//! Multi-Room Stream Relay & Concurrent Fan-Out: allows multiple televisions and DVR captures
//! in the household to share a single upstream IPTV provider connection over LAN.
//!
//! What comes in is kept for a while (`timeshift.rs`) and every television is served from there, so
//! each can pause, go back and catch up on its own while the provider sees one connection. A channel that
//! is being recorded here comes over the recording's connection (`live_feed.rs`), whichever was first.

use crate::state::AppState;
use crate::timeshift::{Reader, TimeshiftBuffer, TimeshiftInfo};
use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use hmac::{Hmac, Mac};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, watch};

pub const PRE_ROLL_BYTES_MAX: usize = 512 * 1024; // 512 KB pre-roll buffer for instant player lock
pub const BROADCAST_CAPACITY: usize = 256; // Ring buffer of stream chunks
pub const IDLE_GRACE_PERIOD_SECS: u64 = 12; // Keep upstream stream alive for 12s after last client disconnects
pub const STREAM_TOKEN_VALIDITY_MS: i64 = 24 * 3600 * 1000; // 24 hours
/// How long a television waits for the relay's first bytes before it is told to go direct.
pub const FIRST_BYTES_WAIT: Duration = Duration::from_secs(6);
/// Reconnects after a stream that was flowing drops, before the relay gives up.
pub const MAX_RECONNECTS: u32 = 3;
/// Refusals (before any bytes, with no success since) after which the relay steps aside.
pub const REFUSALS_TO_STEP_ASIDE: usize = 3;
/// How long the relay stays aside after the last refusal before televisions may try it again.
pub const STEP_ASIDE_MS: i64 = 6 * 3600 * 1000;

// The relay must never hammer a provider (owner, 26 Nov 2026). Every upstream request is one of the
// household's few provider connections (1-2 on these accounts), and a provider at its limit answers
// every extra one with a refusal, so retrying is what keeps it refusing.
/// After a provider refuses, it is not asked again for this long; doubled per refusal in a row.
pub const HOST_COOLDOWN_MS: i64 = 60_000;
pub const HOST_COOLDOWN_MAX_MS: i64 = 10 * 60_000;
/// The most upstream connections the relay holds to one provider at once.
pub const MAX_UPSTREAM_PER_HOST: usize = 2;
/// Waits before each reconnect after a flowing stream drops, in seconds; then the relay stops.
pub const RECONNECT_WAITS_S: [u64; 3] = [2, 5, 10];
/// A stream that has flowed this long since its last drop has its reconnects back: a channel left on
/// all evening drops now and then, and four drops in five hours is not a provider refusing.
pub const FLOWING_AGAIN: Duration = Duration::from_secs(60);
/// The most connections to one box in the house (an aerial tuner) at once. It has no account to
/// lock, says itself when it is full, and is left out of the refusals above.
pub const MAX_AT_HOME: usize = 4;
/// The grace period for a player that gives its name: it comes back under it within a moment or not at all.
const NAMED_GRACE_SECS: u64 = 3;
/// A television asks what is kept just before it goes back or forward in it. The player closes one stream before it
/// opens the next, and one that was slow to stop took four and a half seconds over it: the channel was let go in between,
/// and with it the half hour that was kept (`.246`, 24 Dec 2026). One that is leaving says so, and is not waited for.
const JUMP_GRACE_SECS: u64 = 15;
/// How long a television waits for what came before it joined to be put in place. It takes well under one.
const READY_WITHIN: Duration = Duration::from_secs(2);
/// How long a new connection waits for the one it replaces to be closed.
const LET_GO: Duration = Duration::from_secs(1);
/// After the disk would not take what is kept, channels go through without being kept for this long.
const DISK_TROUBLE_MS: i64 = 10 * 60_000;
/// A player whose connection broke asks again within this time, or it has gone.
const LEFT_OFF: Duration = Duration::from_secs(120);
/// What a television had been sent but not yet shown when its connection broke, about.
const NOT_YET_SHOWN_MS: i64 = 3_000;
/// Nearer than this to the newest, a player that comes back to a live channel is given it live.
const AS_GOOD_AS_LIVE_MS: i64 = 10_000;

/// Whether an address is a box on the household's own network.
pub fn at_home(host: &str) -> bool {
    host.parse::<std::net::Ipv4Addr>().is_ok_and(|ip| ip.is_private() || ip.is_link_local())
}

/// The provider a stream belongs to, by host name.
pub fn host_of(url: &str) -> String {
    reqwest::Url::parse(url).ok().and_then(|u| u.host_str().map(str::to_ascii_lowercase)).unwrap_or_default()
}

type HmacSha256 = Hmac<Sha256>;

impl LeftOff {
    fn of(p: Player) -> Option<LeftOff> {
        let relay = &p.guard.relay;
        let ts = relay.timeshift.as_ref()?;
        let at_ms = ts.at_of(p.reached.load(Ordering::Relaxed))?;
        let moved_on = at_ms - p.started_ms.or_else(|| ts.epoch_ms())? >= AS_GOOD_AS_LIVE_MS;
        Some(LeftOff {
            opening: p.opening?,
            key: relay.key.clone(),
            at_ms,
            stuck: if moved_on { 0 } else { p.stuck + 1 },
            since: Instant::now(),
        })
    }
}

/// Why something a provider sent is not a stream that can be kept and passed on, if it is not: a
/// playlist only names the pieces, which the television has to fetch itself.
pub(crate) fn not_a_stream(content_type: &str, first: &[u8]) -> Option<&'static str> {
    let kind = content_type.to_ascii_lowercase();
    let text = first.trim_ascii_start();
    if kind.contains("mpegurl") || text.starts_with(b"#EXTM3U") {
        return Some("this channel comes as a playlist, which only the television can follow");
    }
    if kind.contains("dash+xml") || text.starts_with(b"<MPD") {
        return Some("this channel comes in pieces, which only the television can follow");
    }
    (kind.starts_with("text/html") || text.starts_with(b"<!DOCTYPE") || text.starts_with(b"<html"))
        .then_some("the provider sent a page, not a channel")
}

pub struct ActiveRelay {
    pub key: String,
    pub upstream_url: String,
    pub channel_id: Option<String>,
    pub channel_name: Option<String>,
    pub broadcast_tx: broadcast::Sender<Bytes>,
    pub active_subscribers: Arc<AtomicUsize>,
    pub total_bytes_relayed: Arc<AtomicU64>,
    pub upstream_bytes_received: Arc<AtomicU64>,
    pub started_at_ms: i64,
    pub last_chunk_at_ms: Arc<AtomicI64>,
    pub recent_chunks: Arc<RwLock<VecDeque<Bytes>>>,
    pub recent_bytes: Arc<AtomicUsize>,
    pub stop_tx: watch::Sender<bool>,
    pub timeshift: Option<Arc<TimeshiftBuffer>>,
    /// True once the provider's connection is closed.
    pub over_tx: watch::Sender<bool>,
    /// False while what a stream that was open here already has sent lately is being put in place.
    ready: watch::Sender<bool>,
    /// Watched by a player that gives its name, and so says when it has gone.
    pub named: AtomicBool,
    /// When a television last asked what is kept of it.
    asked_at: std::sync::Mutex<Option<Instant>>,
    /// Why the relay stopped, once it has: televisions waiting for it are told at once.
    pub failure: Arc<RwLock<Option<String>>>,
}

impl ActiveRelay {
    fn unwatched(&self) -> bool {
        self.active_subscribers.load(Ordering::SeqCst) == 0
    }

