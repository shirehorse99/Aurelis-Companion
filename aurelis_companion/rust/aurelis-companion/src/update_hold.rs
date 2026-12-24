//! Keeps restarts away from recordings (owner, 24 Dec 2026: "recordings need to stop HA reboots also
//! until finished").
//!
//! Between 14 and 23 Dec 2026 Home Assistant itself restarted twenty times on the owner's computer, and
//! no recording noticed: the Companion runs beside it. What stopped the Companion was its own updates,
//! which Home Assistant installs by itself. So while something is being recorded or downloaded, or a
//! recording is due within half an hour, the Companion's own "Auto update" is off, and it is put back
//! afterwards. An app may change that about itself and nothing about the computer, so a restart or an
//! update that a person starts cannot be refused. For those there is a sensor to look at or wait for,
//! `binary_sensor.aurelis_companion_recording`, and a notice in Home Assistant when an update that would
//! cut the recording is waiting to be pressed. What is cut off anyway is picked up again (`dvr.rs`).

use crate::dvr::{RecordingEntry, RecordingStatus};
use crate::state::AppState;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// An update begun just before a recording would still be going when it starts.
const DUE_SOON_MS: i64 = 30 * 60_000;
const LOOK_EVERY: Duration = Duration::from_secs(15);
/// Home Assistant forgets a sensor like this one when it restarts, so it is told again.
const TELL_EVERY_MS: i64 = 60_000;
const FILE: &str = "update_hold.json";
const SENSOR: &str = "binary_sensor.aurelis_companion_recording";
const NOTICE: &str = "aurelis_companion_recording";
/// The updates that restart the Companion, by the names Home Assistant gives them.
const WAITING: &str = "{{ states.update | selectattr('state', 'eq', 'on') | selectattr('attributes.title', 'defined') \
| map(attribute='attributes.title') | select('in', ['Home Assistant Operating System', 'Aurelis Companion']) | list | to_json }}";

/// What a restart would harm now.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Need {
    recording: Vec<String>,
    downloading: Vec<String>,
    /// Due within [`DUE_SOON_MS`].
    soon: Option<String>,
    /// When the last of what is being recorded ends.
    until_ms: Option<i64>,
    /// The next recording, however far off.
    next: Option<(String, i64)>,
}

impl Need {
    pub fn of(recordings: &[RecordingEntry], now: i64) -> Need {
        let name = |e: &RecordingEntry| format!("{} on {}", e.title, e.channel_name);
        let under_way = |download: bool| recordings.iter().filter(move |e| e.status == RecordingStatus::Recording && e.download.is_some() == download);
        // A waiting download is not held for: it may wait for days, and starting again costs it nothing.
        let next = recordings.iter()
            .filter(|e| e.status == RecordingStatus::Scheduled && e.download.is_none() && e.scheduled_end_ms > now)
            .min_by_key(|e| e.scheduled_start_ms);
        Need {
            recording: under_way(false).map(name).collect(),
            downloading: under_way(true).map(name).collect(),
            soon: next.filter(|e| e.scheduled_start_ms <= now + DUE_SOON_MS).map(name),
            until_ms: under_way(false).map(|e| e.scheduled_end_ms).max(),
            next: next.map(|e| (name(e), e.scheduled_start_ms)),
        }
    }

    pub fn holds(&self) -> bool {
        !self.recording.is_empty() || !self.downloading.is_empty() || self.soon.is_some()
    }

    fn sensor(&self) -> Value {
        let time = |ms: i64| crate::guide_store::iso_utc(ms);
        json!({
            "state": if self.holds() { "on" } else { "off" },
            "attributes": {
                "friendly_name": "Aurelis Companion recording",
                "device_class": "running",
                "icon": "mdi:record-rec",
                "recording": self.recording,
                "downloading": self.downloading,
                "until": self.until_ms.map(time),
                "next_recording": self.next.as_ref().map(|(name, _)| name),
                "next_recording_at": self.next.as_ref().map(|(_, at)| time(*at)),
            }
        })
    }

