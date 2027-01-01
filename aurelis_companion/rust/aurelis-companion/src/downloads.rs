//! "Download" on a finished programme: the whole of it, fetched from the provider's own archive into
//! Recordings with nothing playing (0.2.58).
//!
//! The television names the programme and the addresses its player would open, provider by provider;
//! this fetches one programme at a time, as fast as the provider sends. Three rules:
//!
//! * **It never keeps a connection somebody wants.** Most subscriptions allow one or two streams. A
//!   download borrows a spare one from the household's pool, and hands it back the moment a television
//!   asks for it or a recording is due, then carries on later from where it was.
//! * **It never makes room for itself.** The recorder deletes the oldest recordings when the disk runs
//!   low; a download that would bring that about is refused instead, and says why.
//! * **It is only "Finished" when the programme is all there.** An archive's reply can stop early and
//!   look like an ending, so the length is read off the stream's own clock.

use crate::dvr::{RecordingEntry, RecordingStatus};
use crate::live_feed::{same_account, stream_of};
use crate::state::AppState;
use axum::extract::State;
use axum::http::{header, StatusCode};
use axum::response::Response;
use axum::Extension;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::time::Instant;

/// How often the queue is looked at.
const TICK: Duration = Duration::from_secs(5);
/// How often a running download asks whether its connection is wanted elsewhere.
const CHECK: Duration = Duration::from_millis(250);
/// How often what has come so far is written down.
const PROGRESS: Duration = Duration::from_secs(5);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);
/// While a television is playing, a download takes this much of the line and no more: 5 MB a second.
const GENTLE_BYTES_PER_CHECK: u64 = 5 * 1024 * 1024 / 4;
/// Waits before the same address is tried again after a drop. All shorter than a lease lasts.
const DROP_WAITS_MS: &[u64] = if cfg!(test) { &[10, 10, 10] } else { &[3_000, 10_000, 20_000] };
/// Waits before a programme nobody would send is asked for again.
const RETRY_WAITS_MS: &[i64] = &[2 * 60_000, 10 * 60_000, 30 * 60_000, 60 * 60_000];
/// A provider whose server is down still has the programme, and holds it for days, so it is asked every
/// hour for a day. Giving up after the waits above lost a download to one night's outage (23 Dec 2026).
const UNREACHABLE: &str = "the provider's server is not answering";
const KEEP_ASKING_MS: i64 = 24 * 3_600_000;
/// A programme this close to its full length is whole: guides round, and archives start on a key frame.
const SHORT_BY_MS: i64 = 90_000;
/// How long after a programme ends "not there" may only mean "not there yet".
const ARCHIVE_SETTLES_MS: i64 = 2 * 3_600_000;
const TS_PACKET: usize = 188;

/// One provider that has the programme, and the addresses to ask it at, best first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Source {
    pub provider_id: String,
    #[serde(default = "one")]
    pub max_connections: u32,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    pub urls: Vec<String>,
}

impl Source {
    /// An address of the account it uses, by which its connections are counted.
    fn address(&self) -> &str {
        self.urls.first().map_or("", String::as_str)
    }
}

fn one() -> u32 {
    1
}

/// What makes a recording entry a download. Kept with it, so a restart carries on.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Download {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<Source>,
    /// How much of the programme has come, by the stream's own clock.
    #[serde(default)]
    pub got_ms: i64,
    /// Why it is waiting, in words for the viewer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default)]
    pub retry_at_ms: i64,
    #[serde(default)]
    pub attempts: u32,
    /// The source and address being read, or to be read next.
    #[serde(default)]
    pub source: usize,
    #[serde(default)]
    pub url: usize,
    /// What came of taking the adverts out. None: not looked at yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adverts: Option<Adverts>,
}

/// What was taken out of a finished download, or why nothing was.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Adverts {
    /// Breaks taken from inside the programme.
    pub breaks: u32,
    /// How much went in all, and how much of that was before the programme and after it.
    pub removed_ms: i64,
    pub before_ms: i64,
    pub after_ms: i64,
    /// How long the file runs for now.
    pub length_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// When to look again, for a reason that may pass; nought when this is the last word.
    pub again_at_ms: i64,
    /// What could be told from the sound when it was looked through ([`crate::adverts::RULES`]).
    pub rules: u32,
}

