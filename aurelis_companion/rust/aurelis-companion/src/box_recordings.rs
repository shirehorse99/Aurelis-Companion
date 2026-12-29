//! `/v1/dvr/boxes/report`: the recordings every television keeps for itself, on its own drives and on
//! the network folders it records to, so all of them can be seen and deleted from one place (owner,
//! 23 Dec 2026: "companion should have access to all network pvr storage on boxes, and be able to
//! delete recordings from all devices").
//!
//! The Companion never opens those drives or folders. A television alone has its own USB drive and
//! holds its network folder's login, so it does the deleting: it checks in every minute, says what it
//! holds when that has changed, and is answered with what somebody has asked to be deleted. No login
//! and no address of a file ever reaches the Companion. A request waits here, over a restart too,
//! until that television is next on, and can be taken back until then.
//!
//! Each television also says where the others can read its recordings, in a note sealed by the household.
//! The note is handed to the other televisions as it came: not opened, not shown and never written down.
//! They used to hear it from one another, and stopped when the Companion took over the household's
//! settings, so each forgot where the others were within a day (29 Dec 2026).
use crate::{auth::Session, bundle_store::write_atomic, state::AppState};
use axum::{body::Bytes, extract::State, http::StatusCode, response::Response, Extension};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

const FILE: &str = "box_recordings.json";
const MAX_BOXES: usize = 16;
/// Newest first; a television says how many more it holds.
const MAX_ROWS: usize = 1_000;
/// A television not heard from for this long has gone for good, and its list with it.
const FORGET_AFTER_MS: i64 = 60 * 86_400_000;
/// As long as a television believes one it has heard (`DvrOptions.HOUSEHOLD_SHARE_TTL_MS`).
const SHARE_LASTS_MS: i64 = 86_400_000;
const MAX_SHARE: usize = 1_024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Place {
    /// The television's own storage.
    Box,
    Usb,
    /// A shared network folder, which other televisions may list too.
    Network,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Row {
    pub id: String,
    pub title: String,
    pub channel: String,
    pub start_ms: i64,
    /// "finished", "partial" or "failed".
    pub status: String,
    #[serde(default)]
    pub bytes: u64,
    #[serde(default)]
    pub keep: bool,
    pub place: Place,
    /// The network folder in words, never with a login.
    #[serde(default)]
    pub folder: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Television {
    pub name: String,
    pub seen_ms: i64,
    signature: String,
    pub rows: Vec<Row>,
    /// Recordings it holds beyond the ones listed.
    #[serde(default)]
    pub more: usize,
    /// Asked to be deleted, and when.
    #[serde(default)]
    pub asked: BTreeMap<String, i64>,
    /// What it could not delete, and why.
    #[serde(default)]
    pub refused: BTreeMap<String, String>,
    /// Where it shares its recordings, sealed by the household.
    #[serde(skip)]
    share: Option<String>,
}

type Book = BTreeMap<String, Television>;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Report {
    #[serde(rename = "box")]
    id: String,
    name: String,
    /// Of the list as it stands; the list itself comes only when this is not the one held here.
    signature: String,
    rows: Option<Vec<Row>>,
    #[serde(default)]
    more: usize,
    /// What it was asked to delete and could not, with the reason.
    #[serde(default)]
    refused: BTreeMap<String, String>,
    /// Absent when it has nothing new to say of it; one that has stopped sharing says so inside the note.
    #[serde(default)]
    share: Option<String>,
}

#[derive(Debug, Default, PartialEq)]
struct Answer {
    /// The list held here is not the one it has: send it.
    list: bool,
    delete: Vec<String>,
    /// What to put in the activity list.
    news: Vec<String>,
    /// The other televisions' sealed notes.
    shares: Vec<String>,
}

fn is_id(id: &str) -> bool {
    (1..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn short(text: &str, most: usize) -> String {
    text.chars().filter(|c| !c.is_control()).take(most).collect::<String>().trim().to_string()
}

/// A folder is shown on a page, so anything that could be a login or an address is left out.
fn folder(text: &str) -> Option<String> {
    let text = short(text, 100);
    (!text.is_empty() && !text.contains('@') && !text.contains("://")).then_some(text)
}

fn clean(mut row: Row) -> Option<Row> {
    if !is_id(&row.id) || !matches!(row.status.as_str(), "finished" | "partial" | "failed") {
        return None;
    }
    row.title = short(&row.title, 160);
    row.channel = short(&row.channel, 80);
    row.folder = row.folder.as_deref().and_then(folder);
    (!row.title.is_empty()).then_some(row)
}

fn take_in(book: &mut Book, report: Report, now: i64) -> Answer {
    let asker = report.id.clone();
    let mut answer = take_in_list(book, report, now);
    answer.shares = book
        .iter()
        .filter(|(id, tv)| **id != asker && now - tv.seen_ms < SHARE_LASTS_MS)
        .filter_map(|(_, tv)| tv.share.clone())
        .collect();
    answer
}

fn take_in_list(book: &mut Book, report: Report, now: i64) -> Answer {
    book.retain(|id, tv| *id == report.id || now - tv.seen_ms < FORGET_AFTER_MS);
    while book.len() >= MAX_BOXES && !book.contains_key(&report.id) {
        let Some(oldest) = book.iter().min_by_key(|(_, tv)| tv.seen_ms).map(|(id, _)| id.clone()) else { break };
        book.remove(&oldest);
    }
    let known = book.contains_key(&report.id);
    let tv = book.entry(report.id).or_default();
    tv.name = report.name;
    tv.seen_ms = now;
    if let Some(note) = report.share.filter(|n| (1..=MAX_SHARE).contains(&n.len()) && n.is_ascii()) {
        tv.share = Some(note);
    }
    let mut answer = Answer::default();
    for (id, why) in report.refused {
        if tv.asked.remove(&id).is_some() {
            let why = short(&why, 200);
            let title = tv.rows.iter().find(|r| r.id == id).map(|r| r.title.clone()).unwrap_or_default();
            answer.news.push(format!("dvr: {} could not delete '{title}': {why}", tv.name));
            tv.refused.insert(id, why);
        }
    }
    match report.rows {
        Some(rows) => {
            let sent = rows.len();
            let mut rows: Vec<Row> = rows.into_iter().filter_map(clean).collect();
            rows.sort_by_key(|r| std::cmp::Reverse(r.start_ms));
            rows.truncate(MAX_ROWS);
            tv.more = report.more + (sent - rows.len());
            let gone = |id: &String| !rows.iter().any(|r| r.id == *id);
            // With more than it lists, one that is missing may only have dropped off the end.
            for id in tv.asked.keys().filter(|id| report.more == 0 && gone(id)) {
                if let Some(row) = tv.rows.iter().find(|r| r.id == *id) {
                    answer.news.push(format!("dvr: '{}' deleted by {}", row.title, tv.name));
                }
            }
            tv.asked.retain(|id, _| !gone(id));
            tv.refused.retain(|id, _| !gone(id));
            tv.rows = rows;
            tv.signature = report.signature;
        }
        None if !known || tv.signature != report.signature => {
            answer.list = true;
            return answer;
        }
        None => {}
    }
    answer.delete = tv.asked.keys().cloned().collect();
    answer
}

/// Every television that lists [id]: one recording on a network folder may be listed by several, and
/// each takes its own line out, the first of them with the file.
fn holders<'a>(book: &'a mut Book, id: &'a str) -> impl Iterator<Item = &'a mut Television> + 'a {
    book.values_mut().filter(move |tv| tv.rows.iter().any(|r| r.id == id))
}

pub struct BoxRecordings {
    dir: PathBuf,
    book: Mutex<Book>,
}

/// What a request to delete came to: the recording's title and the televisions asked.
#[derive(Debug, PartialEq)]
pub struct Asked {
    pub title: String,
    pub televisions: Vec<String>,
}

impl BoxRecordings {
    pub fn open(data_dir: &Path) -> BoxRecordings {
        let book = match std::fs::read(data_dir.join(FILE)) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
                eprintln!("the televisions' recordings could not be read ({e}); each sends its list again");
                Book::new()
            }),
            Err(_) => Book::new(),
        };
        BoxRecordings { dir: data_dir.to_path_buf(), book: Mutex::new(book) }
    }

    fn lock(&self) -> MutexGuard<'_, Book> {
        self.book.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn save(&self, book: &Book) -> Result<(), String> {
        let bytes = serde_json::to_vec(book).map_err(|e| e.to_string())?;
        write_atomic(&self.dir, FILE, &bytes)
    }

    fn report(&self, report: Report, now: i64) -> Answer {
        let mut book = self.lock();
        // Written only for a change: a television checks in every minute.
        let changes = report.rows.is_some() || !report.refused.is_empty();
        let answer = take_in(&mut book, report, now);
        if changes {
            if let Err(e) = self.save(&book) {
                eprintln!("the televisions' recordings were not saved: {e}");
            }
        }
        answer
    }

    /// Has every television that lists [id] delete it when it next checks in. One marked Keep only
    /// where [kept_too]: the page's question says that it is kept, and a television's cannot know.
    pub fn ask(&self, id: &str, kept_too: bool, now: i64) -> Result<Asked, String> {
        let mut book = self.lock();
        if let Some(tv) = holders(&mut book, id).find(|tv| !kept_too && tv.rows.iter().any(|r| r.id == id && r.keep)) {
            return Err(format!("it is marked Keep on {}. Take that off there, or delete it on the Companion's page", tv.name));
        }
        let mut asked = Asked { title: String::new(), televisions: Vec::new() };
        for tv in holders(&mut book, id) {
            asked.title = tv.rows.iter().find(|r| r.id == id).map(|r| r.title.clone()).unwrap_or_default();
            tv.asked.insert(id.to_string(), now);
            tv.refused.remove(id);
            asked.televisions.push(tv.name.clone());
        }
        if asked.televisions.is_empty() {
            return Err("no television lists that recording".to_string());
        }
        // Not kept is not asked: after a restart nobody would know of it.
        if let Err(e) = self.save(&book) {
            holders(&mut book, id).for_each(|tv| drop(tv.asked.remove(id)));
            return Err(format!("the request could not be saved: {e}"));
        }
        Ok(asked)
    }

    /// Takes the request back. False when it had already been carried out, or was never made.
    pub fn take_back(&self, id: &str) -> bool {
        let mut book = self.lock();
        let taken = holders(&mut book, id).filter_map(|tv| tv.asked.remove(id)).count() > 0;
        if taken {
            if let Err(e) = self.save(&book) {
                eprintln!("a request taken back was not saved: {e}");
            }
        }
        taken
    }

    pub fn televisions(&self) -> Vec<Television> {
        self.lock().values().cloned().collect()
    }

    pub fn reset(&self) {
        self.lock().clear();
        let _ = std::fs::remove_file(self.dir.join(FILE));
    }
}

