//! Guides that do not come as one file, fetched once for the house and kept: the aerial's (`aerial_guide.rs`),
//! Freeview's week ahead, and the listings an Xtream provider gives one channel at a time.
//!
//! Only whole guide files were kept here (`guide_store.rs`), and every television fetched the rest for itself: on
//! 1 Jan 2027 one of them had made 1,500 requests to a provider by the middle of the morning, and four others the
//! same ones. A television now asks here first, and for itself only when it gets no answer.
//!
//! What is asked for is named, never an address: a tuner by its place on the home network, a Freeview region and
//! day, or a registered guide and a stream's number. The Companion makes the address, and a login comes from the
//! guide the master registered. Nothing here prints an address, a login, or a postcode.
//!
//! A copy young enough is given at once. An older one is fetched again while the television waits, once however many
//! ask; if that fails, the copy held still goes out while it is worth having, with the reason beside it. A site that
//! says no is left alone for hours, by the televisions too (HTTP 423 from here means that, a code nothing else
//! here answers with, and 504 that it is being read now; any other refusal leaves them free to ask themselves).

use crate::aerial_guide::{body_of, Failure, Pace, Tuner, MAKERS_GUIDE};
use crate::auth::Session;
use crate::dvr::RecordingStatus;
use crate::guide_store::{fetch_allowed, http_client, one_line, sealed_body, sha_hex, Source};
use crate::sources_ui::Listed;
use crate::state::AppState;
use crate::store::{BlobStore, Meta};
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::Response;
use axum::Extension;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::{watch, Semaphore};

/// The card's capability. It is offered whenever guides are kept at all.
pub const CAPABILITY: &str = "guidePieces";
const FREEVIEW: &str = "https://www.freeview.co.uk";
const BOOK: &str = "guide_pieces.json";
const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;
const DAY: i64 = 24 * HOUR;
/// How many of one provider's channels are asked for together, by the whole house.
const AT_ONCE: usize = 3;
/// A provider that failed this many in a row is not asked again for a while.
const GIVE_UP_AFTER: u32 = 9;
const GIVE_UP_FOR: i64 = 30 * MINUTE;
/// Nobody tunes for a guide this close to an aerial recording.
const BEFORE_A_RECORDING: i64 = 3 * MINUTE;
const MAX_WEEK: usize = 32 * 1024 * 1024;
const MAX_CHANNEL: usize = 8 * 1024 * 1024;
const PATIENCE: Duration = Duration::from_secs(20);
const MOST_PATIENCE: u64 = 100_000;
/// A channel nobody has asked for in this long is let go.
const CHANNEL_KEPT: i64 = 3 * DAY;
const AERIAL_KEPT: i64 = 14 * DAY;

#[derive(Debug, Clone, PartialEq)]
enum Ask {
    Listings(Tuner),
    Tables(Tuner),
    Week { region: u32, day: i64, name: String },
    Region { postcode: String },
    Channel { guide: String, stream: u64 },
}

/// Up to `behind` a copy is simply given; up to `fresh` it is given and fetched again for the next to ask; after that
/// the television waits for a new one, and gets the old one up to `worth_having` if there is none to be had.
struct Ages {
    behind: i64,
    fresh: i64,
    worth_having: i64,
}

impl Ask {
    fn of(v: &Value, now: i64) -> Result<Ask, String> {
        let text = |k: &str| v[k].as_str().map(str::trim).unwrap_or_default();
        match text("kind") {
            "aerial" => {
                let tuner = Tuner::at(text("tuner"))?;
                match text("part") {
                    "listings" => Ok(Ask::Listings(tuner)),
                    "tables" => Ok(Ask::Tables(tuner)),
                    _ => Err("'part' is listings or tables".into()),
                }
            }
            "week" => {
                let region = v["region"].as_u64().and_then(|n| u32::try_from(n).ok()).filter(|n| *n > 0).ok_or("'region' is a Freeview region's number")?;
                let day = v["day"].as_i64().filter(|s| s % 86_400 == 0 && (-2 * DAY..=14 * DAY).contains(&(s * 1000 - now))).ok_or("'day' is a midnight of this week or next, in seconds")?;
                Ok(Ask::Week { region, day, name: one_line(text("name"), 40) })
            }
            "region" => {
                let postcode = text("postcode").to_ascii_uppercase();
                let plain = postcode.bytes().filter(|b| *b != b' ').all(|b| b.is_ascii_alphanumeric());
                if !plain || !(5..=8).contains(&postcode.len()) {
                    return Err("'postcode' is a whole postcode".into());
                }
                Ok(Ask::Region { postcode })
            }
            "channel" => {
                let stream = text("stream").parse().map_err(|_| "'stream' is a stream's number")?;
                let guide = text("guide");
                if guide.is_empty() || guide.len() > 200 {
                    return Err("'guide' is a registered guide's id".into());
                }
                Ok(Ask::Channel { guide: guide.to_string(), stream })
            }
            _ => Err("'kind' is aerial, week, region or channel".into()),
        }
    }

    fn key(&self) -> String {
        match self {
            Ask::Listings(t) => format!("piece:aerial:{}:listings", t.host),
            Ask::Tables(t) => format!("piece:aerial:{}:tables", t.host),
            Ask::Week { region, day, .. } => week_key(*region, *day),
            Ask::Region { postcode } => format!("piece:region:{}", sha_hex(postcode)),
            Ask::Channel { guide, stream } => channel_key(guide, *stream),
        }
    }

    /// What goes quiet together when whoever is asked says no.
    fn asks(&self) -> String {
        match self {
            Ask::Listings(t) => format!("listings {}", t.host),
            Ask::Tables(t) => format!("tables {}", t.host),
            Ask::Week { .. } | Ask::Region { .. } => "freeview".to_string(),
            Ask::Channel { guide, .. } => format!("channels {guide}"),
        }
    }

    fn ages(&self) -> Ages {
        let (behind, fresh, worth_having) = match self {
            Ask::Listings(_) => (50 * MINUTE, 50 * MINUTE, 6 * HOUR),
            Ask::Tables(_) => (45 * MINUTE, 90 * MINUTE, 12 * HOUR),
            Ask::Week { .. } => (6 * HOUR, 6 * HOUR, 2 * DAY),
            Ask::Region { .. } => (30 * DAY, 30 * DAY, 120 * DAY),
            // Under the six hours after which a television asks again for a channel whose listings were short.
            Ask::Channel { .. } => (5 * HOUR, 5 * HOUR, DAY),
        };
        Ages { behind, fresh, worth_having }
    }
}

fn week_key(region: u32, day: i64) -> String {
    format!("piece:week:{region}:{day}")
}

fn channel_key(guide: &str, stream: u64) -> String {
    format!("piece:channel:{guide}:{stream}")
}