impl Adverts {
    /// Whether it is to be looked through once more: what stood in the way may have passed, or more can be told now.
    fn is_due(&self, now: i64) -> bool {
        due(self.again_at_ms, self.rules, now)
    }
}

fn due(again_at_ms: i64, rules: u32, now: i64) -> bool {
    if again_at_ms > 0 { again_at_ms <= now } else { rules < crate::adverts::RULES }
}

/// Where the advert breaks are in a recording. A download can be fetched again if a cut were wrong and a
/// recording cannot, so nothing is taken out of one: the television offers to pass over them.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Marks {
    /// "start-end,…" in milliseconds from its start, as a television writes down its own.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// When to look again, for a reason that may pass; nought when this is the last word.
    #[serde(skip_serializing_if = "is_nought")]
    pub again_at_ms: i64,
    /// As [`Adverts::rules`].
    pub rules: u32,
}

fn is_nought(n: &i64) -> bool {
    *n == 0
}

impl Marks {
    pub fn count(&self) -> usize {
        self.at.split(',').filter(|b| !b.is_empty()).count()
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadRequest {
    pub channel_id: String,
    pub channel_name: String,
    pub title: String,
    #[serde(default)]
    pub description: Option<String>,
    pub start_ms: i64,
    pub end_ms: i64,
    pub device_name: String,
    pub sources: Vec<Source>,
}

pub async fn route(
    State(state): State<Arc<AppState>>,
    Extension(session): Extension<crate::auth::Session>,
    body: axum::body::Bytes,
) -> Response {
    let mut req: DownloadRequest = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => return session.sealed_reason(StatusCode::BAD_REQUEST, &format!("invalid request JSON: {e}")),
    };
    req.sources.retain(|s| s.urls.iter().any(|u| u.starts_with("http://") || u.starts_with("https://")));
    match state.dvr.queue_download(req) {
        Ok(mut entry) => {
            if let Some(d) = &mut entry.download {
                d.sources.clear();
            }
            session.sealed_json(StatusCode::CREATED, &serde_json::to_value(&entry).unwrap_or_default())
        }
        Err((status, reason)) => session.sealed_reason(status, &reason),
    }
}

/// How one address answered.
#[derive(Debug, PartialEq)]
enum Ended {
    Whole(Option<String>),
    Short(String),
    /// Somebody needed the connection: who.
    GaveWay(String),
    Cancelled,
    /// This address does not have the programme.
    NotHere(String),
    /// It stopped, or was refused in a way that may pass.
    Dropped(String),
    NoRoom(String),
}

/// Picks up after a restart.
fn pick_up(state: &Arc<AppState>) {
    // Nothing is being fetched yet, so whatever says it is was cut off by a restart.
    for e in state.dvr.list().into_iter().filter(|e| e.download.is_some() && e.status == RecordingStatus::Recording) {
        if e.download.as_ref().is_some_and(|d| d.note.as_deref() == Some(TAKING_OUT)) {
            eprintln!("download {}: the Companion restarted; its adverts are looked at again shortly", e.id);
            state.dvr.finish_download(&e.id, RecordingStatus::Finished, None);
            continue;
        }
        eprintln!("download {}: the Companion restarted; carrying on", e.id);
        state.dvr.update_status(&e.id, RecordingStatus::Scheduled, None, None);
    }
    state.dvr.clear_unfinished_cuts();
}

/// Runs for as long as the Companion does, one programme at a time.
pub async fn run(state: Arc<AppState>) {
    pick_up(&state);
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        if !state.is_paused() && !step(&state).await && !mark_one(&state).await {
            tidy_one(&state).await;
        }
    }
}

/// Fetches the first programme in the queue that a connection can be had for. False: there was none.
async fn step(state: &Arc<AppState>) -> bool {
    let now = state.wall_ms();
    let mut waiting: Vec<RecordingEntry> = state.dvr.list().into_iter()
        .filter(|e| e.status == RecordingStatus::Scheduled && e.download.as_ref().is_some_and(|d| d.retry_at_ms <= now))
        .collect();
    waiting.sort_by_key(|e| e.created_at_ms);
    for entry in waiting {
        match borrow(state, &entry).await {
            Ok((source, lease)) => {
                fetch(state, entry, source, lease).await;
                return true;
            }
            Err(why) => state.dvr.note_download(&entry.id, |d| d.note = Some(why.clone())),
        }
    }
    false
}

