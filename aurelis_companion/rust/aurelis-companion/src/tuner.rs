//! Household IPTV Tuner Arbiter and Concurrent Connection Lease Pool.
//!
//! IPTV subscriptions typically limit concurrent streams (e.g. 1, 2, or 3 connections).
//! Exceeding this limit causes provider 401s, stream drops, or account lockouts.
//!
//! The Tuner Arbiter provides central household coordination:
//! 1. Allocates and enforces tuner leases per provider/host.
//! 2. Reclaims inactive streams via a 30-second heartbeat window.
//! 3. Enables multi-room stream sharing: if TV B requests a stream that comes through the
//!    Companion for TV A already, the lease is granted as `shared: true` with a local live relay URL
//!    (`/v1/relay/live`), and uses no further connection to the provider. Televisions play straight
//!    from the provider first (24 Dec 2026), so TV A watching it is not enough: relaying it to TV B
//!    then opens a second connection, which is counted like any other.
//! 4. A channel being recorded here is shared with whoever watches it, and uses one connection between
//!    them: a television that asks for it is given the recording's stream, and one that was playing it
//!    from the provider already is told at its next heartbeat to come through here (`comeThrough`). What
//!    is being recorded is counted like a television, so that nothing else is let in on its connection.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::Mutex;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use axum::Extension;
use crate::live_feed::{certainly_same_account, stream_of, LiveFeeds};
use crate::state::{AppState, WallClock};
use crate::stream_relay::StreamRelayManager;

pub const DEFAULT_LEASE_EXPIRY_SEC: u32 = 30;
/// What a download calls itself in the pool. Its connection is only ever a spare one.
pub const DOWNLOAD_DEVICE: &str = "companion-download";
/// What a recording calls itself among those using a connection.
pub const RECORDING_DEVICE: &str = "companion-recording";
/// How long a television is kept back after a download is told to let go, so that the provider sees
/// one connection close before the next one opens.
const LET_GO: std::time::Duration = std::time::Duration::from_millis(600);
pub const HEARTBEAT_EXPIRY_MS: i64 = (DEFAULT_LEASE_EXPIRY_SEC as i64) * 1000;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TunerLeaseRequest {
    pub device_id: String,
    pub device_name: String,
    pub provider_id: String,
    pub stream_url: String,
    pub channel_name: String,
    #[serde(default = "default_max_connections")]
    pub max_connections: u32,
}