    fn why_stopped(&self) -> Option<String> {
        self.failure.read().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

pub struct SubscriberGuard {
    relay: Arc<ActiveRelay>,
    released: AtomicBool,
}

impl SubscriberGuard {
    /// Stops counting this television, once however often it is asked.
    fn release(&self) {
        if !self.released.swap(true, Ordering::SeqCst) {
            self.relay.active_subscribers.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

impl Drop for SubscriberGuard {
    fn drop(&mut self) {
        self.release();
    }
}

/// One television's player and what it is watching through here. A player shows one channel at a
/// time, so the next one it asks for ends this one at once: the provider's connection must not be
/// held for a channel that has been left while the player is refused the one it went to.
struct Player {
    number: u64,
    guard: Arc<SubscriberGuard>,
    /// Where on the channel's clock its stream began; none is the channel's very beginning.
    started_ms: Option<i64>,
    since: Instant,
    end_tx: watch::Sender<bool>,
    /// The television's own number for this opening of the channel, and how far it has been sent.
    opening: Option<String>,
    reached: Arc<AtomicU64>,
    stuck: u32,
}

/// Where a player had got to when its connection broke. Its software asks for the same address again
/// by itself, and that must not take the viewer back to where the address began, nor on to live.
struct LeftOff {
    opening: String,
    key: String,
    at_ms: i64,
    stuck: u32,
    since: Instant,
}

pub struct StreamRelayManager {
    relays: Arc<RwLock<HashMap<String, Arc<ActiveRelay>>>>,
    wall: crate::state::WallClock,
    /// Where every live stream comes in, for the recordings as well.
    pub feeds: Arc<crate::live_feed::LiveFeeds>,
    timeshift_dir: Option<std::path::PathBuf>,
    timeshift_minutes: u64,
    /// When the provider refused the Companion before sending anything, and why (newest last).
    refusals: std::sync::Mutex<VecDeque<(i64, String)>>,
    last_success_ms: AtomicI64,
    /// Where the refusals are kept, so a restart does not offer a refused relay again.
    refusals_file: Option<std::path::PathBuf>,
    /// Per provider host: not to be asked again before this time, and refusals in a row.
    cooldowns: std::sync::Mutex<HashMap<String, (i64, u32)>>,
    players: std::sync::Mutex<HashMap<String, Player>>,
    left_off: std::sync::Mutex<HashMap<String, LeftOff>>,
    next_player: AtomicU64,
    disk_trouble_until: AtomicI64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RelaySummary {
    pub key: String,
    pub channel_id: Option<String>,
    pub channel_name: Option<String>,
    pub sanitized_url: String,
    pub active_subscribers: usize,
    pub upstream_bytes_received: u64,
    pub total_bytes_relayed: u64,
    pub upstream_streams_saved: usize,
    pub uptime_seconds: u64,
    pub timeshift_buffer_seconds: u64,
}

pub fn url_hash(url: &str) -> String {
    let mut h = Sha256::new();
    h.update(url.as_bytes());
    format!("{:x}", h.finalize())
}

pub fn sanitize_stream_url(url: &str) -> String {
    if let Ok(mut parsed) = reqwest::Url::parse(url) {
        let _ = parsed.set_password(None);
        let _ = parsed.set_username("");

        // Redact Xtream path: /live/<user>/<pass>/<id> or /movie/... or /series/...
        let path = parsed.path().to_string();
        let segments: Vec<&str> = path.split('/').collect();
        if segments.len() >= 5 && (segments[1] == "live" || segments[1] == "movie" || segments[1] == "series") {
            let mut new_segments = segments;
            new_segments[2] = "***";
            new_segments[3] = "***";
            let new_path = new_segments.join("/");
            parsed.set_path(&new_path);
        }

        let query_pairs: Vec<(String, String)> = parsed.query_pairs().map(|(k, v)| {
            if k.eq_ignore_ascii_case("password") || k.eq_ignore_ascii_case("pass") || k.eq_ignore_ascii_case("token") {
                (k.into_owned(), "***".to_string())
            } else {
                (k.into_owned(), v.into_owned())
            }
        }).collect();
        parsed.query_pairs_mut().clear().extend_pairs(query_pairs);
        parsed.to_string()
    } else {
        url.split('?').next().unwrap_or(url).to_string()
    }
}

impl StreamRelayManager {
    pub fn new(
        wall: crate::state::WallClock,
        data_dir: Option<std::path::PathBuf>,
        timeshift_enabled: bool,
        timeshift_minutes: u64,
        feeds: Arc<crate::live_feed::LiveFeeds>,
    ) -> Arc<Self> {
        let refusals_file = data_dir.as_ref().map(|d| d.join("stream_relay_refusals.json"));
        let (refusals, last_success) = refusals_file.as_ref()
            .and_then(|f| std::fs::read(f).ok())
            .and_then(|b| serde_json::from_slice::<(Vec<(i64, String)>, i64)>(&b).ok())
            .map(|(list, ok)| (list.into_iter().collect::<VecDeque<_>>(), ok))
            .unwrap_or_default();
        let timeshift_dir = if timeshift_enabled { data_dir } else { None };

        Arc::new(Self {
            relays: Arc::new(RwLock::new(HashMap::new())),
            wall,
            feeds,
            timeshift_dir,
            timeshift_minutes,
            refusals: std::sync::Mutex::new(refusals),
            last_success_ms: AtomicI64::new(last_success),
            refusals_file,
            cooldowns: std::sync::Mutex::new(HashMap::new()),
            players: std::sync::Mutex::new(HashMap::new()),
            left_off: std::sync::Mutex::new(HashMap::new()),
            next_player: AtomicU64::new(1),
            disk_trouble_until: AtomicI64::new(0),
        })
    }

    fn players(&self) -> std::sync::MutexGuard<'_, HashMap<String, Player>> {
        self.players.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The player is about to be given something else: what it was watching ends now.
    pub fn let_go(&self, player: &str) {
        self.end_player(player);
    }

    fn end_player(&self, player: &str) -> Option<Arc<ActiveRelay>> {
        let p = self.players().remove(player)?;
        p.guard.release();
        p.end_tx.send_replace(true);
        Some(p.guard.relay.clone())
    }

    /// The player is going somewhere that does not come through here, to the provider itself perhaps:
    /// its channel is closed now, not after the grace period, unless somebody else is watching it.
    /// `key` is that channel: a player that closed its connection before it said so is not known here
    /// any more, and the grace period then kept the provider's line for three seconds it was wanted in.
    pub async fn leave(&self, player: &str, key: &str) {
        let watched = self.end_player(player);
        let Some(relay) = watched.or_else(|| self.get_relay(key)).filter(|r| r.unwatched()) else { return };
        let mut over = relay.over_tx.subscribe();
        relay.stop_tx.send_replace(true);
        let _ = tokio::time::timeout(LET_GO, over.wait_for(|over| *over)).await;
    }

    /// Notes what a player is watching. Its number tells this stream from a later one of the same player.
    fn note_player(&self, player: &str, mut noted: Player) -> u64 {
        noted.guard.relay.named.store(true, Ordering::Relaxed);
        noted.number = self.next_player.fetch_add(1, Ordering::Relaxed);
        let number = noted.number;
        self.players().insert(player.to_string(), noted);
        number
    }

    /// The player's stream is over. Where it had got to is kept a while, in case it comes back.
    fn forget_player(&self, player: &str, number: u64) {
        let mut players = self.players();
        if players.get(player).is_some_and(|p| p.number == number) {
            let gone = players.remove(player);
            drop(players);
            if let Some(left) = gone.and_then(LeftOff::of) {
                let mut kept = self.left_off.lock().unwrap_or_else(|e| e.into_inner());
                kept.retain(|_, l| l.since.elapsed() < LEFT_OFF);
                kept.insert(player.to_string(), left);
            }
        }
    }

    /// Ends what the player was watching, and says where to carry on from when this is the same
    /// opening of the same channel again: its connection broke, nobody chose anything.
    fn come_back(&self, player: &str, opening: Option<&str>, key: &str) -> Option<(i64, u32)> {
        let watching = self.players().remove(player);
        let left = match watching {
            Some(p) => {
                p.guard.release();
                p.end_tx.send_replace(true);
                LeftOff::of(p)
            }
            None => self.left_off.lock().unwrap_or_else(|e| e.into_inner()).remove(player),
        }?;
        (Some(left.opening.as_str()) == opening && left.key == key && left.since.elapsed() < LEFT_OFF)
            // Breaking off at the same spot again and again, a little more of it is left out each time.
            .then(|| (left.at_ms + (left.stuck.saturating_sub(1) as i64 * 2 - 1) * NOT_YET_SHOWN_MS, left.stuck))
    }

    /// Why this provider must not be asked now, or `None`.
    pub fn cooldown_reason(&self, host: &str) -> Option<String> {
        let now = (self.wall)();
        let map = self.cooldowns.lock().unwrap_or_else(|e| e.into_inner());
        let (until, streak) = *map.get(host)?;
        (until > now).then(|| format!(
            "{host} refused the Companion {streak} time{} in a row; not asking it again for {} s",
            if streak == 1 { "" } else { "s" }, (until - now + 999) / 1000,
        ))
    }

    fn note_host_refusal(&self, host: &str) {
        let now = (self.wall)();
        let mut map = self.cooldowns.lock().unwrap_or_else(|e| e.into_inner());
        let entry = map.entry(host.to_string()).or_insert((0, 0));
        entry.1 += 1;
        let wait = (HOST_COOLDOWN_MS << (entry.1 - 1).min(8)).min(HOST_COOLDOWN_MAX_MS);
        entry.0 = now + wait;
    }

    fn note_host_success(&self, host: &str) {
        self.cooldowns.lock().unwrap_or_else(|e| e.into_inner()).remove(host);
    }

    fn save_refusals(&self, list: &VecDeque<(i64, String)>) {
        if let Some(f) = &self.refusals_file {
            let body = (list.iter().cloned().collect::<Vec<_>>(), self.last_success_ms.load(Ordering::Relaxed));
            if let Ok(bytes) = serde_json::to_vec(&body) {
                let _ = std::fs::write(f, bytes);
            }
        }
    }

    fn note_refusal(&self, why: &str) {
        let now = (self.wall)();
        let mut list = self.refusals.lock().unwrap_or_else(|e| e.into_inner());
        list.push_back((now, why.to_string()));
        while list.len() > 16 {
            list.pop_front();
        }
        self.save_refusals(&list);
    }

    fn note_success(&self) {
        self.last_success_ms.store((self.wall)(), Ordering::Relaxed);
        let list = self.refusals.lock().unwrap_or_else(|e| e.into_inner());
        self.save_refusals(&list);
    }

    /// Why televisions should not use the relay now, or `None`. When the provider refuses the
    /// Companion itself (26 Nov 2026: HTTP 502 on every channel, the televisions reaching the
    /// provider through a VPN the Companion is not on), every channel change waited for the relay
    /// to fail before playing direct, about 11 s a zap. After [`REFUSALS_TO_STEP_ASIDE`] refusals
    /// with no success since, the card withdraws the relay for [`STEP_ASIDE_MS`] and says why.
    pub fn stepped_aside(&self) -> Option<String> {
        let now = (self.wall)();
        let since_success = self.last_success_ms.load(Ordering::Relaxed);
        let list = self.refusals.lock().unwrap_or_else(|e| e.into_inner());
        let recent: Vec<&(i64, String)> = list.iter()
            .filter(|(at, _)| *at > since_success && now - *at < STEP_ASIDE_MS).collect();
        if recent.len() < REFUSALS_TO_STEP_ASIDE {
            return None;
        }
        let (_, last) = recent.last()?;
        Some(format!(
            "the IPTV provider refused the Companion {} times ({last}); televisions play channels directly until it is tried again",
            recent.len()
        ))
    }

    pub fn generate_stream_token(&self, secret: &[u8; 32], key: &str, expires_at_ms: i64) -> String {
        let mut mac = HmacSha256::new_from_slice(secret).expect("HMAC can take 32-byte key");
        mac.update(format!("{key}:{expires_at_ms}").as_bytes());
        let result = mac.finalize().into_bytes();
        crate::auth::b64(&result)
    }

    pub fn verify_stream_token(
        &self,
        secret: &[u8; 32],
        key: &str,
        token: &str,
        expires_at_ms: i64,
        now_ms: i64,
    ) -> bool {
        if now_ms > expires_at_ms {
            return false;
        }
        let Some(given_bytes) = crate::auth::unb64(token) else {
            return false;
        };
        let mut mac = HmacSha256::new_from_slice(secret).expect("HMAC can take 32-byte key");
        mac.update(format!("{key}:{expires_at_ms}").as_bytes());
        mac.verify_slice(&given_bytes).is_ok()
    }

    pub async fn subscribe(
        self: &Arc<Self>,
        upstream_url: &str,
        channel_id: Option<String>,
        channel_name: Option<String>,
    ) -> Result<(Vec<Bytes>, broadcast::Receiver<Bytes>, SubscriberGuard), String> {
        let key = url_hash(upstream_url);

        // Check if relay already exists
        let relay = {
            let read = self.relays.read().unwrap_or_else(|e| e.into_inner());
            read.get(&key).cloned()
        };

        let relay = match relay {
            Some(r) => r,
            None => {
                let mut write = self.relays.write().unwrap_or_else(|e| e.into_inner());
                if let Some(r) = write.get(&key) {
                    r.clone()
                } else {
                    // A new upstream connection: never to a provider that just refused, and never
                    // more than MAX_UPSTREAM_PER_HOST to one provider. The television goes direct.
                    let host = host_of(upstream_url);
                    // One that is coming in already, for a recording, asks the provider for nothing.
                    let coming_in = self.feeds.has_open(upstream_url);
                    if let Some(why) = self.cooldown_reason(&host).filter(|_| !coming_in) {
                        return Err(why);
                    }
                    // A channel nobody is watching any more gives its connection up to this one, and
                    // this one waits until it is closed: many accounts have a single line.
                    let left: Vec<Arc<ActiveRelay>> = write.values()
                        .filter(|r| r.unwatched() && host_of(&r.upstream_url) == host).cloned().collect();
                    let mut closing = Vec::new();
                    for relay in left {
                        write.remove(&relay.key);
                        closing.push(relay.over_tx.subscribe());
                        relay.stop_tx.send_replace(true);
                    }
                    let held = write.values().filter(|r| host_of(&r.upstream_url) == host).count();
                    if !coming_in && held >= if at_home(&host) { MAX_AT_HOME } else { MAX_UPSTREAM_PER_HOST } {
                        return Err(format!("the Companion already holds {held} connections to {host}; play this one directly"));
                    }
                    let (broadcast_tx, _) = broadcast::channel(BROADCAST_CAPACITY);
                    let (stop_tx, stop_rx) = watch::channel(false);
                    let now = (self.wall)();
                    let kept_in = self.timeshift_dir.as_ref()
                        .filter(|_| self.timeshift_minutes > 0 && now >= self.disk_trouble_until.load(Ordering::Relaxed));
                    let timeshift = kept_in.and_then(|dir| {
                        TimeshiftBuffer::new(&key, dir, self.timeshift_minutes, self.wall.clone())
                            .map_err(|e| eprintln!("live rewind {key}: nothing can be kept in {}: {e}", dir.display())).ok()
                    });

                    let new_relay = Arc::new(ActiveRelay {
                        key: key.clone(),
                        upstream_url: upstream_url.to_string(),
                        channel_id,
                        channel_name,
                        broadcast_tx,
                        active_subscribers: Arc::new(AtomicUsize::new(0)),
                        total_bytes_relayed: Arc::new(AtomicU64::new(0)),
                        upstream_bytes_received: Arc::new(AtomicU64::new(0)),
                        started_at_ms: now,
                        last_chunk_at_ms: Arc::new(AtomicI64::new(now)),
                        recent_chunks: Arc::new(RwLock::new(VecDeque::new())),
                        recent_bytes: Arc::new(AtomicUsize::new(0)),
                        stop_tx,
                        timeshift,
                        over_tx: watch::channel(false).0,
                        ready: watch::channel(!coming_in).0,
                        named: AtomicBool::new(false),
                        asked_at: std::sync::Mutex::new(None),
                        failure: Arc::new(RwLock::new(None)),
                    });
                    write.insert(key.clone(), new_relay.clone());

                    // Spawn upstream ingestion worker
                    let mgr = self.clone();
                    let r = new_relay.clone();
                    tokio::spawn(async move {
                        let _ = tokio::time::timeout(LET_GO, async {
                            for over in &mut closing {
                                let _ = over.wait_for(|over| *over).await;
                            }
                        }).await;
                        run_upstream_ingest(mgr, r, stop_rx).await;
                    });

                    new_relay
                }
            }
        };

        // Increment subscribers
        relay.active_subscribers.fetch_add(1, Ordering::SeqCst);
        let guard = SubscriberGuard { relay: relay.clone(), released: AtomicBool::new(false) };
        let _ = tokio::time::timeout(READY_WITHIN, relay.ready.subscribe().wait_for(|ready| *ready)).await;

        // Pre-roll buffer snapshot
        let pre_roll: Vec<Bytes> = {
            let recent = relay.recent_chunks.read().unwrap_or_else(|e| e.into_inner());
            recent.iter().cloned().collect()
        };

        let rx = relay.broadcast_tx.subscribe();

        Ok((pre_roll, rx, guard))
    }

    /// Takes a finished relay off the list. A newer one of the same channel stays.
    fn remove_relay(&self, relay: &Arc<ActiveRelay>) {
        let mut write = self.relays.write().unwrap_or_else(|e| e.into_inner());
        if write.get(&relay.key).is_some_and(|r| Arc::ptr_eq(r, relay)) {
            write.remove(&relay.key);
        }
    }

    /// Unpairing: every relay is closed (its timeshift buffer's folder with it), and the refused
    /// providers' hosts are forgotten with the household's other data.
    pub fn forget_all(&self) {
        let drained: Vec<Arc<ActiveRelay>> = {
            let mut write = self.relays.write().unwrap_or_else(|e| e.into_inner());
            write.drain().map(|(_, relay)| relay).collect()
        };
        for relay in drained {
            relay.stop_tx.send_replace(true);
            if let Some(ts) = &relay.timeshift {
                ts.close();
            }
        }
        // Somebody well behind may still be reading a channel that has already stopped.
        for (_, p) in self.players().drain() {
            if let Some(ts) = &p.guard.relay.timeshift {
                ts.close();
            }
            p.end_tx.send_replace(true);
        }
        self.cooldowns.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.refusals.lock().unwrap_or_else(|e| e.into_inner()).clear();
        if let Some(path) = &self.refusals_file {
            match std::fs::remove_file(path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => eprintln!("unpair: cannot delete {}: {e}", path.display()),
            }
        }
    }

    pub fn get_relay(&self, key: &str) -> Option<Arc<ActiveRelay>> {
        let read = self.relays.read().unwrap_or_else(|e| e.into_inner());
        read.get(key).cloned()
    }

    pub fn timeshift_info(&self, key: &str, player: Option<&str>) -> Option<TimeshiftInfo> {
        if let (Some(relay), true) = (self.get_relay(key), player.is_some()) {
            *relay.asked_at.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
        }
        let watching = player.and_then(|p| self.players().get(p).map(|p| (p.guard.relay.clone(), p.started_ms, p.since)));
        if let Some((relay, started, since)) = watching.filter(|(relay, _, _)| relay.key == key) {
            if let Some(ts) = &relay.timeshift {
                return Some(TimeshiftInfo {
                    player_start_ms: started.or_else(|| ts.epoch_ms()),
                    player_for_ms: Some(since.elapsed().as_millis() as i64),
                    ..ts.info()
                });
            }
        }
        self.get_relay(key).and_then(|r| r.timeshift.as_ref().map(|ts| ts.info()))
    }

    pub fn active_summaries(&self) -> Vec<RelaySummary> {
        let now = (self.wall)();
        let read = self.relays.read().unwrap_or_else(|e| e.into_inner());
        read.values().map(|r| {
            let subs = r.active_subscribers.load(Ordering::Relaxed);
            let upstream_bytes = r.upstream_bytes_received.load(Ordering::Relaxed);
            let relayed_bytes = r.total_bytes_relayed.load(Ordering::Relaxed);
            let uptime = (now.saturating_sub(r.started_at_ms) / 1000).max(0) as u64;
            let timeshift_seconds = r.timeshift.as_ref().map(|ts| ts.buffer_seconds()).unwrap_or(0);
            RelaySummary {
                key: r.key.clone(),
                channel_id: r.channel_id.clone(),
                channel_name: r.channel_name.clone(),
                sanitized_url: sanitize_stream_url(&r.upstream_url),
                active_subscribers: subs,
                upstream_bytes_received: upstream_bytes,
                total_bytes_relayed: relayed_bytes,
                upstream_streams_saved: subs.saturating_sub(1),
                uptime_seconds: uptime,
                timeshift_buffer_seconds: timeshift_seconds,
            }
        }).collect()
    }

    pub fn total_streams_saved(&self) -> usize {
        let read = self.relays.read().unwrap_or_else(|e| e.into_inner());
        read.values().map(|r| {
            let subs = r.active_subscribers.load(Ordering::Relaxed);
            subs.saturating_sub(1)
        }).sum()
    }
}

/// Puts away what came of a channel at `at_ms`, for every television that watches it. The error is why the
/// relay has to stop.
fn put_away(manager: &StreamRelayManager, relay: &ActiveRelay, at_ms: i64, chunk: &Bytes) -> Result<(), String> {
    // Every television is served from what is kept, when it is kept.
    if let Some(ts) = &relay.timeshift {
        return ts.write_as_of(at_ms, chunk).map_err(|e| {
            eprintln!("live rewind {}: the disk would not take it: {e}", relay.key);
            manager.disk_trouble_until.store((manager.wall)() + DISK_TROUBLE_MS, Ordering::Relaxed);
            format!("the Companion's disk would not take the stream: {e}")
        });
    }
    let mut recent = relay.recent_chunks.write().unwrap_or_else(|e| e.into_inner());
    recent.push_back(chunk.clone());
    let mut total = relay.recent_bytes.fetch_add(chunk.len(), Ordering::Relaxed) + chunk.len();
    while total > PRE_ROLL_BYTES_MAX && recent.len() > 1 {
        if let Some(front) = recent.pop_front() {
            relay.recent_bytes.fetch_sub(front.len(), Ordering::Relaxed);
            total = total.saturating_sub(front.len());
        }
    }
    Ok(())
}

async fn run_upstream_ingest(
    manager: Arc<StreamRelayManager>,
    relay: Arc<ActiveRelay>,
    mut stop_rx: watch::Receiver<bool>,
) {
    let mut reconnects = 0u32;
    let mut why_stopped: Option<String> = None;
    let host = host_of(&relay.upstream_url);
    let ours = at_home(&host);
    let mut coming: Option<crate::live_feed::Share> = None;
    // What is open here already, for a recording, comes with its last seconds: a television that joins has a
    // picture to start on, and enough of it to last until the provider sends more.
    let mut joined = None;
    if let Some((lately, share)) = manager.feeds.join_with_lately(&relay.upstream_url) {
        joined = Some(share);
        let (manager, relay, now, wall) = (manager.clone(), relay.clone(), Instant::now(), (manager.wall)());
        let put = tokio::task::spawn_blocking(move || {
            lately.iter().try_for_each(|(came, piece)| put_away(&manager, &relay, wall - now.saturating_duration_since(*came).as_millis() as i64, piece))
        }).await;
        why_stopped = put.unwrap_or_else(|e| Err(e.to_string())).err();
    }
    relay.ready.send_replace(true);
    let disk_refused = why_stopped.is_some();

    'outer: loop {
        if disk_refused || *stop_rx.borrow() {
            break 'outer;
        }
        if reconnects > 0 {
            // A pause before every reconnect, longer each time; never straight back.
            let Some(wait) = RECONNECT_WAITS_S.get(reconnects as usize - 1) else { break 'outer };
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(*wait)) => {},
                _ = stop_rx.changed() => break 'outer,
            }
            if relay.unwatched() {
                break 'outer;
            }
        }
        if let Some(why) = manager.cooldown_reason(&host).filter(|_| !manager.feeds.has_open(&relay.upstream_url)) {
            why_stopped = Some(why);
            break 'outer;
        }
        let headers = Default::default();
        let answer = match joined.take() {
            Some(share) => Ok(share),
            None => tokio::select! {
                answer = manager.feeds.open(&relay.upstream_url, &headers) => answer,
                _ = stop_rx.changed() => break 'outer,
            },
        };
        let stream = match answer {
            Ok(share) => coming.insert(share),
            Err(why) => {
                eprintln!("stream relay {}: {why}", relay.key);
                // Before any bytes, a refusal is final: the televisions go direct at once rather
                // than wait while the relay knocks on the provider (a refused provider is often
                // one at its connection limit, and every retry is another connection).
                if !ours {
                    manager.note_host_refusal(&host);
                    if relay.upstream_bytes_received.load(Ordering::Relaxed) == 0 {
                        manager.note_refusal(&why);
                    }
                }
                why_stopped = Some(why);
                break 'outer;
            }
        };

        let content_type = stream.content_type.clone();
        let mut idle_since: Option<Instant> = None;
        let connected = Instant::now();

        loop {
            tokio::select! {
                _ = stop_rx.changed() => {
                    break 'outer;
                }
                chunk_opt = stream.next() => {
                    match chunk_opt {
                        Some(Ok(chunk)) => {
                            let len = chunk.len();
                            if relay.upstream_bytes_received.load(Ordering::Relaxed) == 0 {
                                // The provider has answered, so this counts against nobody.
                                if let Some(why) = not_a_stream(&content_type, &chunk) {
                                    why_stopped = Some(why.into());
                                    break 'outer;
                                }
                            }
                            if relay.upstream_bytes_received.load(Ordering::Relaxed) == 0 && !ours {
                                manager.note_success();
                                manager.note_host_success(&host);
                            }
                            relay.upstream_bytes_received.fetch_add(len as u64, Ordering::Relaxed);
                            relay.last_chunk_at_ms.store((manager.wall)(), Ordering::Relaxed);

                            if let Err(why) = put_away(&manager, &relay, (manager.wall)(), &chunk) {
                                why_stopped = Some(why);
                                break 'outer;
                            }

                            let sub_count = relay.active_subscribers.load(Ordering::Relaxed);
                            if sub_count > 0 {
                                idle_since = None;
                                relay.total_bytes_relayed.fetch_add((len * sub_count) as u64, Ordering::Relaxed);
                                if relay.timeshift.is_none() {
                                    let _ = relay.broadcast_tx.send(chunk);
                                }
                            } else {
                                let now = Instant::now();
                                match idle_since {
                                    None => idle_since = Some(now),
                                    Some(since) => {
                                        let named = relay.named.load(Ordering::Relaxed);
                                        let asked = relay.asked_at.lock().unwrap_or_else(|e| e.into_inner()).map(|at| now.saturating_duration_since(at));
                                        if is_given_up(now.duration_since(since), named, asked) {
                                            break 'outer;
                                        }
                                    }
                                }
                            }
                        }
                        Some(Err(why)) => {
                            eprintln!("stream relay {}: {why}", relay.key);
                            why_stopped = Some(why);
                            break;
                        }
                        None => {
                            why_stopped = Some("this Companion fell too far behind the stream".into());
                            break;
                        }
                    }
                }
            }
        }

        if relay.unwatched() {
            break 'outer;
        }
        if connected.elapsed() >= FLOWING_AGAIN {
            reconnects = 0;
        }
        reconnects += 1;
        if reconnects > MAX_RECONNECTS {
            break 'outer;
        }
    }

    // The provider's connection first, unless a recording still has it: what follows says it is closed.
    if let Some(share) = coming.take() {
        share.leave().await;
    }

    // Tell every television still attached that this relay is finished, so its player moves on
    // (to the direct stream it holds as a fallback) instead of waiting on a silent connection.
    *relay.failure.write().unwrap_or_else(|e| e.into_inner()) =
        Some(why_stopped.unwrap_or_else(|| "the relay stopped".into()));
    manager.remove_relay(&relay);
    // One that is behind live still gets what was kept.
    if let Some(ts) = &relay.timeshift {
        ts.finish();
    }
    relay.over_tx.send_replace(true);
    relay.stop_tx.send_replace(true);
}

/// Whether a channel nobody is reading is let go of. `asked` is how long ago a television asked what is kept of it.
fn is_given_up(idle: Duration, named: bool, asked: Option<Duration>) -> bool {
    let grace = if named { NAMED_GRACE_SECS } else { IDLE_GRACE_PERIOD_SECS };
    idle.as_secs() >= grace && asked.is_none_or(|ago| ago.as_secs() >= JUMP_GRACE_SECS)
}

/// What a stream address asks for. A television writes it with Java's `URLEncoder`, so every escape
/// is read, not only the few a plain address needs.
#[derive(Debug, Default)]
struct Asked {
    url: Option<String>,
    token: Option<String>,
    expires: Option<i64>,
    channel_id: Option<String>,
    channel_name: Option<String>,
    /// Which player is asking: one shows one channel at a time.
    player: Option<String>,
    /// Its own number for this opening: the same one again is the same viewing, broken off.
    opening: Option<String>,
    from_ms: Option<i64>,
}

fn asked(query: Option<&str>) -> Asked {
    let mut out = Asked::default();
    let Ok(parsed) = reqwest::Url::parse(&format!("http://companion/?{}", query.unwrap_or_default())) else { return out };
    for (k, v) in parsed.query_pairs() {
        let v = v.into_owned();
        match &*k {
            "url" => out.url = Some(v),
            // A plus sign sent as it stands reads as a space.
            "token" => out.token = Some(v.replace(' ', "+")),
            "expires" => out.expires = v.parse().ok(),
            "channel_id" => out.channel_id = Some(v),
            "channel_name" => out.channel_name = Some(v),
            "player" => out.player = Some(v).filter(|p| !p.is_empty() && p.len() <= 64),
            "opening" => out.opening = Some(v).filter(|o| !o.is_empty() && o.len() <= 64),
            "from_ms" => out.from_ms = v.parse().ok(),
            _ => {}
        }
    }
    out
}

/// The channel an address asks for, once it is shown to come from a paired television. A refusal is
/// logged with its reason and never with the address, which carries the household's login.
fn admitted(state: &AppState, asked: &Asked, what: &str) -> Result<(String, String), Response> {
    let refuse = |status: StatusCode, why: &str| {
        eprintln!("stream relay: refused a request for {what}: {why}");
        (status, why.to_string()).into_response()
    };
    let Some(url) = asked.url.clone().filter(|u| !u.trim().is_empty()) else {
        return Err(refuse(StatusCode::BAD_REQUEST, "missing 'url' parameter"));
    };
    let (Some(token), Some(expires)) = (&asked.token, asked.expires) else {
        return Err(refuse(StatusCode::UNAUTHORIZED, "the address is not signed"));
    };
    let Some(secret) = state.auth.household_secret() else {
        return Err(refuse(StatusCode::UNAUTHORIZED, "this Companion is not paired"));
    };
    let key = url_hash(&url);
    let now = state.wall_ms();
    if now > expires {
        return Err(refuse(StatusCode::UNAUTHORIZED, "the address has run out"));
    }
    if !state.stream_relay.verify_stream_token(&secret, &key, token, expires, now) {
        return Err(refuse(StatusCode::UNAUTHORIZED, "the signature is not this household's"));
    }
    Ok((url, key))
}

fn video(rx: tokio::sync::mpsc::Receiver<Result<Bytes, std::convert::Infallible>>) -> Response {
    let stream = futures_util::stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|item| (item, rx)) });
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "video/mp2t"),
            (header::CACHE_CONTROL, "no-cache, no-store, must-revalidate"),
            (header::CONNECTION, "keep-alive"),
        ],
        Body::from_stream(stream),
    )
        .into_response()
}

