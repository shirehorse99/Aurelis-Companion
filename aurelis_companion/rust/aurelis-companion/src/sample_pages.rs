//! The Companion's pages for a made-up house, written to a folder so they can be looked at in a browser
//! before a release: light and dark, a desk's width and a phone's. Nothing here comes from a real house.
//!
//! `SAMPLE_PAGES=/some/folder cargo test -p aurelis-companion writes_sample_pages -- --ignored`

use crate::ai_jobs::{AttemptOutcome, AttemptRecord, JobState, JobSummary};
use crate::dvr::{RecordingEntry, RecordingPlace};
use crate::lineup::ChannelQuery;
use crate::state::{test_config, test_state, AppState, DeviceReachability, PageView};
use crate::status_page;
use serde_json::json;
use std::sync::Arc;

const MIN: i64 = 60_000;

fn recording(now: i64, id: &str, title: &str, channel: &str, from: i64, mins: i64, status: &str, mb: u64) -> RecordingEntry {
    serde_json::from_value(json!({
        "id": id, "channelId": id, "channelName": channel, "title": title, "streamUrl": "http://example.invalid/1.ts",
        "scheduledStartMs": now + from * MIN, "scheduledEndMs": now + (from + mins) * MIN,
        "status": status, "scheduledByDevice": "Lounge", "createdAtMs": now, "bytesWritten": mb * 1024 * 1024,
    }))
    .unwrap()
}

fn job(now: i64, label: &str, state: JobState, mins: i64, provider: Option<&str>, reason: Option<&str>) -> JobSummary {
    JobSummary {
        id: "0".repeat(32),
        state,
        label: label.into(),
        cache_key: String::new(),
        queued_at_ms: (now - mins * MIN) as u64,
        provider: provider.map(Into::into),
        reason: reason.map(Into::into),
    }
}

fn a_busy_house(state: &AppState) -> PageView {
    state.set_pairing(true, Some("a1b2c3".into()), None);
    for name in ["Lounge", "Bedroom", "Box room", "Kitchen"] {
        state.see_device(name.into(), name.into(), None);
    }
    let mut v = state.page_view();
    let now = v.now_ms;
    for (i, d) in v.devices.iter_mut().enumerate() {
        d.reachability = if i == 3 { DeviceReachability::NoReply } else { DeviceReachability::Online };
        d.last_seen_ms = now - i as i64 * 47 * MIN;
        d.last_lineup_sync_ms = (i != 2).then_some(now - 9 * MIN);
        d.synced_lineup_etag = (i != 2).then(|| if i == 1 { "older".into() } else { v.lineup_etag.clone() });
    }
    let mut fetching = recording(now, "a", "New: Midsomer Murders", "ITV1", -700, 120, "recording", 2_260);
    fetching.download = serde_json::from_value(json!({ "gotMs": 44 * MIN })).ok();
    let mut waiting = recording(now, "b", "Ella Bella Bingo", "TG4", -300, 10, "scheduled", 0);
    waiting.download = serde_json::from_value(json!({ "gotMs": 0, "note": "the provider's server is not answering" })).ok();
    let mut partial = recording(now, "c", "New: Midsomer Murders", "ITV1 Wales", -640, 120, "partial", 3_113);
    partial.failure_reason = Some("1 stream drop, 1620 s missing; last: the Companion restarted while recording".into());
    let mut failed = recording(now, "d", "Entertainment News on 5", "5", -200, 5, "failed", 0);
    failed.failure_reason = Some("the provider could not be reached: error sending request: client error (Connect): tcp connect error: No route to host (os error 113)".into());
    let mut kept = recording(now, "e", "New: 24 Hours in Police Custody", "Channel 4", -900, 60, "finished", 1_865);
    kept.protected = true;
    v.dvr_recordings = vec![fetching, waiting, partial, failed, kept, recording(now, "f", "Uncanny", "BBC 2 Wales", 840, 60, "scheduled", 0), recording(now, "g", "The Nine O'Clock Film", "Film4", -30, 110, "recording", 640)];
    v.dvr_recordings.extend((0..6).map(|i| recording(now, &format!("x{i}"), "Vera", "ITV3", -1500 - i * 1440, 120, "finished", 2_900)));
    let place = |path: &str, own: bool, free: u64, used: u64, n: usize, problem: Option<&str>| RecordingPlace {
        path: path.into(), name: "x".into(), disk_total_mb: None, own, free_mb: Some(free), used_mb: used, limit_mb: None, recordings: n, problem: problem.map(Into::into),
    };
    v.dvr_places = vec![place("/data/recordings", true, 14_700, 9_800, 9, None), place("/media/usb/recordings", false, 412_000, 88_000, 31, None)];
    v.ai_jobs = vec![
        job(now, "copy-desk", JobState::Queued, 2, None, None),
        job(now, "news", JobState::Queued, 4, None, Some("waiting for a free provider until 11:40")),
        job(now, "tv-times", JobState::Queued, 31, None, None),
        job(now, "sport-facts", JobState::Running, 37, Some("openrouter"), None),
        job(now, "copy-desk", JobState::Done, 43, Some("groq"), None),
        job(now, "copy-desk", JobState::Done, 44, Some("cohere"), None),
        job(now, "sport-ledger", JobState::Done, 46, Some("openrouter"), None),
        job(now, "movie-critic-rail", JobState::Failed, 80, Some("glm"), Some("every provider refused: HTTP 429")),
    ];
    v.ai_refusals = vec![AttemptRecord { at_ms: (now - 80 * MIN) as u64, provider: "glm".into(), http_code: Some(429), detail: Some("Rate limit reached for requests".into()), free: true, outcome: AttemptOutcome::Failed }];
    v.jobs = (0..30).map(|i| (now - i * 9_000, format!("Betfair listMarketBook: HTTP 200 in {} ms", 70 + i))).collect();
    v.jobs.extend([
        (now - 2 * MIN, "AI job queued: copy-desk".to_string()),
        (now - 3 * MIN, "ai runner: groq for 'copy-desk': answered (HTTP 200)".to_string()),
        (now - 9 * MIN, "lineup: saved 2 channels from the editor".to_string()),
        (now - 90 * MIN, "Guide Example TV: downloaded".to_string()),
        (now - 200 * MIN, "dvr: 'Pointless' removed from the status page".to_string()),
    ]);
    v.guides = vec![
        ("g4bab17817bf6bb2d78aca194891834b3".into(), "Example TV".into(), "parsed 33530 programmes in 1 s".into()),
        ("ga16ecd493259a70326f5d0e4ea184d21".into(), "Example TV".into(), "parsed 33419 programmes in 1 s".into()),
        ("gc6ab87454dbdd28df8584fda193f69ac".into(), "Second provider".into(), "not parsed: needs 1290 MB free, 850 MB free".into()),
    ];
    v.broadcasters.asked = true;
    v.broadcasters.radio_times = 31;
    v.broadcasters.fetched_ahead = 212;
    for (i, s) in v.broadcasters.sites.iter_mut().enumerate() {
        s.programmes = [0, 48, 9, 1_204][i];
        s.pictures = [0, 41, 9, 1_120][i];
        s.read_at = (i != 0).then_some(now - 12 * MIN);
        s.left_alone = (i == 0).then(|| (now + 190 * MIN, "HTTP 403: <html><body>Forbidden</body></html>".into()));
    }
    v.lineup_channels_count = 5_412;
    v.lineup_overrides_count = 318;
    v
}