fn default_max_connections() -> u32 {
    2
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ActiveViewer {
    pub device_id: String,
    pub device_name: String,
    pub channel_name: String,
    pub stream_url: String,
    pub started_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TunerConflict {
    pub active_viewers: Vec<ActiveViewer>,
    pub max_connections: u32,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TunerLeaseResponse {
    pub granted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lease_id: Option<String>,
    pub shared: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relay_url: Option<String>,
    pub expires_in_sec: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conflict: Option<TunerConflict>,
    /// With `shared`: the provider has a connection to spare, so a television that cannot have the shared
    /// stream (this computer or the network failing it) may go to the provider after all.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub spare: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TunerHeartbeatRequest {
    pub lease_id: String,
    pub device_id: String,
    /// Its picture comes straight from the provider now, whatever it was given: the shared stream would not
    /// play there, or its viewer chose so. From 0.2.76.
    #[serde(default)]
    pub straight: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TunerHeartbeatResponse {
    pub extended: bool,
    pub expires_in_sec: u32,
    /// The channel is being recorded here: ask for a lease again, and it comes over that connection.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub come_through: bool,
    /// With `come_through`: it is open here already, so the television need not let go of its own first. It
    /// must when this is not said, since the recording may be waiting for that very connection.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub open_here: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TunerReleaseRequest {
    pub lease_id: String,
    pub device_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TunerLease {
    pub lease_id: String,
    pub device_id: String,
    pub device_name: String,
    pub provider_id: String,
    pub stream_url: String,
    pub channel_name: String,
    pub max_connections: u32,
    pub acquired_at_ms: i64,
    pub last_heartbeat_ms: i64,
    pub shared: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TunerStatus {
    pub active_leases: Vec<TunerLease>,
    pub total_active: usize,
}

pub struct TunerStore {
    inner: Mutex<TunerInner>,
    clock: WallClock,
    /// What is being recorded, and what is open here.
    feeds: Arc<LiveFeeds>,
}

struct TunerInner {
    leases: HashMap<String, TunerLease>,
}

impl TunerLease {
    /// Whether it is on the account that `url` is an address of. The id alone does not say: every television
    /// has ids of its own for its providers, so by the id two televisions were never on the same one
    /// (31 Dec 2026).
    fn is_on(&self, provider_id: &str, url: &str) -> bool {
        self.provider_id == provider_id || certainly_same_account(&self.stream_url, url)
    }
}

impl TunerStore {
    #[cfg(test)]
    pub fn new(clock: WallClock) -> Arc<Self> {
        Self::with_feeds(clock, Default::default())
    }

    pub fn with_feeds(clock: WallClock, feeds: Arc<LiveFeeds>) -> Arc<Self> {
        Arc::new(Self {
            feeds,
            inner: Mutex::new(TunerInner {
                leases: HashMap::new(),
            }),
            clock,
        })
    }

    pub fn set_clock(&mut self, clock: WallClock) {
        self.clock = clock;
    }

    fn now_ms(&self) -> i64 {
        (self.clock)()
    }

    pub async fn sweep_expired(&self) {
        let now = self.now_ms();
        let mut inner = self.inner.lock().await;
        inner.leases.retain(|_, lease| {
            now - lease.last_heartbeat_ms < HEARTBEAT_EXPIRY_MS
        });
    }

    pub async fn acquire(
        &self,
        req: TunerLeaseRequest,
        secret: &[u8; 32],
        stream_relay: Option<&StreamRelayManager>,
    ) -> TunerLeaseResponse {
        let now = self.now_ms();
        let mut inner = self.inner.lock().await;

        // 1. Purge expired leases first
        inner.leases.retain(|_, lease| {
            now - lease.last_heartbeat_ms < HEARTBEAT_EXPIRY_MS
        });

        let stream = stream_of(&req.stream_url);
        let max_conn = if req.max_connections == 0 { 2 } else { req.max_connections };

        // 2. Is this very stream coming in here anyway: for a recording, or for another television that
        // watches through here? Then it is shared, on the one connection.
        let shared_here = stream_relay.filter(|relay| self.comes_in(&inner, relay, &req.device_id, &req.stream_url));

        // 3. This television may hold a lease on it already.
        let held = inner.leases.values().find(|l| l.device_id == req.device_id && stream_of(&l.stream_url) == stream).map(|l| (l.lease_id.clone(), l.shared));
        if let Some((lease_id, shared)) = held.as_ref().filter(|(_, shared)| *shared || shared_here.is_none()).cloned() {
            if let Some(lease) = inner.leases.get_mut(&lease_id) {
                lease.last_heartbeat_ms = now;
            }
            return TunerLeaseResponse {
                granted: true,
                lease_id: Some(lease_id),
                shared,
                relay_url: stream_relay.filter(|_| shared).map(|relay| relay_address(relay, secret, &req.stream_url, now)),
                expires_in_sec: DEFAULT_LEASE_EXPIRY_SEC,
                conflict: None,
                spare: shared && self.lines(&inner, &req.provider_id, &req.stream_url).len() < max_conn as usize,
            };
        }

        if let Some(relay) = shared_here {
            // One it held was for playing it straight from the provider, which it is about to stop.
            if let Some((id, _)) = held {
                inner.leases.remove(&id);
            }
            let lease_id = format!("lease_{}_{}", req.device_id, now);
            let relay_url = Some(relay_address(relay, secret, &req.stream_url, now));
            let spare = self.lines(&inner, &req.provider_id, &req.stream_url).len() < max_conn as usize;

            inner.leases.insert(lease_id.clone(), TunerLease {
                lease_id: lease_id.clone(),
                device_id: req.device_id,
                device_name: req.device_name,
                provider_id: req.provider_id,
                stream_url: req.stream_url,
                channel_name: req.channel_name,
                max_connections: req.max_connections,
                acquired_at_ms: now,
                last_heartbeat_ms: now,
                shared: true,
            });

            return TunerLeaseResponse {
                granted: true,
                lease_id: Some(lease_id),
                shared: true,
                relay_url,
                expires_in_sec: DEFAULT_LEASE_EXPIRY_SEC,
                conflict: None,
                spare,
            };
        }

        // 4. Count the connections in use on this provider
        let mut active_for_provider = self.lines(&inner, &req.provider_id, &req.stream_url);

        // A download has the last connection: a viewer comes first, and it carries on later.
        let mut told_to_let_go = false;
        if active_for_provider.len() >= max_conn as usize {
            let spare = inner.leases.values().find(|l| l.device_id == DOWNLOAD_DEVICE && l.is_on(&req.provider_id, &req.stream_url)).map(|l| l.lease_id.clone());
            if let Some(id) = spare {
                inner.leases.remove(&id);
                active_for_provider.retain(|v| v.device_id != DOWNLOAD_DEVICE);
                told_to_let_go = true;
            }
        }

        if active_for_provider.len() >= (max_conn as usize) {
            // Max concurrent streams reached for this provider!
            return TunerLeaseResponse {
                granted: false,
                lease_id: None,
                shared: false,
                relay_url: None,
                expires_in_sec: 0,
                conflict: Some(TunerConflict {
                    active_viewers: active_for_provider,
                    max_connections: max_conn,
                    reason: format!(
                        "Household limit of {} concurrent stream{} reached for this provider",
                        max_conn,
                        if max_conn == 1 { "" } else { "s" }
                    ),
                }),
                spare: false,
            };
        }

        // 5. Capacity available -> grant lease
        let lease_id = format!("lease_{}_{}", req.device_id, now);
        inner.leases.insert(lease_id.clone(), TunerLease {
            lease_id: lease_id.clone(),
            device_id: req.device_id,
            device_name: req.device_name,
            provider_id: req.provider_id,
            stream_url: req.stream_url,
            channel_name: req.channel_name,
            max_connections: max_conn,
            acquired_at_ms: now,
            last_heartbeat_ms: now,
            shared: false,
        });
        drop(inner);
        if told_to_let_go {
            tokio::time::sleep(LET_GO).await;
        }

        TunerLeaseResponse {
            granted: true,
            lease_id: Some(lease_id),
            shared: false,
            relay_url: None,
            expires_in_sec: DEFAULT_LEASE_EXPIRY_SEC,
            conflict: None,
            spare: false,
        }
    }

    /// Whether `url` is coming in here whatever `device_id` does: for a recording, or for another television
    /// that watches it through here.
    fn comes_in(&self, inner: &TunerInner, relay: &StreamRelayManager, device_id: &str, url: &str) -> bool {
        let stream = stream_of(url);
        self.feeds.is_recorded(url) || (relay.get_relay(&crate::stream_relay::url_hash(url)).is_some()
            && inner.leases.values().any(|l| l.device_id != device_id && l.device_id != DOWNLOAD_DEVICE && stream_of(&l.stream_url) == stream))
    }

    /// Which of a channel's addresses is coming in here already, by its place among `urls`. A television asks
    /// when every connection is in use, before it tells its viewer so: this one can be watched without another.
    pub async fn coming(&self, device_id: &str, urls: &[String], relay: &StreamRelayManager) -> Option<usize> {
        let inner = self.inner.lock().await;
        urls.iter().position(|url| self.comes_in(&inner, relay, device_id, url))
    }

    /// Who is using the provider's connections, one entry for each: a television playing straight from
    /// it, a recording, and a channel that comes through here for televisions alone. `url` is any address
    /// of the account: what is recorded on it is told by that.
    fn lines(&self, inner: &TunerInner, provider_id: &str, url: &str) -> Vec<ActiveViewer> {
        let of = |l: &TunerLease| ActiveViewer {
            device_id: l.device_id.clone(),
            device_name: l.device_name.clone(),
            channel_name: l.channel_name.clone(),
            stream_url: l.stream_url.clone(),
            started_at_ms: l.acquired_at_ms,
        };
        let mut lines: Vec<ActiveViewer> = self.leased(inner, provider_id, url).into_iter().map(of).collect();
        lines.extend(self.feeds.recorded_on_account_of(url).into_iter().map(|r| ActiveViewer {
            device_id: RECORDING_DEVICE.into(),
            device_name: format!("recording {}", r.title),
            channel_name: r.title,
            stream_url: r.url,
            started_at_ms: self.now_ms(),
        }));
        lines
    }

    /// The leases that each stand for a connection of their own. One that is shared stands for one only
    /// when nobody else does: the first television has gone, or the recording it came with is over.
    fn leased<'a>(&self, inner: &'a TunerInner, provider_id: &str, url: &str) -> Vec<&'a TunerLease> {
        let now = self.now_ms();
        let on: Vec<&TunerLease> = inner.leases.values()
            .filter(|l| l.is_on(provider_id, url) && now - l.last_heartbeat_ms < HEARTBEAT_EXPIRY_MS).collect();
        let mut seen: std::collections::HashSet<String> = on.iter().filter(|l| !l.shared).map(|l| stream_of(&l.stream_url)).collect();
        let (mut out, shared): (Vec<_>, Vec<_>) = on.into_iter().partition(|l| !l.shared);
        out.extend(shared.into_iter().filter(|l| !self.feeds.is_recorded(&l.stream_url) && seen.insert(stream_of(&l.stream_url))));
        out
    }

    /// How a recording would fare at `url` now.
    pub async fn standing(&self, provider_id: Option<&str>, max_connections: u32, url: &str) -> Standing {
        if self.feeds.has_open(url) {
            return Standing::Open;
        }
        let (stream, now) = (stream_of(url), self.now_ms());
        let inner = self.inner.lock().await;
        let watched = inner.leases.values().find(|l| !l.shared && stream_of(&l.stream_url) == stream && now - l.last_heartbeat_ms < HEARTBEAT_EXPIRY_MS);
        let (provider, most) = match (watched, provider_id) {
            (Some(l), _) => (l.provider_id.as_str(), l.max_connections),
            (None, Some(p)) => (p, max_connections),
            (None, None) => return Standing::Free,
        };
        // This recording may have said already that it is recording it.
        let others = self.lines(&inner, provider, url).into_iter()
            .filter(|v| v.device_id != RECORDING_DEVICE || stream_of(&v.stream_url) != stream)
            // A download gives its connection up to a recording (`downloads.rs`, `interrupted`).
            .filter(|v| v.device_id != DOWNLOAD_DEVICE);
        let names: Vec<String> = others.map(|v| if v.device_name.trim().is_empty() { "a television".into() } else { v.device_name }).collect();
        let full = names.len() >= if most == 0 { 2 } else { most } as usize;
        match watched {
            Some(l) => Standing::Watched { by: l.device_name.clone(), full },
            None if full => Standing::Full(names),
            None => Standing::Free,
        }
    }

    /// Lends a download from `url` a connection nobody is using, or says who has them all. `others` is
    /// what is being recorded on the same provider, which holds no lease.
    pub async fn borrow(&self, provider_id: &str, url: &str, max_connections: u32, others: usize, channel_name: &str) -> Result<String, Vec<String>> {
        let watching = self.watching(Some((provider_id, url))).await;
        if watching.len() + others >= max_connections.max(1) as usize {
            return Err(watching);
        }
        let now = self.now_ms();
        let lease_id = format!("lease_{DOWNLOAD_DEVICE}_{now}");
        self.inner.lock().await.leases.insert(lease_id.clone(), TunerLease {
            lease_id: lease_id.clone(),
            device_id: DOWNLOAD_DEVICE.into(),
            device_name: "a download".into(),
            provider_id: provider_id.into(),
            stream_url: url.into(),
            channel_name: channel_name.into(),
            max_connections: max_connections.max(1),
            acquired_at_ms: now,
            last_heartbeat_ms: now,
            shared: false,
        });
        Ok(lease_id)
    }

    /// Whether a download still has its connection; asking keeps it.
    pub async fn holds(&self, lease_id: &str) -> bool {
        let now = self.now_ms();
        match self.inner.lock().await.leases.get_mut(lease_id) {
            Some(lease) => { lease.last_heartbeat_ms = now; true }
            None => false,
        }
    }

    pub async fn give_back(&self, lease_id: &str) {
        self.inner.lock().await.leases.remove(lease_id);
    }

    /// The televisions playing something: on one provider, by its id and an address of it, those that use
    /// a connection of it.
    pub async fn watching(&self, on: Option<(&str, &str)>) -> Vec<String> {
        let now = self.now_ms();
        let inner = self.inner.lock().await;
        let leases = match on {
            Some((provider_id, url)) => self.leased(&inner, provider_id, url),
            None => inner.leases.values().filter(|l| now - l.last_heartbeat_ms < HEARTBEAT_EXPIRY_MS).collect(),
        };
        leases.into_iter().filter(|l| l.device_id != DOWNLOAD_DEVICE)
            .map(|l| if l.device_name.trim().is_empty() { "a television".into() } else { l.device_name.clone() })
            .collect()
    }

    pub async fn heartbeat(&self, req: TunerHeartbeatRequest) -> TunerHeartbeatResponse {
        let now = self.now_ms();
        let mut inner = self.inner.lock().await;

        if let Some(lease) = inner.leases.get_mut(&req.lease_id) {
            if lease.device_id == req.device_id {
                lease.last_heartbeat_ms = now;
                // On a connection of its own again, it counts as one, and is asked back. A television that
                // left the shared stream used to stay on a second connection unnoticed (31 Dec 2026).
                lease.shared &= !req.straight;
                let come_through = !lease.shared && self.feeds.is_recorded(&lease.stream_url);
                return TunerHeartbeatResponse {
                    extended: true,
                    expires_in_sec: DEFAULT_LEASE_EXPIRY_SEC,
                    come_through,
                    open_here: come_through && self.feeds.has_open(&lease.stream_url),
                };
            }
        }

        TunerHeartbeatResponse {
            extended: false,
            expires_in_sec: 0,
            come_through: false,
            open_here: false,
        }
    }

    pub async fn release(&self, req: TunerReleaseRequest) -> bool {
        let mut inner = self.inner.lock().await;
        if let Some(lease) = inner.leases.get(&req.lease_id) {
            if lease.device_id == req.device_id {
                inner.leases.remove(&req.lease_id);
                return true;
            }
        }
        false
    }

    pub async fn status(&self) -> TunerStatus {
        let now = self.now_ms();
        let mut inner = self.inner.lock().await;
        inner.leases.retain(|_, lease| {
            now - lease.last_heartbeat_ms < HEARTBEAT_EXPIRY_MS
        });

        let mut list: Vec<TunerLease> = inner.leases.values().cloned().collect();
        list.sort_by_key(|l| l.acquired_at_ms);

        TunerStatus {
            total_active: list.len(),
            active_leases: list,
        }
    }

    pub async fn reset(&self) {
        let mut inner = self.inner.lock().await;
        inner.leases.clear();
    }
}

/// How a recording would fare at an address now.
#[derive(Debug, Clone, PartialEq)]
pub enum Standing {
    /// The stream is open here: it is joined, and the provider is asked for nothing.
    Open,
    /// A television plays it straight from the provider, and is asked to come through here. `full` when
    /// the provider has no connection for the recording until it does.
    Watched { by: String, full: bool },
    Free,
    /// Every connection is in use, by these.
    Full(Vec<String>),
}

/// Where a television is given a stream that comes in here. Signed over the address's fingerprint, as the
/// televisions sign theirs and the relay checks it: over the address itself, every shared one was refused.
fn relay_address(relay: &StreamRelayManager, secret: &[u8; 32], url: &str, now: i64) -> String {
    let expires_at_ms = now + 4 * 3600 * 1000;
    let token = relay.generate_stream_token(secret, &crate::stream_relay::url_hash(url), expires_at_ms);
    format!("/v1/relay/live?url={}&token={}&expires={expires_at_ms}", urlencoding_encode(url), urlencoding_encode(&token))
}

fn urlencoding_encode(s: &str) -> String {
    let mut encoded = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.' || b == b'~' {
            encoded.push(b as char);
        } else {
            encoded.push_str(&format!("%{:02X}", b));
        }
    }
    encoded
}

pub async fn acquire_route(
    State(state): State<Arc<AppState>>,
    Extension(session): Extension<crate::auth::Session>,
    body: axum::body::Bytes,
) -> Response {
    if !state.card().capabilities.tuner {
        return session.sealed_reason(StatusCode::SERVICE_UNAVAILABLE, "tuner arbiter is disabled or companion is paused");
    }
    let req: TunerLeaseRequest = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => return session.sealed_reason(StatusCode::BAD_REQUEST, &format!("invalid request JSON: {e}")),
    };
    let secret = match state.auth.household_secret() {
        Some(s) => s,
        None => return session.sealed_reason(StatusCode::UNAUTHORIZED, "unpaired"),
    };
    // Also while the relay has stepped aside: what is shared is coming in already.
    let relay = state.config.stream_relay.then_some(&*state.stream_relay);
    let res = state.tuner.acquire(req, &secret, relay).await;
    session.sealed_json(StatusCode::OK, &serde_json::to_value(&res).unwrap_or_default())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ComingRequest {
    device_id: String,
    stream_urls: Vec<String>,
}

/// `{"index": 2}`, or `{}` where none of them is coming in here.
pub async fn coming_route(
    State(state): State<Arc<AppState>>,
    Extension(session): Extension<crate::auth::Session>,
    body: axum::body::Bytes,
) -> Response {
    let req: ComingRequest = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => return session.sealed_reason(StatusCode::BAD_REQUEST, &format!("invalid request JSON: {e}")),
    };
    let index = if state.config.stream_relay { state.tuner.coming(&req.device_id, &req.stream_urls, &state.stream_relay).await } else { None };
    session.sealed_json(StatusCode::OK, &index.map_or_else(|| serde_json::json!({}), |index| serde_json::json!({ "index": index })))
}

pub async fn heartbeat_route(
    State(state): State<Arc<AppState>>,
    Extension(session): Extension<crate::auth::Session>,
    body: axum::body::Bytes,
) -> Response {
    let req: TunerHeartbeatRequest = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => return session.sealed_reason(StatusCode::BAD_REQUEST, &format!("invalid request JSON: {e}")),
    };
    let mut res = state.tuner.heartbeat(req).await;
    res.come_through &= state.config.stream_relay;
    session.sealed_json(StatusCode::OK, &serde_json::to_value(&res).unwrap_or_default())
}

