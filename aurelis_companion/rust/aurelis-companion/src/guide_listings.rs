//! What each guide channel actually holds, read from the parsed guides (`guide_parse.rs`): how many
//! programmes and until when, what is on now, and one channel's whole schedule for a television.
//!
//! For choosing a channel's TV guide (owner, 23 Dec 2026: "i need to be able to edit epg data for
//! channels on companion via dropdown", "any edits made need to implement immediately for checking,
//! not every epg refresh"). A guide lists a channel whether or not it has any programmes for it:
//! `mysteryx.uk` was chosen that morning and the row went blank. So the list says what each one has
//! before it is chosen, and a television told of a choice takes that channel's listings from here at
//! once instead of waiting for its next whole guide.

use crate::auth::Session;
use crate::guide_channels::GuideChannel;
use crate::state::AppState;
use axum::body::Bytes;
use axum::extract::{Extension, State};
use axum::http::StatusCode;
use axum::response::Response;
use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// How far ahead of the reading the summary keeps programme names, for "on now" and "next".
const SOON_MS: i64 = 48 * 3_600_000;
/// Past this the names kept no longer reach far enough, and the summary is made again.
const REMAKE_AFTER_MS: i64 = 36 * 3_600_000;
/// How much of the past a television is sent: catch-up reaches back over it.
const PAST_MS: i64 = 7 * 86_400_000;

/// What one guide holds for one of its channels.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Held {
    /// Programmes in the guide, past ones included.
    pub n: u32,
    /// When the last of them ends.
    pub until: i64,
    /// `(start, end, title)` around the reading, in order.
    pub soon: Vec<(i64, i64, String)>,
}

impl Held {
    /// Whether anything is listed from `now` on. A guide that stopped yesterday has nothing to show.
    pub fn has_more(&self, now: i64) -> bool {
        self.until > now
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Summary {
    made_at: i64,
    channels: BTreeMap<String, Held>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Slim<'a> {
    #[serde(borrow)]
    channel_id: Cow<'a, str>,
    start_time: i64,
    end_time: i64,
    #[serde(borrow)]
    title: Cow<'a, str>,
}

/// The ending of the summary's file name; `store.rs` clears it away with its guide.
pub const SUMMARY_SUFFIX: &str = ".held.json";

fn summary_path(artefact: &Path) -> PathBuf {
    let mut name = artefact.as_os_str().to_owned();
    name.push(SUMMARY_SUFFIX);
    PathBuf::from(name)
}

/// The programme lines of a parsed guide. Stops, naming why, at a line that cannot be read.
fn each_line(artefact: &Path, mut take: impl FnMut(&str)) -> Result<(), String> {
    let file = std::fs::File::open(artefact).map_err(|_| "this guide has not been read yet".to_string())?;
    let mut reader = BufReader::with_capacity(1 << 17, GzDecoder::new(BufReader::new(file)));
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => return Ok(()),
            Ok(_) => take(line.trim_end()),
            Err(e) => return Err(format!("the read guide is damaged ({e})")),
        }
    }
}

fn summarise(artefact: &Path, now: i64) -> Result<Summary, String> {
    let mut channels: BTreeMap<String, Held> = BTreeMap::new();
    each_line(artefact, |line| {
        // The header, the icons and the trailer have no title and are passed over here.
        let Ok(p) = serde_json::from_str::<Slim>(line) else { return };
        let held = match channels.get_mut(p.channel_id.as_ref()) {
            Some(h) => h,
            None => channels.entry(p.channel_id.to_string()).or_default(),
        };
        held.n += 1;
        held.until = held.until.max(p.end_time);
        if p.end_time > now && p.start_time < now + SOON_MS {
            held.soon.push((p.start_time, p.end_time, p.title.into_owned()));
        }
    })?;
    for held in channels.values_mut() {
        held.soon.sort();
    }
    Ok(Summary { made_at: now, channels })
}