fn no_stream(status: StatusCode, why: &str) -> Response {
    eprintln!("stream relay: nothing to send: {why}");
    (status, format!("Companion relay: {why}")).into_response()
}

/// Who is watching, and for which time of asking.
struct Viewer {
    player: Option<String>,
    opening: Option<String>,
    stuck: u32,
}

/// Serves one television from what is kept of the channel, at its own pace.
async fn send_kept(state: &Arc<AppState>, mut reader: Reader, started_ms: Option<i64>, guard: SubscriberGuard, by: Viewer) -> Response {
    let relay = guard.relay.clone();
    // Answer only once there is something to play. Answering 200 at once and then sending nothing
    // while the provider refused left every player buffering until its own timeout on every
    // channel change (26 Nov 2026). A refusal now reaches the television within seconds as a 502,
    // and its player switches to the direct stream.
    let first = match tokio::time::timeout(FIRST_BYTES_WAIT, reader.next()).await {
        Ok(Some(first)) => first,
        Ok(None) => return no_stream(StatusCode::BAD_GATEWAY, &relay.why_stopped().unwrap_or_else(|| "the relay stopped".into())),
        Err(_) => return no_stream(StatusCode::GATEWAY_TIMEOUT, &format!("no video from the provider within {} s", FIRST_BYTES_WAIT.as_secs())),
    };
    let guard = Arc::new(guard);
    let (end_tx, mut end_rx) = watch::channel(false);
    // Held here for a player that gave no name, so that its stream is not ended by the sender going.
    let unnamed = by.player.is_none().then(|| end_tx.clone());
    let reached = Arc::new(AtomicU64::new(reader.pos()));
    let known = by.player.map(|p| {
        let noted = Player { number: 0, guard: guard.clone(), started_ms, since: Instant::now(), end_tx, opening: by.opening, reached: reached.clone(), stuck: by.stuck };
        let number = state.stream_relay.note_player(&p, noted);
        (p, number)
    });
    // A paused television takes nothing, so little is held for it here; the rest waits on the disk.
    let (tx, rx) = tokio::sync::mpsc::channel(4);
    let manager = state.stream_relay.clone();
    // Paused for longer than is kept, there is nothing left to come back to, and a television
    // switched off while paused would hold the provider's connection for good.
    let patience = Duration::from_millis(relay.timeshift.as_ref().map_or(0, |ts| ts.retention_ms)).max(Duration::from_secs(60));
    tokio::spawn(async move {
        let _unnamed = unnamed;
        let mut piece = Some(first);
        while let Some(bytes) = piece {
            tokio::select! {
                _ = end_rx.wait_for(|end| *end) => break,
                sent = tokio::time::timeout(patience, tx.send(Ok(bytes))) => match sent {
                    Ok(Ok(())) => reached.store(reader.pos(), Ordering::Relaxed),
                    Ok(Err(_)) => break,
                    Err(_) => {
                        eprintln!("live rewind {}: a television paused for longer than is kept was let go", relay.key);
                        break;
                    }
                },
            }
            piece = tokio::select! {
                // The television hung up, or its player went to another channel: let go now, not
                // when the next piece fails to send.
                _ = tx.closed() => None,
                _ = end_rx.wait_for(|end| *end) => None,
                piece = reader.next() => piece,
            };
        }
        guard.release();
        if let Some((player, number)) = known {
            manager.forget_player(&player, number);
        }
    });
    video(rx)
}

