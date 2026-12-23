//! `/v1/broadcasters`: the pictures broadcasters and Radio Times print beside their programmes, and what
//! Radio Times recommends, read once for the whole house.
//!
//! Owner, 22 Dec 2026: "heavy lifting of pictures would be companion?", "yes to radio times", "can use
//! radio times in tv times also". Each television used to read Premier Sports' and Sky
//! Sports' pages for itself (a megabyte of HTML on a stick) and only once a card was already on screen.
//!
//! **It reads only while a television asks.** Only the household's own test build does
//! (`PublisherAccess.HOUSEHOLD_TEST`), so that switch rules this too: with no asking for [ASKED_WITHIN_MS]
//! nothing here makes a request. These sites' terms are in `docs/LEGAL_SOURCE_AUDIT_2026-10-09.md`.
//!
//! **It is a light visitor.** One request at a time, [GAP] apart, a day's limit for Radio Times, whose
//! robots.txt asks readers of its `/api` to stay out and which the owner chose to use at home all the
//! same. A site that refuses is left alone for [REFUSED_MS], under this program's own name, and a
//! television is told so and does not go and ask it instead.
//!
//! **TNT Sports is not here.** It refuses this program (HTTP 403, 22 Dec 2026) and answers the televisions,
//! which read its schedule for themselves by the owner's word ("Yes, let them", 23 Dec 2026). It is not to be
//! asked from here again, under this name or any other.
//!
//! **DAZN draws matches, not channels** (owner, 23 Dec 2026: "can you dazn website to gather backdrops also?"). Its
//! schedule answers this program by name, and its robots.txt leaves that page open. A television is given each match's
//! time, sport, title and picture, for cards whose league has none. **HBO Max does the same for the week ahead on TNT
//! Sports**, which it streams (the owner, the same day: "also check on hbo max for backdrops").
//!
//! No AI is shown any of this: titles, times and pictures only.

use crate::broadcaster_pages::{self as pages, Channels, Dial, Meeting, Row};
use crate::guide_store::{describe_err, fetch_allowed, picture_http_client};
use crate::picture_size::Want;
use crate::picture_store;
use crate::state::AppState;
use crate::{ai_store, auth::Session};
use axum::{body::Bytes, extract::State, http::StatusCode, response::Response, Extension};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;
const DAY: i64 = 24 * HOUR;

/// Between two requests, whichever site they are for.
const GAP: Duration = Duration::from_millis(1_200);
/// How often there is a look for something worth having ready.
const LOOK_AHEAD_EVERY: Duration = Duration::from_secs(300);
/// A television that has not asked for this long is not going to.
const ASKED_WITHIN_MS: i64 = 36 * HOUR;
/// A channel is kept up to date for this long after a television last asked about it.
const WANTED_MS: i64 = 7 * DAY;
const REFUSED_MS: i64 = 6 * HOUR;
/// A job that failed is not tried again before this.
const TRY_AGAIN_MS: i64 = 15 * MINUTE;
/// A day of 106 channels is 106; the rest is pictures.
const RADIO_TIMES_A_DAY: u32 = 700;
/// Of those, how many may be spent on having the evening ready.
const AHEAD_A_DAY: u32 = 300;
const PICTURES_AHEAD_A_DAY: u32 = 400;
const KEEP_DAYS: i64 = 9;
const MAX_PAGE_BYTES: usize = 8 * 1024 * 1024;
const MAX_ARTWORK: usize = 800;
const MAX_MEETINGS: usize = 1_000;
/// Highlights go round for a while after a match.
const MEETINGS_KEPT_MS: i64 = 14 * DAY;
const MAX_ASKED_CHANNELS: usize = 150;
const MAX_ASKED_PICTURES: usize = 60;
const COUNTRIES: [&str; 3] = ["GB", "UK", "IE"];
const PREFIX: &str = "broadcasters:v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Site {
    Premier,
    Sky,
    RadioTimes,
    Dazn,
    HboMax,
}

/// What the Companion holds of the broadcasters' own schedules.
pub struct BroadcastersView {
    /// Whether any television has asked since the household was paired.
    pub asked: bool,
    pub sites: Vec<SiteView>,
    pub radio_times: u64,
    pub radio_times_most: u64,
    pub fetched_ahead: u64,
    pub waiting: usize,
}

pub struct SiteView {
    pub name: &'static str,
    pub programmes: usize,
    pub pictures: usize,
    pub read_at: Option<i64>,
    /// Until when the site is not asked again, and why.
    pub left_alone: Option<(i64, String)>,
}

impl Site {
    const ALL: [Site; 5] = [Site::Premier, Site::Sky, Site::RadioTimes, Site::Dazn, Site::HboMax];
    /// These draw matches and list no channel, and are read once a match is asked for.
    const MATCHES: [Site; 2] = [Site::Dazn, Site::HboMax];

    fn name(self) -> &'static str {
        match self {
            Site::Premier => "Premier Sports",
            Site::Sky => "Sky Sports",
            Site::RadioTimes => "Radio Times",
            Site::Dazn => "DAZN",
            Site::HboMax => "HBO Max",
        }
    }

    /// How long what its page says stands. Sky Sports' shows only what is on now.
    fn fresh_ms(self) -> i64 {
        match self {
            Site::Premier => 3 * HOUR,
            Site::Sky => 10 * MINUTE,
            Site::RadioTimes | Site::Dazn | Site::HboMax => 6 * HOUR,
        }
    }
}

/// Where the sites are; a test puts its own server here.
#[derive(Debug, Clone)]
pub struct Addresses {
    pub premier: String,
    pub sky: String,
    pub radio_times: String,
    pub dazn: String,
    pub hbo_max: String,
}