/// What the parsed guide at `artefact` holds for each channel, kept beside it and made again when the
/// guide is newer or the names kept have run out. Reading a whole guide takes a second or two.
pub fn held_in(artefact: &Path, now: i64) -> Result<BTreeMap<String, Held>, String> {
    let made = std::fs::metadata(artefact).and_then(|m| m.modified()).map_err(|_| "this guide has not been read yet".to_string())?;
    let path = summary_path(artefact);
    if std::fs::metadata(&path).and_then(|m| m.modified()).is_ok_and(|t| t >= made) {
        if let Some(kept) = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice::<Summary>(&b).ok()) {
            if (0..REMAKE_AFTER_MS).contains(&(now - kept.made_at)) {
                return Ok(kept.channels);
            }
        }
    }
    let summary = summarise(artefact, now)?;
    if let Ok(bytes) = serde_json::to_vec(&summary) {
        let tmp = path.with_extension("tmp");
        if std::fs::write(&tmp, bytes).is_ok() && std::fs::rename(&tmp, &path).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }
    Ok(summary.channels)
}

/// One channel's programmes as the parser wrote them, from a week back. The id is matched as written,
/// then whatever its capitals.
pub fn listings(artefact: &Path, id: &str, now: i64) -> Result<Vec<Value>, String> {
    // As it stands in the file: most lines are another channel's, and only those naming this one are opened.
    let written = json!(id).to_string();
    let mut found = Vec::new();
    let mut take = |line: &str, same: &dyn Fn(&str) -> bool| {
        let Ok(p) = serde_json::from_str::<Slim>(line) else { return };
        if p.end_time >= now - PAST_MS && same(&p.channel_id) {
            found.extend(serde_json::from_str::<Value>(line).ok());
        }
    };
    let mut named = false;
    each_line(artefact, |line| {
        if line.contains(&written) {
            named = true;
            take(line, &|other| other == id);
        }
    })?;
    if !named {
        let wanted = id.to_lowercase();
        each_line(artefact, |line| take(line, &|other| other.to_lowercase() == wanted))?;
    }
    Ok(found)
}

/// A guide the Companion keeps: its id, what the household calls it, and where its body is.
pub type Guide = (String, String, PathBuf);

pub fn guides(state: &AppState) -> Vec<Guide> {
    state.guides.bodies(&state.stores.guide).into_iter()
        .map(|(id, name, body)| {
            let label = if name.trim().is_empty() { "A guide with no name".to_string() } else { name };
            (id, label, body)
        })
        .collect()
}

#[derive(Default)]
struct Choice {
    name: String,
    guides: Vec<String>,
    held: Option<Held>,
    /// A guide holding this channel has been read, so an absent `held` means it has no programmes.
    read: bool,
}

/// Every guide channel the household can choose, each once: `{id, name, guides, n, until, now, next}`.
/// `n` is absent while no guide holding it has been read. What could not be opened is in `skipped`.
pub fn choices(guides: &[Guide], now: i64) -> Value {
    let mut all: BTreeMap<String, Choice> = BTreeMap::new();
    let mut skipped = Vec::new();
    for (_, label, body) in guides {
        let list: Vec<GuideChannel> = match crate::guide_channels::channels_of(body) {
            Ok(list) => list,
            Err(why) => {
                skipped.push(json!({ "guide": label, "why": why }));
                continue;
            }
        };
        let held = held_in(&crate::store::artefact_path(body), now);
        for ch in list {
            let choice = all.entry(ch.id.clone()).or_default();
            if choice.name.is_empty() {
                choice.name = ch.name;
            }
            if !choice.guides.contains(label) {
                choice.guides.push(label.clone());
            }
            let Ok(held) = &held else { continue };
            choice.read = true;
            if let Some(h) = held.get(&ch.id) {
                if choice.held.as_ref().is_none_or(|best| h.until > best.until) {
                    choice.held = Some(h.clone());
                }
            }
        }
    }
    let channels: Vec<Value> = all.into_iter().map(|(id, c)| {
        let mut v = json!({ "id": id, "name": c.name, "guides": c.guides });
        if c.read {
            let held = c.held.unwrap_or_default();
            v["n"] = json!(if held.has_more(now) { held.n } else { 0 });
            v["until"] = json!(held.until);
            let mut ahead = held.soon.iter().filter(|(_, end, _)| *end > now);
            if let Some((start, end, title)) = ahead.next() {
                v["now"] = json!({ "title": title, "from": start, "to": end });
                if let Some((start, end, title)) = ahead.next() {
                    v["next"] = json!({ "title": title, "from": start, "to": end });
                }
            }
        }
        v
    }).collect();
    json!({ "channels": channels, "skipped": skipped })
}