    /// What to say beside `waiting` updates, or None when no recording would be cut. A download carries on.
    fn notice(&self, waiting: &[String]) -> Option<String> {
        if waiting.is_empty() {
            return None;
        }
        let doing = match (&self.recording[..], &self.soon) {
            ([], None) => return None,
            ([], Some(soon)) => format!("is about to record {soon}"),
            (now, _) => format!("is recording {}", now.join(" and ")),
        };
        Some(format!(
            "The Companion {doing}. Installing the update for {} now would leave a gap in it, so please wait until it has finished. This message goes by itself then.",
            waiting.join(" and "),
        ))
    }
}

/// Home Assistant's Supervisor, asked only about this app itself.
pub struct Supervisor {
    client: reqwest::Client,
    base: String,
    token: String,
}

impl Supervisor {
    /// None when the Companion does not run under Home Assistant.
    pub fn from_env() -> Option<Supervisor> {
        let token = std::env::var("SUPERVISOR_TOKEN").ok().filter(|t| !t.trim().is_empty())?;
        Some(Supervisor::at("http://supervisor", &token))
    }

    fn at(base: &str, token: &str) -> Supervisor {
        let client = reqwest::Client::builder().timeout(Duration::from_secs(10)).build().unwrap_or_else(|_| reqwest::Client::new());
        Supervisor { client, base: base.into(), token: token.into() }
    }

    async fn call(&self, request: reqwest::RequestBuilder) -> Result<Value, String> {
        let answer = request.bearer_auth(&self.token).send().await.map_err(|e| format!("no answer from the Supervisor: {}", e.without_url()))?;
        let status = answer.status();
        let body = answer.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(format!("the Supervisor answered {status}: {}", body.chars().take(200).collect::<String>()));
        }
        serde_json::from_str(&body).map_err(|e| format!("the Supervisor's answer could not be read: {e}"))
    }

    async fn auto_update(&self) -> Result<bool, String> {
        let info = self.call(self.client.get(format!("{}/addons/self/info", self.base))).await?;
        info["data"]["auto_update"].as_bool().ok_or_else(|| "the Supervisor did not say whether automatic updates are on".into())
    }

    async fn set_auto_update(&self, on: bool) -> Result<(), String> {
        let body = json!({ "auto_update": on }).to_string();
        let request = self.client.post(format!("{}/addons/self/options", self.base)).header("Content-Type", "application/json").body(body);
        self.call(request).await.map(|_| ())
    }
}

/// Written before automatic updates are switched off, so that a Companion that stops while holding
/// them still knows to put them back.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PutBack {
    since_ms: i64,
}

#[derive(Debug, Default, Clone, PartialEq)]
struct Held {
    put_back: Option<PutBack>,
    /// The Supervisor has confirmed that they are off.
    off: bool,
    /// The household keeps automatic updates off itself, so there is nothing to hold or put back.
    theirs: bool,
    problem: Option<String>,
}

/// For the Overview.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HoldView {
    pub holding: bool,
    pub problem: Option<String>,
}

pub struct UpdateHold {
    dir: PathBuf,
    held: Mutex<Held>,
}

impl UpdateHold {
    pub fn open(dir: &Path) -> UpdateHold {
        let put_back = std::fs::read(dir.join(FILE)).ok().and_then(|b| serde_json::from_slice(&b).ok());
        UpdateHold { dir: dir.into(), held: Mutex::new(Held { put_back, ..Held::default() }) }
    }