pub async fn live_relay_route(State(state): State<Arc<AppState>>, req: Request) -> Response {
    if !state.config.stream_relay {
        return (StatusCode::SERVICE_UNAVAILABLE, "stream relay is disabled").into_response();
    }
    let asked = asked(req.uri().query());
    let (upstream_url, key) = match admitted(&state, &asked, "a live channel") {
        Ok(ok) => ok,
        Err(refused) => return refused,
    };
    // A television that has not re-read the card since the relay stepped aside is answered here,
    // without the provider being asked. What is being recorded here comes in whatever was refused.
    if let Some(why) = state.stream_relay.stepped_aside().filter(|_| !state.stream_relay.feeds.has_open(&upstream_url)) {
        return (StatusCode::SERVICE_UNAVAILABLE, format!("Companion relay: {why}")).into_response();
    }
    let back = asked.player.as_ref().and_then(|p| state.stream_relay.come_back(p, asked.opening.as_deref(), &key));
    let (pre_roll, rx_broadcast, guard) = match state.stream_relay.subscribe(&upstream_url, asked.channel_id, asked.channel_name).await {
        Ok(t) => t,
        Err(e) => return no_stream(StatusCode::BAD_GATEWAY, &e),
    };
    match guard.relay.timeshift.clone() {
        Some(ts) => {
            // One that was paused or well behind when its connection broke is not thrown on to live.
            let behind = back.filter(|(at, _)| ts.epoch_ms().is_some() && ts.end_ms() - at > AS_GOOD_AS_LIVE_MS + NOT_YET_SHOWN_MS);
            let (reader, started_ms) = match behind {
                Some((at, _)) => from_time(&ts, at),
                None => ts.read_live(),
            };
            let by = Viewer { player: asked.player, opening: asked.opening, stuck: behind.map_or(0, |(_, stuck)| stuck) };
            send_kept(&state, reader, started_ms, guard, by).await
        }
        None => send_unkept(pre_roll, rx_broadcast, guard).await,
    }
}