impl Default for Addresses {
    fn default() -> Addresses {
        Addresses {
            premier: "https://www.premiersports.com/gb".into(),
            sky: "https://www.skysports.com/watch/sky-sports-main-event".into(),
            radio_times: "https://www.radiotimes.com".into(),
            dazn: "https://epg.discovery.indazn.com/eu/v5/Epg".into(),
            hbo_max: "https://www.hbomax.com/gb/en/sports".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Job {
    Page(Site),
    Schedule { id: String, name: String, day: i64 },
    Details { id: String },
    /// A picture to have here, at the size the televisions draw it.
    Picture(String),
}

impl Job {
    fn site(&self) -> Option<Site> {
        match self {
            Job::Page(s) => Some(*s),
            Job::Schedule { .. } | Job::Details { .. } => Some(Site::RadioTimes),
            Job::Picture(_) => None,
        }
    }
}

/// One site's day, counted from midnight UTC.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Shelf {
    channels: Channels,
    /// When each channel was last read (Radio Times, which is read a channel at a time).
    #[serde(default)]
    read: BTreeMap<String, i64>,
}

/// What outlives a restart beside the shelves.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Book {
    country: String,
    asked_at: i64,
    /// Channels a television asked about, with when.
    wanted: BTreeMap<String, i64>,
    /// Those among them it wanted pictures for.
    pictured: BTreeMap<String, i64>,
    page_read: BTreeMap<Site, i64>,
    dial: Dial,
    /// Pictures a site draws of a match or a title, whatever the hour.
    artwork: BTreeMap<Site, Vec<(String, String)>>,
    /// Matches [`Site::MATCHES`] have drawn, the latest read first, and when a television last asked for them.
    #[serde(default)]
    meetings: Vec<Meeting>,
    #[serde(default)]
    meetings_wanted: i64,
    card: Option<(u32, u32)>,
    /// The day the counts below are for.
    day: i64,
    radio_times: u32,
    ahead: u32,
    pictures: u32,
}

#[derive(Default)]
struct Inner {
    book: Book,
    opened: bool,
    shelves: BTreeMap<(Site, i64), Shelf>,
    loaded: HashSet<(Site, i64)>,
    unsaved: BTreeSet<(Site, i64)>,
    queue: VecDeque<Job>,
    /// When a job last failed, so that it is not tried over and over.
    failed: HashMap<Job, i64>,
    refused: BTreeMap<Site, (i64, String)>,
    /// How often each size of card has been asked for since the start.
    sizes: HashMap<Want, u32>,
}

pub struct Desk {
    inner: Mutex<Inner>,
    wake: tokio::sync::Notify,
    at: Addresses,
}

impl Desk {
    pub fn new(at: Addresses) -> Desk {
        Desk { inner: Mutex::default(), wake: tokio::sync::Notify::new(), at }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Unpairing empties the store; what is held here goes with it.
    pub fn reset(&self) {
        *self.lock() = Inner::default();
    }

    /// The size a card asked for, so that pictures got ready are got ready at that size.
    pub fn asked_size(&self, want: Want) {
        if !want.cover || want.width < 320 {
            return;
        }
        let mut i = self.lock();
        if i.sizes.len() < 32 || i.sizes.contains_key(&want) {
            *i.sizes.entry(want).or_default() += 1;
        }
        i.book.card = i.sizes.iter().max_by_key(|(w, n)| (**n, w.width)).map(|(w, _)| (w.width, w.height));
    }

    /// What is held from each site and which are being left alone, for the Overview.
    pub fn view(&self, now: i64) -> BroadcastersView {
        let i = self.lock();
        let sites = Site::ALL
            .iter()
            .map(|s| {
                let rows: Vec<&Row> = i.shelves.iter().filter(|((site, _), _)| site == s).flat_map(|(_, shelf)| shelf.channels.values().flatten()).collect();
                if Site::MATCHES.contains(s) {
                    let n = i.book.meetings.iter().filter(|m| m.5 == s.name()).count();
                    return SiteView { name: s.name(), programmes: n, pictures: n, read_at: i.book.page_read.get(s).copied(), left_alone: i.refused.get(s).filter(|(until, _)| *until > now).cloned() };
                }
                SiteView {
                    name: s.name(),
                    programmes: rows.len(),
                    pictures: rows.iter().filter(|r| r.picture.as_deref().is_some_and(|p| !p.is_empty())).count(),
                    read_at: i.book.page_read.get(s).copied(),
                    left_alone: i.refused.get(s).filter(|(until, _)| *until > now).cloned(),
                }
            })
            .collect();
        BroadcastersView {
            asked: i.book.asked_at != 0,
            sites,
            radio_times: i.book.radio_times as u64,
            radio_times_most: RADIO_TIMES_A_DAY as u64,
            fetched_ahead: i.book.pictures as u64,
            waiting: i.queue.len(),
        }
    }

    /// The same for the log.
    pub fn summary(&self, now: i64) -> Vec<String> {
        let v = self.view(now);
        if !v.asked {
            return vec!["no television has asked for broadcasters' pictures".to_string()];
        }
        let mut out: Vec<String> = v
            .sites
            .iter()
            .map(|s| {
                let state = match (&s.left_alone, s.read_at) {
                    (Some((until, why)), _) => format!("left alone for {} more min: {why}", (until - now) / MINUTE + 1),
                    (None, Some(at)) => format!("read {} min ago", (now - at) / MINUTE),
                    (None, None) => "not read yet".to_string(),
                };
                format!("{}: {} programmes, {} with a picture, {state}", s.name, s.programmes, s.pictures)
            })
            .collect();
        out.push(format!("today: {} of {} requests to Radio Times, {} pictures fetched ahead; {} jobs waiting", v.radio_times, v.radio_times_most, v.fetched_ahead, v.waiting));
        out
    }
}

impl Inner {
    fn queue(&mut self, job: Job, now: i64, first: bool) {
        if self.queue.contains(&job) || self.failed.get(&job).is_some_and(|at| now - at < TRY_AGAIN_MS) {
            return;
        }
        if job.site().is_some_and(|s| self.refused.get(&s).is_some_and(|(until, _)| *until > now)) {
            return;
        }
        if first {
            self.queue.push_front(job);
        } else {
            self.queue.push_back(job);
        }
    }

    fn stale(&self, site: Site, now: i64) -> bool {
        now - self.book.page_read.get(&site).copied().unwrap_or(0) > site.fresh_ms()
    }

    /// The sites that list a channel under this very name.
    fn sites_of(&self, name: &str) -> Vec<Site> {
        let mut out: BTreeSet<Site> = self.shelves.iter().filter(|(_, shelf)| shelf.channels.contains_key(name)).map(|((s, _), _)| *s).collect();
        if self.book.dial.channels.contains_key(name) {
            out.insert(Site::RadioTimes);
        }
        out.into_iter().collect()
    }

    /// Puts rows where they belong, a new reading of a slot in place of the old. A picture already found stays.
    fn shelve(&mut self, site: Site, channels: Channels, now: i64) {
        for (channel, rows) in channels {
            for mut row in rows {
                let day = row.start.div_euclid(DAY);
                if day < now.div_euclid(DAY) - KEEP_DAYS {
                    continue;
                }
                self.unsaved.insert((site, day));
                let held = self.shelves.entry((site, day)).or_default().channels.entry(channel.clone()).or_default();
                if let Some(before) = held.iter().find(|r| r.start == row.start && (r.id == row.id && r.title == row.title)) {
                    row.picture = row.picture.or_else(|| before.picture.clone());
                }
                held.retain(|r| r.end <= row.start || r.start >= row.end);
                held.push(row);
                held.sort_by_key(|r| r.start);
            }
        }
    }