    fn now(&self) -> Held {
        self.held.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn set(&self, change: impl FnOnce(&mut Held)) {
        change(&mut self.held.lock().unwrap_or_else(|e| e.into_inner()));
    }

    pub fn view(&self) -> HoldView {
        let held = self.now();
        HoldView { holding: held.put_back.is_some() && held.off, problem: held.problem }
    }

    async fn step(&self, supervisor: &Supervisor, need: bool, now: i64) {
        let came = if need { self.hold(supervisor, now).await } else { self.put_back(supervisor).await };
        let problem = came.err();
        if let Some(why) = problem.as_ref().filter(|_| problem != self.now().problem) {
            eprintln!("updates: {} automatic updates: {why}; trying again", if need { "could not hold back" } else { "could not put back" });
        }
        self.set(|h| h.problem = problem);
    }

    async fn hold(&self, supervisor: &Supervisor, now: i64) -> Result<(), String> {
        let held = self.now();
        if held.off || held.theirs {
            return Ok(());
        }
        if held.put_back.is_none() {
            if !supervisor.auto_update().await? {
                self.set(|h| h.theirs = true);
                return Ok(());
            }
            let put_back = PutBack { since_ms: now };
            let bytes = serde_json::to_vec(&put_back).map_err(|e| e.to_string())?;
            crate::bundle_store::write_atomic(&self.dir, FILE, &bytes)?;
            self.set(|h| h.put_back = Some(put_back));
        }
        supervisor.set_auto_update(false).await?;
        self.set(|h| h.off = true);
        println!("updates: automatic updates of the Companion wait until nothing is being recorded");
        Ok(())
    }

    async fn put_back(&self, supervisor: &Supervisor) -> Result<(), String> {
        if self.now().put_back.is_some() {
            supervisor.set_auto_update(true).await?;
            match std::fs::remove_file(self.dir.join(FILE)) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(format!("{FILE} could not be deleted: {e}")),
                _ => println!("updates: nothing is being recorded, so automatic updates are on again"),
            }
        }
        self.set(|h| *h = Held::default());
        Ok(())
    }
}

/// What Home Assistant has been told, so that it is told again only when it should be.
#[derive(Default)]
struct Told {
    need: Option<Need>,
    at_ms: i64,
    /// None until the first look: an earlier run may have left its notice behind.
    notice: Option<Option<String>>,
}

async fn tell(state: &AppState, need: &Need, told: &mut Told, now: i64) {
    if told.need.as_ref() == Some(need) && (now - told.at_ms).abs() < TELL_EVERY_MS {
        return;
    }
    if state.ha.post_core(&format!("states/{SENSOR}"), &need.sensor()).await.is_err() {
        // Restarting, most likely. The next look tries again.
        return;
    }
    (told.need, told.at_ms) = (Some(need.clone()), now);

    let waiting: Vec<String> = if need.recording.is_empty() && need.soon.is_none() {
        Vec::new()
    } else {
        let Ok(answer) = state.ha.post_core("template", &json!({ "template": WAITING })).await else { return };
        serde_json::from_str(&answer).unwrap_or_default()
    };
    let notice = need.notice(&waiting);
    if told.notice.as_ref() == Some(&notice) {
        return;
    }
    let (service, body) = match &notice {
        Some(text) => ("create", json!({ "notification_id": NOTICE, "title": "Aurelis is recording", "message": text })),
        None => ("dismiss", json!({ "notification_id": NOTICE })),
    };
    if state.ha.post_core(&format!("services/persistent_notification/{service}"), &body).await.is_ok() {
        told.notice = Some(notice);
    }
}