/// A channel that is not being kept: each piece goes to whoever is reading when it comes.
async fn send_unkept(mut pre_roll: Vec<Bytes>, mut rx_broadcast: broadcast::Receiver<Bytes>, guard: SubscriberGuard) -> Response {
    let relay = guard.relay.clone();
    let mut stopped = relay.stop_tx.subscribe();
    if pre_roll.is_empty() {
        let first = tokio::time::timeout(FIRST_BYTES_WAIT, async {
            loop {
                if let Some(why) = relay.why_stopped() {
                    return Err(why);
                }
                tokio::select! {
                    got = rx_broadcast.recv() => match got {
                        Ok(chunk) => return Ok(chunk),
                        Err(broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(broadcast::error::RecvError::Closed) => return Err("the relay stopped".to_string()),
                    },
                    _ = stopped.changed() => continue,
                    _ = tokio::time::sleep(Duration::from_millis(200)) => continue,
                }
            }
        }).await;
        match first {
            Ok(Ok(chunk)) => pre_roll.push(chunk),
            Ok(Err(why)) => return no_stream(StatusCode::BAD_GATEWAY, &why),
            Err(_) => return no_stream(StatusCode::GATEWAY_TIMEOUT, &format!("no video from the provider within {} s", FIRST_BYTES_WAIT.as_secs())),
        }
    }
    let (tx, rx) = tokio::sync::mpsc::channel(64);
    tokio::spawn(async move {
        let _guard = guard; // Drops when this task ends, decrementing active subscribers
        for chunk in pre_roll {
            if tx.send(Ok(chunk)).await.is_err() {
                return;
            }
        }
        loop {
            tokio::select! {
                _ = tx.closed() => break,
                // The relay finished: end this television's stream so its player moves on.
                _ = stopped.changed() => break,
                got = rx_broadcast.recv() => match got {
                    Ok(chunk) => {
                        if tx.send(Ok(chunk)).await.is_err() {
                            break;
                        }
                    }
                    // Client lagged behind live edge: resume with next chunk
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                },
            }
        }
    });
    video(rx)
}

pub async fn status_route(
    State(state): State<Arc<AppState>>,
) -> Response {
    let summaries = state.stream_relay.active_summaries();
    let total_saved = state.stream_relay.total_streams_saved();
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        serde_json::to_string(&serde_json::json!({
            "activeRelays": summaries,
            "totalStreamsSaved": total_saved,
        })).unwrap_or_else(|_| "{}".to_string())
    ).into_response()
}