pub async fn report_route(State(state): State<Arc<AppState>>, Extension(session): Extension<Session>, body: Bytes) -> Response {
    let mut report: Report = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(e) => return session.sealed_reason(StatusCode::BAD_REQUEST, &format!("the report could not be read: {e}")),
    };
    report.name = short(&report.name, 60);
    if !is_id(&report.id) || report.name.is_empty() {
        return session.sealed_reason(StatusCode::BAD_REQUEST, "'box' and 'name' must name the television");
    }
    let answer = state.box_recordings.report(report, state.wall_ms());
    answer.news.iter().for_each(|line| state.push_job(line));
    session.sealed_json(StatusCode::OK, &json!({ "list": answer.list, "delete": answer.delete, "shares": answer.shares }))
}

/// One television asking for a recording another one keeps to be deleted.
pub async fn delete_route(State(state): State<Arc<AppState>>, Extension(session): Extension<Session>, body: Bytes) -> Response {
    let input: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
    let Some(id) = input["id"].as_str().filter(|id| is_id(id)) else {
        return session.sealed_reason(StatusCode::BAD_REQUEST, "'id' must be a recording's");
    };
    match state.box_recordings.ask(id, false, state.wall_ms()) {
        Ok(asked) => {
            state.push_job(&format!("dvr: {} asked to delete '{}'", asked.televisions.join(", "), asked.title));
            session.sealed_json(StatusCode::OK, &json!({ "televisions": asked.televisions }))
        }
        Err(why) => session.sealed_reason(StatusCode::NOT_FOUND, &why),
    }
}

