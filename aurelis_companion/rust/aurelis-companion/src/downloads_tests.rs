use super::*;
use crate::dvr::ScheduleRequest;
use crate::state::{test_config, test_state};
use axum::response::IntoResponse;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

const MIN: i64 = 60_000;

/// Television with a clock in every packet, a tenth of a second apart.
fn television(ms: i64) -> Vec<u8> {
    television_from(ms, 0)
}

fn television_from(ms: i64, start_ticks: u64) -> Vec<u8> {
    (0..=ms / 100).flat_map(|i| {
        let t = (start_ticks + i as u64 * 9_000) % (1 << 33);
        let mut p = [0xffu8; TS_PACKET];
        p[..12].copy_from_slice(&[
            0x47, 0x01, 0x00, 0x20, 183, 0x10,
            (t >> 25) as u8, (t >> 17) as u8, (t >> 9) as u8, (t >> 1) as u8, ((t & 1) << 7) as u8 | 0x7e, 0,
        ]);
        // Something of its own in each packet, so that a wrong join shows.
        p[20..28].copy_from_slice(&(i as u64).to_be_bytes().map(|b| if b == 0x47 { 0 } else { b }));
        p
    }).collect()
}

#[derive(Clone, Copy, PartialEq)]
enum Manner {
    /// Sends it all, with its length, and any part of it that is asked for.
    Well,
    /// The first reply stops half-way; parts may be asked for.
    DropsOnce,
    /// The first reply stops half-way, and it always starts from the beginning.
    DropsOnceNoParts,
    /// Slowly, so that there is time to interrupt it.
    Slowly,
    Page,
    Gone,
    Refuses,
}

struct Provider {
    host: String,
    asked: Arc<AtomicU32>,
}