pub async fn release_route(
    State(state): State<Arc<AppState>>,
    Extension(session): Extension<crate::auth::Session>,
    body: axum::body::Bytes,
) -> Response {
    let req: TunerReleaseRequest = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => return session.sealed_reason(StatusCode::BAD_REQUEST, &format!("invalid request JSON: {e}")),
    };
    let success = state.tuner.release(req).await;
    session.sealed_json(StatusCode::OK, &serde_json::json!({ "released": success }))
}

pub async fn status_route(
    State(state): State<Arc<AppState>>,
    Extension(session): Extension<crate::auth::Session>,
) -> Response {
    let status = state.tuner.status().await;
    session.sealed_json(StatusCode::OK, &serde_json::to_value(&status).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicI64, Ordering};

    fn make_test_clock(initial_ms: i64) -> (WallClock, Arc<AtomicI64>) {
        let current = Arc::new(AtomicI64::new(initial_ms));
        let cur_clone = current.clone();
        let clock = Arc::new(move || cur_clone.load(Ordering::SeqCst));
        (clock, current)
    }

    #[tokio::test]
    async fn acquire_under_capacity_is_granted() {
        let (clock, _) = make_test_clock(100_000);
        let store = TunerStore::new(clock);
        let secret = [0x42u8; 32];

        let req = TunerLeaseRequest {
            device_id: "tv_living_room".into(),
            device_name: "Living Room TV".into(),
            provider_id: "provider_alpha".into(),
            stream_url: "http://stream.example.com/live/ch1.ts".into(),
            channel_name: "Sky Sports 1".into(),
            max_connections: 2,
        };

        let res = store.acquire(req, &secret, None).await;
        assert!(res.granted);
        assert!(!res.shared);
        assert!(res.lease_id.is_some());
        assert_eq!(res.expires_in_sec, DEFAULT_LEASE_EXPIRY_SEC);
        assert!(res.conflict.is_none());

        let status = store.status().await;
        assert_eq!(status.total_active, 1);
        assert_eq!(status.active_leases[0].channel_name, "Sky Sports 1");
    }

    #[tokio::test]
    async fn same_device_same_stream_refreshes_lease() {
        let (clock, _) = make_test_clock(100_000);
        let store = TunerStore::new(clock);
        let secret = [0x42u8; 32];

        let req = TunerLeaseRequest {
            device_id: "tv_living_room".into(),
            device_name: "Living Room TV".into(),
            provider_id: "provider_alpha".into(),
            stream_url: "http://stream.example.com/live/ch1.ts".into(),
            channel_name: "Sky Sports 1".into(),
            max_connections: 2,
        };

        let res1 = store.acquire(req.clone(), &secret, None).await;
        assert!(res1.granted);
        let lease_id1 = res1.lease_id.unwrap();

        let res2 = store.acquire(req, &secret, None).await;
        assert!(res2.granted);
        assert_eq!(res2.lease_id.unwrap(), lease_id1);

        let status = store.status().await;
        assert_eq!(status.total_active, 1);
    }

    fn watching(device: &str, url: &str, lines: u32) -> TunerLeaseRequest {
        TunerLeaseRequest {
            device_id: device.into(),
            device_name: device.into(),
            provider_id: "provider_alpha".into(),
            stream_url: url.into(),
            channel_name: "Sky Sports 1".into(),
            max_connections: lines,
        }
    }

    /// Two televisions on one channel use one of the provider's lines, once the channel comes through here.
    #[tokio::test]
    async fn multi_room_same_stream_is_shared() {
        let app = axum::Router::new().route("/ch1.ts", axum::routing::get(|| async {
            axum::body::Body::from_stream(futures_util::stream::pending::<Result<axum::body::Bytes, std::io::Error>>())
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/ch1.ts", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let relay = StreamRelayManager::new(Arc::new(crate::state::now_ms), None, false, 0, Default::default());
        let store = TunerStore::new(make_test_clock(100_000).0);
        let secret = [0x42u8; 32];

        assert!(store.acquire(watching("tv_living_room", &url, 1), &secret, Some(&relay)).await.granted);
        // Paused, or opened there because it could not be had directly.
        let (_, _, guard) = relay.subscribe(&url, None, None).await.unwrap();
        let second = store.acquire(watching("tv_bedroom", &url, 1), &secret, Some(&relay)).await;
        assert!(second.granted && second.shared && second.conflict.is_none());
        assert!(second.relay_url.unwrap().starts_with("/v1/relay/live?"));
        assert_eq!(store.status().await.total_active, 2);
        drop(guard);
    }

    /// The first television plays it straight from the provider (24 Dec 2026), so sharing it would be
    /// a second connection: with one line it knocked the first television off its channel.
    #[tokio::test]
    async fn a_channel_played_straight_from_the_provider_is_not_shared_and_is_counted() {
        let relay = StreamRelayManager::new(Arc::new(crate::state::now_ms), None, false, 0, Default::default());
        let store = TunerStore::new(make_test_clock(100_000).0);
        let secret = [0x42u8; 32];
        let url = "http://stream.example.com/live/ch1.ts";
        assert!(store.acquire(watching("tv_living_room", url, 1), &secret, Some(&relay)).await.granted);
        let refused = store.acquire(watching("tv_bedroom", url, 1), &secret, Some(&relay)).await;
        assert!(!refused.granted);
        assert_eq!(refused.conflict.unwrap().active_viewers[0].device_name, "tv_living_room");
        // With a line to spare, it plays it straight from the provider too.
        let second = store.acquire(watching("tv_bedroom", url, 2), &secret, Some(&relay)).await;
        assert!(second.granted && !second.shared && second.relay_url.is_none());
        assert!(!store.acquire(watching("tv_kitchen", "http://stream.example.com/live/ch2.ts", 2), &secret, Some(&relay)).await.granted);
    }

    #[tokio::test]
    async fn max_connections_conflict_on_different_streams() {
        let (clock, _) = make_test_clock(100_000);
        let store = TunerStore::new(clock);
        let secret = [0x42u8; 32];

        let req1 = TunerLeaseRequest {
            device_id: "tv_living_room".into(),
            device_name: "Living Room TV".into(),
            provider_id: "provider_alpha".into(),
            stream_url: "http://stream.example.com/live/ch1.ts".into(),
            channel_name: "Sky Sports 1".into(),
            max_connections: 1,
        };
        let res1 = store.acquire(req1, &secret, None).await;
        assert!(res1.granted);

        // TV 2 requests a DIFFERENT stream on the same 1-connection provider
        let req2 = TunerLeaseRequest {
            device_id: "tv_bedroom".into(),
            device_name: "Bedroom TV".into(),
            provider_id: "provider_alpha".into(),
            stream_url: "http://stream.example.com/live/ch2.ts".into(),
            channel_name: "TNT Sports 1".into(),
            max_connections: 1,
        };
        let res2 = store.acquire(req2, &secret, None).await;
        assert!(!res2.granted);
        assert!(res2.conflict.is_some());
        let conflict = res2.conflict.unwrap();
        assert_eq!(conflict.max_connections, 1);
        assert_eq!(conflict.active_viewers.len(), 1);
        assert_eq!(conflict.active_viewers[0].device_name, "Living Room TV");
        assert_eq!(conflict.active_viewers[0].channel_name, "Sky Sports 1");
    }

    #[tokio::test]
    async fn heartbeat_and_release_lifecycle() {
        let (clock, time_ref) = make_test_clock(100_000);
        let store = TunerStore::new(clock);
        let secret = [0x42u8; 32];

        let req = TunerLeaseRequest {
            device_id: "tv_living_room".into(),
            device_name: "Living Room TV".into(),
            provider_id: "provider_alpha".into(),
            stream_url: "http://stream.example.com/live/ch1.ts".into(),
            channel_name: "Sky Sports 1".into(),
            max_connections: 1,
        };

        let res = store.acquire(req, &secret, None).await;
        let lease_id = res.lease_id.unwrap();

        // Heartbeat succeeds
        let hb = store.heartbeat(TunerHeartbeatRequest {
            lease_id: lease_id.clone(),
            device_id: "tv_living_room".into(),
            straight: false,
        }).await;
        assert!(hb.extended);

        // Advance clock past expiry (35 seconds)
        time_ref.store(135_000, Ordering::SeqCst);
        store.sweep_expired().await;

        let status = store.status().await;
        assert_eq!(status.total_active, 0); // Expired automatically!

        // Acquire again at 135_000
        let res2 = store.acquire(TunerLeaseRequest {
            device_id: "tv_living_room".into(),
            device_name: "Living Room TV".into(),
            provider_id: "provider_alpha".into(),
            stream_url: "http://stream.example.com/live/ch1.ts".into(),
            channel_name: "Sky Sports 1".into(),
            max_connections: 1,
        }, &secret, None).await;
        let lease_id2 = res2.lease_id.unwrap();

        // Explicit release
        let released = store.release(TunerReleaseRequest {
            lease_id: lease_id2,
            device_id: "tv_living_room".into(),
        }).await;
        assert!(released);

        let status2 = store.status().await;
        assert_eq!(status2.total_active, 0);
    }

    fn on(device: &str, number: u32) -> TunerLeaseRequest {
        watching(device, &format!("http://stream.example.com/live/me/pw/{number}.ts"), 2)
    }

    /// Owner, 31 Dec 2026: "why isnt the same stream being used if on the same channel - no need for second connection".
    #[tokio::test]
    async fn a_television_and_a_recording_of_the_same_channel_use_one_connection() {
        let relay = StreamRelayManager::new(Arc::new(crate::state::now_ms), None, false, 0, Default::default());
        let feeds = Arc::new(LiveFeeds::default());
        let store = TunerStore::with_feeds(make_test_clock(100_000).0, feeds.clone());
        let secret = [0x42u8; 32];
        let lounge = store.acquire(on("lounge", 7), &secret, Some(&relay)).await;
        assert!(lounge.granted && !lounge.shared);
        let beat = |id: String| TunerHeartbeatRequest { lease_id: id, device_id: "lounge".into(), straight: false };
        assert!(!store.heartbeat(beat(lounge.lease_id.clone().unwrap())).await.come_through);

        // The recording begins while the lounge is watching: the lounge is asked over, and stays one line.
        let recording = feeds.recording("http://stream.example.com/me/pw/7", "Fred and Rose");
        let asked = store.heartbeat(beat(lounge.lease_id.unwrap())).await;
        assert!(asked.come_through && !asked.open_here, "the recording is waiting for the lounge's own connection");
        let lounge = store.acquire(on("lounge", 7), &secret, Some(&relay)).await;
        assert!(lounge.shared && lounge.spare && lounge.relay_url.unwrap().starts_with("/v1/relay/live?"));
        let lounge = lounge.lease_id.unwrap();
        assert!(!store.heartbeat(beat(lounge.clone())).await.come_through, "asked once");
        // The shared stream stood still there, and its player went to the provider (`.246`, 31 Dec 2026).
        let straight = |id: &str| TunerHeartbeatRequest { straight: true, ..beat(id.into()) };
        assert!(store.heartbeat(straight(&lounge)).await.come_through, "it is asked back");
        assert_eq!(store.borrow("provider_alpha", &on("", 7).stream_url, 2, 1, "x").await.is_ok(), false, "and it is a connection of its own until it is");
        let back = store.acquire(on("lounge", 7), &secret, Some(&relay)).await;
        assert!(back.shared && !store.heartbeat(beat(back.lease_id.unwrap())).await.come_through);
        assert_eq!(store.status().await.total_active, 1, "the lease it had before is not kept beside it");

        // Another television on the same channel shares it too, and the second line is still free.
        assert!(store.acquire(on("bedroom", 7), &secret, Some(&relay)).await.shared);
        assert!(store.borrow("provider_alpha", &on("", 7).stream_url, 2, 1, "x").await.is_ok(), "one line is all three of them");
        let kitchen = store.acquire(on("kitchen", 8), &secret, Some(&relay)).await;
        assert!(kitchen.granted && !kitchen.shared);
        // Both are taken now, and the one refused is told by what.
        let refused = store.acquire(on("office", 9), &secret, Some(&relay)).await;
        let names: Vec<String> = refused.conflict.unwrap().active_viewers.into_iter().map(|v| v.device_name).collect();
        assert!(names.len() == 2 && names.contains(&"recording Fred and Rose".to_string()) && names.contains(&"kitchen".to_string()), "{names:?}");

        // The office is told that the recorded channel is there to be watched, whatever is in use.
        let urls: Vec<String> = [9, 8, 7].map(|n| on("", n).stream_url).to_vec();
        assert_eq!(store.coming("office", &urls, &relay).await, Some(2));
        assert_eq!(store.coming("office", &urls[..2], &relay).await, None, "the kitchen's comes straight from the provider");

        // The recording is over and the two are still watching through here: that is still one line.
        drop(recording);
        assert!(!store.acquire(on("office", 9), &secret, Some(&relay)).await.granted);
        assert_eq!(store.watching(Some(("provider_alpha", ""))).await.len(), 2);
    }

    #[tokio::test]
    async fn a_recording_knows_how_it_would_fare_at_an_address() {
        let feeds = Arc::new(LiveFeeds::default());
        let store = TunerStore::with_feeds(make_test_clock(100_000).0, feeds.clone());
        let secret = [0x42u8; 32];
        let url = |n: u32| on("", n).stream_url;
        let at = |n: u32| { let (store, u) = (store.clone(), url(n)); async move { store.standing(Some("provider_alpha"), 2, &u).await } };
        assert_eq!(at(7).await, Standing::Free);
        store.acquire(on("lounge", 7), &secret, None).await;
        assert_eq!(at(7).await, Standing::Watched { by: "lounge".into(), full: false });
        assert_eq!(at(8).await, Standing::Free);
        store.acquire(on("kitchen", 8), &secret, None).await;
        assert_eq!(at(7).await, Standing::Watched { by: "lounge".into(), full: true });
        let Standing::Full(mut names) = at(9).await else { panic!() };
        names.sort();
        assert_eq!(names, ["kitchen", "lounge"]);
        // Saying that it is recording it does not make a recording stand in its own way.
        let _mine = feeds.recording(&url(9), "Mine");
        let Standing::Full(names) = at(9).await else { panic!() };
        assert_eq!(names.len(), 2);
    }

    /// A lease that ran out with its television leaves nothing behind that a recording waits for.
    #[tokio::test]
    async fn a_television_that_went_away_is_not_waited_for() {
        let (clock, now) = make_test_clock(100_000);
        let store = TunerStore::with_feeds(clock, Default::default());
        store.acquire(on("lounge", 7), &[0x42u8; 32], None).await;
        now.fetch_add(HEARTBEAT_EXPIRY_MS + 1, Ordering::SeqCst);
        assert_eq!(store.standing(Some("provider_alpha"), 2, &on("", 7).stream_url).await, Standing::Free);
        assert!(store.watching(Some(("provider_alpha", ""))).await.is_empty());
    }

    /// A television of the house as it really is: its own id for the provider.
    fn at_home(device: &str, url: &str) -> TunerLeaseRequest {
        TunerLeaseRequest { provider_id: format!("the id {device} has for it"), ..watching(device, url, 2) }
    }

    #[tokio::test]
    async fn televisions_that_each_have_an_id_of_their_own_for_a_provider_share_its_connections() {
        let feeds = Arc::new(LiveFeeds::default());
        let store = TunerStore::with_feeds(make_test_clock(100_000).0, feeds.clone());
        let secret = [0x42u8; 32];
        let url = |n: u32| format!("http://stream.example.com/live/me/pw/{n}.ts");
        let archive = "http://stream.example.com/timeshift/me/pw/60/2026-12-30:21-00/7.ts";
        assert!(store.acquire(at_home("lounge", &url(7)), &secret, None).await.granted);
        assert_eq!(store.watching(Some(("the office's", archive))).await, ["lounge"]);

        // A download has the other one, and gives it to the bedroom.
        let download = store.borrow("the id office has for it", archive, 2, 0, "x").await.unwrap();
        assert!(store.acquire(at_home("bedroom", &url(8)), &secret, None).await.granted);
        assert!(!store.holds(&download).await);
        assert_eq!(store.borrow("the id office has for it", archive, 2, 0, "x").await.map_err(|busy| busy.len()), Err(2));

        // Both are in use, whoever asks, and a recording booked on the kitchen's television knows it too.
        let refused = store.acquire(at_home("kitchen", &url(9)), &secret, None).await;
        assert_eq!(refused.conflict.map(|c| c.active_viewers.len()), Some(2));
        let booked = |n: u32| { let (store, url) = (store.clone(), url(n)); async move { store.standing(Some("the id kitchen has for it"), 2, &url).await } };
        assert!(matches!(booked(9).await, Standing::Full(names) if names.len() == 2));
        assert_eq!(booked(7).await, Standing::Watched { by: "lounge".into(), full: true });

        // Somebody else's login there has connections of its own.
        assert!(store.acquire(at_home("kitchen", "http://stream.example.com/live/her/pw/9.ts"), &secret, None).await.granted);
    }

    #[tokio::test]
    async fn an_aerial_is_counted_for_the_house_and_a_website_with_free_channels_is_not() {
        let store = TunerStore::new(make_test_clock(100_000).0);
        let secret = [0x42u8; 32];
        for (device, url) in [("lounge", "http://192.168.1.40:5004/auto/v101"), ("bedroom", "http://192.168.1.40:5004/auto/v102")] {
            assert!(store.acquire(at_home(device, url), &secret, None).await.granted);
        }
        assert!(!store.acquire(at_home("kitchen", "http://192.168.1.40:5004/auto/v103"), &secret, None).await.granted);
        for (n, device) in ["lounge", "bedroom", "kitchen", "office"].into_iter().enumerate() {
            assert!(store.acquire(at_home(device, &format!("https://free.example.com/channel{n}/index.m3u8")), &secret, None).await.granted);
        }
    }
}