/// What a download says of itself while its adverts are being taken out.
pub const TAKING_OUT: &str = "taking the adverts out";
/// How long to leave a file whose adverts could not be taken out for a reason that may pass.
const LOOK_AGAIN_MS: i64 = 6 * 3_600_000;

/// Finds the advert breaks in the newest recording not yet looked through. It is only read, and gently, so
/// this does not wait for another recording to finish: somebody may be about to watch this one.
/// False: there was none.
async fn mark_one(state: &Arc<AppState>) -> bool {
    let now = state.wall_ms();
    let next = state.dvr.list().into_iter().filter(|e| {
        matches!(e.status, RecordingStatus::Finished | RecordingStatus::Partial) && e.download.is_none()
            && e.advert_breaks.as_ref().is_none_or(|m| due(m.again_at_ms, m.rules, now))
            && !state.dvr.in_use(&e.id)
    }).max_by_key(|e| e.scheduled_start_ms);
    let Some(entry) = next else { return false };
    let id = entry.id;
    let began = Instant::now();
    let came = match std::fs::File::open(state.dvr.file_path(&id)) {
        // A drive that is not plugged in may be tomorrow.
        Err(e) => Err((format!("its file could not be opened: {e}"), true)),
        Ok(file) => {
            let (dvr, watch) = (state.dvr.clone(), id.clone());
            let job = tokio::task::spawn_blocking(move || crate::adverts::mark(file, || {
                std::thread::sleep(Duration::from_millis(40));
                if dvr.get(&watch).is_some() { Ok(()) } else { Err("it was deleted".into()) }
            }));
            match job.await {
                Ok(found) => found.map_err(|why| (why, false)),
                Err(e) => Err((format!("looking for them failed: {e}"), false)),
            }
        }
    };
    let secs = began.elapsed().as_secs_f64();
    let marks = match came {
        Ok(found) => {
            eprintln!("recording {id}: {} advert breaks marked in {secs:.0} s", found.len());
            Marks { at: found.iter().map(|(from, to)| format!("{from}-{to}")).collect::<Vec<_>>().join(","), rules: crate::adverts::RULES, ..Default::default() }
        }
        Err((why, may_pass)) => {
            eprintln!("recording {id}: adverts not marked after {secs:.0} s: {why}");
            Marks { why: Some(why), again_at_ms: if may_pass { state.wall_ms() + LOOK_AGAIN_MS } else { 0 }, rules: crate::adverts::RULES, ..Default::default() }
        }
    };
    state.dvr.note_breaks(&id, marks);
    true
}

/// A download that finished before this could be done, or could not be done then: once each, when
/// nobody has it open and nothing is being recorded that would want the disk.
async fn tidy_one(state: &Arc<AppState>) {
    let now = state.wall_ms();
    let all = state.dvr.list();
    if all.iter().any(|e| e.status == RecordingStatus::Recording) {
        return;
    }
    let next = all.into_iter().find(|e| {
        matches!(e.status, RecordingStatus::Finished | RecordingStatus::Partial)
            && e.download.as_ref().is_some_and(|d| d.adverts.as_ref().is_none_or(|a| a.is_due(now)))
            && !state.dvr.in_use(&e.id)
    });
    if let Some(entry) = next {
        take_adverts_out(state, &entry.id).await;
    }
}

