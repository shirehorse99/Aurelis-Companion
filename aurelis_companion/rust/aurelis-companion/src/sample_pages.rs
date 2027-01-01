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

pub fn job(now: i64, label: &str, state: JobState, mins: i64, provider: Option<&str>, reason: Option<&str>) -> JobSummary {
    JobSummary {
        id: "0".repeat(32),
        state,
        label: label.into(),
        cache_key: String::new(),
        queued_at_ms: (now - mins * MIN) as u64,
        provider: provider.map(Into::into),
        reason: reason.map(Into::into),
        finished_at_ms: (state == JobState::Done).then_some((now - (mins - 1) * MIN) as u64),
    }
}

pub fn a_busy_house(state: &AppState) -> PageView {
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
    kept.advert_breaks = serde_json::from_value(json!({ "at": "912000-1118000,2010000-2221000" })).ok();
    let mut cut = recording(now, "h", "New: Midsomer Murders", "ITV1", -900, 120, "finished", 5_310);
    cut.download = serde_json::from_value(json!({ "gotMs": 93 * MIN, "adverts": { "breaks": 3, "removedMs": 32 * MIN, "beforeMs": 5 * MIN, "afterMs": 6 * MIN, "lengthMs": 93 * MIN } })).ok();
    v.dvr_recordings = vec![fetching, waiting, partial, failed, kept, cut, recording(now, "f", "Uncanny", "BBC 2 Wales", 840, 60, "scheduled", 0), recording(now, "g", "The Nine O'Clock Film", "Film4", -30, 110, "recording", 640)];
    v.dvr_recordings.extend((0..6).map(|i| recording(now, &format!("x{i}"), "Vera", "ITV3", -1500 - i * 1440, 120, "finished", 2_900)));
    let place = |path: &str, own: bool, free: u64, used: u64, n: usize, problem: Option<&str>| RecordingPlace {
        path: path.into(), name: "x".into(), disk_total_mb: None, own, free_mb: Some(free), used_mb: used, limit_mb: None, recordings: n, problem: problem.map(Into::into),
    };
    v.update_hold.holding = true;
    v.dvr_places = vec![place("/data/recordings", true, 14_700, 9_800, 9, None), place("/media/usb/recordings", false, 412_000, 88_000, 31, None)];
    v.ai_jobs = vec![
        job(now, "copy-desk", JobState::Queued, 2, None, None),
        job(now, "news", JobState::Queued, 4, None, Some("waiting for a free provider until 11:40")),
        job(now, "tv-times", JobState::Queued, 31, None, None),
        job(now, "sport-facts", JobState::Running, 37, Some("openrouter"), None),
        job(now, "copy-desk", JobState::Done, 43, Some("groq"), None),
        job(now, "copy-desk", JobState::Done, 44, Some("cohere"), None),
        job(now, "sport-ledger", JobState::Done, 46, Some("openrouter"), None),
        job(now, "movie-critic-rail", JobState::Failed, 80, Some("glm"), Some("every provider refused; last cohere: HTTP 429: {\"error\":{\"message\":\"You are using a Trial key, which is limited to 1000 API calls / month. You can continue to use the Tr…")),
    ];
    v.ai_uncollected = Some((2, (now - 43 * MIN) as u64));
    v.ai_refusals = vec![AttemptRecord { at_ms: (now - 80 * MIN) as u64, provider: "glm".into(), http_code: Some(429), detail: Some("Rate limit reached for requests".into()), free: true, outcome: AttemptOutcome::Failed }];
    v.jobs = (0..30).map(|i| (now - i * 9_000, format!("Betfair listMarketBook: HTTP 200 in {} ms", 70 + i))).collect();
    v.jobs.extend([
        (now - 2 * MIN, "AI job queued: copy-desk".to_string()),
        (now - 3 * MIN, "ai runner: groq for 'copy-desk': answered (HTTP 200)".to_string()),
        (now - 9 * MIN, "lineup: saved 2 channels from the editor".to_string()),
        (now - 90 * MIN, "Guide Example TV: downloaded".to_string()),
        (now - 200 * MIN, "dvr: 'Pointless' removed from the status page".to_string()),
    ]);
    let guide = |id: &str, name: &str, parsed: &str, read: i64, trouble: Option<&str>, differs: Option<&str>| crate::guide_store::GuideRow {
        id: id.into(), name: name.into(), parsed: parsed.into(), every_minutes: 480, read_at_ms: Some(now - read * MIN),
        trouble: trouble.map(Into::into), differs: differs.map(Into::into),
    };
    v.guides = vec![
        guide("g4bab17817bf6bb2d78aca194891834b3", "Example TV", "parsed 33530 programmes in 1 s", 130, None, Some("the same login, over https")),
        guide("ga16ecd493259a70326f5d0e4ea184d21", "Example TV", "parsed 33419 programmes in 1 s", 1_400, Some("error sending request: client error (Connect): tcp connect error: No route to host (os error 113)"), Some("the same login, over http")),
        guide("gc6ab87454dbdd28df8584fda193f69ac", "Second provider", "not parsed: needs 1290 MB free, 850 MB free", 12, None, None),
    ];
    let read = |programmes: usize, channels: usize, ago: i64| crate::guide_pieces::Read { at: now - ago * MIN, programmes, channels, until: now + 7 * 1_440 * MIN };
    let failed = |why: &str| Some(crate::guide_pieces::Trouble { at: now - 4 * MIN, why: why.into() });
    v.pieces.aerials.insert("192.168.1.40".into(), crate::guide_pieces::Aerial {
        name: "HDHomeRun CONNECT".into(), listings: Some(read(652, 120, 25)), tables: Some(read(9_812, 176, 47)),
        tables_trouble: failed("a tuner is in use, and the guide waits until none is"), ..Default::default()
    });
    v.pieces.regions.insert(64_418, crate::guide_pieces::Region { name: "Wales".into(), days: (0..8).map(|d| (d * 86_400, read(4_342, 163, 300))).collect(), trouble: None });
    v.pieces.channels.insert("gc6ab87454dbdd28df8584fda193f69ac".into(), crate::guide_pieces::Channels { held: (0..1_204).map(|n| (n, read(61, 1, 12))).collect(), trouble: None });
    v.sources = [("hdhomerun", "HDHomeRun CONNECT"), ("xtream", "Example TV"), ("xtream", "Second provider"), ("emby", "Films at home"), ("cctv", "Drive"), ("unifi-protect", "Front door"), ("dahua", "Garage")]
        .map(|(kind, name)| crate::sources_ui::Listed { kind: kind.into(), name: name.into() }).into();
    v.broadcasters.asked = true;
    v.broadcasters.radio_times = 31;
    v.broadcasters.fetched_ahead = 212;
    for (i, s) in v.broadcasters.sites.iter_mut().enumerate() {
        s.programmes = [0, 48, 1_204, 163, 25][i];
        s.pictures = [0, 41, 1_120, 163, 25][i];
        s.read_at = (i != 0).then_some(now - 12 * MIN);
        s.left_alone = (i == 0).then(|| (now + 190 * MIN, "HTTP 403: <html><body>Forbidden</body></html>".into()));
    }
    let kept = |id: &str, title: &str, channel: &str, days: i64, place: &str, gb: u64| json!({
        "id": id, "title": title, "channel": channel, "startMs": now - days * 1_440 * MIN, "status": if id == "u3" { "partial" } else { "finished" },
        "bytes": gb << 30, "place": place, "folder": if place == "network" { Some("Recordings on nas") } else { None }, "keep": id == "u2",
    });
    let shared = [kept("n1", "New: Vera", "ITV3", 1, "network", 5), kept("n2", "The Repair Shop", "BBC One", 6, "network", 3)];
    let own: Vec<_> = (1..9).map(|i| kept(&format!("u{i}"), ["Silo", "Shetland", "Grand Designs", "Inside the Factory"][i as usize % 4], "Channel 4", i * 3, "usb", 4)).collect();
    v.box_recordings = vec![
        crate::box_recordings::sample("Lounge", now - 20_000, json!([&shared[..], &own[..]].concat()), &["u1"], &[("u3", "the USB drive is not connected")]),
        crate::box_recordings::sample("Bedroom", now - 200 * MIN, json!(shared), &[], &[]),
    ];
    v.lineup_channels_count = 5_412;
    v.lineup_overrides_count = 318;
    v
}