#[cfg(test)]
pub fn sample(name: &str, seen_ms: i64, rows: serde_json::Value, asked: &[&str], refused: &[(&str, &str)]) -> Television {
    Television {
        name: name.into(),
        seen_ms,
        signature: String::new(),
        rows: serde_json::from_value(rows).unwrap(),
        more: 0,
        asked: asked.iter().map(|id| (id.to_string(), seen_ms)).collect(),
        refused: refused.iter().map(|(id, why)| (id.to_string(), why.to_string())).collect(),
        share: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::household::TempDir;
    const NOW: i64 = 1_797_000_000_000;

    fn row(id: &str, place: &str) -> serde_json::Value {
        json!({ "id": id, "title": format!("Title {id}"), "channel": "ITV1", "startMs": NOW - 1, "status": "finished", "bytes": 5, "place": place })
    }

    fn says(tv: &str, signature: &str, rows: Option<serde_json::Value>) -> Report {
        serde_json::from_value(json!({ "box": tv, "name": tv.to_uppercase(), "signature": signature, "rows": rows })).unwrap()
    }

    #[test]
    fn each_television_is_told_where_the_others_share_theirs() {
        let d = TempDir::new();
        let b = BoxRecordings::open(&d.0);
        let with = |tv: &str, note: Option<&str>| Report { share: note.map(str::to_string), ..says(tv, "s", Some(json!([row(tv, "box")]))) };
        assert!(b.report(with("attic", Some("sealed-attic")), NOW).shares.is_empty(), "never its own");
        assert_eq!(b.report(with("den", Some("sealed-den")), NOW).shares, ["sealed-attic"]);
        assert_eq!(b.report(says("attic", "s", None), NOW + 1).shares, ["sealed-den"], "told when nothing else has changed");
        assert_eq!(b.report(says("den", "other", None), NOW + 2).shares, ["sealed-attic"], "one that says nothing new keeps its note");
        assert_eq!(b.report(with("den", Some("moved")), NOW + 3).shares, ["sealed-attic"]);
        assert_eq!(b.report(says("attic", "s", None), NOW + 4).shares, ["moved"]);
        b.report(with("den", Some(&"x".repeat(MAX_SHARE + 1))), NOW + 5);
        assert_eq!(b.report(says("attic", "s", None), NOW + 6).shares, ["moved"], "one that is too long is not taken");
        assert!(b.report(says("attic", "s", None), NOW + 6 + SHARE_LASTS_MS).shares.is_empty(), "one not heard from for a day has gone");
        let kept = std::fs::read_to_string(d.0.join(FILE)).unwrap();
        assert!(!kept.contains("moved") && !kept.contains("sealed"), "written down: {kept}");
    }

    #[test]
    fn the_list_is_asked_for_only_when_it_has_changed() {
        let d = TempDir::new();
        let b = BoxRecordings::open(&d.0);
        assert!(b.report(says("a", "1", None), NOW).list, "a television not known yet sends its list");
        assert!(!b.report(says("a", "1", Some(json!([row("r1", "usb")]))), NOW).list);
        assert_eq!(b.report(says("a", "1", None), NOW), Answer::default());
        assert!(b.report(says("a", "2", None), NOW).list);
        assert!(b.report(says("b", "1", None), NOW).list, "another television's list is its own");
    }

    #[test]
    fn a_request_waits_for_its_television_over_a_restart_and_ends_when_the_recording_has_gone() {
        let d = TempDir::new();
        let b = BoxRecordings::open(&d.0);
        b.report(says("a", "1", Some(json!([row("r1", "usb"), row("r2", "usb")]))), NOW);
        assert_eq!(b.ask("r1", true, NOW).unwrap(), Asked { title: "Title r1".into(), televisions: vec!["A".into()] });
        let b = BoxRecordings::open(&d.0);
        assert_eq!(b.report(says("a", "1", None), NOW).delete, ["r1"]);
        assert_eq!(b.report(says("a", "1", None), NOW).delete, ["r1"], "asked again until it is done");
        let after = b.report(says("a", "2", Some(json!([row("r2", "usb")]))), NOW);
        assert_eq!((after.delete.len(), after.news), (0, vec!["dvr: 'Title r1' deleted by A".to_string()]));
        assert_eq!(b.televisions()[0].rows.len(), 1);
    }

    #[test]
    fn one_on_a_network_folder_is_asked_of_every_television_that_lists_it() {
        let d = TempDir::new();
        let b = BoxRecordings::open(&d.0);
        for tv in ["a", "b"] {
            b.report(says(tv, "1", Some(json!([row("n1", "network"), row(&format!("own-{tv}"), "usb")]))), NOW);
        }
        assert_eq!(b.ask("n1", true, NOW).unwrap().televisions, ["A", "B"]);
        assert_eq!(b.report(says("b", "1", None), NOW).delete, ["n1"]);
        assert_eq!(b.ask("own-a", true, NOW).unwrap().televisions, ["A"]);
        assert!(b.ask("nobody-has-it", true, NOW).is_err());
        let mut kept = row("k", "usb");
        kept["keep"] = json!(true);
        b.report(says("a", "2", Some(json!([kept]))), NOW);
        assert!(b.ask("k", false, NOW).unwrap_err().contains("marked Keep on A"), "a television cannot know, so it may not");
        assert!(b.ask("k", true, NOW).is_ok());
    }

    #[test]
    fn a_request_can_be_taken_back_and_a_refusal_is_kept_with_its_reason() {
        let d = TempDir::new();
        let b = BoxRecordings::open(&d.0);
        b.report(says("a", "1", Some(json!([row("r1", "usb")]))), NOW);
        b.ask("r1", true, NOW).unwrap();
        assert!(b.take_back("r1") && !b.take_back("r1"));
        assert!(b.report(says("a", "1", None), NOW).delete.is_empty());
        b.ask("r1", true, NOW).unwrap();
        let mut no = says("a", "1", None);
        no.refused.insert("r1".into(), "the drive is not connected".into());
        let answer = b.report(no, NOW);
        assert!(answer.delete.is_empty() && answer.news[0].ends_with("the drive is not connected"));
        assert_eq!(b.televisions()[0].refused["r1"], "the drive is not connected");
        b.ask("r1", true, NOW).unwrap();
        assert!(b.televisions()[0].refused.is_empty(), "asking again starts afresh");
    }

    #[test]
    fn no_login_or_address_is_kept_and_a_broken_row_is_counted_not_listed() {
        let d = TempDir::new();
        let b = BoxRecordings::open(&d.0);
        let mut bad = row("n1", "network");
        bad["folder"] = json!("smb://me:pass@nas/tv");
        let mut good = row("n2", "network");
        good["folder"] = json!("Recordings on nas");
        b.report(says("a", "1", Some(json!([bad, good, row("../../etc", "usb")]))), NOW);
        let tv = &b.televisions()[0];
        assert_eq!((tv.rows.len(), tv.more), (2, 1));
        assert_eq!(tv.rows.iter().filter_map(|r| r.folder.as_deref()).collect::<Vec<_>>(), ["Recordings on nas"]);
        assert!(!std::fs::read_to_string(d.0.join(FILE)).unwrap().contains("pass"));
    }

    #[test]
    fn a_television_long_gone_is_forgotten_and_unpairing_forgets_them_all() {
        let d = TempDir::new();
        let b = BoxRecordings::open(&d.0);
        b.report(says("old", "1", Some(json!([row("r1", "usb")]))), NOW - FORGET_AFTER_MS - 1);
        b.report(says("a", "1", Some(json!([]))), NOW);
        assert_eq!(b.televisions().iter().map(|t| t.name.clone()).collect::<Vec<_>>(), ["A"]);
        b.reset();
        assert!(b.televisions().is_empty() && !d.0.join(FILE).exists());
    }
}