/// Runs for as long as the Companion does. Without a Supervisor there are no automatic updates to hold,
/// but a Home Assistant elsewhere can still be told.
pub async fn run(state: Arc<AppState>, supervisor: Option<Supervisor>) {
    let mut told = Told::default();
    let mut tick = tokio::time::interval(LOOK_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        let now = state.wall_ms();
        let need = Need::of(&state.dvr.list(), now);
        if let Some(supervisor) = &supervisor {
            state.update_hold.step(supervisor, need.holds(), now).await;
        }
        tell(&state, &need, &mut told, now).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::{get, post};
    use axum::Router;

    const NOW: i64 = 1_800_000_000_000;
    const MIN: i64 = 60_000;

    fn entry(title: &str, status: &str, from: i64, to: i64) -> RecordingEntry {
        serde_json::from_value(json!({
            "id": title, "channelId": "c", "channelName": "ITV1", "title": title, "streamUrl": "http://x/1.ts",
            "scheduledStartMs": NOW + from * MIN, "scheduledEndMs": NOW + to * MIN, "status": status,
            "scheduledByDevice": "tv", "createdAtMs": 1,
        })).unwrap()
    }

    fn download(title: &str, status: &str) -> RecordingEntry {
        let mut e = entry(title, status, -700, -600);
        e.download = serde_json::from_value(json!({ "gotMs": 1 })).ok();
        e
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("aurelis-hold-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn what_is_held_for() {
        let holds = |e: RecordingEntry| Need::of(&[e], NOW).holds();
        assert!(holds(entry("now", "recording", -10, 50)));
        assert!(holds(entry("soon", "scheduled", 29, 90)));
        assert!(holds(download("fetching", "recording")), "its adverts are taken out under the same status");
        assert!(!holds(entry("tonight", "scheduled", 31, 90)));
        assert!(!holds(entry("missed", "scheduled", -90, -30)));
        assert!(!holds(download("waiting", "scheduled")), "it may wait for days");
        assert!(!holds(entry("done", "finished", -90, -30)) && !holds(entry("stopped", "cancelled", -9, 30)));

        let need = Need::of(&[entry("a", "recording", -10, 50), entry("b", "recording", -5, 80), download("c", "recording"), entry("d", "scheduled", 300, 360)], NOW);
        assert_eq!(need.until_ms, Some(NOW + 80 * MIN));
        let sensor = need.sensor();
        assert_eq!(sensor["state"], "on");
        assert_eq!(sensor["attributes"]["recording"], json!(["a on ITV1", "b on ITV1"]));
        assert_eq!(sensor["attributes"]["downloading"], json!(["c on ITV1"]));
        assert_eq!(sensor["attributes"]["next_recording"], "d on ITV1");
        assert_eq!(Need::default().sensor()["state"], "off");
    }

    #[test]
    fn a_notice_is_only_for_an_update_that_would_cut_a_recording() {
        let os = vec!["Home Assistant Operating System".to_string()];
        let need = Need::of(&[entry("Vera", "recording", -10, 50)], NOW);
        let text = need.notice(&os).unwrap();
        assert!(text.contains("is recording Vera on ITV1") && text.contains("Home Assistant Operating System"), "{text}");
        assert_eq!(need.notice(&[]), None);
        assert!(Need::of(&[entry("Vera", "scheduled", 10, 50)], NOW).notice(&os).unwrap().contains("is about to record Vera"));
        assert_eq!(Need::of(&[download("Vera", "recording")], NOW).notice(&os), None, "a download carries on");
    }

    /// A Supervisor holding one setting. `up` false: it answers 500.
    struct Fake {
        on: Mutex<bool>,
        up: Mutex<bool>,
        asked: Mutex<Vec<String>>,
    }

    async fn supervisor(on: bool) -> (Arc<Fake>, Supervisor) {
        let fake = Arc::new(Fake { on: Mutex::new(on), up: Mutex::new(true), asked: Mutex::default() });
        let (info, options) = (fake.clone(), fake.clone());
        let failed = || (axum::http::StatusCode::INTERNAL_SERVER_ERROR, "{\"result\":\"error\"}".to_string());
        let app = Router::new()
            .route("/addons/self/info", get(move || async move {
                if !*info.up.lock().unwrap() { return failed(); }
                (axum::http::StatusCode::OK, json!({ "result": "ok", "data": { "auto_update": *info.on.lock().unwrap() } }).to_string())
            }))
            .route("/addons/self/options", post(move |headers: axum::http::HeaderMap, body: String| async move {
                assert_eq!(headers["authorization"], "Bearer t");
                if !*options.up.lock().unwrap() { return failed(); }
                let asked: Value = serde_json::from_str(&body).unwrap();
                *options.on.lock().unwrap() = asked["auto_update"].as_bool().unwrap();
                options.asked.lock().unwrap().push(body);
                (axum::http::StatusCode::OK, "{\"result\":\"ok\",\"data\":{}}".to_string())
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (fake, Supervisor::at(&base, "t"))
    }

    #[tokio::test]
    async fn automatic_updates_wait_for_a_recording_and_come_back() {
        let dir = temp_dir("back");
        let (fake, sup) = supervisor(true).await;
        let hold = UpdateHold::open(&dir);
        hold.step(&sup, false, NOW).await;
        assert!(fake.asked.lock().unwrap().is_empty(), "nothing is recording, so nothing is touched");
        for _ in 0..3 { hold.step(&sup, true, NOW).await; }
        assert!(!*fake.on.lock().unwrap() && hold.view().holding);
        assert_eq!(fake.asked.lock().unwrap().len(), 1, "asked for once");
        for _ in 0..3 { hold.step(&sup, false, NOW).await; }
        assert!(*fake.on.lock().unwrap() && !hold.view().holding && !dir.join(FILE).exists());
        assert_eq!(fake.asked.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn a_companion_restarted_while_holding_still_puts_them_back() {
        let dir = temp_dir("restart");
        let (fake, sup) = supervisor(true).await;
        UpdateHold::open(&dir).step(&sup, true, NOW).await;
        let after = UpdateHold::open(&dir);
        after.step(&sup, true, NOW + MIN).await;
        assert!(!*fake.on.lock().unwrap() && after.view().holding, "still recording");
        after.step(&sup, false, NOW + 2 * MIN).await;
        assert!(*fake.on.lock().unwrap());
    }

    #[tokio::test]
    async fn a_household_that_keeps_them_off_finds_them_off() {
        let dir = temp_dir("theirs");
        let (fake, sup) = supervisor(false).await;
        let hold = UpdateHold::open(&dir);
        hold.step(&sup, true, NOW).await;
        hold.step(&sup, false, NOW).await;
        assert!(!*fake.on.lock().unwrap() && fake.asked.lock().unwrap().is_empty() && !hold.view().holding);
    }

    #[tokio::test]
    async fn a_supervisor_that_fails_is_asked_again_and_the_reason_kept() {
        let dir = temp_dir("fails");
        let (fake, sup) = supervisor(true).await;
        let hold = UpdateHold::open(&dir);
        *fake.up.lock().unwrap() = false;
        hold.step(&sup, true, NOW).await;
        assert!(!hold.view().holding && hold.view().problem.unwrap().contains("500"));
        *fake.up.lock().unwrap() = true;
        hold.step(&sup, true, NOW).await;
        assert_eq!(hold.view(), HoldView { holding: true, problem: None });
        *fake.up.lock().unwrap() = false;
        hold.step(&sup, false, NOW).await;
        assert!(dir.join(FILE).exists() && hold.view().problem.is_some(), "still to be put back");
        *fake.up.lock().unwrap() = true;
        hold.step(&sup, false, NOW).await;
        assert!(*fake.on.lock().unwrap() && !dir.join(FILE).exists());
    }

    #[tokio::test]
    async fn home_assistant_is_told_and_its_notice_goes_when_the_recording_ends() {
        let log: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
        let seen = log.clone();
        let app = Router::new().fallback(post(move |uri: axum::http::Uri, body: String| async move {
            seen.lock().unwrap().push((uri.path().to_string(), serde_json::from_str(&body).unwrap()));
            if uri.path() == "/api/template" { "[\"Aurelis Companion\"]" } else { "{}" }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut config = crate::state::test_config();
        config.hass_url = Some(format!("http://{}/api", listener.local_addr().unwrap()));
        config.hass_token = Some("t".into());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let state = crate::state::test_state(config);
        let (mut told, take) = (Told::default(), || std::mem::take(&mut *log.lock().unwrap()));
        let paths = |l: &[(String, Value)]| l.iter().map(|(p, _)| p.trim_start_matches("/api/").to_string()).collect::<Vec<_>>();

        tell(&state, &Need::default(), &mut told, NOW).await;
        assert_eq!(paths(&take()), ["states/binary_sensor.aurelis_companion_recording", "services/persistent_notification/dismiss"], "an earlier run may have left one");
        let need = Need::of(&[entry("Vera", "recording", -10, 50)], NOW);
        tell(&state, &need, &mut told, NOW).await;
        let sent = take();
        assert_eq!(paths(&sent), ["states/binary_sensor.aurelis_companion_recording", "template", "services/persistent_notification/create"]);
        assert_eq!(sent[0].1["state"], "on");
        assert!(sent[2].1["message"].as_str().unwrap().contains("Vera on ITV1"));
        tell(&state, &need, &mut told, NOW + 1_000).await;
        assert!(take().is_empty());
        tell(&state, &need, &mut told, NOW + TELL_EVERY_MS).await;
        assert_eq!(paths(&take()), ["states/binary_sensor.aurelis_companion_recording", "template"], "one dismissed by hand is not put back");
        tell(&state, &Need::default(), &mut told, NOW + 2 * TELL_EVERY_MS).await;
        assert_eq!(paths(&take()), ["states/binary_sensor.aurelis_companion_recording", "services/persistent_notification/dismiss"]);
    }
}