/// An XMLTV time in UTC.
fn xmltv_time(ms: i64) -> String {
    let (days, secs) = (ms.div_euclid(86_400_000), ms.rem_euclid(86_400_000) / 1000);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}{m:02}{d:02}{:02}{:02}{:02} +0000", secs / 3600, secs / 60 % 60, secs % 60)
}

#[tokio::test]
#[ignore = "writes pages to look at; name a folder in SAMPLE_PAGES"]
async fn writes_sample_pages() {
    let Some(folder) = std::env::var_os("SAMPLE_PAGES").map(std::path::PathBuf::from) else { return };
    let state = Arc::new(test_state(test_config()));
    let channels: Vec<_> = [("BBC One", "UK"), ("BBC Two", "UK"), ("ITV1", "UK"), ("Channel 4", "UK"), ("Sky Sports Main Event", "SPORT"), ("Darts 1", "SPORT_EXTRA"), ("Darts 2", "SPORT_EXTRA")]
        .iter()
        .enumerate()
        .map(|(i, (name, group))| json!({ "id": format!("ch{i}"), "epgId": (i == 1).then_some("bbc2.uk"), "name": name, "countryCode": "GB", "aurelisCategory": group, "channelNumber": 101 + i, "sportsExtraGroup": if *group == "SPORT_EXTRA" { Some("Darts") } else { None } }))
        .collect();
    state.lineup.report_channels(serde_json::from_value(json!(channels)).unwrap()).unwrap();
    crate::lineup::sample_to_sort(&state.lineup);
    let busy = a_busy_house(&state);
    let mut xml = String::from("<tv>");
    for (id, name, titles) in [("bbc1.uk", "BBC One", ["Bargain Hunt", "BBC News at One"]), ("BBCOne.london", "BBC One London HD", ["Bargain Hunt", "BBC News at One"]), ("bbc2.uk", "BBC Two", ["Politics Live", "Impossible"]), ("itv1.uk", "ITV1", ["This Morning", "Loose Women"]), ("c4.uk", "Channel 4", ["Countdown", "A Place in the Sun"])] {
        xml.push_str(&format!("<channel id=\"{id}\"><display-name>{name}</display-name></channel>"));
        for (i, title) in titles.iter().enumerate() {
            let from = state.wall_ms() + (i as i64 * 60 - 20) * MIN;
            xml.push_str(&format!("<programme channel=\"{id}\" start=\"{}\" stop=\"{}\"><title>{title}</title></programme>", xmltv_time(from), xmltv_time(from + 60 * MIN)));
        }
    }
    xml.push_str("<channel id=\"empty.uk\"><display-name>BBC One Wales</display-name></channel>");
    for i in 0..200 { xml.push_str(&format!("<channel id=\"x{i}.uk\"><display-name>Shopping {i}</display-name></channel>")); }
    xml.push_str("</tv>");
    state.lineup.set_override(serde_json::from_value(json!({ "channelId": "ch2", "epgId": "itv1.uk" })).unwrap()).unwrap();
    state.lineup.set_override(serde_json::from_value(json!({ "channelId": "ch3", "epgId": "empty.uk" })).unwrap()).unwrap();
    crate::guide_listings::tests::hold_guide(&state, "src-1", "Example TV", &xml).await;
    let guide_list = crate::guide_listings::choices(&crate::guide_listings::guides(&state), state.wall_ms()).to_string();
    let new = test_state(test_config());
    new.set_pairing(false, None, Some("ABCD2345".into()));
    let table = ChannelQuery::default();
    let pages = [
        ("index.html", status_page::render(&busy, true)),
        ("network.html", status_page::render(&busy, false)),
        ("new.html", status_page::render(&new.page_view(), true)),
        ("lineup", crate::lineup_tv::render(&busy, &state.lineup, true, &crate::lineup_tv::page_query(""))),
        ("to-sort", crate::lineup_tv::render(&busy, &state.lineup, true, &crate::lineup_tv::page_query("list=to-sort"))),
        ("table", status_page::render_lineup(&busy, &state.lineup, true, &table)),
        ("sports-extra", crate::sports_extra_page::render(&busy, &state.lineup, true, "SPORT_EXTRA")),
        ("diagnostics", crate::diagnostics_page::render(&crate::diagnostics::run_diagnostics(&state, &state.diagnostics).await, &state.dvr.list())),
        ("ai-models", crate::ai_models::render(&state.ai_models, state.wall_ms())),
        ("sources", crate::sources_ui::sample_page()),
    ];
    std::fs::create_dir_all(&folder).unwrap();
    for (name, html) in pages {
        std::fs::write(folder.join(name), html).unwrap();
    }
    std::fs::create_dir_all(folder.join("ui")).unwrap();
    std::fs::write(folder.join("ui/guide_channels"), guide_list).unwrap();
}