/// Takes the adverts out of what `id` has on disk and writes down what came of it. The file is only
/// changed for one that has been written whole, read back and found to be the right length.
async fn take_adverts_out(state: &Arc<AppState>, id: &str) {
    let Some(entry) = state.dvr.get(id) else { return };
    // One whose breaks were taken out before is looked through for what was left of them.
    let was = entry.download.as_ref().and_then(|d| d.adverts.clone()).filter(|a| a.removed_ms > 0);
    let listed = match &was {
        Some(w) if w.after_ms > 0 => 0,
        _ => entry.scheduled_end_ms - entry.scheduled_start_ms - was.as_ref().map_or(0, |w| w.removed_ms),
    };
    let cut = was.is_some();
    let path = state.dvr.file_path(id);
    let new = path.with_extension(crate::dvr::CUT);
    let began = Instant::now();
    let came = match state.dvr.room_to_cut(id) {
        Err(why) => Err((why, true)),
        Ok(()) => {
            let (dvr, watch, from, to) = (state.dvr.clone(), id.to_string(), path.clone(), new.clone());
            let job = tokio::task::spawn_blocking(move || crate::adverts::tidy(&from, &to, listed, cut, || {
                // A television may be reading from the same disk.
                std::thread::sleep(Duration::from_millis(10));
                match dvr.get(&watch).map(|e| e.status) {
                    None | Some(RecordingStatus::Cancelled) => Err("it was stopped".into()),
                    _ => Ok(()),
                }
            }));
            match job.await {
                Ok(Ok(done)) => Ok(done),
                Ok(Err(why)) => Err((why, false)),
                Err(e) => Err((format!("looking for them failed: {e}"), false)),
            }
        }
    };
    let came = came.and_then(|done| if state.dvr.in_use(id) {
        Err(("somebody is watching it".into(), true))
    } else {
        std::fs::rename(&new, &path).map(|_| done).map_err(|e| (format!("the new file could not be put in place: {e}"), true))
    });
    let secs = began.elapsed().as_secs_f64();
    let adverts = match came {
        Ok(done) => {
            eprintln!(
                "download {id}: adverts taken out in {secs:.0} s: {} breaks, {} s before the programme, {} s after it, {} min in all; it runs {} min now",
                done.breaks, done.before / 1000, done.after / 1000, done.removed / 60_000, done.length / 60_000,
            );
            state.dvr.download_progress(id, done.bytes, done.length);
            let was = was.unwrap_or_default();
            Adverts {
                breaks: done.breaks.max(was.breaks),
                removed_ms: done.removed + was.removed_ms,
                before_ms: done.before + was.before_ms,
                after_ms: done.after + was.after_ms,
                length_ms: done.length,
                rules: crate::adverts::RULES,
                ..Default::default()
            }
        }
        Err((why, may_pass)) => {
            let _ = std::fs::remove_file(&new);
            eprintln!("download {id}: adverts left in after {secs:.0} s: {why}");
            let again_at_ms = if may_pass { state.wall_ms() + LOOK_AGAIN_MS } else { 0 };
            // What was taken out before is still out.
            let (why, was) = (was.is_none().then_some(why), was.unwrap_or_default());
            Adverts { why, again_at_ms, rules: crate::adverts::RULES, ..was }
        }
    };
    state.dvr.note_download(id, |d| d.adverts = Some(adverts));
}

/// A spare connection for `entry`: the source and the lease, or who has them all.
///
/// Once some of it has come from one source, only that source can carry it on.
async fn borrow(state: &Arc<AppState>, entry: &RecordingEntry) -> Result<(usize, String), String> {
    let job = entry.download.as_ref().ok_or("not a download")?;
    let mut busy = Vec::new();
    for (i, source) in job.sources.iter().enumerate().skip(job.source) {
        let recordings = recordings_on(state, source);
        match state.tuner.borrow(&source.provider_id, source.address(), source.max_connections, recordings.len(), &entry.channel_name).await {
            Ok(lease) => return Ok((i, lease)),
            Err(watching) => busy.extend(watching.into_iter().chain(recordings)),
        }
        if job.got_ms > 0 {
            break;
        }
    }
    busy.sort();
    busy.dedup();
    Err(format!("waiting for a free connection ({})", if busy.is_empty() { "all in use".into() } else { busy.join(", ") }))
}

/// What is being recorded, or is about to be, over the same provider's lines: one for each line, since
/// recordings of the same stream share theirs.
fn recordings_on(state: &Arc<AppState>, source: &Source) -> Vec<String> {
    let Some(url) = source.urls.first() else { return Vec::new() };
    let now = state.wall_ms();
    // Where each is being recorded from, which may not be where it was booked.
    let mut on = state.dvr.feeds.recorded_on_account_of(url);
    for e in state.dvr.list() {
        let soon = e.download.is_none() && e.status == RecordingStatus::Scheduled && e.scheduled_start_ms <= now + 90_000 && e.scheduled_end_ms > now;
        if soon && same_account(&e.stream_url, url) && !on.iter().any(|r| stream_of(&r.url) == stream_of(&e.stream_url)) {
            on.push(crate::live_feed::Recorded { title: e.title, url: e.stream_url });
        }
    }
    on.into_iter().map(|r| format!("recording {}", r.title)).collect()
}