/// `GET /v1/relay/timeshift?...&from_ms=`: the channel from a time on its own clock. One that is not
/// being kept any more starts as it goes out.
pub async fn timeshift_stream_route(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let asked = asked(req.uri().query());
    let (upstream_url, key) = match admitted(&state, &asked, "part of a channel already shown") {
        Ok(ok) => ok,
        Err(refused) => return refused,
    };
    if !state.config.stream_relay {
        return (StatusCode::SERVICE_UNAVAILABLE, "stream relay is disabled").into_response();
    }
    let back = asked.player.as_ref().and_then(|p| state.stream_relay.come_back(p, asked.opening.as_deref(), &key));
    let (_, _, guard) = match state.stream_relay.subscribe(&upstream_url, asked.channel_id, asked.channel_name).await {
        Ok(t) => t,
        Err(e) => return no_stream(StatusCode::BAD_GATEWAY, &e),
    };
    let Some(ts) = guard.relay.timeshift.clone() else {
        return no_stream(StatusCode::CONFLICT, "nothing is being kept of this channel");
    };
    let (reader, started_ms) = match back.map(|(at, _)| at).or(asked.from_ms).filter(|_| ts.epoch_ms().is_some()) {
        Some(from) => from_time(&ts, from),
        None => ts.read_live(),
    };
    let by = Viewer { player: asked.player, opening: asked.opening, stuck: back.map_or(0, |(_, stuck)| stuck) };
    send_kept(&state, reader, started_ms, guard, by).await
}