/// What to say of a guide channel once it is chosen: its name and guide, and whether it has anything.
/// `Err` when no guide held here has it.
pub fn describe(guides: &[Guide], id: &str, now: i64) -> Result<String, String> {
    let all = choices(guides, now);
    let Some(c) = all["channels"].as_array().into_iter().flatten().find(|c| c["id"] == id) else {
        return Err("No TV guide the Companion holds has that channel. Choose one from the list.".into());
    };
    let guide = c["guides"][0].as_str().unwrap_or("");
    let name = c["name"].as_str().unwrap_or(id);
    Ok(match c["n"].as_u64() {
        Some(0) => format!("{name} from {guide}. That guide has no programmes for it, so televisions keep the listings they had."),
        _ => format!("{name} from {guide}. Televisions change over straight away."),
    })
}

/// Every television asks for a newly chosen channel within a second of the others, and each answer means
/// reading whole guides: they are worked out one at a time, and the last few kept while their guides stand.
static ANSWERS: std::sync::Mutex<Vec<(String, Value)>> = std::sync::Mutex::new(Vec::new());
const ANSWERS_KEPT: usize = 8;

fn answer(guides: &[Guide], id: &str, now: i64) -> Value {
    let mut stamp = format!("{id}\n{}", now / 3_600_000);
    for (guide, _, body) in guides {
        let made = std::fs::metadata(crate::store::artefact_path(body)).and_then(|m| m.modified()).ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis());
        stamp.push_str(&format!("\n{} {guide} {made}", body.display()));
    }
    let mut kept = ANSWERS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, v)) = kept.iter().find(|(s, _)| *s == stamp) {
        return v.clone();
    }
    let mut sent: Vec<Value> = Vec::new();
    let mut why: HashMap<String, String> = HashMap::new();
    for (guide, label, body) in guides {
        match listings(&crate::store::artefact_path(body), id, now) {
            // The same guide registered under two addresses is sent once.
            Ok(list) if !list.is_empty() && !sent.iter().any(|g| same_listings(&g["entries"], &list)) => {
                sent.push(json!({ "guide": guide, "name": label, "entries": list }));
            }
            Ok(_) => {}
            Err(e) => { why.insert(label.clone(), e); }
        }
    }
    let v = json!({ "id": id, "guides": sent, "why": why });
    if kept.len() >= ANSWERS_KEPT {
        kept.remove(0);
    }
    kept.push((stamp, v.clone()));
    v
}

/// `POST /v1/guide_listings` `{"id"}`: that channel's programmes from every guide that has them, so a
/// television can show a newly chosen guide at once.
pub async fn route(State(state): State<Arc<AppState>>, Extension(session): Extension<Session>, body: Bytes) -> Response {
    let id = serde_json::from_slice::<Value>(&body).ok().and_then(|v| v["id"].as_str().map(|s| s.trim().to_string())).unwrap_or_default();
    if id.is_empty() || id.len() > 200 {
        return session.sealed_reason(StatusCode::BAD_REQUEST, "'id' must name one guide channel");
    }
    let guides = guides(&state);
    let now = state.wall_ms();
    let shown = id.clone();
    let reply = tokio::task::spawn_blocking(move || answer(&guides, &id, now)).await;
    match reply {
        Ok(v) => {
            let n: usize = v["guides"].as_array().into_iter().flatten().filter_map(|g| g["entries"].as_array()).map(Vec::len).sum();
            state.push_job(&format!("TV guide listings sent for {shown}: {n} programme(s)"));
            session.sealed_json(StatusCode::OK, &v)
        }
        Err(e) => session.sealed_reason(StatusCode::INTERNAL_SERVER_ERROR, &format!("the guides could not be read ({e})")),
    }
}