async fn fetch(state: &Arc<AppState>, entry: RecordingEntry, source_index: usize, lease: String) {
    let id = entry.id.clone();
    let Some(job) = entry.download.clone() else { return };
    let Some(source) = job.sources.get(source_index).cloned() else { return };
    let same = source_index == job.source;
    state.dvr.note_download(&id, |d| {
        d.source = source_index;
        d.note = None;
        if !same { d.url = 0; }
    });
    if let Err(why) = state.dvr.room_for_download(&id, entry.scheduled_end_ms - entry.scheduled_start_ms) {
        state.tuner.give_back(&lease).await;
        state.dvr.finish_download(&id, RecordingStatus::Failed, Some(why));
        return;
    }
    state.dvr.update_status(&id, RecordingStatus::Recording, None, None);

    let started = Instant::now();
    let had = state.dvr.get(&id).and_then(|e| e.download).map_or(0, |d| d.got_ms);
    let mut url = if same { job.url } else { 0 };
    let mut drops = 0;
    let mut nowhere = String::from("the provider gave no address for it");
    let ended = loop {
        let Some(address) = source.urls.get(url) else { break Ended::NotHere(nowhere) };
        state.dvr.note_download(&id, |d| d.url = url);
        match pull(state, &entry, &source, address, &lease, drops > 0).await {
            Ended::NotHere(why) => {
                eprintln!("download {id}: address {} of {}: {why}", url + 1, source.urls.len());
                nowhere = why;
                url += 1;
                drops = 0;
            }
            // One that is down is not worth waiting for while another provider may have it.
            Ended::Dropped(why) if why == UNREACHABLE && had == 0 && source_index + 1 < job.sources.len() => break Ended::Dropped(why),
            Ended::Dropped(why) if drops < DROP_WAITS_MS.len() => {
                eprintln!("download {id}: {why}; trying again");
                tokio::time::sleep(Duration::from_millis(DROP_WAITS_MS[drops])).await;
                drops += 1;
                if let Some(end) = interrupted(state, &entry, &source, &lease).await {
                    break end;
                }
            }
            other => break other,
        }
    };
    state.tuner.give_back(&lease).await;
    let whole = match &ended {
        Ended::Whole(note) => Some(note.clone()),
        _ => None,
    };
    settle(state, &entry, source_index, ended, started.elapsed(), had);
    if let Some(note) = whole {
        state.dvr.note_download(&id, |d| d.note = Some(TAKING_OUT.into()));
        take_adverts_out(state, &id).await;
        if state.dvr.get(&id).is_some_and(|e| e.status == RecordingStatus::Cancelled) {
            let _ = state.dvr.delete(&id);
        } else {
            state.dvr.finish_download(&id, RecordingStatus::Finished, note);
        }
    }
}

/// How long to leave it before asking again, or None when it has been asked for long enough.
fn next_wait(attempts: u32, unreachable: bool, asked_for_ms: i64) -> Option<i64> {
    RETRY_WAITS_MS.get(attempts as usize).copied()
        .or_else(|| (unreachable && asked_for_ms < KEEP_ASKING_MS).then_some(RETRY_WAITS_MS[RETRY_WAITS_MS.len() - 1]))
}