fn from_time(ts: &Arc<TimeshiftBuffer>, at_ms: i64) -> (Reader, Option<i64>) {
    let (reader, at) = ts.read_from(at_ms);
    (reader, Some(at))
}

pub async fn timeshift_info_route(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let asked = asked(req.uri().query());
    let (_, key) = match admitted(&state, &asked, "what is kept of a channel") {
        Ok(ok) => ok,
        Err(refused) => return refused,
    };
    let body = match state.stream_relay.timeshift_info(&key, asked.player.as_deref()) {
        Some(info) => serde_json::to_string(&info).unwrap_or_else(|_| "{}".to_string()),
        None => serde_json::json!({ "available": false, "reason": "nothing is being kept of this channel" }).to_string(),
    };
    (StatusCode::OK, [(header::CONTENT_TYPE, "application/json")], body).into_response()
}

/// `GET /v1/relay/leave?...&player=`: answered once the provider's connection is closed, so that the
/// television can go to the provider itself without being one connection too many.
pub async fn leave_route(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let asked = asked(req.uri().query());
    let key = match admitted(&state, &asked, "leaving a channel") {
        Ok((_, key)) => key,
        Err(refused) => return refused,
    };
    if let Some(player) = &asked.player {
        state.stream_relay.leave(player, &key).await;
    }
    (StatusCode::OK, "ok").into_response()
}