async fn provider(programme: Vec<u8>, manner: Manner) -> Provider {
    let asked = Arc::new(AtomicU32::new(0));
    let count = asked.clone();
    let programme = Arc::new(programme);
    let app = axum::Router::new().route("/timeshift.ts", axum::routing::get(move |headers: axum::http::HeaderMap| {
        let n = count.fetch_add(1, Ordering::SeqCst);
        let programme = programme.clone();
        async move {
            let from: usize = headers.get(header::RANGE).and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix("bytes=")?.strip_suffix('-')?.parse().ok()).unwrap_or(0);
            match manner {
                Manner::Page => return axum::response::Html("<html>".repeat(200)).into_response(),
                Manner::Gone => return StatusCode::NOT_FOUND.into_response(),
                Manner::Refuses => return StatusCode::FORBIDDEN.into_response(),
                _ => {}
            }
            let parts = manner != Manner::DropsOnceNoParts;
            if parts && from >= programme.len() {
                return StatusCode::RANGE_NOT_SATISFIABLE.into_response();
            }
            let from = if parts { from } else { 0 };
            let drops = n == 0 && matches!(manner, Manner::DropsOnce | Manner::DropsOnceNoParts);
            let upto = if drops { programme.len() / 2 + 77 } else { programme.len() };
            let piece = if manner == Manner::Slowly { 20_000 } else { 60_000 };
            let body = futures_util::stream::unfold(from, move |at| {
                let programme = programme.clone();
                async move {
                    if at >= upto { return None; }
                    if manner == Manner::Slowly { tokio::time::sleep(Duration::from_millis(20)).await; }
                    let to = (at + piece).min(upto);
                    Some((Ok::<_, std::io::Error>(axum::body::Bytes::copy_from_slice(&programme[at..to])), to))
                }
            });
            let status = if from > 0 { StatusCode::PARTIAL_CONTENT } else { StatusCode::OK };
            let range = format!("bytes {from}-");
            (status, [(header::CONTENT_TYPE, "video/mp2t".to_string()), (header::CONTENT_RANGE, range)], axum::body::Body::from_stream(body)).into_response()
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let host = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Provider { host, asked }
}

struct House {
    state: Arc<AppState>,
    dir: PathBuf,
}

impl Drop for House {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn house() -> House {
    let dir = std::env::temp_dir().join(format!("aurelis-downloads-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut config = test_config();
    config.data_dir = dir.clone();
    House { state: Arc::new(test_state(config)), dir }
}

fn source(id: &str, p: &Provider, connections: u32) -> Source {
    Source { provider_id: id.into(), max_connections: connections, headers: BTreeMap::from([("User-Agent".into(), "Aurelis".into())]), urls: vec![format!("{}/timeshift.ts", p.host)] }
}

impl House {
    /// A ten-minute programme that finished an hour ago.
    fn ask(&self, sources: Vec<Source>) -> Result<RecordingEntry, (StatusCode, String)> {
        self.ask_for_one_begun(70, sources)
    }

    fn ask_for_one_begun(&self, minutes_ago: i64, sources: Vec<Source>) -> Result<RecordingEntry, (StatusCode, String)> {
        let start = (self.state.wall_ms() / MIN - minutes_ago) * MIN;
        self.state.dvr.queue_download(DownloadRequest {
            channel_id: "itv1".into(), channel_name: "ITV1".into(), title: "Midsomer Murders".into(), description: None,
            start_ms: start, end_ms: start + 10 * MIN, device_name: "Living Room".into(), sources,
        })
    }

    fn now(&self, id: &str) -> RecordingEntry {
        self.state.dvr.get(id).unwrap()
    }

    /// Waits until some of it is being written.
    async fn under_way(&self, id: &str) {
        for _ in 0..200 {
            if self.state.dvr.file_path(id).exists() {
                return tokio::time::sleep(Duration::from_millis(100)).await;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("nothing came");
    }

    fn file(&self, id: &str) -> Vec<u8> {
        std::fs::read(self.state.dvr.file_path(id)).unwrap()
    }

    async fn watch(&self, provider: &str, max: u32) -> crate::tuner::TunerLeaseResponse {
        self.state.tuner.acquire(crate::tuner::TunerLeaseRequest {
            device_id: "tv".into(), device_name: "Bedroom".into(), provider_id: provider.into(),
            stream_url: "http://elsewhere/live.ts".into(), channel_name: "BBC One".into(), max_connections: max,
        }, &[0; 32], None).await
    }
}

#[test]
fn the_streams_own_clock_is_read_across_uneven_pieces_a_wrap_and_a_join() {
    let mut clock = TsClock::default();
    for piece in television(5 * MIN).chunks(1_001) {
        clock.feed(piece);
    }
    assert_eq!(clock.ms(), 5 * MIN);

    let mut wrapping = TsClock::default();
    wrapping.feed(&television_from(2 * MIN, (1 << 33) - 90_000));
    assert_eq!(wrapping.ms(), 2 * MIN);

    // The next piece of an archive starts its clock again: the jump is not time that passed.
    let mut joined = TsClock::default();
    joined.feed(&television_from(MIN, 900_000_000));
    joined.feed(&television_from(MIN, 5));
    assert_eq!(joined.ms(), 2 * MIN);
}

#[tokio::test]
async fn a_finished_programme_arrives_whole() {
    let (house, whole) = (house(), television(10 * MIN));
    let p = provider(whole.clone(), Manner::Well).await;
    let asked = house.ask(vec![source("a", &p, 1)]).unwrap();
    step(&house.state).await;
    let done = house.now(&asked.id);
    assert_eq!((done.status, done.failure_reason.as_deref()), (RecordingStatus::Finished, None));
    assert_eq!(house.file(&asked.id), whole);
    assert_eq!((done.actual_start_ms, done.actual_end_ms), (Some(asked.scheduled_start_ms), Some(asked.scheduled_end_ms)));
    let job = done.download.unwrap();
    assert_eq!(job.got_ms, 10 * MIN);
    assert!(job.sources.is_empty(), "the account's addresses are not kept once it is here");
    assert!(house.state.tuner.watching(None).await.is_empty() && house.state.tuner.status().await.total_active == 0, "the connection went back");
}

#[tokio::test]
async fn a_page_is_not_a_programme_and_the_next_address_and_provider_are_asked() {
    let (house, whole) = (house(), television(10 * MIN));
    let (page, gone, good) = (provider(vec![], Manner::Page).await, provider(vec![], Manner::Gone).await, provider(whole.clone(), Manner::Well).await);
    let mut first = source("a", &page, 1);
    first.urls.push(format!("{}/timeshift.ts", gone.host));
    let asked = house.ask(vec![first, source("b", &good, 1)]).unwrap();
    step(&house.state).await;
    assert_eq!(house.now(&asked.id).download.unwrap().note.as_deref(), Some("trying another provider"));
    step(&house.state).await;
    assert_eq!(house.now(&asked.id).status, RecordingStatus::Finished);
    assert_eq!(house.file(&asked.id), whole);
}

#[tokio::test]
async fn a_drop_is_carried_on_from_where_it_was() {
    let (house, whole) = (house(), television(10 * MIN));
    let p = provider(whole.clone(), Manner::DropsOnce).await;
    let asked = house.ask(vec![source("a", &p, 1)]).unwrap();
    step(&house.state).await;
    let done = house.now(&asked.id);
    assert_eq!(done.status, RecordingStatus::Finished, "{:?}", done.failure_reason);
    assert_eq!(p.asked.load(Ordering::SeqCst), 2);
    assert!(house.file(&asked.id) == whole, "joined without a gap or a repeat");
}

#[tokio::test]
async fn a_provider_that_will_not_send_parts_is_read_from_the_start_again() {
    let (house, whole) = (house(), television(10 * MIN));
    let p = provider(whole.clone(), Manner::DropsOnceNoParts).await;
    let asked = house.ask(vec![source("a", &p, 1)]).unwrap();
    step(&house.state).await;
    let done = house.now(&asked.id);
    assert_eq!(done.status, RecordingStatus::Finished, "{:?}", done.failure_reason);
    assert!(house.file(&asked.id) == whole);
    assert_eq!(done.download.unwrap().got_ms, 10 * MIN, "what was thrown away is not counted twice");
}

#[tokio::test]
async fn an_archive_that_holds_part_of_it_is_never_called_finished() {
    let house = house();
    let p = provider(television(4 * MIN), Manner::Well).await;
    let asked = house.ask_for_one_begun(200, vec![source("a", &p, 1)]).unwrap();
    step(&house.state).await;
    let done = house.now(&asked.id);
    assert_eq!(done.status, RecordingStatus::Partial);
    assert_eq!(done.failure_reason.as_deref(), Some("the provider has only 4 of its 10 minutes"));
}

#[tokio::test]
async fn one_that_has_only_just_finished_is_given_time_to_arrive() {
    let house = house();
    let p = provider(television(4 * MIN), Manner::Well).await;
    let asked = house.ask_for_one_begun(12, vec![source("a", &p, 1)]).unwrap();
    step(&house.state).await;
    let waiting = house.now(&asked.id);
    assert_eq!(waiting.status, RecordingStatus::Scheduled);
    let job = waiting.download.unwrap();
    assert_eq!((job.note.as_deref(), job.got_ms), (Some("the provider has only 4 of its 10 minutes"), 4 * MIN), "what came is kept");
    assert!(job.retry_at_ms > house.state.wall_ms());
    for _ in 0..RETRY_WAITS_MS.len() {
        house.state.dvr.note_download(&asked.id, |d| d.retry_at_ms = 0);
        step(&house.state).await;
    }
    assert_eq!(house.now(&asked.id).status, RecordingStatus::Partial, "and not for ever");
}

#[tokio::test]
async fn a_viewer_takes_the_connection_and_the_download_carries_on_later() {
    let (house, whole) = (house(), television(10 * MIN));
    let p = provider(whole.clone(), Manner::Slowly).await;
    let asked = house.ask(vec![source("a", &p, 1)]).unwrap();
    let running = tokio::spawn({ let s = house.state.clone(); async move { step(&s).await } });
    house.under_way(&asked.id).await;
    assert_eq!(house.now(&asked.id).status, RecordingStatus::Recording);

    let lease = house.watch("a", 1).await;
    assert!(lease.granted, "the only line went to the viewer: {:?}", lease.conflict);
    running.await.unwrap();
    let waiting = house.now(&asked.id);
    assert_eq!(waiting.status, RecordingStatus::Scheduled);
    let part = house.file(&asked.id).len();
    assert!(part > 0 && part < whole.len(), "{part}");

    // Still watching: it waits, and says for whom.
    step(&house.state).await;
    assert_eq!(house.now(&asked.id).download.unwrap().note.as_deref(), Some("waiting for a free connection (Bedroom)"));
    assert_eq!(p.asked.load(Ordering::SeqCst), 1, "the provider was not asked while the line was in use");

    house.state.tuner.give_back(&lease.lease_id.unwrap()).await;
    step(&house.state).await;
    assert_eq!(house.now(&asked.id).status, RecordingStatus::Finished);
    assert!(house.file(&asked.id) == whole);
}

#[tokio::test]
async fn a_recording_that_is_due_comes_first() {
    let house = house();
    let p = provider(television(10 * MIN), Manner::Well).await;
    let now = house.state.wall_ms();
    house.state.dvr.schedule(ScheduleRequest {
        channel_id: "bbc2".into(), channel_name: "BBC Two".into(), title: "Uncanny".into(), description: None,
        stream_url: format!("{}/live.ts", p.host), start_ms: now + 60_000, end_ms: now + 3_600_000, device_name: "tv".into(),
        epg_programme_id: None, programme_start_ms: None, programme_end_ms: None, sources: Vec::new(), padding_before_ms: 0, padding_after_ms: 0,
    }, 100_000).unwrap();
    let asked = house.ask(vec![source("a", &p, 1)]).unwrap();
    step(&house.state).await;
    assert_eq!(house.now(&asked.id).download.unwrap().note.as_deref(), Some("waiting for a free connection (recording Uncanny)"));
    assert_eq!(p.asked.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_refusal_is_tried_again_later_and_not_for_ever() {
    let house = house();
    let p = provider(vec![], Manner::Refuses).await;
    let asked = house.ask(vec![source("a", &p, 1)]).unwrap();
    step(&house.state).await;
    let waiting = house.now(&asked.id);
    assert_eq!(waiting.status, RecordingStatus::Scheduled);
    let job = waiting.download.unwrap();
    assert_eq!(job.note.as_deref(), Some("the provider refused the stream (HTTP 403 Forbidden)"));
    assert!(job.retry_at_ms > house.state.wall_ms());
    for _ in 0..RETRY_WAITS_MS.len() {
        house.state.dvr.note_download(&asked.id, |d| d.retry_at_ms = 0);
        step(&house.state).await;
    }
    let gave_up = house.now(&asked.id);
    assert_eq!((gave_up.status, gave_up.failure_reason.as_deref()), (RecordingStatus::Failed, Some("the provider refused the stream (HTTP 403 Forbidden)")));
}

#[tokio::test]
async fn one_that_is_down_is_passed_over_at_once_for_one_that_is_not() {
    let (house, whole) = (house(), television(10 * MIN));
    let good = provider(whole.clone(), Manner::Well).await;
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let mut down = source("a", &good, 1);
    down.urls = vec![format!("http://127.0.0.1:{port}/1.ts"), format!("http://127.0.0.1:{port}/2.ts")];
    let asked = house.ask(vec![down, source("b", &good, 1)]).unwrap();
    step(&house.state).await;
    let next = house.now(&asked.id).download.unwrap();
    assert_eq!((next.note.as_deref(), next.source, next.retry_at_ms), (Some("trying another provider"), 1, 0));
    step(&house.state).await;
    assert_eq!(house.now(&asked.id).status, RecordingStatus::Finished);
}

#[tokio::test]
async fn a_provider_that_is_down_is_asked_all_day() {
    let house = house();
    // A port nothing listens on.
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let mut down = source("a", &provider(vec![], Manner::Gone).await, 1);
    down.urls = vec![format!("http://127.0.0.1:{port}/timeshift/user/pass/5/x/1.ts")];
    let asked = house.ask(vec![down]).unwrap();
    for _ in 0..RETRY_WAITS_MS.len() + 3 {
        house.state.dvr.note_download(&asked.id, |d| d.retry_at_ms = 0);
        step(&house.state).await;
    }
    let waiting = house.now(&asked.id);
    assert_eq!(waiting.status, RecordingStatus::Scheduled);
    assert_eq!(waiting.download.unwrap().note.as_deref(), Some("the provider's server is not answering"));

    let hour = 3_600_000;
    assert_eq!(next_wait(4, true, 23 * hour), Some(hour));
    assert_eq!(next_wait(27, true, 24 * hour), None, "a day is long enough");
    assert_eq!(next_wait(4, false, 2 * hour), None, "a provider that refuses is not pestered");
}

#[tokio::test]
async fn cancelling_takes_the_file_away() {
    let house = house();
    let p = provider(television(10 * MIN), Manner::Slowly).await;
    let asked = house.ask(vec![source("a", &p, 1)]).unwrap();
    let running = tokio::spawn({ let s = house.state.clone(); async move { step(&s).await } });
    house.under_way(&asked.id).await;
    house.state.dvr.delete(&asked.id).unwrap();
    running.await.unwrap();
    assert!(house.state.dvr.get(&asked.id).is_none());
    assert!(!house.state.dvr.file_path(&asked.id).exists());
}

/// Cancelled in the moment its provider let go of it: it was put back in the queue, where nobody could see it.
#[tokio::test]
async fn one_that_is_cancelled_as_it_fails_is_not_fetched_again() {
    for ended in [Ended::Dropped("the provider closed it".into()), Ended::GaveWay("the lounge".into()), Ended::Short("half of it".into())] {
        let house = house();
        let p = provider(vec![], Manner::Gone).await;
        let asked = house.ask(vec![source("a", &p, 1)]).unwrap();
        house.state.dvr.update_status(&asked.id, RecordingStatus::Recording, None, None);
        house.state.dvr.delete(&asked.id).unwrap();
        settle(&house.state, &asked, 0, ended, Duration::from_secs(1), 0);
        assert!(house.state.dvr.get(&asked.id).is_none());
    }
}

#[tokio::test]
async fn what_may_be_asked_for() {
    let house = house();
    let p = provider(vec![], Manner::Gone).await;
    let now = house.state.wall_ms();
    let on_air = DownloadRequest {
        channel_id: "c".into(), channel_name: "C".into(), title: "News".into(), description: None,
        start_ms: now - MIN, end_ms: now + MIN, device_name: "tv".into(), sources: vec![source("a", &p, 1)],
    };
    assert_eq!(house.state.dvr.queue_download(on_air).unwrap_err().1, "the programme has not finished yet");
    assert_eq!(house.ask(vec![]).unwrap_err().1, "no provider was named that has it");

    let first = house.ask(vec![source("a", &p, 1)]).unwrap();
    assert_eq!(house.ask(vec![source("a", &p, 1)]).unwrap().id, first.id, "asking twice is asking once");
    house.state.dvr.finish_download(&first.id, RecordingStatus::Failed, Some("no".into()));
    let again = house.ask(vec![source("a", &p, 1)]).unwrap();
    assert_ne!(again.id, first.id, "one that failed may be asked for again");
    assert!(house.state.dvr.get(&first.id).is_none());

    house.state.dvr.finish_download(&again.id, RecordingStatus::Partial, Some("the provider has only 4 of its 10 minutes".into()));
    assert_ne!(house.ask(vec![source("a", &p, 1)]).unwrap().id, again.id);
    assert!(house.state.dvr.get(&again.id).is_some(), "the part that did arrive is kept");
}

#[test]
fn it_reads_what_a_television_sends() {
    // Word for word what CompanionClientTest holds the television to.
    let req: DownloadRequest = serde_json::from_str(concat!(
        r#"{"channelId":"itv1","channelName":"ITV1","title":"Vera","startMs":1,"endMs":2,"deviceName":"Living Room","#,
        r#""sources":[{"providerId":"a","maxConnections":1,"headers":{"User-Agent":"x"},"urls":["http://a/1.ts","http://a/2.ts"]}]}"#,
    )).unwrap();
    assert_eq!((req.channel_id.as_str(), req.end_ms, req.device_name.as_str(), req.description), ("itv1", 2, "Living Room", None));
    assert_eq!(req.sources[0].urls.len(), 2);
    assert_eq!(req.sources[0].headers["User-Agent"], "x");
}

/// Nine and a half minutes with a break in them, as a provider sends a ten-minute programme.
fn with_adverts() -> Vec<u8> {
    crate::adverts::tests::made(570.0, &crate::adverts::tests::JOINS)
}

#[tokio::test]
async fn a_download_is_finished_only_once_its_adverts_are_out() {
    let (house, sent) = (house(), with_adverts());
    let p = provider(sent.clone(), Manner::Well).await;
    let id = house.ask(vec![source("a", &p, 1)]).unwrap().id;
    step(&house.state).await;
    let e = house.now(&id);
    let done = e.download.clone().unwrap();
    let adverts = done.adverts.unwrap();
    assert_eq!((e.status, done.note, adverts.why.clone(), adverts.breaks), (RecordingStatus::Finished, None, None, 1));
    assert!((adverts.removed_ms - 90_000).abs() < 1000 && (adverts.length_ms - 480_000).abs() < 1000, "{adverts:?}");
    let kept = house.file(&id);
    assert_eq!(e.bytes_written, kept.len() as u64);
    assert!(kept.len() < sent.len() * 9 / 10);
    assert!(!house.state.dvr.file_path(&id).with_extension(crate::dvr::CUT).exists());
}

#[tokio::test]
async fn one_that_finished_before_is_seen_to_when_nobody_has_it_open() {
    let (house, sent) = (house(), with_adverts());
    let p = provider(sent.clone(), Manner::Well).await;
    let id = house.ask(vec![source("a", &p, 1)]).unwrap().id;
    step(&house.state).await;
    let as_it_was = || {
        std::fs::write(house.state.dvr.file_path(&id), &sent).unwrap();
        house.state.dvr.note_download(&id, |d| d.adverts = None);
    };
    as_it_was();
    assert!(!step(&house.state).await);
    tidy_one(&house.state).await;
    assert_eq!(house.now(&id).download.unwrap().adverts.unwrap().breaks, 1);
    assert!(house.file(&id).len() < sent.len());

    // Looked at once, it is not looked at again.
    let (size, before) = (house.file(&id).len(), house.now(&id));
    tidy_one(&house.state).await;
    assert_eq!((house.file(&id).len(), house.now(&id)), (size, before));

    as_it_was();
    let held = house.state.dvr.reading(&id);
    tidy_one(&house.state).await;
    drop(held);
    // A player that has just let go may only be paused.
    tidy_one(&house.state).await;
    assert_eq!(house.file(&id), sent);
    assert_eq!(house.now(&id).download.unwrap().adverts, None);
}

/// What was looked through before more could be told from the sound is looked through once more, and what was
/// taken out of it then is still counted.
#[tokio::test]
async fn one_looked_through_by_older_rules_is_looked_through_once_more() {
    let (house, sent) = (house(), with_adverts());
    let p = provider(sent.clone(), Manner::Well).await;
    let id = house.ask(vec![source("a", &p, 1)]).unwrap().id;
    step(&house.state).await;
    let adverts = || house.now(&id).download.unwrap().adverts.unwrap();
    let (first, cut) = (adverts(), house.file(&id));
    assert_eq!(first.rules, crate::adverts::RULES);

    // Nothing was left of the break, so nothing more goes, and what was done is still what it says.
    house.state.dvr.note_download(&id, |d| d.adverts.as_mut().unwrap().rules = 0);
    tidy_one(&house.state).await;
    assert_eq!((adverts(), house.file(&id)), (first.clone(), cut));

    // One the older rules found nothing in.
    std::fs::write(house.state.dvr.file_path(&id), &sent).unwrap();
    house.state.dvr.note_download(&id, |d| d.adverts = Some(Adverts { why: Some("no advert breaks were found".into()), ..Default::default() }));
    tidy_one(&house.state).await;
    assert_eq!(adverts(), first);

    // And one that two minutes went from already, with a break in it still.
    std::fs::write(house.state.dvr.file_path(&id), &sent).unwrap();
    house.state.dvr.note_download(&id, |d| d.adverts = Some(Adverts { breaks: 1, removed_ms: 120_000, before_ms: 30_000, ..Default::default() }));
    tidy_one(&house.state).await;
    let now = adverts();
    assert_eq!((now.breaks, now.removed_ms, now.before_ms, now.why), (1, first.removed_ms + 120_000, 30_000, None));
}

#[tokio::test]
async fn one_whose_adverts_cannot_be_found_is_whole_all_the_same_and_says_why() {
    let house = house();
    let sent = crate::adverts::tests::made(570.0, &[]);
    let p = provider(sent.clone(), Manner::Well).await;
    let id = house.ask(vec![source("a", &p, 1)]).unwrap().id;
    step(&house.state).await;
    let e = house.now(&id);
    assert_eq!((e.status, e.failure_reason), (RecordingStatus::Finished, None));
    let adverts = e.download.unwrap().adverts.unwrap();
    assert_eq!((adverts.why.as_deref(), adverts.again_at_ms), (Some("no advert breaks were found"), 0));
    assert_eq!(house.file(&id), sent);
}

#[tokio::test]
async fn a_restart_while_the_adverts_were_coming_out_loses_nothing() {
    let (house, sent) = (house(), with_adverts());
    let p = provider(sent.clone(), Manner::Well).await;
    let id = house.ask(vec![source("a", &p, 1)]).unwrap().id;
    step(&house.state).await;
    let half = house.state.dvr.file_path(&id).with_extension(crate::dvr::CUT);
    std::fs::write(house.state.dvr.file_path(&id), &sent).unwrap();
    std::fs::write(&half, b"half").unwrap();
    house.state.dvr.note_download(&id, |d| (d.adverts, d.note) = (None, Some(TAKING_OUT.into())));
    house.state.dvr.update_status(&id, RecordingStatus::Recording, None, None);
    pick_up(&house.state);
    assert_eq!(house.now(&id).status, RecordingStatus::Finished);
    assert!(!half.exists());
    assert_eq!(p.asked.load(Ordering::SeqCst), 1, "it was not fetched again");
    tidy_one(&house.state).await;
    assert_eq!(house.now(&id).download.unwrap().adverts.unwrap().breaks, 1);
}

impl House {
    /// A recording that has finished, with this on disk.
    fn recorded(&self, id: &str, sent: &[u8], ended_minutes_ago: i64) {
        let end = self.state.wall_ms() - ended_minutes_ago * MIN;
        let entry: RecordingEntry = serde_json::from_value(serde_json::json!({
            "id": id, "channelId": "itv1", "channelName": "ITV1", "title": "Vera", "streamUrl": "http://a/1.ts",
            "scheduledStartMs": end - 10 * MIN, "scheduledEndMs": end, "status": "finished", "scheduledByDevice": "Living Room", "createdAtMs": 1,
        })).unwrap();
        self.state.dvr.put(entry);
        std::fs::write(self.state.dvr.file_path(id), sent).unwrap();
    }
}

#[tokio::test]
async fn a_recordings_breaks_are_marked_and_the_recording_left_whole() {
    let (house, sent) = (house(), with_adverts());
    house.recorded("older", &crate::adverts::tests::made(570.0, &[]), 600);
    house.recorded("newer", &sent, 60);
    assert!(mark_one(&house.state).await);
    let marks = house.now("newer").advert_breaks.expect("the newest first");
    assert_eq!((marks.count(), marks.why.clone()), (1, None));
    let (from, to) = marks.at.split_once('-').map(|(a, b)| (a.parse::<i64>().unwrap(), b.parse::<i64>().unwrap())).unwrap();
    assert!((from - 80_000).abs() < 500 && (to - 170_000).abs() < 500, "{marks:?}");
    assert_eq!(house.file("newer"), sent);
    assert_eq!(serde_json::to_value(house.now("newer")).unwrap()["advertBreaks"]["at"], marks.at);

    assert!(mark_one(&house.state).await);
    assert_eq!(house.now("older").advert_breaks.unwrap().why.as_deref(), Some("no advert breaks were found"));
    assert!(!mark_one(&house.state).await, "each is looked through once");
    house.state.dvr.note_breaks("newer", Marks { at: "1-2".into(), ..Default::default() });
    assert!(mark_one(&house.state).await, "and once more when more can be told");
    assert_eq!(house.now("newer").advert_breaks.unwrap(), marks);
    assert!(!mark_one(&house.state).await);
    tidy_one(&house.state).await;
    assert_eq!(house.file("newer"), sent, "a recording is never cut");
}

#[tokio::test]
async fn one_whose_file_is_not_there_is_looked_for_again_later() {
    let house = house();
    house.recorded("a", b"", 60);
    std::fs::remove_file(house.state.dvr.file_path("a")).unwrap();
    assert!(mark_one(&house.state).await);
    let marks = house.now("a").advert_breaks.unwrap();
    assert!(marks.why.unwrap().contains("could not be opened") && marks.again_at_ms > house.state.wall_ms());
    assert!(!mark_one(&house.state).await);
}