/// Writes down how it ended, or when to go on. One that came whole is only finished once its adverts are out.
fn settle(state: &Arc<AppState>, entry: &RecordingEntry, source: usize, ended: Ended, took: Duration, had_ms: i64) {
    let id = entry.id.as_str();
    let Some((bytes, deleting, job)) = state.dvr.get(id).and_then(|e| Some((e.bytes_written, e.deleting, e.download?))) else { return };
    // However it ended, one that was deleted meanwhile is not put back in the queue.
    let ended = if deleting { Ended::Cancelled } else { ended };
    let got = job.got_ms;
    let secs = took.as_secs_f64().max(0.1);
    eprintln!(
        "download {id}: {}; {} min of {} in {:.0} s, {:.1} times as fast as it plays, {} MB",
        match &ended {
            Ended::Whole(_) => "all here".into(),
            Ended::Short(w) | Ended::NotHere(w) | Ended::Dropped(w) | Ended::NoRoom(w) => w.clone(),
            Ended::GaveWay(who) => format!("gave way to {who}"),
            Ended::Cancelled => "cancelled".into(),
        },
        got / 60_000, (entry.scheduled_end_ms - entry.scheduled_start_ms) / 60_000, secs,
        (got - had_ms).max(0) as f64 / 1000.0 / secs, bytes / (1024 * 1024),
    );
    let wait = |note: String, retry_at_ms: i64, attempts: u32, source: usize| {
        state.dvr.note_download(id, |d| {
            if d.source != source { d.url = 0; }
            (d.note, d.retry_at_ms, d.attempts, d.source) = (Some(note.clone()), retry_at_ms, attempts, source);
        });
        state.dvr.update_status(id, RecordingStatus::Scheduled, None, None);
    };
    let some = if got > 0 { RecordingStatus::Partial } else { RecordingStatus::Failed };
    match ended {
        Ended::Whole(_) => {}
        // One that has only just finished may still be being put away: the rest may come.
        Ended::Short(why) if state.wall_ms() < entry.scheduled_end_ms + ARCHIVE_SETTLES_MS && (job.attempts as usize) < RETRY_WAITS_MS.len() => {
            wait(why, state.wall_ms() + RETRY_WAITS_MS[job.attempts as usize], job.attempts + 1, source)
        }
        Ended::Short(why) | Ended::NoRoom(why) => state.dvr.finish_download(id, some, Some(why)),
        Ended::Cancelled => { let _ = state.dvr.delete(id); }
        Ended::GaveWay(who) => wait(format!("waiting while {who} uses the connection"), 0, job.attempts, source),
        // Another provider may have it, unless part of it has already come from this one.
        Ended::NotHere(_) | Ended::Dropped(_) if got == 0 && source + 1 < job.sources.len() => {
            wait("trying another provider".into(), 0, job.attempts, source + 1)
        }
        Ended::NotHere(why) | Ended::Dropped(why) => {
            let now = state.wall_ms();
            let missing = why.contains("HTTP 404") && now > entry.scheduled_end_ms + ARCHIVE_SETTLES_MS;
            match next_wait(job.attempts, why == UNREACHABLE, now - entry.created_at_ms) {
                Some(ms) if !missing => wait(why, now + ms, job.attempts + 1, if got > 0 { source } else { 0 }),
                _ => state.dvr.finish_download(id, some, Some(why)),
            }
        }
    }
}

/// Why a running download has to stop now, if it does.
async fn interrupted(state: &Arc<AppState>, entry: &RecordingEntry, source: &Source, lease: &str) -> Option<Ended> {
    if state.dvr.get(&entry.id).is_none_or(|e| e.status != RecordingStatus::Recording) {
        return Some(Ended::Cancelled);
    }
    if !state.tuner.holds(lease).await {
        return Some(Ended::GaveWay("a television".into()));
    }
    let recordings = recordings_on(state, source);
    if !recordings.is_empty() && recordings.len() + state.tuner.watching(Some((&source.provider_id, source.address()))).await.len() >= source.max_connections.max(1) as usize {
        return Some(Ended::GaveWay(recordings.join(", ")));
    }
    None
}

/// One client for every download; no limit on the whole, only on connecting and on silence.
fn client() -> Result<&'static reqwest::Client, String> {
    static CLIENT: std::sync::OnceLock<Result<reqwest::Client, String>> = std::sync::OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder().connect_timeout(CONNECT_TIMEOUT).read_timeout(IDLE_TIMEOUT).build().map_err(|e| format!("HTTP client error: {e}"))
    }).as_ref().map_err(Clone::clone)
}