/// `POST /v1/relay/pause`: what televisions up to 23 Dec 2026 say when they pause. Nothing is done
/// with it. A paused player keeps its connection, which is what holds the channel; this used to hold
/// it as well, and for good when the television was switched off without another word.
pub async fn pause_route(State(state): State<Arc<AppState>>, req: Request) -> Response {
    match admitted(&state, &asked(req.uri().query()), "a pause") {
        Ok(_) => (StatusCode::OK, "ok").into_response(),
        Err(refused) => refused,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_hash_is_deterministic() {
        let u1 = "http://example.com/live/user/pass/1.ts";
        let u2 = "http://example.com/live/user/pass/1.ts";
        let u3 = "http://example.com/live/user/pass/2.ts";
        assert_eq!(url_hash(u1), url_hash(u2));
        assert_ne!(url_hash(u1), url_hash(u3));
    }

    #[test]
    fn sanitize_stream_url_redacts_credentials() {
        let raw = "http://user:secret123@iptv.server:8080/live/user/secret123/100.ts?token=xyz987&other=ok";
        let sanitized = sanitize_stream_url(raw);
        assert!(!sanitized.contains("secret123"));
        assert!(!sanitized.contains("xyz987"));
        assert!(sanitized.contains("token=***"));
        assert!(sanitized.contains("other=ok"));
    }

    #[tokio::test]
    async fn subscriber_guard_tracks_active_count() {
        let wall: crate::state::WallClock = Arc::new(|| 1_000_000);
        let mgr = StreamRelayManager::new(wall, None, false, 0, Default::default());

        let url = "http://127.0.0.1:9/fake.ts";
        let (_pre1, _rx1, guard1) = mgr.subscribe(url, Some("ch1".into()), Some("Channel 1".into())).await.unwrap();

        let summaries = mgr.active_summaries();
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].active_subscribers, 1);
        assert_eq!(summaries[0].upstream_streams_saved, 0);

        let (_pre2, _rx2, guard2) = mgr.subscribe(url, Some("ch1".into()), Some("Channel 1".into())).await.unwrap();
        let summaries = mgr.active_summaries();
        assert_eq!(summaries[0].active_subscribers, 2);
        assert_eq!(summaries[0].upstream_streams_saved, 1); // 1 connection saved!

        drop(guard1);
        let summaries = mgr.active_summaries();
        assert_eq!(summaries[0].active_subscribers, 1);

        drop(guard2);
        let summaries = mgr.active_summaries();
        assert_eq!(summaries[0].active_subscribers, 0);
    }

    #[test]
    fn token_generation_and_verification() {
        let wall: crate::state::WallClock = Arc::new(|| 1_000_000);
        let mgr = StreamRelayManager::new(wall, None, false, 0, Default::default());
        let secret = [42u8; 32];
        let wrong_secret = [99u8; 32];
        let key = url_hash("http://provider.tv/1.ts");
        let expires = 2_000_000;

        let token = mgr.generate_stream_token(&secret, &key, expires);
        assert!(mgr.verify_stream_token(&secret, &key, &token, expires, 1_500_000));
        assert!(!mgr.verify_stream_token(&secret, &key, &token, expires, 2_000_001)); // expired
        assert!(!mgr.verify_stream_token(&wrong_secret, &key, &token, expires, 1_500_000)); // wrong secret
        assert!(!mgr.verify_stream_token(&secret, "other-key", &token, expires, 1_500_000)); // wrong key
    }

    async fn upstream(status: u16, seconds: u64) -> String {
        upstream_counted(status, seconds).await.0
    }

    async fn upstream_counted(status: u16, seconds: u64) -> (String, Arc<AtomicUsize>) {
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = hits.clone();
        let app = axum::Router::new().route("/live.ts", axum::routing::get(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            async move {
            if status != 200 {
                return (StatusCode::from_u16(status).unwrap(), "nope").into_response();
            }
            let started = tokio::time::Instant::now();
            let body = futures_util::stream::unfold((), move |_| async move {
                if started.elapsed() >= Duration::from_secs(seconds) { return None; }
                tokio::time::sleep(Duration::from_millis(100)).await;
                Some((Ok::<_, std::io::Error>(Bytes::from(vec![0x47u8; 1880])), ()))
            });
            Body::from_stream(body).into_response()
        }}));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{addr}/live.ts"), hits)
    }

    fn movable_clock() -> (crate::state::WallClock, Arc<AtomicI64>) {
        let now = Arc::new(AtomicI64::new(crate::state::now_ms()));
        let c = now.clone();
        (Arc::new(move || c.load(Ordering::SeqCst)), now)
    }

    /// Owner, 26 Nov 2026: "stream relay must never hammer the server".
    #[tokio::test]
    async fn ten_quick_zaps_to_a_refusing_provider_ask_it_once() {
        let (url, hits) = upstream_counted(502, 0).await;
        let mgr = StreamRelayManager::new(Arc::new(crate::state::now_ms), None, false, 0, Default::default());
        let (_, _, guard) = mgr.subscribe(&url, None, None).await.unwrap();
        let mut stopped = guard.relay.stop_tx.subscribe();
        tokio::time::timeout(Duration::from_secs(3), stopped.changed()).await.unwrap().unwrap();
        drop(guard);
        for _ in 0..9 {
            let why = mgr.subscribe(&url, None, None).await.err().expect("refused without asking");
            assert!(why.contains("not asking it again"), "{why}");
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(hits.load(Ordering::SeqCst), 1, "the provider was asked once");
    }

    #[tokio::test]
    async fn never_more_than_two_connections_to_one_provider() {
        let (url, hits) = upstream_counted(200, 30).await;
        let mgr = StreamRelayManager::new(Arc::new(crate::state::now_ms), None, false, 0, Default::default());
        let (_, _, a) = mgr.subscribe(&format!("{url}?a"), None, None).await.unwrap();
        let (_, _, b) = mgr.subscribe(&format!("{url}?b"), None, None).await.unwrap();
        let third = mgr.subscribe(&format!("{url}?c"), None, None).await.err().expect("third refused");
        assert!(third.contains("already holds 2 connections"), "{third}");
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        drop((a, b));
    }

    /// 26 Nov 2026: a refused provider kept the relay retrying while every television buffered.
    #[tokio::test]
    async fn a_refused_provider_stops_the_relay_at_once_and_says_why() {
        let url = upstream(502, 0).await;
        let mgr = StreamRelayManager::new(std::sync::Arc::new(crate::state::now_ms), None, false, 0, Default::default());
        let (_, mut rx, guard) = mgr.subscribe(&url, None, Some("CNN".into())).await.unwrap();
        let relay = guard.relay.clone();
        let started = Instant::now();
        let mut stopped = relay.stop_tx.subscribe();
        tokio::time::timeout(Duration::from_secs(3), stopped.changed()).await.expect("stopped within 3 s").unwrap();
        assert!(started.elapsed() < Duration::from_secs(3));
        assert!(relay.failure.read().unwrap().as_deref().unwrap_or("").contains("502"), "{:?}", relay.failure.read().unwrap());
        assert!(mgr.active_summaries().is_empty(), "gone from the list");
        assert!(rx.try_recv().is_err());
    }

    /// The relay's client had a 15 s total timeout, which cut every relayed channel.
    /// Run with `--ignored` (about 18 s).
    #[tokio::test]
    #[ignore]
    async fn a_relayed_channel_keeps_flowing_past_fifteen_seconds() {
        let url = upstream(200, 60).await;
        let mgr = StreamRelayManager::new(std::sync::Arc::new(crate::state::now_ms), None, false, 0, Default::default());
        let (_, mut rx, guard) = mgr.subscribe(&url, None, None).await.unwrap();
        let started = Instant::now();
        let mut bytes = 0usize;
        while started.elapsed() < Duration::from_secs(18) {
            match tokio::time::timeout(Duration::from_secs(5), rx.recv()).await {
                Ok(Ok(chunk)) => bytes += chunk.len(),
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => continue,
                other => panic!("stream stopped after {:?}: {other:?}", started.elapsed()),
            }
        }
        assert!(bytes > 150 * 1880, "{bytes}");
        assert!(guard.relay.failure.read().unwrap().is_none());
    }

    #[tokio::test]
    async fn the_relay_steps_aside_after_three_refusals_and_says_why() {
        let url = upstream(502, 0).await;
        let (wall, now) = movable_clock();
        let mgr = StreamRelayManager::new(wall, None, false, 0, Default::default());
        for n in 1..=3 {
            assert!(mgr.stepped_aside().is_none(), "not after {} refusals", n - 1);
            let (_, _, guard) = mgr.subscribe(&url, None, None).await.unwrap();
            let mut stopped = guard.relay.stop_tx.subscribe();
            tokio::time::timeout(Duration::from_secs(3), stopped.changed()).await.unwrap().unwrap();
            now.fetch_add(HOST_COOLDOWN_MAX_MS + 1, Ordering::SeqCst); // past the cool-down
        }
        let why = mgr.stepped_aside().expect("aside after three");
        assert!(why.contains("502") && why.contains("3 times"), "{why}");
        // A success clears it.
        mgr.note_success();
        assert!(mgr.stepped_aside().is_none());
    }

    #[tokio::test]
    async fn stepping_aside_survives_a_restart() {
        let dir = crate::household::TempDir::new();
        let url = upstream(502, 0).await;
        let (wall, now) = movable_clock();
        let mgr = StreamRelayManager::new(wall.clone(), Some(dir.0.clone()), false, 0, Default::default());
        for _ in 0..3 {
            let (_, _, guard) = mgr.subscribe(&url, None, None).await.unwrap();
            let mut stopped = guard.relay.stop_tx.subscribe();
            tokio::time::timeout(Duration::from_secs(3), stopped.changed()).await.unwrap().unwrap();
            now.fetch_add(HOST_COOLDOWN_MAX_MS + 1, Ordering::SeqCst);
        }
        assert!(mgr.stepped_aside().is_some());
        let again = StreamRelayManager::new(wall, Some(dir.0.clone()), false, 0, Default::default());
        assert!(again.stepped_aside().is_some(), "still aside after a restart");
    }
}

#[cfg(test)]
#[path = "stream_relay_tests.rs"]
mod whole;