    fn rows<'a>(&'a self, site: Site, name: &'a str, from: i64, to: i64) -> impl Iterator<Item = &'a Row> {
        let days = (from.div_euclid(DAY) - 1)..=to.div_euclid(DAY);
        self.shelves
            .range((site, *days.start())..=(site, *days.end()))
            .flat_map(move |(_, shelf)| shelf.channels.get(name).into_iter().flatten())
            .filter(move |r| r.end > from && r.start < to)
    }

    fn new_day(&mut self, now: i64) {
        let today = now.div_euclid(DAY);
        if self.book.day != today {
            (self.book.day, self.book.radio_times, self.book.ahead, self.book.pictures) = (today, 0, 0, 0);
        }
        self.book.wanted.retain(|_, at| now - *at < WANTED_MS);
        self.book.pictured.retain(|_, at| now - *at < WANTED_MS);
        self.failed.retain(|_, at| now - *at < TRY_AGAIN_MS);
        self.shelves.retain(|(_, day), _| *day >= today - KEEP_DAYS);
        self.loaded.retain(|(_, day)| *day >= today - KEEP_DAYS);
    }

    /// Queues what tonight is going to need: the wanted channels' day, the pictures of what Radio Times
    /// recommends and of the evening on channels whose pictures were looked at.
    fn look_ahead(&mut self, now: i64) {
        self.new_day(now);
        if now - self.book.asked_at > ASKED_WITHIN_MS {
            return;
        }
        let wanted: Vec<String> = self.book.wanted.keys().cloned().collect();
        if self.stale(Site::Premier, now) && wanted.iter().any(|n| self.sites_of(n).contains(&Site::Premier)) {
            self.queue(Job::Page(Site::Premier), now, false);
        }
        if self.stale(Site::RadioTimes, now) {
            self.queue(Job::Page(Site::RadioTimes), now, false);
        }
        for site in Site::MATCHES {
            if self.stale(site, now) && now - self.book.meetings_wanted <= ASKED_WITHIN_MS {
                self.queue(Job::Page(site), now, false);
            }
        }
        let today = now.div_euclid(DAY);
        // The evening before is when tomorrow's listings are settled.
        let days = if now.rem_euclid(DAY) >= 16 * HOUR { today..=today + 1 } else { today..=today };
        for day in days {
            for name in &wanted {
                self.queue_schedule(name, day, now, false);
            }
        }
        let until = now + 9 * HOUR;
        let mut details = Vec::new();
        let mut pictures = Vec::new();
        for name in &wanted {
            let looked_at = self.book.pictured.contains_key(name);
            for site in self.sites_of(name) {
                for r in self.rows(site, name, now, until) {
                    match r.picture.as_deref() {
                        None if r.pick || (looked_at && r.start.rem_euclid(DAY) >= 17 * HOUR) => details.push((!r.pick, r.start, r.id.clone())),
                        Some(p) if !p.is_empty() && (r.pick || looked_at) => pictures.push((r.start, p.to_string())),
                        _ => {}
                    }
                }
            }
        }
        // What is recommended first, then what is on soonest.
        details.sort();
        for (_, _, id) in details.into_iter().take(AHEAD_A_DAY.saturating_sub(self.book.ahead) as usize) {
            self.queue(Job::Details { id }, now, false);
        }
        pictures.sort();
        for (_, url) in pictures.into_iter().take(PICTURES_AHEAD_A_DAY.saturating_sub(self.book.pictures) as usize) {
            self.queue(Job::Picture(url), now, false);
        }
    }