/// Reads one address to its end, onto what has already come when the provider allows that.
async fn pull(state: &Arc<AppState>, entry: &RecordingEntry, source: &Source, url: &str, lease: &str, again: bool) -> Ended {
    let id = entry.id.as_str();
    let programme_ms = entry.scheduled_end_ms - entry.scheduled_start_ms;
    let path = state.dvr.file_path(id);
    let have = tokio::fs::metadata(&path).await.map_or(0, |m| m.len());
    let had_ms = state.dvr.get(id).and_then(|e| e.download).map_or(0, |d| d.got_ms);
    let client = match client() {
        Ok(c) => c,
        Err(e) => return Ended::Dropped(e),
    };
    let mut request = client.get(url);
    for (k, v) in &source.headers {
        request = request.header(k, v);
    }
    if have > 0 {
        request = request.header(header::RANGE, format!("bytes={have}-"));
    }
    let reply = match request.send().await {
        Ok(r) => r,
        Err(e) => {
            let (down, why) = (e.is_connect(), crate::guide_store::describe_err(e));
            eprintln!("download {id}: the provider could not be reached: {why}");
            return Ended::Dropped(if down { UNREACHABLE.into() } else { "the provider did not reply".into() });
        }
    };
    let status = reply.status();
    if status == StatusCode::RANGE_NOT_SATISFIABLE && have > 0 {
        return judge(had_ms, programme_ms, true);
    }
    if matches!(status.as_u16(), 400 | 404 | 406 | 410) {
        return Ended::NotHere(crate::dvr::stream_refusal(status));
    }
    if !status.is_success() {
        return Ended::Dropped(crate::dvr::stream_refusal(status));
    }
    let resuming = have > 0 && status == StatusCode::PARTIAL_CONTENT
        && reply.headers().get(header::CONTENT_RANGE).and_then(|v| v.to_str().ok()).is_some_and(|v| v.starts_with(&format!("bytes {have}-")));
    let length = reply.content_length();
    eprintln!(
        "download {id}: {} from the provider ({}, length {})",
        if resuming { format!("carrying on after {} MB", have / (1024 * 1024)) } else { "reading".into() },
        reply.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("no type given"),
        length.map_or("not given".into(), |l| format!("{} MB", l / (1024 * 1024))),
    );

    let mut stream = reply.bytes_stream();
    let mut clock = TsClock::default();
    let mut head: Vec<u8> = Vec::new();
    let mut out: Option<tokio::io::BufWriter<tokio::fs::File>> = None;
    let (mut written, base_ms) = if resuming { (have, had_ms) } else { (0, 0) };
    let mut came = 0u64;
    let mut check = tokio::time::interval(CHECK);
    check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut noted = Instant::now();
    let mut gentle = false;
    let mut window = 0u64;

    let stopped = loop {
        let mut due = false;
        tokio::select! {
            biased;
            _ = check.tick() => due = true,
            next = stream.next() => match next {
                None => break None,
                Some(Err(e)) => break Some(Ended::Dropped(format!("the provider's stream dropped: {}", crate::guide_store::describe_err(e)))),
                Some(Ok(chunk)) => {
                    came += chunk.len() as u64;
                    window += chunk.len() as u64;
                    let chunk = if out.is_none() {
                        head.extend_from_slice(&chunk);
                        if head.len() < TS_PACKET * 2 {
                            continue;
                        }
                        if !resuming && !looks_like_ts(&head) {
                            return Ended::NotHere(what_came(&head));
                        }
                        // Only now is what came before given up, when the provider starts it again.
                        let opened = tokio::fs::OpenOptions::new().create(true).write(true).append(resuming).truncate(!resuming).open(&path).await;
                        match opened {
                            Ok(f) => out = Some(tokio::io::BufWriter::with_capacity(256 * 1024, f)),
                            Err(e) => return Ended::NoRoom(format!("the file could not be opened: {e}")),
                        }
                        axum::body::Bytes::from(std::mem::take(&mut head))
                    } else {
                        chunk
                    };
                    clock.feed(&chunk);
                    if let Some(w) = out.as_mut() {
                        if let Err(e) = w.write_all(&chunk).await {
                            break Some(Ended::NoRoom(format!("the file could not be written: {e}")));
                        }
                        written += chunk.len() as u64;
                    }
                    if gentle && window >= GENTLE_BYTES_PER_CHECK {
                        check.tick().await;
                        due = true;
                    }
                }
            }
        }
        if due {
            window = 0;
            if let Some(end) = interrupted(state, entry, source, lease).await {
                break Some(end);
            }
            gentle = !state.tuner.watching(None).await.is_empty();
            if noted.elapsed() >= PROGRESS {
                noted = Instant::now();
                if let Some(w) = out.as_mut() {
                    let _ = w.flush().await;
                    state.dvr.download_progress(id, written, base_ms + clock.ms());
                    if let Some(why) = path.parent().and_then(|dir| state.dvr.place_low(dir)) {
                        break Some(Ended::NoRoom(format!("the disk ran short: {why}")));
                    }
                }
            }
        }
    };
    let Some(mut w) = out else {
        return stopped.unwrap_or_else(|| if have > 0 && resuming { judge(had_ms, programme_ms, true) } else { Ended::NotHere("the provider sent nothing".into()) });
    };
    let flushed = w.flush().await;
    let got = base_ms + clock.ms();
    state.dvr.download_progress(id, written, got);
    if let Some(end) = stopped {
        return end;
    }
    if let Err(e) = flushed {
        return Ended::NoRoom(format!("the file could not be written: {e}"));
    }
    match length {
        Some(l) if came < l => Ended::Dropped(format!("the provider stopped {} MB short", (l - came).div_ceil(1024 * 1024))),
        _ => judge(got, programme_ms, again),
    }
}