/// What one reading held.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Read {
    pub at: i64,
    pub programmes: usize,
    pub channels: usize,
    /// When the last of them ends; 0 where that is not worked out.
    pub until: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Trouble {
    pub at: i64,
    pub why: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Aerial {
    pub name: String,
    pub listings: Option<Read>,
    pub listings_trouble: Option<Trouble>,
    pub tables: Option<Read>,
    pub tables_trouble: Option<Trouble>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Region {
    pub name: String,
    /// By the day's midnight, in seconds.
    pub days: BTreeMap<i64, Read>,
    pub trouble: Option<Trouble>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Channels {
    /// By the stream's number.
    pub held: BTreeMap<u64, Read>,
    pub trouble: Option<Trouble>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Rest {
    until: i64,
    why: String,
    leave_alone: bool,
}

/// What is held, in figures: for the page, and to let go of what is past. It outlives a restart, and holds no login,
/// address or postcode.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Book {
    pub aerials: BTreeMap<String, Aerial>,
    pub regions: BTreeMap<u32, Region>,
    /// By the registered guide's id.
    pub channels: BTreeMap<String, Channels>,
    resting: BTreeMap<String, Rest>,
}

type Landed = Option<Result<(), (StatusCode, String)>>;

/// One provider's channels as they are asked for: how many together, and how it is going.
#[derive(Default)]
struct Going {
    failed_in_a_row: u32,
    fetched: usize,
    failed: usize,
    last_ms: i64,
}

#[derive(Default)]
struct Inner {
    book: Book,
    changed: bool,
    flying: HashMap<String, watch::Receiver<Landed>>,
    going: HashMap<String, Going>,
    gates: HashMap<String, Arc<Semaphore>>,
    /// The household's sources, and the revision of its settings they were read from.
    listed: (Option<u64>, Vec<Listed>),
}

pub struct Pieces {
    dir: PathBuf,
    inner: Mutex<Inner>,
    pub(crate) origins: Mutex<Origins>,
}

/// Where the two public guides are, and how long a tuner is held; a test has its own.
#[derive(Clone)]
pub(crate) struct Origins {
    pub makers_guide: String,
    pub freeview: String,
    pub pace: Pace,
}

impl Pieces {
    pub fn open(data_dir: &Path) -> Pieces {
        let book = match std::fs::read(data_dir.join(BOOK)) {
            Ok(raw) => serde_json::from_slice(&raw).unwrap_or_else(|e| {
                eprintln!("guide pieces: {BOOK} is damaged ({e}); what is held is counted afresh");
                Book::default()
            }),
            Err(e) => {
                if e.kind() != std::io::ErrorKind::NotFound {
                    eprintln!("guide pieces: cannot read {BOOK}: {e}; what is held is counted afresh");
                }
                Book::default()
            }
        };
        Pieces {
            dir: data_dir.to_path_buf(),
            inner: Mutex::new(Inner { book, ..Default::default() }),
            origins: Mutex::new(Origins { makers_guide: MAKERS_GUIDE.to_string(), freeview: FREEVIEW.to_string(), pace: Pace::default() }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn book(&self) -> Book {
        self.lock().book.clone()
    }

    pub fn listed(&self) -> Vec<Listed> {
        self.lock().listed.1.clone()
    }

    fn write(&self, edit: impl FnOnce(&mut Book)) {
        let mut inner = self.lock();
        edit(&mut inner.book);
        inner.changed = true;
    }

    fn save(&self) {
        let bytes = {
            let mut inner = self.lock();
            if !inner.changed {
                return;
            }
            inner.changed = false;
            serde_json::to_vec(&inner.book)
        };
        let done = bytes.map_err(|e| e.to_string()).and_then(|b| crate::bundle_store::write_atomic(&self.dir, BOOK, &b));
        if let Err(why) = done {
            eprintln!("guide pieces: {why}; it will be written at the next change");
        }
    }

    /// After unpairing. The pieces themselves go with the guide store.
    pub fn clear(&self) {
        *self.lock() = Inner::default();
        if let Err(e) = std::fs::remove_file(self.dir.join(BOOK)) {
            if e.kind() != std::io::ErrorKind::NotFound {
                eprintln!("guide pieces: cannot delete {BOOK}: {e}");
            }
        }
    }

    fn gate(&self, of: &str, permits: usize) -> Arc<Semaphore> {
        self.lock().gates.entry(of.to_string()).or_insert_with(|| Arc::new(Semaphore::new(permits))).clone()
    }

    fn resting(&self, asks: &str, now: i64) -> Option<Rest> {
        self.lock().book.resting.get(asks).filter(|r| r.until > now).cloned()
    }
}

/// A piece ready to keep: its bytes as they are sent, packed, and what they hold.
struct Ready {
    packed: Vec<u8>,
    read: Read,
}

fn packed(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let mut z = flate2::write::GzEncoder::new(Vec::with_capacity(bytes.len() / 4), flate2::Compression::fast());
    z.write_all(bytes).and_then(|()| z.finish()).map_err(|e| format!("it could not be packed: {e}"))
}

/// Counts what came, and refuses what is not the thing that was asked for.
fn checked(ask: &Ask, body: &[u8]) -> Result<Read, String> {
    let v: Value = serde_json::from_slice(body).map_err(|_| "the answer was not a guide".to_string())?;
    let list = |v: &Value| v.as_array().cloned().unwrap_or_default();
    let read = match ask {
        Ask::Listings(_) => {
            let channels = list(&v);
            let all: Vec<&Value> = channels.iter().filter_map(|c| c["Guide"].as_array()).flatten().collect();
            let until = all.iter().filter_map(|p| p["EndTime"].as_i64()).max().unwrap_or(0) * 1000;
            Read { programmes: all.len(), channels: channels.len(), until, at: 0 }
        }
        Ask::Week { .. } => {
            let channels = list(&v["data"]["programs"]);
            Read { programmes: channels.iter().filter_map(|c| c["events"].as_array()).map(Vec::len).sum(), channels: channels.len(), ..Default::default() }
        }
        Ask::Region { .. } => {
            let known = v["data"]["network_id"].as_u64().or_else(|| v["data"]["network_id"].as_str()?.parse().ok()).is_some_and(|n| n > 0);
            return if known { Ok(Read::default()) } else { Err("Freeview knows no region for that postcode".into()) };
        }
        // A provider with nothing for a channel says so with an empty list, which is an answer like any other.
        Ask::Channel { .. } => {
            let listed = v.get("epg_listings").ok_or("the answer held no listings")?;
            let listed = list(listed);
            let of = |p: &Value, k: &str| p[k].as_i64().or_else(|| p[k].as_str()?.trim().parse().ok());
            return Ok(Read { programmes: listed.len(), channels: 1, until: listed.iter().filter_map(|p| of(p, "stop_timestamp")).max().unwrap_or(0) * 1000, at: 0 });
        }
        Ask::Tables(_) => unreachable!("tables are not JSON"),
    };
    if read.programmes == 0 {
        return Err("the answer had no programmes in it".into());
    }
    Ok(read)
}

async fn ready(ask: &Ask, body: Vec<u8>) -> Result<Ready, Failure> {
    let ask = ask.clone();
    tokio::task::spawn_blocking(move || Ok(Ready { read: checked(&ask, &body)?, packed: packed(&body)? }))
        .await
        .unwrap_or_else(|e| Err(format!("the work stopped: {e}")))
        .map_err(Failure::now)
}

/// Whether a reading off the air may take the held one's place. One that was cut short, or heard through bad
/// reception, is not worth a whole one of the same day.
fn better_than(new: &Read, held: Option<&Read>, now: i64) -> bool {
    held.is_none_or(|h| now - h.at > 12 * HOUR || new.programmes * 10 >= h.programmes * 8)
}

/// The address of a channel's own listings at a provider, made from that of its guide file, which has the login.
fn channel_address(guide: &str, stream: u64) -> Option<reqwest::Url> {
    let mut url = reqwest::Url::parse(guide).ok()?;
    let of = |k: &str| url.query_pairs().find(|(n, _)| n == k).map(|(_, v)| v.into_owned());
    let (user, pass) = (of("username")?, of("password")?);
    let path = url.path().strip_suffix("xmltv.php")?.to_string() + "player_api.php";
    url.set_path(&path);
    url.query_pairs_mut().clear()
        .append_pair("username", &user).append_pair("password", &pass)
        .append_pair("action", "get_simple_data_table").append_pair("stream_id", &stream.to_string());
    Some(url)
}

/// Why a tuner may be wanted in a moment: a recording from this box that is about to begin.
fn recording_due(state: &AppState, tuner: &Tuner) -> Option<String> {
    let now = state.wall_ms();
    let soon = |r: &crate::dvr::RecordingEntry| {
        r.status == RecordingStatus::Scheduled
            && (now - MINUTE..now + BEFORE_A_RECORDING).contains(&r.scheduled_start_ms)
            && crate::stream_relay::host_of(&r.stream_url) == tuner.host
    };
    state.dvr.list().iter().any(soon).then(|| "a recording from the aerial is about to begin".to_string())
}

async fn fetch(state: &Arc<AppState>, ask: &Ask) -> Result<(), Failure> {
    let pieces = &state.pieces;
    let now = state.wall_ms();
    let from = pieces.origins.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let (ready, name) = match ask {
        Ask::Listings(t) => {
            let (who, body) = t.listings(&from.makers_guide).await?;
            (ready(ask, body).await?, who.name)
        }
        Ask::Tables(t) => {
            // All a mast sends is some 25 Mbps. On a slower line most of it is lost, and the rest crowds out a recording.
            if let Some(mbps) = state.facts().slow_line() {
                return Err(Failure::now(format!("the Companion's network line is running at {mbps} Mbps, too slow for all that an aerial sends, so each television reads it for itself")).theirs());
            }
            // One box is listened to at a time, and never by two at once.
            let gate = pieces.gate("aerial", 1);
            let _permit = gate.acquire().await;
            let (who, tables) = t.listen(recording_due(state, t), from.pace).await?;
            let c = tables.counted();
            let read = Read { at: now, programmes: c.programmes, channels: c.channels, until: c.until_ms };
            let held = pieces.lock().book.aerials.get(&t.host).and_then(|a| a.tables);
            if !better_than(&read, held.as_ref(), now) {
                let held = held.map_or(0, |h| h.programmes);
                return Err(Failure::in_vain(format!("only {} programmes were heard, and the {held} of the last reading are kept", read.programmes)));
            }
            let packed = tokio::task::spawn_blocking(move || packed(&tables.packets())).await.unwrap_or_else(|e| Err(format!("the work stopped: {e}"))).map_err(Failure::now)?;
            (Ready { packed, read }, who.name)
        }
        Ask::Week { .. } | Ask::Region { .. } => {
            let gate = pieces.gate("freeview", 1);
            let _permit = gate.acquire().await;
            // It may have said no while this one waited its turn.
            if let Some(r) = pieces.resting("freeview", state.wall_ms()) {
                return Err(Failure { leave_alone: r.leave_alone, ..Failure::now(r.why) });
            }
            let base = &from.freeview;
            let url = match ask {
                Ask::Week { region, day, .. } => reqwest::Url::parse_with_params(&format!("{base}/api/tv-guide"), [("nid", region.to_string()), ("start", day.to_string())]),
                Ask::Region { postcode } => reqwest::Url::parse_with_params(&format!("{base}/api/get-network-id"), [("postcode", postcode)]),
                _ => unreachable!("only Freeview's two"),
            };
            let req = http_client().map_err(Failure::now)?.get(url.map_err(|_| Failure::now("Freeview has no address"))?).timeout(Duration::from_secs(30));
            let body = body_of(req, MAX_WEEK).await.map_err(|(code, why)| match code {
                Some(401 | 403 | 429) => Failure::refused(format!("Freeview said no ({why})"), 6 * HOUR),
                _ => Failure::now(format!("Freeview: {why}")),
            })?;
            (ready(ask, body).await?, String::new())
        }
        Ask::Channel { guide, stream } => {
            let source = state.guides.answering(guide).ok_or_else(|| Failure::now("no such guide is registered"))?;
            let body = one_channel(pieces, &source, *stream).await?;
            (ready(ask, body).await?, String::new())
        }
    };
    let read = Read { at: now, ..ready.read };
    // Small and many, so the store's index is not written after each of them.
    match state.stores.guide.put_small(&ask.key(), &ready.packed, Meta::at(now)).await {
        Ok(()) => {}
        Err(r) if r.reason.starts_with("stored, but") => eprintln!("guide pieces: {}", r.reason),
        Err(r) => return Err(Failure::now(r.reason)),
    }
    let mut gone = Vec::new();
    pieces.write(|book| match ask {
        Ask::Listings(t) => {
            let a = book.aerials.entry(t.host.clone()).or_default();
            (a.name, a.listings, a.listings_trouble) = (name, Some(read), None);
        }
        Ask::Tables(t) => {
            let a = book.aerials.entry(t.host.clone()).or_default();
            (a.name, a.tables, a.tables_trouble) = (name, Some(read), None);
        }
        Ask::Week { region, day, name } => {
            let r = book.regions.entry(*region).or_default();
            if !name.is_empty() {
                r.name.clone_from(name);
            }
            r.trouble = None;
            r.days.insert(*day, read);
            gone = days_past(r, now).into_iter().map(|d| week_key(*region, d)).collect();
        }
        Ask::Region { .. } => {}
        Ask::Channel { guide, stream } => {
            let c = book.channels.entry(guide.clone()).or_default();
            c.trouble = None;
            c.held.insert(*stream, read);
        }
    });
    for key in gone {
        state.stores.guide.discard(&key, "as a day that is past").await;
    }
    match ask {
        Ask::Listings(t) => println!("aerial guide: HDHomeRun's listings for {}: {} programmes on {} channels", t.host, read.programmes, read.channels),
        Ask::Tables(t) => println!("aerial guide: {} off the air: {} programmes on {} channels", t.host, read.programmes, read.channels),
        Ask::Week { region, day, .. } => println!("freeview: region {region}, the day from {}: {} programmes on {} channels", crate::guide_store::iso_utc(day * 1000), read.programmes, read.channels),
        Ask::Region { .. } => println!("freeview: a region was looked up"),
        Ask::Channel { .. } => {}
    }
    Ok(())
}

/// Takes the days that are over out of a region's book, and says which they were.
fn days_past(r: &mut Region, now: i64) -> Vec<i64> {
    let past: Vec<i64> = r.days.keys().copied().filter(|d| d * 1000 < now - 2 * DAY).collect();
    for d in &past {
        r.days.remove(d);
    }
    past
}

async fn one_channel(pieces: &Pieces, source: &Source, stream: u64) -> Result<Vec<u8>, Failure> {
    let gate = pieces.gate(&format!("channels {}", source.id), AT_ONCE);
    let _permit = gate.acquire().await;
    let client = http_client().map_err(Failure::now)?;
    let mut last = Failure::now("this guide's address has no login that one channel can be asked for with");
    for url in source.addresses().filter_map(|a| channel_address(a, stream)) {
        match body_of(client.get(url).timeout(Duration::from_secs(30)), MAX_CHANNEL).await {
            Ok(body) => return Ok(body),
            Err((Some(429), _)) => return Err(Failure::refused("the provider asked to be left alone (HTTP 429)", GIVE_UP_FOR)),
            // It answered: its other address is the same provider, and would say the same.
            Err((Some(_), why)) => return Err(Failure::now(format!("the provider answered {why}"))),
            Err((None, why)) => last = Failure::now(why),
        }
    }
    Err(last)
}

/// Writes down how it went: what the page says, and whether whoever was asked is left alone for a while.
fn settle(state: &AppState, ask: &Ask, outcome: &Result<(), Failure>) {
    let (pieces, now, asks) = (&state.pieces, state.wall_ms(), ask.asks());
    let mut rest = outcome.as_ref().err().filter(|f| f.rest_ms > 0).map(|f| Rest { until: now + f.rest_ms, why: f.why.clone(), leave_alone: f.leave_alone });
    if let Ask::Channel { guide, .. } = ask {
        let mut inner = pieces.lock();
        let g = inner.going.entry(guide.clone()).or_default();
        g.last_ms = now;
        match outcome {
            Ok(()) => (g.fetched, g.failed_in_a_row) = (g.fetched + 1, 0),
            Err(f) => {
                (g.failed, g.failed_in_a_row) = (g.failed + 1, g.failed_in_a_row + 1);
                if g.failed_in_a_row >= GIVE_UP_AFTER && rest.is_none() {
                    g.failed_in_a_row = 0;
                    rest = Some(Rest { until: now + GIVE_UP_FOR, why: format!("{GIVE_UP_AFTER} requests in a row failed, the last: {}", f.why), leave_alone: false });
                }
            }
        }
    }
    if let Some(r) = &rest {
        eprintln!("guide pieces: {} left alone until {}: {}", one_line(&asks, 40), crate::guide_store::iso_utc(r.until), r.why);
    }
    let Err(f) = outcome else { return };
    if !matches!(ask, Ask::Channel { .. }) && rest.is_none() {
        eprintln!("guide pieces: {}: {}", one_line(&asks, 40), f.why);
    }
    let trouble = Some(Trouble { at: now, why: f.why.clone() });
    pieces.write(|book| {
        if let Some(r) = rest {
            book.resting.insert(asks, r);
        }
        match ask {
            Ask::Listings(t) => book.aerials.entry(t.host.clone()).or_default().listings_trouble = trouble,
            Ask::Tables(t) => {
                let a = book.aerials.entry(t.host.clone()).or_default();
                a.tables_trouble = trouble;
                if f.theirs {
                    a.tables = None;
                }
            }
            Ask::Week { region, .. } => book.regions.entry(*region).or_default().trouble = trouble,
            Ask::Region { .. } => {}
            Ask::Channel { guide, .. } => book.channels.entry(guide.clone()).or_default().trouble = trouble,
        }
    });
}

/// Has `ask` fetched, once however many want it, and carries on when nobody is waiting any more.
fn send_for(state: &Arc<AppState>, ask: &Ask) -> watch::Receiver<Landed> {
    let key = ask.key();
    let mut inner = state.pieces.lock();
    if let Some(flying) = inner.flying.get(&key) {
        return flying.clone();
    }
    let (tx, rx) = watch::channel(None);
    inner.flying.insert(key.clone(), rx.clone());
    drop(inner);
    let (state, ask) = (state.clone(), ask.clone());
    tokio::spawn(async move {
        let (s, a) = (state.clone(), ask.clone());
        // In a task of its own, so that whatever happens in it this one still says that it is over.
        let outcome = tokio::spawn(async move { fetch(&s, &a).await }).await.unwrap_or_else(|e| Err(Failure::now(format!("the work stopped: {e}"))));
        settle(&state, &ask, &outcome);
        if outcome.as_ref().is_err_and(|f| f.theirs) && matches!(ask, Ask::Tables(_)) {
            state.stores.guide.discard(&key, "as the televisions can have a newer one for themselves").await;
        }
        state.pieces.lock().flying.remove(&key);
        let code = |f: &Failure| if f.leave_alone { StatusCode::LOCKED } else { StatusCode::BAD_GATEWAY };
        let _ = tx.send(Some(outcome.map_err(|f| (code(&f), f.why))));
    });
    rx
}

pub async fn route(State(state): State<Arc<AppState>>, Extension(session): Extension<Session>, body: Bytes) -> Response {
    let no = |code: StatusCode, why: &str| session.sealed_reason(code, why);
    let Ok(v) = serde_json::from_slice::<Value>(&body) else { return no(StatusCode::BAD_REQUEST, "request body is not JSON") };
    let mut ask = match Ask::of(&v, state.wall_ms()) {
        Ok(a) => a,
        Err(why) => return no(StatusCode::BAD_REQUEST, &why),
    };
    if let Ask::Channel { guide, .. } = &mut ask {
        // A login has an id for each of its addresses: whichever is asked for, it is the one guide.
        match state.guides.answering(guide) {
            Some(s) => *guide = s.id,
            None => return no(StatusCode::NOT_FOUND, "no such guide is registered here"),
        }
    }
    let (key, ages, store) = (ask.key(), ask.ages(), &state.stores.guide);
    let age = || store.meta(&key).map(|m| state.wall_ms() - m.stored_at_ms);
    let mut trouble = None;
    if age().is_none_or(|a| a >= ages.behind) {
        let may = match state.pieces.resting(&ask.asks(), state.wall_ms()) {
            Some(r) => Err((if r.leave_alone { StatusCode::LOCKED } else { StatusCode::SERVICE_UNAVAILABLE }, r.why)),
            None => fetch_allowed(&state, |c| c.guide_store, "guideStore").map_err(|why| (StatusCode::SERVICE_UNAVAILABLE, why)),
        };
        trouble = match may {
            Err(no) => Some(no),
            Ok(()) => {
                let mut flying = send_for(&state, &ask);
                let waits = v["waitMs"].as_u64().map_or(PATIENCE, |ms| Duration::from_millis(ms.min(MOST_PATIENCE)));
                if age().is_some_and(|a| a < ages.fresh) {
                    None
                } else {
                    match tokio::time::timeout(waits, flying.wait_for(Option::is_some)).await {
                        Ok(Ok(landed)) => landed.clone().and_then(Result::err),
                        Ok(Err(_)) => Some((StatusCode::BAD_GATEWAY, "the work stopped".to_string())),
                        Err(_) => Some((StatusCode::GATEWAY_TIMEOUT, "it is being read now, and will be here for the next to ask".to_string())),
                    }
                }
            }
        };
    }
    let held = match age() {
        Some(a) if trouble.is_none() || a < ages.worth_having => store.get(&key).await,
        _ => None,
    };
    let Some((meta, file)) = held else {
        let (code, why) = trouble.unwrap_or((StatusCode::BAD_GATEWAY, "it was stored but could not be read back; ask again".to_string()));
        return no(code, &why);
    };
    let status = trouble.map_or("ok".to_string(), |(_, why)| format!("kept: {}", one_line(&why, 300)));
    let mut res = Response::new(sealed_body(file, &session.secret));
    let h = res.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/octet-stream"));
    h.insert("x-fetched-at-ms", HeaderValue::from(meta.stored_at_ms.max(0) as u64));
    h.insert("x-source-status", HeaderValue::from_str(&status).unwrap_or_else(|_| HeaderValue::from_static("kept")));
    h.insert("x-piece-form", HeaderValue::from_static("gzip"));
    res
}

/// Lets go of what is past, unwanted or no longer registered, and forgets what the store has already let go.
async fn tidy(state: &Arc<AppState>) {
    let (store, now): (&BlobStore, i64) = (&state.stores.guide, state.wall_ms());
    let mut gone: Vec<(String, &str)> = Vec::new();
    let held = |key: &str| store.meta(key).is_some();
    state.pieces.write(|book| {
        book.resting.retain(|_, r| r.until > now);
        for (region, r) in &mut book.regions {
            gone.extend(days_past(r, now).into_iter().map(|d| (week_key(*region, d), "as a day that is past")));
            r.days.retain(|d, _| held(&week_key(*region, *d)));
        }
        book.regions.retain(|_, r| !r.days.is_empty() || r.trouble.as_ref().is_some_and(|t| now - t.at < DAY));
        for (guide, c) in &mut book.channels {
            let registered = state.guides.answering(guide).is_some();
            c.held.retain(|stream, r| {
                let (key, keep) = (channel_key(guide, *stream), registered && now - r.at < CHANNEL_KEPT);
                if keep {
                    return held(&key);
                }
                gone.push((key, if registered { "as listings nobody has asked for lately" } else { "as listings of a guide that is no longer registered" }));
                false
            });
        }
        book.channels.retain(|guide, c| state.guides.answering(guide).is_some() && (!c.held.is_empty() || c.trouble.is_some()));
        book.aerials.retain(|host, a| {
            let last = [a.listings.map(|r| r.at), a.tables.map(|r| r.at), a.listings_trouble.as_ref().map(|t| t.at), a.tables_trouble.as_ref().map(|t| t.at)].into_iter().flatten().max().unwrap_or(0);
            let keep = now - last < AERIAL_KEPT;
            if !keep {
                gone.extend(["listings", "tables"].map(|part| (format!("piece:aerial:{host}:{part}"), "as the guide of a tuner nobody asks about")));
            }
            keep
        });
    });
    for (key, why) in gone {
        store.discard(&key, why).await;
    }
}

/// Reads which sources the household has, when its settings have changed: the page says which have no guide, and why.
async fn look_up_sources(state: &AppState) {
    let of = state.bundle.captured_at_ms();
    if of.is_none() || state.pieces.lock().listed.0 == of {
        return;
    }
    if let Some(sources) = crate::sources_ui::listed(state).await {
        state.pieces.lock().listed = (of, sources);
    }
}

/// For the life of the Companion: writes the book when it has changed, says how a run of channels went once it is over,
/// and tidies up every hour.
pub async fn run(state: Arc<AppState>) {
    let mut tick = tokio::time::interval(Duration::from_secs(5));
    let mut n = 0u64;
    loop {
        tick.tick().await;
        if n % 720 == 0 {
            tidy(&state).await;
        }
        n += 1;
        for line in state.pieces.runs_over(&state) {
            println!("{line}");
            state.push_job(&line);
        }
        look_up_sources(&state).await;
        let s = state.clone();
        let _ = tokio::task::spawn_blocking(move || s.pieces.save()).await;
    }
}

impl Pieces {
    fn runs_over(&self, state: &AppState) -> Vec<String> {
        let now = state.wall_ms();
        let mut inner = self.lock();
        let over: Vec<(String, usize, usize)> = inner.going.iter_mut()
            .filter(|(_, g)| g.fetched + g.failed > 0 && now - g.last_ms > MINUTE)
            .map(|(guide, g)| (guide.clone(), std::mem::take(&mut g.fetched), std::mem::take(&mut g.failed)))
            .collect();
        drop(inner);
        over.into_iter().map(|(guide, fetched, failed)| {
            let name = state.guides.answering(&guide).map(|s| s.name).filter(|n| !n.is_empty()).unwrap_or_else(|| one_line(&guide, 12));
            format!("Guide {name}: {fetched} channels' own listings fetched{}", if failed > 0 { format!(", {failed} failed") } else { String::new() })
        }).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guide_store::testkit::*;
    use axum::extract::{Query, State as AxState};
    use axum::routing::get;
    use axum::Router;
    use serde_json::json;
    use std::io::Read as _;
    use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU16, AtomicUsize, Ordering::SeqCst};

    /// 1 January 2027, 10:00.
    const NOW: i64 = 1_798_797_600_000;
    const AUTH: &str = "s3cret-device-auth";

    /// A tuner, its maker's guide, Freeview and a provider, all on one port.
    #[derive(Default)]
    struct Town {
        tuned: AtomicUsize,
        listening: Arc<AtomicUsize>,
        others: AtomicUsize,
        tuners: AtomicUsize,
        hushed: AtomicBool,
        /// Its pages do not answer while it sends, for this many looks.
        mute: AtomicUsize,
        /// How much of the sample is sent, in packets; 0 is all of it.
        part: AtomicUsize,
        listings: AtomicUsize,
        weeks: AtomicUsize,
        regions: AtomicUsize,
        channels: AtomicUsize,
        /// What the websites and the provider answer with; 0 is as they should.
        code: AtomicU16,
    }

    struct House {
        rig: Rig,
        town: Arc<Town>,
        at: String,
        clock: Arc<AtomicI64>,
    }

    struct Leaves(Arc<AtomicUsize>);
    impl Drop for Leaves {
        fn drop(&mut self) {
            self.0.fetch_sub(1, SeqCst);
        }
    }

    fn code(t: &Town) -> Option<StatusCode> {
        StatusCode::from_u16(t.code.load(SeqCst)).ok().filter(|c| !c.is_success())
    }

    async fn town() -> (Arc<Town>, String) {
        type T = AxState<Arc<Town>>;
        type Q = Query<HashMap<String, String>>;
        fn json_or(t: &Town, body: Value) -> Response {
            use axum::response::IntoResponse;
            match code(t) {
                Some(c) => (c, "no").into_response(),
                None => axum::Json(body).into_response(),
            }
        }
        async fn status(AxState(t): T) -> axum::Json<Value> {
            if t.listening.load(SeqCst) > 0 && t.mute.fetch_update(SeqCst, SeqCst, |n| n.checked_sub(1)).is_ok() {
                return axum::Json(json!("busy"));
            }
            let busy = t.others.load(SeqCst) + t.listening.load(SeqCst);
            axum::Json(json!((0..t.tuners.load(SeqCst)).map(|i| if i < busy { json!({"Resource": format!("tuner{i}"), "TargetIP": "192.168.3.9", "NetworkRate": 1}) } else { json!({"Resource": format!("tuner{i}")}) }).collect::<Vec<_>>()))
        }
        async fn multiplex(AxState(t): T) -> Response {
            t.tuned.fetch_add(1, SeqCst);
            t.listening.fetch_add(1, SeqCst);
            let leaves = Leaves(t.listening.clone());
            let si = crate::ts_tables::tests::freeview();
            let part = match t.part.load(SeqCst) { 0 => si.len(), n => n * 188 };
            let mut filler = vec![0x47u8, 0x1F, 0xFF, 0x10];
            filler.resize(188, 0xFF);
            let piece = if t.hushed.load(SeqCst) { Vec::new() } else { [&si[..part], &filler.repeat(1_000)[..]].concat() };
            let sent = futures_util::stream::unfold((leaves, piece), |(leaves, piece)| async move {
                tokio::time::sleep(Duration::from_millis(5)).await;
                Some((Ok::<_, std::io::Error>(Bytes::from(piece.clone())), (leaves, piece)))
            });
            Response::new(axum::body::Body::from_stream(sent))
        }
        async fn listings(AxState(t): T, Query(q): Q) -> Response {
            t.listings.fetch_add(1, SeqCst);
            assert_eq!(q.get("DeviceAuth").map(String::as_str), Some(AUTH));
            json_or(&t, json!([{"GuideNumber": "1", "GuideName": "BBC ONE", "Guide": [{"StartTime": NOW / 1000, "EndTime": NOW / 1000 + 3600, "Title": "News"}]}]))
        }
        async fn week(AxState(t): T) -> Response {
            t.weeks.fetch_add(1, SeqCst);
            json_or(&t, json!({"data": {"programs": [{"service_id": "1", "title": "BBC ONE Wales", "events": [{"main_title": "News"}, {"main_title": "Weather"}]}]}}))
        }
        async fn region(AxState(t): T, Query(q): Q) -> Response {
            t.regions.fetch_add(1, SeqCst);
            json_or(&t, json!({"data": {"network_id": if q["postcode"].starts_with("CF") { json!(64418) } else { Value::Null }, "network_name": "Wales"}}))
        }
        async fn channel(AxState(t): T, Query(q): Q) -> Response {
            t.channels.fetch_add(1, SeqCst);
            assert_eq!((q["username"].as_str(), q["password"].as_str(), q["action"].as_str()), ("bob", "hunter2+&", "get_simple_data_table"));
            json_or(&t, json!({"epg_listings": [{"title": "TmV3cw==", "start_timestamp": "1798797600", "stop_timestamp": "1798801200", "channel_id": q["stream_id"]}]}))
        }
        let t = Arc::new(Town { tuners: AtomicUsize::new(2), ..Default::default() });
        let app = Router::new()
            .route("/discover.json", get(|| async { axum::Json(json!({"FriendlyName": "HDHomeRun CONNECT", "DeviceID": "1", "DeviceAuth": AUTH, "LineupURL": "x", "TunerCount": 2})) }))
            .route("/lineup.json", get(|| async { axum::Json(json!([{"GuideNumber": "1", "GuideName": "BBC ONE", "Frequency": 474_000_000u64}])) }))
            .route("/status.json", get(status)).route("/auto/ch474000000", get(multiplex))
            .route("/api/guide", get(listings)).route("/api/tv-guide", get(week)).route("/api/get-network-id", get(region))
            .route("/panel/xmltv.php", get(|| async { "<tv><channel id=\"a\"/></tv>" })).route("/panel/player_api.php", get(channel))
            .with_state(t.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap().to_string();
        tokio::spawn(async move { axum::serve(listener, app).await });
        (t, at)
    }

    impl House {
        async fn new() -> House {
            let (town, at) = town().await;
            let mut rig = rig();
            let clock = Arc::new(AtomicI64::new(NOW));
            let c = clock.clone();
            Arc::get_mut(&mut rig.state).unwrap().set_wall(Arc::new(move || c.load(SeqCst)));
            let pace = Pace { listen: Duration::from_secs(3), all_heard: Duration::from_millis(150), look_every: Duration::from_millis(20), silence: Duration::from_millis(300), enough: Duration::from_millis(600) };
            *rig.state.pieces.origins.lock().unwrap() = Origins { makers_guide: format!("http://{at}/api/guide"), freeview: format!("http://{at}"), pace };
            House { rig, town, at, clock }
        }

        fn later(&self, ms: i64) {
            self.clock.fetch_add(ms, SeqCst);
        }

        /// The piece as a television reads it, or why there is none; and what the Companion says of it.
        async fn ask(&self, ask: &Value) -> Result<(Vec<u8>, String), (u16, String)> {
            let (code, headers, body) = self.rig.authed_raw("/v1/guide/piece", ask).await;
            if code != StatusCode::OK {
                let opened = companion_protocol::seal::open(&body, &SECRET).unwrap();
                return Err((code.as_u16(), serde_json::from_slice::<Value>(&opened).unwrap()["reason"].as_str().unwrap().to_string()));
            }
            let mut out = Vec::new();
            flate2::read::GzDecoder::new(&open_stream(&body)[..]).read_to_end(&mut out).unwrap();
            Ok((out, headers["x-source-status"].to_str().unwrap().to_string()))
        }

        fn aerial(&self, part: &str) -> Value {
            json!({"kind": "aerial", "tuner": self.at, "part": part})
        }

        async fn provider(&self) -> Value {
            let url = format!("http://{}/panel/xmltv.php?username=bob&password=hunter2%2B%26", self.at);
            let (s, _) = self.rig.authed("/v1/guide/register", &json!({"sources": [{"id": "g1", "name": "SimplyVPS", "url": url, "refreshMinutes": 480}]})).await;
            assert_eq!(s, StatusCode::OK);
            self.rig.wait_idle().await;
            json!({"kind": "channel", "guide": "g1", "stream": "7"})
        }

        async fn free_again(&self) {
            for _ in 0..200 {
                if self.town.listening.load(SeqCst) == 0 {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            panic!("the tuner was never given back");
        }
    }

    fn day() -> i64 {
        NOW / DAY * 86_400
    }

    fn week() -> Value {
        json!({"kind": "week", "region": 64418, "name": "Wales", "day": day()})
    }

    #[tokio::test]
    async fn the_aerial_is_listened_to_once_for_every_television() {
        let h = House::new().await;
        let ask = h.aerial("tables");
        let (a, b) = tokio::join!(h.ask(&ask), h.ask(&ask));
        let (a, b) = (a.unwrap(), b.unwrap());
        assert_eq!((&a, a.1.as_str()), (&b, "ok"));
        h.free_again().await;
        let mut heard = crate::ts_tables::Tables::default();
        heard.accept(&a.0);
        let counted = heard.counted();
        let mut sample = crate::ts_tables::Tables::default();
        sample.accept(&crate::ts_tables::tests::freeview());
        assert_eq!(counted, sample.counted());
        let held = h.rig.state.pieces.book().aerials[&h.at].clone();
        assert_eq!((held.name.as_str(), held.tables.unwrap().programmes, held.tables_trouble), ("HDHomeRun CONNECT", counted.programmes, None));
        // Half an hour on it is given at once; an hour on too, and heard again for the next to ask.
        h.later(30 * MINUTE);
        h.ask(&ask).await.unwrap();
        assert_eq!(h.town.tuned.load(SeqCst), 1);
        h.later(30 * MINUTE);
        h.ask(&ask).await.unwrap();
        let mut waited = h.rig.state.pieces.lock().flying.get(&format!("piece:aerial:{}:tables", h.at)).cloned().expect("it is being heard again");
        waited.wait_for(Option::is_some).await.unwrap();
        assert_eq!((h.town.tuned.load(SeqCst), h.rig.state.pieces.book().aerials[&h.at].tables.unwrap().at), (2, NOW + HOUR));
    }

    #[tokio::test]
    async fn nobody_loses_a_tuner_to_the_guide() {
        let h = House::new().await;
        let ask = h.aerial("tables");
        h.town.others.store(1, SeqCst);
        let (code, why) = h.ask(&ask).await.unwrap_err();
        assert_eq!((code, h.town.tuned.load(SeqCst)), (502, 0), "{why}");
        assert!(why.contains("in use"), "{why}");
        h.town.others.store(0, SeqCst);
        h.town.tuners.store(1, SeqCst);
        assert!(h.ask(&ask).await.unwrap_err().1.contains("one tuner"));
        assert_eq!(h.town.tuned.load(SeqCst), 0);
        // Somebody begins to watch while it listens: the tuner goes back at once.
        h.town.tuners.store(2, SeqCst);
        h.rig.state.pieces.origins.lock().unwrap().pace.all_heard = Duration::from_secs(30);
        h.rig.state.pieces.origins.lock().unwrap().pace.listen = Duration::from_secs(30);
        let watches = |after: u64| {
            let town = h.town.clone();
            async move {
                while town.listening.load(SeqCst) == 0 {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                tokio::time::sleep(Duration::from_millis(after)).await;
                town.others.store(1, SeqCst);
            }
        };
        let begun = std::time::Instant::now();
        let (heard, ()) = tokio::join!(h.ask(&ask), watches(200));
        let (code, why) = heard.unwrap_err();
        assert!(code == 502 && why.contains("somebody wanted a tuner"), "{code} {why}");
        h.free_again().await;
        assert!(begun.elapsed() < Duration::from_secs(5), "{:?}", begun.elapsed());
        // They have finished, so the next to ask has it heard; and by half a minute there is a guide whoever comes.
        h.town.others.store(0, SeqCst);
        let (heard, ()) = tokio::join!(h.ask(&ask), watches(900));
        assert_eq!(heard.expect("what was heard by then counts").1, "ok");
        h.free_again().await;
        assert!(begun.elapsed() < Duration::from_secs(8), "{:?}", begun.elapsed());
    }

    /// The first live reading (1 Jan 2027): three looks in a row failed, it stopped after 18 s, and the 2,645 programmes
    /// it had by then were given to the house for an hour. A television by itself hears 10,000.
    #[tokio::test]
    async fn a_box_that_is_slow_to_say_is_listened_to_all_the_same() {
        let h = House::new().await;
        let ask = h.aerial("tables");
        let pace = |listen, silence| {
            let mut from = h.rig.state.pieces.origins.lock().unwrap();
            from.pace = Pace { listen, all_heard: listen, silence, enough: Duration::from_secs(8), ..from.pace };
        };
        pace(Duration::from_secs(1), Duration::from_secs(10));
        h.town.mute.store(5, SeqCst);
        assert_eq!(h.ask(&ask).await.unwrap().1, "ok");
        h.free_again().await;
        // One that never says has its tuner back, nothing is given out, and the reason is kept.
        h.later(HOUR);
        h.rig.state.pieces.write(|b| b.aerials.clear());
        h.rig.state.stores.guide.discard(&format!("piece:aerial:{}:tables", h.at), "for the test").await;
        h.town.mute.store(usize::MAX, SeqCst);
        pace(Duration::from_secs(30), Duration::from_millis(300));
        let begun = std::time::Instant::now();
        let (code, why) = h.ask(&ask).await.unwrap_err();
        h.free_again().await;
        assert!(code == 502 && why.contains("whether anybody wanted a tuner: the tuner did not say what it is doing"), "{code} {why}");
        assert!(begun.elapsed() < Duration::from_secs(5), "{:?}", begun.elapsed());
        assert!(h.town.mute.load(SeqCst) < usize::MAX - 1, "one look is not silence");
        // Nor is a tuner taken again for each television that asks next.
        let tuned = h.town.tuned.load(SeqCst);
        for _ in 0..4 {
            assert_eq!(h.ask(&ask).await.unwrap_err().0, 503);
        }
        assert_eq!(h.town.tuned.load(SeqCst), tuned);
    }

    /// The house's own state on 1 Jan 2027: a 10 Mbps line, and a poor reading already held. It was to be given out for
    /// twelve hours, and a television that is given one does not listen for itself.
    #[tokio::test]
    async fn on_a_slow_line_the_aerial_is_left_to_the_televisions() {
        let h = House::new().await;
        let (ask, makers) = (h.aerial("tables"), h.aerial("listings"));
        h.ask(&ask).await.unwrap();
        h.free_again().await;
        let line = |mbps| h.rig.state.update_facts(crate::host::HostFacts { line_mbps: mbps, ..h.rig.state.facts() });
        line(Some(10));
        h.later(2 * HOUR);
        for _ in 0..2 {
            let (code, why) = h.ask(&ask).await.unwrap_err();
            assert!(code == 502 && why.contains("10 Mbps"), "{code} {why}");
        }
        assert_eq!((h.town.tuned.load(SeqCst), h.rig.state.pieces.book().aerials[&h.at].tables), (1, None));
        h.ask(&makers).await.expect("what is small is still read once for the house");
        // A new cable, and it is the Companion's again within a minute.
        line(Some(1000));
        assert_eq!(h.ask(&ask).await.unwrap().1, "ok");
        assert_eq!((h.town.tuned.load(SeqCst), h.rig.state.pieces.book().aerials[&h.at].tables_trouble.clone()), (2, None));
    }

    #[tokio::test]
    async fn a_poor_reading_does_not_take_a_good_ones_place() {
        let h = House::new().await;
        let ask = h.aerial("tables");
        let good = h.ask(&ask).await.unwrap().0;
        h.free_again().await;
        h.later(3 * HOUR);
        h.town.part.store(150, SeqCst);
        let (kept, status) = h.ask(&ask).await.unwrap();
        assert!(kept == good && status.starts_with("kept: only "), "{status}");
        h.free_again().await;
        // The next televisions to ask get the good one as well, and no tuner is taken for each of them.
        for _ in 0..4 {
            assert_eq!(h.ask(&ask).await.unwrap(), (good.clone(), status.clone()));
        }
        assert_eq!(h.town.tuned.load(SeqCst), 2);
        h.town.hushed.store(true, SeqCst);
        h.later(HOUR / 2);
        for _ in 0..3 {
            let (kept, status) = h.ask(&ask).await.unwrap();
            assert!(kept == good && status.contains("reception"), "{status}");
        }
        assert_eq!(h.town.tuned.load(SeqCst), 3);
        // By the evening it is too old to be worth more than what there is.
        h.free_again().await;
        h.town.hushed.store(false, SeqCst);
        h.later(10 * HOUR);
        let (new, status) = h.ask(&ask).await.unwrap();
        assert!(new != good && status == "ok", "{status}");
    }

    #[tokio::test]
    async fn an_aerial_recording_comes_first() {
        let h = House::new().await;
        let t = Tuner::at(&h.at).unwrap();
        assert!(t.listen(Some("a recording from the aerial is about to begin".into()), Pace::default()).await.is_err_and(|f| f.why.contains("recording")));
        assert_eq!(h.town.tuned.load(SeqCst), 0);
        // Bookings are taken by the real clock.
        let now = crate::state::now_ms();
        h.clock.store(now, SeqCst);
        let tuner = Tuner::at("192.168.1.40").unwrap();
        for (title, host, begins, due) in [("News", "192.168.1.40:5004/auto/v101", 30, false), ("Vera", "192.168.1.41:5004/auto/v101", 2, false), ("Silo", "192.168.1.40:5004/auto/v102", 2, true)] {
            let start = now + begins * MINUTE;
            let booking = json!({"channelId": title, "channelName": title, "title": title, "streamUrl": format!("http://{host}"), "startMs": start, "endMs": start + HOUR, "deviceName": "Lounge"});
            h.rig.state.dvr.schedule(serde_json::from_value(booking).unwrap(), 100_000).unwrap();
            assert_eq!(recording_due(&h.rig.state, &tuner).is_some(), due, "{title}");
        }
    }

    #[tokio::test]
    async fn the_makers_listings_are_fetched_once_an_hour_and_left_alone_when_refused() {
        let h = House::new().await;
        let ask = h.aerial("listings");
        let (body, _) = h.ask(&ask).await.unwrap();
        assert!(String::from_utf8(body).unwrap().contains("BBC ONE"));
        h.ask(&ask).await.unwrap();
        assert_eq!(h.town.listings.load(SeqCst), 1);
        h.town.code.store(403, SeqCst);
        h.later(HOUR);
        assert!(h.ask(&ask).await.unwrap().1.contains("HTTP 403"));
        h.ask(&ask).await.unwrap();
        assert_eq!(h.town.listings.load(SeqCst), 2, "left alone after it said no");
        h.rig.state.pieces.save();
        let book = std::fs::read_to_string(h.rig.dir.0.join(BOOK)).unwrap();
        assert!(!book.contains(AUTH), "{book}");
    }

    #[tokio::test]
    async fn only_a_tuner_at_home_is_ever_asked() {
        let h = House::new().await;
        for host in ["example.com", "8.8.8.8", "127.0.0.1", "192.168.3.1/../x", "192.168.3.1:22", ""] {
            assert_eq!(h.ask(&json!({"kind": "aerial", "tuner": host, "part": "listings"})).await.unwrap_err().0, 400, "{host}");
        }
        let (base, _) = origin().await;
        let (code, why) = h.ask(&json!({"kind": "aerial", "tuner": base.trim_start_matches("http://"), "part": "tables"})).await.unwrap_err();
        assert_eq!(code, 502, "{why}");
    }

    #[tokio::test]
    async fn freeviews_week_is_kept_and_a_no_is_taken_for_the_whole_house() {
        let h = House::new().await;
        assert!(String::from_utf8(h.ask(&week()).await.unwrap().0).unwrap().contains("Weather"));
        h.later(5 * HOUR);
        h.ask(&week()).await.unwrap();
        assert_eq!(h.town.weeks.load(SeqCst), 1);
        let held = h.rig.state.pieces.book().regions[&64418].clone();
        assert_eq!((held.name.as_str(), held.days[&day()].programmes), ("Wales", 2));
        // It says no. What is held still goes out; a day that is not held is refused so that no television asks either.
        h.town.code.store(403, SeqCst);
        h.later(2 * HOUR);
        assert!(h.ask(&week()).await.unwrap().1.contains("HTTP 403"));
        let mut tomorrow = week();
        tomorrow["day"] = json!(day() + 86_400);
        assert_eq!(h.ask(&tomorrow).await.unwrap_err().0, 423);
        assert_eq!(h.ask(&json!({"kind": "region", "postcode": "CF10 1AA"})).await.unwrap_err().0, 423);
        assert_eq!((h.town.weeks.load(SeqCst), h.town.regions.load(SeqCst)), (2, 0));
        // A restart does not forget it, nor what is held.
        h.rig.state.pieces.save();
        let again = Pieces::open(&h.rig.dir.0);
        assert_eq!(again.book(), h.rig.state.pieces.book());
        assert!(again.resting("freeview", NOW + 8 * HOUR).is_some_and(|r| r.leave_alone));
        assert!(again.resting("freeview", NOW + 14 * HOUR).is_none());
    }

    #[tokio::test]
    async fn a_day_that_is_past_is_let_go() {
        let h = House::new().await;
        h.ask(&week()).await.unwrap();
        h.later(4 * DAY);
        let mut then = week();
        then["day"] = json!(day() + 4 * 86_400);
        h.ask(&then).await.unwrap();
        assert!(h.rig.state.stores.guide.meta(&week_key(64418, day())).is_none());
        assert_eq!(h.rig.state.pieces.book().regions[&64418].days.keys().copied().collect::<Vec<_>>(), [day() + 4 * 86_400]);
    }

    #[tokio::test]
    async fn a_postcode_is_looked_up_once_and_never_written_down() {
        let h = House::new().await;
        for _ in 0..2 {
            assert!(String::from_utf8(h.ask(&json!({"kind": "region", "postcode": "cf10 1aa"})).await.unwrap().0).unwrap().contains("64418"));
        }
        assert_eq!(h.town.regions.load(SeqCst), 1);
        assert_eq!(h.ask(&json!({"kind": "region", "postcode": "ZZ1 1ZZ"})).await.unwrap_err().0, 502);
        h.rig.state.pieces.write(|_| {});
        h.rig.state.pieces.save();
        assert!(!std::fs::read_to_string(h.rig.dir.0.join(BOOK)).unwrap().contains("CF10"));
    }

    #[tokio::test]
    async fn a_channels_listings_are_fetched_once_with_the_login_of_the_registered_guide() {
        let h = House::new().await;
        let ask = h.provider().await;
        let (a, b) = tokio::join!(h.ask(&ask), h.ask(&ask));
        assert!(String::from_utf8(a.unwrap().0).unwrap().contains("TmV3cw==") && b.is_ok());
        h.later(HOUR);
        h.ask(&ask).await.unwrap();
        assert_eq!(h.town.channels.load(SeqCst), 1);
        let held = h.rig.state.pieces.book().channels["g1"].held.clone();
        assert_eq!((held.len(), held[&7].programmes, held[&7].until), (1, 1, NOW + HOUR));
        assert_eq!(h.ask(&json!({"kind": "channel", "guide": "another", "stream": "7"})).await.unwrap_err().0, 404);
        assert_eq!(h.ask(&json!({"kind": "channel", "guide": "g1", "stream": "7/../x"})).await.unwrap_err().0, 400);
        h.later(2 * MINUTE);
        assert_eq!(h.rig.state.pieces.runs_over(&h.rig.state), ["Guide SimplyVPS: 1 channels' own listings fetched"]);
        assert!(h.rig.state.pieces.runs_over(&h.rig.state).is_empty(), "said once");
    }

    #[tokio::test]
    async fn a_provider_that_keeps_failing_is_left_alone() {
        let h = House::new().await;
        let mut ask = h.provider().await;
        h.town.code.store(500, SeqCst);
        for n in 0..12 {
            ask["stream"] = json!(n.to_string());
            assert_eq!(h.ask(&ask).await.unwrap_err().0, if n < GIVE_UP_AFTER { 502 } else { 503 });
        }
        assert_eq!(h.town.channels.load(SeqCst), GIVE_UP_AFTER as usize);
        // It is back, and asked again once the rest is over. Too many requests is a no to everybody.
        h.town.code.store(0, SeqCst);
        h.later(GIVE_UP_FOR + 1);
        h.ask(&ask).await.unwrap();
        h.town.code.store(429, SeqCst);
        h.later(6 * HOUR);
        ask["stream"] = json!("50");
        assert_eq!(h.ask(&ask).await.unwrap_err().0, 423);
        assert_eq!(h.ask(&ask).await.unwrap_err().0, 423);
        assert_eq!(h.town.channels.load(SeqCst), GIVE_UP_AFTER as usize + 2);
    }

    #[tokio::test]
    async fn a_paused_companion_gives_what_it_holds_and_fetches_nothing() {
        let h = House::new().await;
        h.ask(&week()).await.unwrap();
        h.rig.state.set_paused(true);
        h.later(7 * HOUR);
        assert!(h.ask(&week()).await.unwrap().1.starts_with("kept: "));
        assert_eq!(h.ask(&h.aerial("tables")).await.unwrap_err().0, 503);
        assert_eq!((h.town.weeks.load(SeqCst), h.town.tuned.load(SeqCst)), (1, 0));
    }

    #[tokio::test]
    async fn a_television_is_told_when_it_is_still_being_read() {
        let h = House::new().await;
        let mut ask = h.aerial("tables");
        ask["waitMs"] = json!(20);
        assert_eq!(h.ask(&ask).await.unwrap_err().0, 504);
        ask["waitMs"] = json!(10_000);
        h.ask(&ask).await.unwrap();
        assert_eq!(h.town.tuned.load(SeqCst), 1, "the one reading");
    }

    #[tokio::test]
    async fn what_nobody_wants_any_more_is_let_go() {
        let h = House::new().await;
        let ask = h.provider().await;
        h.ask(&ask).await.unwrap();
        h.ask(&h.aerial("listings")).await.unwrap();
        let key = channel_key("g1", 7);
        tidy(&h.rig.state).await;
        assert!(h.rig.state.stores.guide.meta(&key).is_some());
        h.later(CHANNEL_KEPT + 1);
        tidy(&h.rig.state).await;
        assert!(h.rig.state.stores.guide.meta(&key).is_none() && h.rig.state.pieces.book().channels.is_empty());
        h.ask(&ask).await.unwrap();
        h.rig.state.guides.clear().await.unwrap();
        tidy(&h.rig.state).await;
        assert!(h.rig.state.stores.guide.meta(&key).is_none());
        assert_eq!(h.rig.state.pieces.book().aerials.len(), 1);
        h.later(AERIAL_KEPT);
        tidy(&h.rig.state).await;
        assert!(h.rig.state.pieces.book().aerials.is_empty());
        assert!(h.rig.state.stores.guide.meta(&format!("piece:aerial:{}:listings", h.at)).is_none());
    }

    #[tokio::test]
    async fn the_card_says_whether_pieces_are_kept() {
        let on = |r: &Rig| serde_json::from_str::<Value>(&r.state.card_json().unwrap()).unwrap()["capabilities"][CAPABILITY].clone();
        assert_eq!(on(&rig()), true);
        assert_eq!(on(&rig_with(|c| c.guides_enabled = false)), false);
    }

    #[test]
    fn a_channels_address_is_made_from_its_guides() {
        let of = |a: &str| channel_address(a, 9).map(|u| u.to_string());
        assert_eq!(of("http://p.example:8080/xmltv.php?username=a&password=b&x=1").as_deref(), Some("http://p.example:8080/player_api.php?username=a&password=b&action=get_simple_data_table&stream_id=9"));
        for no in ["http://p.example/guide.xml?username=a&password=b", "http://p.example/xmltv.php", "nonsense"] {
            assert_eq!(of(no), None, "{no}");
        }
    }
}