    fn queue_schedule(&mut self, name: &str, day: i64, now: i64, first: bool) {
        let Some(id) = self.book.dial.channels.get(name).cloned() else { return };
        let today = now.div_euclid(DAY);
        let read = self.shelves.get(&(Site::RadioTimes, day)).and_then(|s| s.read.get(name)).copied();
        // A day that is over does not change, and Radio Times keeps nine behind and nine ahead.
        let due = match read {
            Some(at) => day >= today && now - at > 12 * HOUR,
            None => (today - 7..=today + 8).contains(&day),
        };
        if due {
            self.queue(Job::Schedule { id, name: name.to_string(), day }, now, first);
        }
    }
}

// ---- keeping -------------------------------------------------------------------------------------

fn shelf_key(site: Site, day: i64) -> String {
    format!("{PREFIX}:{site:?}:{day}")
}

async fn kept<T: for<'a> Deserialize<'a>>(state: &AppState, key: &str) -> Option<T> {
    match ai_store::get(&state.stores.ai, key).await {
        Ok(Some((v, _))) => serde_json::from_value(v).map_err(|e| eprintln!("broadcasters: {key} is not readable ({e}); starting it again")).ok(),
        Ok(None) => None,
        Err(why) => {
            eprintln!("broadcasters: {key}: {why}");
            None
        }
    }
}

async fn open(state: &AppState) {
    if state.broadcasters.lock().opened {
        return;
    }
    let book: Option<Book> = kept(state, &format!("{PREFIX}:book")).await;
    let mut i = state.broadcasters.lock();
    if !i.opened {
        i.opened = true;
        i.book = book.unwrap_or_default();
    }
}

/// Brings back the days `from..=to` that an earlier run filed.
async fn load(state: &AppState, from: i64, to: i64) {
    for day in from..=to {
        for site in Site::ALL {
            if state.broadcasters.lock().loaded.contains(&(site, day)) {
                continue;
            }
            let shelf: Option<Shelf> = kept(state, &shelf_key(site, day)).await;
            let mut i = state.broadcasters.lock();
            if i.loaded.insert((site, day)) {
                if let Some(shelf) = shelf {
                    i.shelves.entry((site, day)).or_insert(shelf);
                }
            }
        }
    }
}

async fn save(state: &AppState, now: i64) {
    let (book, shelves) = {
        let mut i = state.broadcasters.lock();
        let unsaved = std::mem::take(&mut i.unsaved);
        let shelves: Vec<_> = unsaved.into_iter().filter_map(|k| i.shelves.get(&k).map(|s| (k, serde_json::to_value(s)))).collect();
        (serde_json::to_value(&i.book), shelves)
    };
    let mut put = vec![(format!("{PREFIX}:book"), book)];
    put.extend(shelves.into_iter().map(|((site, day), v)| (shelf_key(site, day), v)));
    for (key, value) in put {
        let why = match value {
            Ok(v) => ai_store::put(&state.stores.ai, &key, &v, now).await.err().map(|r| r.reason),
            Err(e) => Some(e.to_string()),
        };
        if let Some(why) = why {
            eprintln!("broadcasters: {key} was not kept: {why}");
        }
    }
}

// ---- asking --------------------------------------------------------------------------------------

/// What a television wants to know. With `matches`, the matches [`Site::MATCHES`] have drawn. With no `channels`, the names each site lists; with them, their
/// programmes in a window, and `pictures` names the programmes it has a card for.
pub async fn route(State(state): State<Arc<AppState>>, Extension(session): Extension<Session>, body: Bytes) -> Response {
    let bad = |why: &str| session.sealed_reason(StatusCode::BAD_REQUEST, why);
    let Ok(v) = serde_json::from_slice::<Value>(&body) else { return bad("request body is not JSON") };
    let country = v["country"].as_str().unwrap_or("").trim().to_uppercase();
    let names = |field: &str, most: usize| -> Vec<String> {
        v[field].as_array().into_iter().flatten().filter_map(Value::as_str).filter(|s| !s.is_empty() && s.len() <= 80).take(most).map(str::to_string).collect()
    };
    if !COUNTRIES.contains(&country.as_str()) {
        return session.sealed_json(StatusCode::OK, &json!({ "names": {}, "why": "no broadcaster's schedule is known for this country" }));
    }
    let now = state.wall_ms();
    open(&state).await;
    let desk = &state.broadcasters;
    let first_ask = {
        let mut i = desk.lock();
        let first = i.book.asked_at == 0;
        (i.book.asked_at, i.book.country) = (now, country);
        first
    };
    let reply = if v["matches"] == true {
        matches(desk, now)
    } else if v.get("channels").is_some() {
        let (Some(from), Some(to)) = (v["fromMs"].as_i64(), v["toMs"].as_i64()) else { return bad("'fromMs' and 'toMs' must be whole numbers") };
        if to <= from || to - from > 3 * DAY {
            return bad("the window must be from one moment to a later one, three days at most");
        }
        load(&state, from.div_euclid(DAY) - 1, to.div_euclid(DAY)).await;
        programmes(desk, &names("channels", MAX_ASKED_CHANNELS), &names("pictures", MAX_ASKED_PICTURES), v["picturesToo"] == true, (from, to), now)
    } else {
        load(&state, now.div_euclid(DAY) - 1, now.div_euclid(DAY)).await;
        listed(desk, now)
    };
    if first_ask {
        save(&state, now).await;
    }
    desk.wake.notify_one();
    session.sealed_json(StatusCode::OK, &reply)
}

fn left_alone(i: &Inner, now: i64) -> Value {
    i.refused.iter().filter(|(_, (until, _))| *until > now).map(|(s, (_, why))| (s.name().to_string(), json!(why))).collect::<serde_json::Map<_, _>>().into()
}

/// Every match with a picture, whatever channel it is shown on.
fn matches(desk: &Desk, now: i64) -> Value {
    let mut i = desk.lock();
    i.book.meetings_wanted = now;
    for site in Site::MATCHES {
        if i.stale(site, now) {
            i.queue(Job::Page(site), now, true);
        }
    }
    let reading = i.queue.iter().any(|j| matches!(j, Job::Page(s) if Site::MATCHES.contains(s)));
    json!({ "matches": i.book.meetings, "reading": reading, "leftAlone": left_alone(&i, now) })
}

fn listed(desk: &Desk, now: i64) -> Value {
    let mut i = desk.lock();
    for site in Site::ALL.into_iter().filter(|s| !Site::MATCHES.contains(s)) {
        // Each once, to know what it lists; after that only for the channels that are wanted.
        if !i.book.page_read.contains_key(&site) || (site == Site::RadioTimes && i.stale(site, now)) {
            i.queue(Job::Page(site), now, true);
        }
    }
    let mut names: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for ((site, _), shelf) in &i.shelves {
        names.entry(site.name()).or_default().extend(shelf.channels.keys().map(String::as_str));
    }
    names.entry(Site::RadioTimes.name()).or_default().extend(i.book.dial.channels.keys().map(String::as_str));
    let reading = i.queue.iter().any(|j| matches!(j, Job::Page(s) if !Site::MATCHES.contains(s)));
    json!({ "names": names, "reading": reading, "leftAlone": left_alone(&i, now) })
}

fn programmes(desk: &Desk, channels: &[String], pictures: &[String], pictures_too: bool, (from, to): (i64, i64), now: i64) -> Value {
    let mut i = desk.lock();
    let mut out = serde_json::Map::new();
    let mut artwork: BTreeSet<Site> = BTreeSet::new();
    let mut waiting = 0;
    for name in channels {
        let sites = i.sites_of(name);
        if sites.is_empty() {
            continue;
        }
        i.book.wanted.insert(name.clone(), now);
        if pictures_too {
            i.book.pictured.insert(name.clone(), now);
        }
        for site in sites {
            if site == Site::RadioTimes {
                for day in from.div_euclid(DAY)..=(to - 1).div_euclid(DAY) {
                    i.queue_schedule(name, day, now, true);
                }
            } else {
                artwork.insert(site);
                if i.stale(site, now) {
                    i.queue(Job::Page(site), now, true);
                }
            }
            let rows: Vec<&Row> = i.rows(site, name, from, to).collect();
            if !rows.is_empty() {
                let of_site = out.entry(site.name()).or_insert_with(|| json!({}));
                of_site[name.as_str()] = json!(rows);
            }
        }
        waiting += i.queue.iter().filter(|j| matches!(j, Job::Schedule { name: n, .. } if n == name)).count();
    }
    // Only a programme that is on the shelves: an address is never made out of what was sent.
    let known: HashSet<String> = i.shelves.values().flat_map(|s| s.channels.values().flatten()).filter(|r| r.picture.is_none() && !r.id.is_empty()).map(|r| r.id.clone()).collect();
    for id in pictures.iter().rev().filter(|id| known.contains(*id)) {
        i.queue(Job::Details { id: id.clone() }, now, true);
    }
    waiting += i.queue.iter().filter(|j| matches!(j, Job::Details { id } if pictures.contains(id)) || matches!(j, Job::Page(s) if artwork.contains(s))).count();
    let artwork: BTreeMap<&str, &Vec<(String, String)>> = artwork.iter().filter_map(|s| i.book.artwork.get(s).map(|a| (s.name(), a))).collect();
    json!({ "programmes": out, "artwork": artwork, "waiting": waiting, "leftAlone": left_alone(&i, now) })
}

// ---- reading -------------------------------------------------------------------------------------

enum Failed {
    /// The site answered, and the answer was no.
    Refused(String),
    Other(String),
}

async fn read(url: &str) -> Result<String, Failed> {
    let host = reqwest::Url::parse(url).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_default();
    let client = picture_http_client().map_err(Failed::Other)?;
    let resp = client.get(url).timeout(Duration::from_secs(30)).send().await.map_err(|e| Failed::Other(describe_err(e)))?;
    let code = resp.status();
    let mut bytes = Vec::new();
    let mut body = resp.bytes_stream();
    while let Some(chunk) = body.next().await {
        bytes.extend_from_slice(&chunk.map_err(|e| Failed::Other(describe_err(e)))?);
        if bytes.len() > MAX_PAGE_BYTES {
            return Err(Failed::Other(format!("{host} sent more than {} MB", MAX_PAGE_BYTES >> 20)));
        }
    }
    let text = String::from_utf8_lossy(&bytes).into_owned();
    if code.is_success() {
        return Ok(text);
    }
    let said: String = text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(120).collect();
    let what = format!("{host} answered HTTP {}: {}", code.as_u16(), if said.is_empty() { "nothing more" } else { &said });
    Err(if matches!(code.as_u16(), 401 | 403 | 429) { Failed::Refused(what) } else { Failed::Other(what) })
}

async fn do_job(state: &Arc<AppState>, job: &Job, now: i64) -> Result<(), Failed> {
    let desk = &state.broadcasters;
    let at = &desk.at;
    match job {
        Job::Page(Site::Premier) => {
            let mut artwork = Vec::new();
            for sport in pages::PREMIER_SPORTS {
                pages::premier_artwork(&read(&format!("{}/sports/{sport}", at.premier)).await?, &mut artwork);
                tokio::time::sleep(gap()).await;
            }
            let today = chrono::DateTime::from_timestamp_millis(now).map(|t| t.date_naive()).unwrap_or_default();
            let days: Vec<_> = (0..4).map(|n| today + chrono::Days::new(n)).collect();
            let guide = pages::premier_guide(&read(&format!("{}/tv-guide", at.premier)).await?, &artwork, &days);
            artwork.retain(|(title, _)| pages::is_match(title));
            filed(desk, Site::Premier, guide, artwork, now)
        }
        Job::Page(Site::Sky) => {
            let found = pages::sky(&read(&at.sky).await?);
            // A title keeps the picture it was once given: the site shows only what is on.
            let artwork = found.values().flatten().filter_map(|r| r.picture.clone().map(|p| (r.title.clone(), p))).collect();
            filed(desk, Site::Sky, found, artwork, now)
        }
        Job::Page(Site::Dazn) => {
            let country = match desk.lock().book.country.as_str() {
                "IE" => "ie",
                _ => "gb",
            };
            let today = chrono::DateTime::from_timestamp_millis(now).map(|t| t.date_naive()).unwrap_or_default();
            let mut found: Vec<Meeting> = Vec::new();
            for ahead in 0..3 {
                if ahead > 0 {
                    tokio::time::sleep(gap()).await;
                }
                let day = today + chrono::Days::new(ahead);
                let body = read(&format!("{}?country={country}&date={day}&languageCode=en&openBrowse=true&timeZoneOffset=0", at.dazn)).await?;
                found.extend(pages::dazn(&body).map_err(|why| Failed::Other(format!("DAZN: {why}")))?);
            }
            met(desk, Site::Dazn, found, now);
            Ok(())
        }
        Job::Page(Site::HboMax) => {
            let found = pages::hbo_max(&read(&at.hbo_max).await?).map_err(|why| Failed::Other(format!("HBO Max: {why}")))?;
            met(desk, Site::HboMax, found, now);
            Ok(())
        }
        Job::Page(Site::RadioTimes) => {
            let page = read(&format!("{}/tv/tv-listings/", at.radio_times)).await?;
            let dial = pages::radio_times_dial(&page).map_err(|why| Failed::Other(format!("Radio Times: {why}")))?;
            println!("broadcasters: Radio Times lists {} channels and recommends {} programmes", dial.channels.len(), dial.picks.len());
            let mut i = desk.lock();
            // Yesterday's recommendations are no longer on the page; the rows remember them.
            for r in i.shelves.iter_mut().filter(|((s, _), _)| *s == Site::RadioTimes).flat_map(|(_, shelf)| shelf.channels.values_mut().flatten()) {
                r.pick |= dial.picks.contains(&r.id);
            }
            i.book.dial = dial;
            i.book.page_read.insert(Site::RadioTimes, now);
            Ok(())
        }
        Job::Schedule { id, name, day } => {
            let time = |ms: i64| chrono::DateTime::from_timestamp_millis(ms).map(|t| t.format("%Y-%m-%dT%H:%M:%S.000Z").to_string()).unwrap_or_default();
            let url = format!("{}/api/broadcast/broadcast/channels/{id}/schedule?from={}&to={}", at.radio_times, time(day * DAY), time((day + 1) * DAY));
            let body = read(&url).await?;
            let mut i = desk.lock();
            let rows = pages::radio_times_schedule(&body, &i.book.dial.picks).map_err(|why| Failed::Other(format!("Radio Times, {name}: {why}")))?;
            i.shelve(Site::RadioTimes, Channels::from([(name.clone(), rows)]), now);
            // Read, though it may hold nothing: some channels are off the air.
            i.shelves.entry((Site::RadioTimes, *day)).or_default().read.insert(name.clone(), now);
            i.unsaved.insert((Site::RadioTimes, *day));
            Ok(())
        }
        Job::Details { id } => {
            let picture = pages::radio_times_picture(&read(&format!("{}/api/broadcast/broadcast/details/{id}", at.radio_times)).await?).map_err(Failed::Other)?;
            let mut i = desk.lock();
            let mut on = Vec::new();
            for (key, shelf) in i.shelves.iter_mut().filter(|((s, _), _)| *s == Site::RadioTimes) {
                for r in shelf.channels.values_mut().flatten().filter(|r| r.id == *id) {
                    r.picture = Some(picture.clone());
                    on.push(*key);
                }
            }
            i.unsaved.extend(on);
            Ok(())
        }
        Job::Picture(url) => {
            let Some(store) = state.stores.picture.as_ref().filter(|_| state.card().capabilities.picture_store) else { return Ok(()) };
            let want = desk.lock().book.card.map(|(width, height)| Want { width, height, cover: true });
            if picture_store::ready(store, url, want) {
                return Ok(());
            }
            desk.lock().book.pictures += 1;
            picture_store::hold(state, store, url, want).await.map(|_| ()).map_err(Failed::Other)
        }
    }
}

/// Puts a reading of matches in front of the earlier ones.
fn met(desk: &Desk, site: Site, mut found: Vec<Meeting>, now: i64) {
    println!("broadcasters: {}: {} matches with a picture", site.name(), found.len());
    let mut i = desk.lock();
    found.append(&mut i.book.meetings);
    let mut seen = HashSet::new();
    found.retain(|m| now - m.0 < MEETINGS_KEPT_MS && seen.insert((m.5.clone(), m.0, m.1.clone(), m.3.clone())));
    found.truncate(MAX_MEETINGS);
    i.book.meetings = found;
    i.book.page_read.insert(site, now);
}

fn filed(desk: &Desk, site: Site, found: Channels, artwork: Vec<(String, String)>, now: i64) -> Result<(), Failed> {
    if found.is_empty() && artwork.is_empty() {
        return Err(Failed::Other(format!("{}' page held no programme this could read", site.name())));
    }
    println!("broadcasters: {}: {} programmes with a picture on {} channels, {} drawn whatever the hour", site.name(), found.values().map(Vec::len).sum::<usize>(), found.len(), artwork.len());
    let mut i = desk.lock();
    i.shelve(site, found, now);
    if !artwork.is_empty() {
        let mut all = artwork;
        let before = i.book.artwork.remove(&site).unwrap_or_default();
        let have: HashSet<String> = all.iter().map(|(t, _)| t.clone()).collect();
        all.extend(before.into_iter().filter(|(t, _)| !have.contains(t)));
        all.truncate(MAX_ARTWORK);
        i.book.artwork.insert(site, all);
    }
    i.book.page_read.insert(site, now);
    Ok(())
}

fn gap() -> Duration {
    if cfg!(test) { Duration::ZERO } else { GAP }
}

/// Does the next job. False when there was none, or none may be done now.
async fn step(state: &Arc<AppState>) -> bool {
    if fetch_allowed(state, |c| c.broadcasters, "broadcasters").is_err() {
        return false;
    }
    let now = state.wall_ms();
    let job = {
        let mut i = state.broadcasters.lock();
        i.new_day(now);
        loop {
            let Some(job) = i.queue.pop_front() else { return false };
            let site = job.site();
            if site.is_some_and(|s| i.refused.get(&s).is_some_and(|(until, _)| *until > now)) {
                continue;
            }
            if site == Some(Site::RadioTimes) {
                if i.book.radio_times >= RADIO_TIMES_A_DAY {
                    println!("broadcasters: Radio Times is left alone until midnight: {RADIO_TIMES_A_DAY} requests today");
                    i.refused.insert(Site::RadioTimes, ((now.div_euclid(DAY) + 1) * DAY, "the day's requests are spent".to_string()));
                    continue;
                }
                i.book.radio_times += 1;
            }
            break job;
        }
    };
    if let Err(failed) = do_job(state, &job, now).await {
        let mut i = state.broadcasters.lock();
        let why = match failed {
            Failed::Refused(why) => {
                if let Some(site) = job.site() {
                    i.refused.insert(site, (now + REFUSED_MS, why.clone()));
                }
                format!("{why}; left alone for {} h", REFUSED_MS / HOUR)
            }
            Failed::Other(why) => why,
        };
        eprintln!("broadcasters: {why}");
        i.failed.insert(job, now);
    }
    true
}

/// Works through what was asked for, and between askings gets the evening ready.
pub async fn run(state: Arc<AppState>) {
    open(&state).await;
    let today = state.wall_ms().div_euclid(DAY);
    load(&state, today - 1, today + 1).await;
    let mut since_saved = 0;
    loop {
        if step(&state).await {
            since_saved += 1;
            if since_saved >= 20 {
                save(&state, state.wall_ms()).await;
                since_saved = 0;
            }
            tokio::time::sleep(gap()).await;
            continue;
        }
        if since_saved > 0 {
            save(&state, state.wall_ms()).await;
            since_saved = 0;
            state.broadcasters.summary(state.wall_ms()).iter().for_each(|l| println!("broadcasters: {l}"));
        }
        tokio::select! {
            _ = state.broadcasters.wake.notified() => {}
            _ = tokio::time::sleep(LOOK_AHEAD_EVERY) => {}
        }
        let today = state.wall_ms().div_euclid(DAY);
        load(&state, today - 1, today + 1).await;
        let mut i = state.broadcasters.lock();
        let before = i.queue.len();
        i.look_ahead(state.wall_ms());
        i.book.ahead += i.queue.iter().skip(before).filter(|j| matches!(j, Job::Details { .. })).count() as u32;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broadcaster_pages::tests as saved;
    use crate::guide_store::testkit::{rig_with, Rig};
    use axum::{http::header, response::IntoResponse, routing::get, Router};
    use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};

    #[derive(Default)]
    struct Seen {
        paths: Mutex<Vec<String>>,
        refuse: AtomicBool,
    }

    impl Seen {
        fn count(&self, part: &str) -> usize {
            self.paths.lock().unwrap().iter().filter(|p| p.contains(part)).count()
        }
    }

    /// All the sites on one small server.
    async fn sites() -> (Addresses, Arc<Seen>) {
        let seen = Arc::new(Seen::default());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let base = format!("http://{}", listener.local_addr().expect("addr"));
        let (s, b) = (seen.clone(), base.clone());
        let app = Router::new().fallback(
            get(move |uri: axum::http::Uri| {
                let path = uri.path().trim_start_matches('/').to_string();
                let (seen, base) = (s.clone(), b.clone());
                async move {
                    seen.paths.lock().unwrap().push(path.clone());
                    if seen.refuse.load(Ordering::SeqCst) {
                        return (StatusCode::FORBIDDEN, "Access Denied").into_response();
                    }
                    match path.as_str() {
                        "sky" => saved::SKY.into_response(),
                        "dazn" => saved::DAZN.into_response(),
                        "hbo" => saved::HBO_MAX.into_response(),
                        "premier/tv-guide" => saved::PREMIER_GUIDE.into_response(),
                        "premier/sports/rugby-union" => saved::PREMIER_MATCHES.into_response(),
                        "rt/tv/tv-listings/" => saved::DIAL.into_response(),
                        "rt/api/broadcast/broadcast/channels/htpp/schedule" => saved::BBC_ONE.into_response(),
                        "rt/api/broadcast/broadcast/details/b-ia3qr7" => json!({ "image": { "url": format!("{base}/mole.png") }, "description": "words" }).to_string().into_response(),
                        "mole.png" => ([(header::CONTENT_TYPE, "image/png")], vec![0x89u8, b'P', b'N', b'G', 1, 2, 3]).into_response(),
                        p if p.starts_with("premier/") => "".into_response(),
                        p if p.contains("/details/") => json!({ "image": null }).to_string().into_response(),
                        _ => "[]".into_response(),
                    }
                }
            }),
        );
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let at = Addresses { premier: format!("{base}/premier"), sky: format!("{base}/sky"), radio_times: format!("{base}/rt"), dazn: format!("{base}/dazn"), hbo_max: format!("{base}/hbo") };
        (at, seen)
    }

    const EVENING: &str = "2026-12-22T18:55:00Z";

    fn at(text: &str) -> i64 {
        chrono::DateTime::parse_from_rfc3339(text).unwrap().timestamp_millis()
    }

    async fn house() -> (Rig, Arc<Seen>, Arc<AtomicI64>) {
        let (addresses, seen) = sites().await;
        let clock = Arc::new(AtomicI64::new(at(EVENING)));
        let mut rig = rig_with(|c| c.picture_store_enabled = true);
        let state = Arc::get_mut(&mut rig.state).expect("nobody else has it yet");
        state.broadcasters = Desk::new(addresses);
        let c = clock.clone();
        state.set_wall(Arc::new(move || c.load(Ordering::SeqCst)));
        (rig, seen, clock)
    }

    async fn all_done(r: &Rig) {
        while step(&r.state).await {}
    }

    async fn ask(r: &Rig, body: Value) -> Value {
        let (s, v) = r.authed("/v1/broadcasters", &body).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        v
    }

    fn evening(channels: &[&str], pictures: &[&str]) -> Value {
        json!({ "country": "GB", "channels": channels, "fromMs": at("2026-12-22T17:00:00Z"), "toMs": at("2026-12-22T23:00:00Z"), "pictures": pictures, "picturesToo": true })
    }

    #[tokio::test]
    async fn nothing_is_read_until_a_television_asks_and_other_countries_have_nothing_to_ask_for() {
        let (r, seen, clock) = house().await;
        r.state.broadcasters.lock().look_ahead(at(EVENING));
        all_done(&r).await;
        assert_eq!(ask(&r, json!({ "country": "DE" })).await["names"], json!({}));
        all_done(&r).await;
        assert!(seen.paths.lock().unwrap().is_empty());

        ask(&r, json!({ "country": "GB" })).await;
        all_done(&r).await;
        let read = seen.paths.lock().unwrap().len();
        assert!(read > 0);
        clock.fetch_add(2 * DAY, Ordering::SeqCst);
        r.state.broadcasters.lock().look_ahead(at(EVENING) + 2 * DAY);
        all_done(&r).await;
        assert_eq!(seen.paths.lock().unwrap().len(), read, "no television has asked for two days, so nobody is asked");
    }

    #[tokio::test]
    async fn the_whole_house_is_served_by_one_reading_of_each_site() {
        let (r, seen, _) = house().await;
        let first = ask(&r, json!({ "country": "GB" })).await;
        assert_eq!(first["reading"], true, "nothing yet, and it says so");
        all_done(&r).await;
        let names = ask(&r, json!({ "country": "GB" })).await;
        assert_eq!(names["reading"], false);
        assert!(names["names"]["TNT Sports"].is_null(), "TNT Sports is the televisions' to read");
        assert_eq!(names["names"]["Radio Times"], json!(["BBC One London", "Sky Sports Main Event"]));

        for _television in 0..3 {
            ask(&r, evening(&["BBC One London", "Nowhere"], &[])).await;
            all_done(&r).await;
        }
        let v = ask(&r, evening(&["BBC One London"], &[])).await;
        assert_eq!(v["waiting"], 0);
        let bbc = &v["programmes"]["Radio Times"]["BBC One London"];
        assert_eq!(bbc[1], json!([at("2026-12-22T20:00:00Z"), at("2026-12-22T20:30:00Z"), "The Secret Diary of Adrian Mole Aged 13 3/4", null, "b-ia3qr7", true]));
        assert!(!v.to_string().contains("words"), "Radio Times' words are never kept or passed on");
        assert_eq!((seen.count("premier/tv-guide"), seen.count("tv-listings"), seen.count("htpp/schedule")), (1, 1, 1));
    }

    #[tokio::test]
    async fn a_match_is_given_the_picture_a_site_drew_of_it_and_only_once_a_card_asks() {
        let (r, seen, clock) = house().await;
        ask(&r, json!({ "country": "GB" })).await;
        all_done(&r).await;
        assert_eq!(seen.count("dazn") + seen.count("hbo"), 0);
        let first = ask(&r, json!({ "country": "GB", "matches": true })).await;
        assert_eq!((first["reading"].clone(), first["matches"].as_array().unwrap().len()), (json!(true), 0), "nothing yet, and it says so");
        all_done(&r).await;
        let v = ask(&r, json!({ "country": "GB", "matches": true })).await;
        assert_eq!(v["reading"], false);
        assert!(v["matches"].as_array().unwrap().iter().any(|m| m[1] == "Ice Hockey" && m[3] == "Blues @ Lightning"));
        assert!(v["matches"].as_array().unwrap().iter().any(|m| m[3] == "Aston Villa v Leeds United" && m[5] == "HBO Max"));
        assert_eq!((seen.count("dazn"), seen.count("hbo")), (3, 1), "three days of one, a week of the other, once for the house");
        let drawn: usize = r.state.broadcasters.view(at(EVENING)).sites.iter().filter(|s| ["DAZN", "HBO Max"].contains(&s.name)).map(|s| s.pictures).sum();
        assert_eq!(drawn, v["matches"].as_array().unwrap().len(), "and the Overview says how many");
        // It comes back after a restart, and is read again only while a television wants it.
        save(&r.state, at(EVENING) + MINUTE).await;
        r.state.broadcasters.reset();
        assert!(!ask(&r, json!({ "country": "GB", "matches": true })).await["matches"].as_array().unwrap().is_empty());
        clock.fetch_add(2 * DAY, Ordering::SeqCst);
        r.state.broadcasters.lock().look_ahead(at(EVENING) + 2 * DAY);
        all_done(&r).await;
        assert_eq!((seen.count("dazn"), seen.count("hbo")), (3, 1));
    }

    #[tokio::test]
    async fn a_card_gets_its_programmes_picture_and_only_a_known_programme_is_asked_for() {
        let (r, seen, _) = house().await;
        ask(&r, json!({ "country": "GB" })).await;
        all_done(&r).await;
        ask(&r, evening(&["BBC One London"], &[])).await;
        all_done(&r).await;
        let v = ask(&r, evening(&["BBC One London"], &["b-ia3qr7", "../../secret", "b-nobody"])).await;
        assert_eq!(v["waiting"], 1);
        all_done(&r).await;
        assert_eq!(seen.count("/details/"), 1);
        let v = ask(&r, evening(&["BBC One London"], &["b-ia3qr7"])).await;
        assert!(v["programmes"]["Radio Times"]["BBC One London"][1][3].as_str().unwrap().ends_with("/mole.png"));
        assert_eq!(v["waiting"], 0, "had, so not asked for again");
    }

    #[tokio::test]
    async fn the_evening_is_ready_before_anybody_looks() {
        let (r, seen, _) = house().await;
        ask(&r, json!({ "country": "GB" })).await;
        all_done(&r).await;
        // The page read the listings; no card has asked for a picture yet.
        ask(&r, json!({ "country": "GB", "channels": ["BBC One London"], "fromMs": at(EVENING), "toMs": at("2026-12-22T23:00:00Z") })).await;
        for _ in 0..3 {
            all_done(&r).await;
            r.state.broadcasters.lock().look_ahead(at(EVENING));
        }
        all_done(&r).await;
        assert_eq!(seen.count("details/b-ia3qr7"), 1, "what Radio Times recommends");
        assert_eq!(seen.count("details/b-elxjbr"), 0, "not a programme nobody has shown a picture for");
        assert_eq!(seen.count("mole.png"), 1, "and the picture itself is here");
        ask(&r, evening(&["BBC One London"], &[])).await;
        r.state.broadcasters.lock().look_ahead(at(EVENING));
        all_done(&r).await;
        assert_eq!(seen.count("details/b-elxjbr"), 1, "once the channel's pictures are looked at, its evening too");
    }

    #[tokio::test]
    async fn a_site_that_refuses_is_left_alone_for_hours_and_the_television_is_told() {
        let (r, seen, clock) = house().await;
        seen.refuse.store(true, Ordering::SeqCst);
        ask(&r, json!({ "country": "GB" })).await;
        all_done(&r).await;
        let after = seen.paths.lock().unwrap().len();
        let v = ask(&r, json!({ "country": "GB" })).await;
        assert!(v["leftAlone"]["Radio Times"].as_str().unwrap().contains("HTTP 403: Access Denied"), "{v}");
        all_done(&r).await;
        assert_eq!(seen.paths.lock().unwrap().len(), after, "not asked again");
        clock.fetch_add(REFUSED_MS + MINUTE, Ordering::SeqCst);
        seen.refuse.store(false, Ordering::SeqCst);
        ask(&r, json!({ "country": "GB" })).await;
        all_done(&r).await;
        assert!(ask(&r, json!({ "country": "GB" })).await["leftAlone"].as_object().unwrap().is_empty());
    }

    #[tokio::test]
    async fn radio_times_has_a_days_limit() {
        let (r, seen, _) = house().await;
        ask(&r, json!({ "country": "GB" })).await;
        all_done(&r).await;
        r.state.broadcasters.lock().book.radio_times = RADIO_TIMES_A_DAY;
        let v = ask(&r, evening(&["BBC One London"], &[])).await;
        assert_eq!(v["waiting"], 1);
        all_done(&r).await;
        assert_eq!(seen.count("schedule"), 0);
        assert!(ask(&r, evening(&["BBC One London"], &[])).await["leftAlone"]["Radio Times"].as_str().unwrap().contains("spent"));
    }

    #[tokio::test]
    async fn what_was_read_outlives_a_restart_and_goes_with_an_unpairing() {
        let (r, seen, _) = house().await;
        ask(&r, json!({ "country": "GB" })).await;
        all_done(&r).await;
        ask(&r, evening(&["BBC One London"], &[])).await;
        all_done(&r).await;
        save(&r.state, at(EVENING)).await;
        let asked = seen.paths.lock().unwrap().len();
        r.state.broadcasters.reset();
        let v = ask(&r, evening(&["BBC One London"], &[])).await;
        assert_eq!(v["programmes"]["Radio Times"]["BBC One London"].as_array().unwrap().len(), 2, "read back from the store");
        all_done(&r).await;
        assert_eq!(seen.paths.lock().unwrap().len(), asked);
        crate::state::unpair(&r.state).await.unwrap();
        assert_eq!(r.state.broadcasters.summary(at(EVENING)).len(), 1, "nothing is left of the household");
    }

    #[test]
    fn a_later_reading_replaces_a_slot_and_keeps_the_picture_already_found() {
        let mut i = Inner::default();
        let now = at(EVENING);
        let row = |start: &str, end: &str, title: &str, picture: Option<&str>| Row { start: at(start), end: at(end), title: title.into(), picture: picture.map(str::to_string), id: title.into(), pick: false };
        let one = |rows: Vec<Row>| Channels::from([("BBC One".to_string(), rows)]);
        i.shelve(Site::RadioTimes, one(vec![row("2026-12-22T19:00:00Z", "2026-12-22T20:00:00Z", "A", Some("a.jpg")), row("2026-12-22T20:00:00Z", "2026-12-22T21:00:00Z", "B", None)]), now);
        i.shelve(Site::RadioTimes, one(vec![row("2026-12-22T19:00:00Z", "2026-12-22T20:00:00Z", "A", None), row("2026-12-22T20:00:00Z", "2026-12-22T21:30:00Z", "Football", None)]), now);
        let rows: Vec<_> = i.rows(Site::RadioTimes, "BBC One", now, now + DAY).map(|r| (r.title.as_str(), r.picture.as_deref())).collect();
        assert_eq!(rows, [("A", Some("a.jpg")), ("Football", None)]);
    }
}