#[tokio::test]
#[ignore = "writes pages to look at; name a folder in SAMPLE_PAGES"]
async fn writes_sample_pages() {
    let Some(folder) = std::env::var_os("SAMPLE_PAGES").map(std::path::PathBuf::from) else { return };
    let state = Arc::new(test_state(test_config()));
    let channels: Vec<_> = [("BBC One", "UK"), ("BBC Two", "UK"), ("ITV1", "UK"), ("Channel 4", "UK"), ("Sky Sports Main Event", "SPORT"), ("Darts 1", "SPORT_EXTRA"), ("Darts 2", "SPORT_EXTRA")]
        .iter()
        .enumerate()
        .map(|(i, (name, group))| json!({ "id": format!("ch{i}"), "name": name, "countryCode": "GB", "aurelisCategory": group, "channelNumber": 101 + i, "sportsExtraGroup": if *group == "SPORT_EXTRA" { Some("Darts") } else { None } }))
        .collect();
    state.lineup.report_channels(serde_json::from_value(json!(channels)).unwrap()).unwrap();
    let busy = a_busy_house(&state);
    let new = test_state(test_config());
    new.set_pairing(false, None, Some("ABCD2345".into()));
    let table = ChannelQuery::default();
    let pages = [
        ("index.html", status_page::render(&busy, true)),
        ("network.html", status_page::render(&busy, false)),
        ("new.html", status_page::render(&new.page_view(), true)),
        ("lineup", crate::lineup_tv::render(&busy, &state.lineup, true, &crate::lineup_tv::page_query(""))),
        ("table", status_page::render_lineup(&busy, &state.lineup, true, &table)),
        ("sports-extra", crate::sports_extra_page::render(&busy, &state.lineup, true, "SPORT_EXTRA")),
        ("diagnostics", crate::diagnostics_page::render(&crate::diagnostics::run_diagnostics(&state, &state.diagnostics).await)),
        ("ai-models", crate::ai_models::render(&state.ai_models, state.wall_ms())),
        ("sources", crate::sources_ui::sample_page()),
    ];
    std::fs::create_dir_all(&folder).unwrap();
    for (name, html) in pages {
        std::fs::write(folder.join(name), html).unwrap();
    }
}