/// Whether `got` of a programme is the programme. A first short ending is looked at once more: a
/// provider that gives no length ends a dropped reply just as it ends a whole one.
fn judge(got_ms: i64, programme_ms: i64, again: bool) -> Ended {
    if got_ms == 0 {
        return Ended::Whole(Some("its length could not be checked: the file carries no clock".into()));
    }
    if got_ms + SHORT_BY_MS >= programme_ms {
        return Ended::Whole(None);
    }
    let why = format!("the provider has only {} of its {} minutes", got_ms / 60_000, programme_ms / 60_000);
    if again { Ended::Short(why) } else { Ended::Dropped(why) }
}

fn looks_like_ts(head: &[u8]) -> bool {
    (0..TS_PACKET.min(head.len().saturating_sub(TS_PACKET))).any(|i| head[i] == 0x47 && head[i + TS_PACKET] == 0x47)
}

/// What an address sent when it was not the programme.
fn what_came(head: &[u8]) -> String {
    let text = String::from_utf8_lossy(&head[..head.len().min(64)]);
    if text.contains("#EXTM3U") {
        "the provider sent a playlist, not the programme".into()
    } else if text.trim_start().starts_with('<') || text.trim_start().starts_with('{') {
        "the provider sent a page, not the programme".into()
    } else {
        "the provider sent something that is not television".into()
    }
}

/// How much television has gone by, read off the stream's own clock (PCR) as it passes.
#[derive(Default)]
struct TsClock {
    carry: Vec<u8>,
    pid: Option<u16>,
    last: Option<u64>,
    ticks: u64,
    /// Packets since the clock being followed last spoke; a long silence means it has moved.
    silent: u32,
}

impl TsClock {
    const WRAP: u64 = 1 << 33;
    /// A step longer than this is a join between two pieces of archive, not time passing.
    const MAX_STEP: u64 = 10 * 90_000;

    fn ms(&self) -> i64 {
        (self.ticks / 90) as i64
    }

    fn feed(&mut self, data: &[u8]) {
        let mut buf = std::mem::take(&mut self.carry);
        buf.extend_from_slice(data);
        let mut i = 0;
        while i + TS_PACKET <= buf.len() {
            let in_step = buf[i] == 0x47 && buf.get(i + TS_PACKET).is_none_or(|b| *b == 0x47);
            if in_step {
                self.packet(&buf[i..i + TS_PACKET]);
                i += TS_PACKET;
            } else {
                i += 1;
            }
        }
        self.carry = buf.split_off(i);
    }

    fn packet(&mut self, p: &[u8]) {
        self.silent += 1;
        let has_clock = p[3] & 0x20 != 0 && p[4] >= 7 && p[5] & 0x10 != 0;
        if !has_clock {
            return;
        }
        let pid = (u16::from(p[1] & 0x1f) << 8) | u16::from(p[2]);
        if self.pid != Some(pid) {
            if self.pid.is_some() && self.silent < 20_000 {
                return;
            }
            (self.pid, self.last) = (Some(pid), None);
        }
        self.silent = 0;
        let now = u64::from(p[6]) << 25 | u64::from(p[7]) << 17 | u64::from(p[8]) << 9 | u64::from(p[9]) << 1 | u64::from(p[10] >> 7);
        if let Some(last) = self.last {
            let step = (now + Self::WRAP - last) % Self::WRAP;
            if step <= Self::MAX_STEP {
                self.ticks += step;
            }
        }
        self.last = Some(now);
    }
}

#[cfg(test)]
#[path = "downloads_tests.rs"]
mod tests;