/// The Channels page to click about in: `SERVE_PAGES=8799 cargo test -p aurelis-companion serves_a_made_up_house -- --ignored`,
/// then open http://127.0.0.1:8799/lineup. `LINEUP=<file>` takes the channels from a `/v1/lineup/channels` answer
/// instead. Nothing leaves this computer and no television hears of it. Stops after ten minutes.
#[tokio::test]
#[ignore = "serves pages to try; name a port in SERVE_PAGES"]
async fn serves_a_made_up_house() {
    let Some(port) = std::env::var("SERVE_PAGES").ok().and_then(|p| p.parse::<u16>().ok()) else { return };
    let dir = crate::household::TempDir::new();
    let mut config = test_config();
    config.data_dir = dir.0.clone();
    let state = Arc::new(test_state(config));
    let channels = std::env::var_os("LINEUP").map_or_else(
        || json!([{ "id": "bbc1", "name": "BBC One", "countryCode": "GB", "aurelisCategory": "ENTERTAINMENT" }, { "id": "news", "name": "Sky News", "countryCode": "GB", "aurelisCategory": "NEWS" }]),
        |file| serde_json::from_slice::<serde_json::Value>(&std::fs::read(file).unwrap()).unwrap()["channels"].take(),
    );
    state.lineup.report_channels(serde_json::from_value(channels).unwrap()).unwrap();
    crate::lineup::sample_to_sort(&state.lineup);
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await.unwrap();
    let served = axum::serve(listener, crate::router(state).into_make_service_with_connect_info::<std::net::SocketAddr>());
    let _ = tokio::time::timeout(std::time::Duration::from_secs(600), async { served.await }).await;
}