fn same_listings(sent: &Value, list: &[Value]) -> bool {
    sent.as_array().is_some_and(|s| s.len() == list.len()
        && s.iter().zip(list).all(|(a, b)| a["startTime"] == b["startTime"] && a["title"] == b["title"]))
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::household::TempDir;

    pub const NOW: i64 = 1_798_027_200_000; // 23 Dec 2026, 12:00 UTC

    /// A guide with one full channel, one listed with nothing, and one that ended yesterday.
    pub const XML: &str = r#"<tv>
<channel id="sky.1195"><display-name>MysteryX</display-name></channel>
<channel id="mysteryx.uk"><display-name>Mystery X</display-name></channel>
<channel id="old.uk"><display-name>Old</display-name></channel>
<programme channel="sky.1195" start="20261223110000 +0000" stop="20261223123000 +0000"><title>Vera</title></programme>
<programme channel="sky.1195" start="20261223123000 +0000" stop="20261223140000 +0000"><title>Lewis</title></programme>
<programme channel="sky.1195" start="20261201123000 +0000" stop="20261201140000 +0000"><title>Long gone</title></programme>
<programme channel="old.uk" start="20261222090000 +0000" stop="20261222100000 +0000"><title>Yesterday</title></programme>
</tv>"#;

    /// [`XML`] as it would be sent today. A route goes by the clock on the wall and leaves out what ended over a
    /// week ago, so programmes with a date written here pass for a week and fail from then on (31 Dec 2026).
    fn dated(now: i64) -> String {
        let day = |ms: i64| chrono::DateTime::from_timestamp_millis(ms).unwrap().format("%Y%m%d").to_string();
        XML.replace("20261223", &day(now)).replace("20261222", &day(now - 86_400_000)).replace("20261201", &day(now - 22 * 86_400_000))
    }

    pub fn guide_at(dir: &Path, name: &str, xml: &str) -> Guide {
        let body = dir.join(name);
        std::fs::write(&body, xml).unwrap();
        crate::guide_parse::write_parsed(&body, "g1", &crate::store::artefact_path(&body)).unwrap();
        (format!("g-{name}"), name.to_string(), body)
    }

    /// Registers and stores a guide as a television's guide would be, already read.
    pub async fn hold_guide(state: &AppState, id: &str, name: &str, xml: &str) {
        state.guides.register(vec![crate::guide_store::Source {
            id: id.into(), name: name.into(), url: "http://guide.example/x.xml".into(), refresh_minutes: 1440, ..Default::default()
        }]).await.map_err(|r| r.reason).unwrap();
        let key = crate::guide_store::guide_key(id);
        state.stores.guide.put_bytes(&key, xml.as_bytes(), Default::default()).await.map_err(|r| r.reason).unwrap();
        let body = state.stores.guide.path_of(&key);
        crate::guide_parse::write_parsed(&body, id, &crate::store::artefact_path(&body)).unwrap();
    }

    /// Chosen on the page, refused when no guide has it, handed to a television that asks.
    #[tokio::test]
    async fn a_guide_is_chosen_on_the_page_and_its_programmes_are_sent() {
        use axum::body::{to_bytes, Body};
        use axum::http::Request;
        use tower::ServiceExt;
        let dir = TempDir::new();
        let mut config = crate::state::test_config();
        config.data_dir = dir.0.clone();
        let state = Arc::new(crate::state::test_state(config));
        hold_guide(&state, "src-1", "Resoluted", &dated(state.wall_ms())).await;
        state.lineup.report_channels(serde_json::from_value(json!([{ "id": "mx", "name": "Mystery X", "epgId": "mysteryx.uk" }])).unwrap()).unwrap();
        let app = crate::router(state.clone());
        let send = |guide: &str| app.clone().oneshot(Request::builder().method("POST").uri("/ui/channel_guide")
            .header("host", "ha.local:8765").header("origin", "http://ha.local:8765").header("content-type", "application/json")
            .extension(axum::extract::ConnectInfo("127.0.0.1:8765".parse::<std::net::SocketAddr>().unwrap()))
            .body(Body::from(json!({ "channelId": "mx", "guide": guide }).to_string())).unwrap());
        let etag = state.lineup.overrides_etag();
        let r = send("sky.1195").await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        let said: Value = serde_json::from_slice(&to_bytes(r.into_body(), 1 << 16).await.unwrap()).unwrap();
        assert!(said["message"].as_str().unwrap().starts_with("Mystery X now shows MysteryX from Resoluted"), "{said}");
        assert_eq!(state.lineup.get_override("mx").unwrap().epg_id.as_deref(), Some("sky.1195"));
        assert_ne!(state.lineup.overrides_etag(), etag, "the televisions are told");

        assert!(!send("nobody.uk").await.unwrap().status().is_success(), "no guide has it");
        assert_eq!(state.lineup.get_override("mx").unwrap().epg_id.as_deref(), Some("sky.1195"), "and what was chosen stays");

        let session = Session { secret: [7; 32] };
        let r = route(State(state.clone()), Extension(session), json!({ "id": "sky.1195" }).to_string().into()).await;
        let sealed = to_bytes(r.into_body(), 1 << 20).await.unwrap();
        let sent: Value = serde_json::from_slice(&companion_protocol::seal::open(&sealed, &[7; 32]).unwrap()).unwrap();
        assert_eq!(sent["guides"][0]["guide"], "src-1");
        assert!(!sent["guides"][0]["entries"].as_array().unwrap().is_empty());

        assert_eq!(send("").await.unwrap().status(), StatusCode::OK);
        assert!(state.lineup.get_override("mx").and_then(|row| row.epg_id).is_none_or(|id| id.is_empty()), "automatic again");
    }

    #[test]
    fn a_choice_says_what_it_holds_before_it_is_made() {
        let t = TempDir::new();
        let guides = [guide_at(&t.0, "Resoluted", XML), guide_at(&t.0, "SimplyVPS", XML)];
        let all = choices(&guides, NOW);
        let find = |id: &str| all["channels"].as_array().unwrap().iter().find(|c| c["id"] == id).unwrap().clone();
        assert_eq!(all["channels"].as_array().unwrap().len(), 3, "a channel two guides hold is offered once");
        let full = find("sky.1195");
        assert_eq!(full["guides"], json!(["Resoluted", "SimplyVPS"]));
        assert_eq!((full["now"]["title"].as_str(), full["next"]["title"].as_str()), (Some("Vera"), Some("Lewis")));
        assert_eq!(find("mysteryx.uk")["n"], 0, "listed by the guide, with no programmes");
        assert_eq!(find("old.uk")["n"], 0, "nothing from now on is nothing to show");
        assert!(describe(&guides, "mysteryx.uk", NOW).unwrap().contains("no programmes"));
        assert!(describe(&guides, "sky.1195", NOW).unwrap().contains("straight away"));
        assert!(describe(&guides, "nobody.uk", NOW).is_err());
    }

    #[test]
    fn a_guide_not_read_yet_is_offered_without_claiming_it_is_empty() {
        let t = TempDir::new();
        let body = t.0.join("New");
        std::fs::write(&body, XML).unwrap();
        let all = choices(&[("g".into(), "New".into(), body)], NOW);
        assert_eq!(all["channels"].as_array().unwrap().len(), 3);
        assert!(all["channels"].as_array().unwrap().iter().all(|c| c.get("n").is_none()));
    }

    #[test]
    fn a_television_is_sent_one_channel_from_a_week_back() {
        let t = TempDir::new();
        let (_, _, body) = guide_at(&t.0, "Resoluted", XML);
        let artefact = crate::store::artefact_path(&body);
        let list = listings(&artefact, "sky.1195", NOW).unwrap();
        assert_eq!(list.iter().map(|e| e["title"].as_str().unwrap()).collect::<Vec<_>>(), ["Vera", "Lewis"]);
        assert_eq!(listings(&artefact, "SKY.1195", NOW).unwrap().len(), 2, "whatever its capitals");
        assert!(listings(&artefact, "mysteryx.uk", NOW).unwrap().is_empty());
        assert!(listings(&t.0.join("nothing"), "sky.1195", NOW).unwrap_err().contains("not been read"));
    }

    #[test]
    fn the_summary_is_made_again_for_a_newer_guide_and_when_its_names_run_out() {
        let t = TempDir::new();
        let (_, _, body) = guide_at(&t.0, "Resoluted", XML);
        let artefact = crate::store::artefact_path(&body);
        assert_eq!(held_in(&artefact, NOW).unwrap()["sky.1195"].soon.len(), 2);
        assert!(held_in(&artefact, NOW + REMAKE_AFTER_MS).unwrap()["sky.1195"].soon.is_empty(), "both programmes are over by then");
        std::thread::sleep(std::time::Duration::from_millis(1100));
        guide_at(&t.0, "Resoluted", &XML.replace("Vera", "Endeavour"));
        assert_eq!(held_in(&artefact, NOW).unwrap()["sky.1195"].soon[0].2, "Endeavour");
    }
}
