//! Recordings against a provider that behaves as real ones do: a number of connections, and a refusal for
//! the next one (30 Dec 2026: three programmes on Sky Documentaries, HTTP 401 each).
use super::*;
use crate::state::{test_config, test_state};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// A provider that allows so many connections.
pub(crate) struct Provider {
    pub base: String,
    pub open: Arc<AtomicUsize>,
    pub most: Arc<AtomicUsize>,
    pub asked: Arc<AtomicUsize>,
    pub refused: Arc<AtomicUsize>,
    pub refusing: Arc<AtomicBool>,
    /// Drops everybody the next time it sends something.
    pub hang_up: Arc<AtomicBool>,
}

struct Line(Arc<AtomicUsize>);
impl Drop for Line {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

pub(crate) async fn provider(lines: usize) -> Provider {
    let count = || Arc::new(AtomicUsize::new(0));
    let (open, most, asked, refused) = (count(), count(), count(), count());
    let (refusing, hang_up) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
    let app = axum::Router::new().fallback({
        let (open, most, asked, refused, refusing, hang_up) = (open.clone(), most.clone(), asked.clone(), refused.clone(), refusing.clone(), hang_up.clone());
        move || {
            asked.fetch_add(1, Ordering::SeqCst);
            let now = open.fetch_add(1, Ordering::SeqCst) + 1;
            let line = Line(open.clone());
            let answer = if refusing.load(Ordering::SeqCst) || now > lines {
                refused.fetch_add(1, Ordering::SeqCst);
                Err(StatusCode::UNAUTHORIZED)
            } else {
                most.fetch_max(now, Ordering::SeqCst);
                let hang_up = hang_up.clone();
                Ok(Body::from_stream(futures_util::stream::unfold(line, move |line| {
                    let hang_up = hang_up.clone();
                    async move {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                        if hang_up.swap(false, Ordering::SeqCst) {
                            return None;
                        }
                        Some((Ok::<_, std::io::Error>(axum::body::Bytes::from(vec![0x47u8; 188])), line))
                    }
                })))
            };
            async move { answer }
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/live/me/pw", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Provider { base, open, most, asked, refused, refusing, hang_up }
}

impl Provider {
    pub fn channel(&self, number: u32) -> String {
        format!("{}/{number}.ts", self.base)
    }
    fn source(&self, id: &str, number: u32) -> Source {
        Source { provider_id: id.into(), max_connections: 2, headers: Default::default(), urls: vec![self.channel(number)] }
    }
    fn asked(&self) -> usize {
        self.asked.load(Ordering::SeqCst)
    }
}

struct House {
    _dir: crate::household::TempDir,
    state: Arc<AppState>,
}

fn house() -> House {
    let dir = crate::household::TempDir::new();
    let mut config = test_config();
    config.data_dir = dir.0.clone();
    House { state: Arc::new(test_state(config)), _dir: dir }
}

pub(crate) fn book(state: &AppState, url: &str, sources: Vec<Source>, for_ms: i64) -> RecordingEntry {
    let now = state.wall_ms();
    state.dvr.schedule(ScheduleRequest {
        channel_id: "docs".into(), channel_name: "Sky Documentaries".into(), title: "Fred and Rose".into(), description: None,
        stream_url: url.into(), start_ms: now, end_ms: now + for_ms, device_name: "Lounge".into(), epg_programme_id: None,
        programme_start_ms: None, programme_end_ms: None, padding_before_ms: 0, padding_after_ms: 0, sources,
    }, 100_000).unwrap()
}

pub(crate) async fn soon(what: &str, mut is: impl FnMut() -> bool) {
    for _ in 0..400 {
        if is() { return; }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("not within 4 s: {what}");
}

#[tokio::test]
async fn a_provider_that_refuses_at_first_is_asked_until_it_does_not() {
    let (p, h) = (provider(2).await, house());
    p.refusing.store(true, Ordering::SeqCst);
    let entry = book(&h.state, &p.channel(7), vec![], 5_000);
    let running = tokio::spawn(capture_stream(h.state.clone(), entry.clone(), None));
    let now = || h.state.dvr.get(&entry.id).unwrap();
    soon("it was refused twice", || p.refused.load(Ordering::SeqCst) >= 2).await;
    assert_eq!((now().status, now().waiting.as_deref()), (RecordingStatus::Recording, Some("the provider refused the stream (HTTP 401 Unauthorized)")));
    p.refusing.store(false, Ordering::SeqCst);
    soon("it is coming in", || now().waiting.is_none()).await;
    running.await.unwrap();
    let done = now();
    assert_eq!((done.status, done.waiting.as_deref()), (RecordingStatus::Finished, None), "{:?}", done.failure_reason);
    assert!(done.bytes_written > 0 && done.failure_reason.unwrap().starts_with("1 stream drop, "));
    assert!(p.asked() < 8, "it was not hammered: {}", p.asked());
}

#[tokio::test]
async fn one_that_is_never_let_in_says_why_when_it_is_over() {
    let (p, h) = (provider(2).await, house());
    p.refusing.store(true, Ordering::SeqCst);
    let entry = book(&h.state, &p.channel(7), vec![], 1_500);
    capture_stream(h.state.clone(), entry.clone(), None).await;
    let done = h.state.dvr.get(&entry.id).unwrap();
    assert_eq!(done.status, RecordingStatus::Failed);
    assert_eq!(done.failure_reason.as_deref(), Some("the provider refused the stream (HTTP 401 Unauthorized); it was asked again until the programme ended"));
    assert!(h.state.dvr.feeds.recorded_on_account_of(&p.channel(7)).is_empty(), "it keeps no connection to itself afterwards");
}

#[tokio::test]
async fn another_provider_that_has_the_channel_is_asked_at_once() {
    let (refuses, has, h) = (provider(2).await, provider(2).await, house());
    refuses.refusing.store(true, Ordering::SeqCst);
    let entry = book(&h.state, &refuses.channel(7), vec![refuses.source("one", 7), has.source("two", 70)], 2_000);
    capture_stream(h.state.clone(), entry.clone(), None).await;
    let done = h.state.dvr.get(&entry.id).unwrap();
    assert_eq!(done.status, RecordingStatus::Finished, "{:?}", done.failure_reason);
    assert!(done.failure_reason.unwrap().starts_with("1 stream drop, 0 s missing"));
    assert_eq!((refuses.asked(), has.asked()), (1, 1));
}

/// Another provider's copy is laid out differently, so a drop goes back to where it was coming from first.
#[tokio::test]
async fn a_drop_goes_back_to_the_same_provider_and_to_another_only_when_that_refuses() {
    let (one, two, h) = (provider(2).await, provider(2).await, house());
    let entry = book(&h.state, &one.channel(7), vec![one.source("one", 7), two.source("two", 70)], 6_000);
    let running = tokio::spawn(capture_stream(h.state.clone(), entry.clone(), None));
    let coming = || h.state.dvr.feeds.has_open(&one.channel(7));
    soon("it is coming in", coming).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    one.hang_up.store(true, Ordering::SeqCst);
    soon("it went back", || one.asked() == 2 && coming()).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(two.asked(), 0);
    one.refusing.store(true, Ordering::SeqCst);
    one.hang_up.store(true, Ordering::SeqCst);
    soon("the other has it", || h.state.dvr.feeds.has_open(&two.channel(70))).await;
    running.await.unwrap();
    assert_eq!(h.state.dvr.get(&entry.id).unwrap().status, RecordingStatus::Finished);
}

/// Both connections are taken by televisions on other channels: the one with a connection to spare is asked first.
#[tokio::test]
async fn a_provider_with_a_connection_to_spare_is_asked_before_one_that_is_full() {
    let (full, free, h) = (provider(1).await, provider(2).await, house());
    let _watching = reqwest::get(full.channel(8)).await.unwrap();
    let lease = |number: u32| crate::tuner::TunerLeaseRequest {
        device_id: "lounge".into(), device_name: "Lounge".into(), provider_id: "one".into(),
        stream_url: full.channel(number), channel_name: "Dave".into(), max_connections: 1,
    };
    assert!(h.state.tuner.acquire(lease(8), &[1; 32], None).await.granted);
    let mut one = full.source("one", 7);
    one.max_connections = 1;
    let entry = book(&h.state, &full.channel(7), vec![one, free.source("two", 70)], 1_500);
    capture_stream(h.state.clone(), entry.clone(), None).await;
    assert_eq!(h.state.dvr.get(&entry.id).unwrap().status, RecordingStatus::Finished);
    assert_eq!((full.refused.load(Ordering::SeqCst), free.asked()), (0, 1), "nobody's picture was put at risk");
}

#[tokio::test]
async fn a_page_instead_of_a_channel_is_a_refusal_and_not_a_recording() {
    let app = axum::Router::new().fallback(|| async { ([(header::CONTENT_TYPE, "text/html")], "<html>Account expired</html>") });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let page = format!("http://{}/live/me/pw/7.ts", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let h = house();
    let entry = book(&h.state, &page, vec![], 1_000);
    capture_stream(h.state.clone(), entry.clone(), None).await;
    let done = h.state.dvr.get(&entry.id).unwrap();
    assert_eq!((done.status, done.bytes_written), (RecordingStatus::Failed, 0));
    assert!(done.failure_reason.unwrap().contains("sent a page, not a channel"));
}

/// Addresses sent while it is failing are used at the next go: a booking made before they were sent at all.
#[tokio::test]
async fn an_address_that_comes_late_is_still_used() {
    let (refuses, has, h) = (provider(2).await, provider(2).await, house());
    refuses.refusing.store(true, Ordering::SeqCst);
    let entry = book(&h.state, &refuses.channel(7), vec![], 5_000);
    let running = tokio::spawn(capture_stream(h.state.clone(), entry.clone(), None));
    soon("it was refused", || h.state.dvr.get(&entry.id).unwrap().waiting.is_some()).await;
    let new = Some(vec![has.source("two", 70)]);
    assert_eq!(h.state.dvr.move_address(&entry.id, &refuses.channel(9), new.clone()).unwrap_err().0, StatusCode::CONFLICT, "not to another channel once it has begun");
    h.state.dvr.move_address(&entry.id, &refuses.channel(7), new).unwrap();
    soon("the other has it", || has.asked() == 1).await;
    running.await.unwrap();
    assert_eq!(h.state.dvr.get(&entry.id).unwrap().status, RecordingStatus::Finished);
}

/// The master booked it on the Companion under its own number for the channel, and the lounge under another.
#[test]
fn the_same_programme_booked_from_two_televisions_is_recorded_once() {
    let h = house();
    let ask = |id: &str, name: &str, url: &str| h.state.dvr.schedule(ScheduleRequest {
        channel_id: id.into(), channel_name: name.into(), title: "Fred and Rose".into(), description: None, stream_url: url.into(),
        start_ms: h.state.wall_ms() + 3_600_000, end_ms: h.state.wall_ms() + 7_200_000, device_name: "tv".into(), epg_programme_id: None,
        programme_start_ms: None, programme_end_ms: None, padding_before_ms: 0, padding_after_ms: 0, sources: vec![],
    }, 100_000).map(|_| ()).map_err(|(_, why)| why);
    ask("1", "Sky Documentaries", "http://a.example/live/me/pw/7.ts").unwrap();
    for (id, name, url) in [("2", "Something else", "http://a.example/me/pw/7"), ("3", "Sky Documentaries HD", "http://b.example/live/x/y/70.ts")] {
        assert!(ask(id, name, url).unwrap_err().starts_with(ALREADY_BOOKED), "{name}");
    }
    // An hour behind, another region's, and another country's are not the same programme.
    ask("4", "Sky Documentaries +1", "http://a.example/live/me/pw/8.ts").unwrap();
    ask("5", "BBC One Wales", "http://a.example/live/me/pw/9.ts").unwrap();
    ask("6", "BBC One Scotland", "http://a.example/live/me/pw/10.ts").unwrap();
    ask("7", "US: Sky Documentaries", "http://a.example/live/me/pw/11.ts").unwrap();
}

/// "Stop and delete this recording" stopped it and left it there, 407 MB, under a tab for conflicts (31 Dec 2026).
#[tokio::test]
async fn one_that_is_stopped_to_be_deleted_goes_at_once_with_its_file() {
    let (p, h) = (provider(1).await, house());
    let entry = book(&h.state, &p.channel(7), vec![], 60_000);
    let running = tokio::spawn(capture_stream(h.state.clone(), entry.clone(), None));
    let file = h.state.dvr.file_path(&entry.id);
    soon("it is coming in", || h.state.dvr.feeds.has_open(&p.channel(7)) && file.exists()).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    h.state.dvr.delete(&entry.id).unwrap();
    assert!(h.state.dvr.list().is_empty() && h.state.dvr.external_list(Default::default()).is_empty(), "nobody is shown it again");
    tokio::time::timeout(Duration::from_secs(3), running).await.expect("it stops at once").unwrap();
    assert!(h.state.dvr.get(&entry.id).is_none() && !file.exists());
    soon("the provider's connection is closed", || p.open.load(Ordering::SeqCst) == 0).await;
    assert_eq!(h.state.dvr.used_bytes(), 0);
}

/// One that a restart cut off, or that ran out of room, is in several files.
#[tokio::test]
async fn one_in_several_files_is_deleted_with_all_of_them() {
    let (p, h) = (provider(1).await, house());
    let entry = book(&h.state, &p.channel(7), vec![], 60_000);
    let first = h.state.dvr.file_path(&entry.id);
    let files = [first.clone(), first.with_file_name(format!("{}.part1.ts", entry.id)), first.with_file_name(format!("{}.part2.ts", entry.id))];
    for file in &files { std::fs::write(file, vec![0x47u8; 188]).unwrap(); }
    let cut = CutOff { pieces: h.state.dvr.pieces_on_disk(&entry.id), at_ms: h.state.wall_ms() };
    assert_eq!(cut.pieces, files);
    let running = tokio::spawn(capture_stream(h.state.clone(), entry.clone(), Some(cut)));
    soon("it goes on", || std::fs::metadata(&files[2]).unwrap().len() > 188).await;
    h.state.dvr.delete(&entry.id).unwrap();
    tokio::time::timeout(Duration::from_secs(3), running).await.expect("it stops at once").unwrap();
    assert_eq!(files.iter().filter(|f| f.exists()).count(), 0);
}

/// The same when nothing is coming in: a channel that is silent, or a provider that refuses.
#[tokio::test]
async fn one_that_gets_nothing_is_stopped_and_deleted_as_quickly() {
    let app = axum::Router::new().fallback(|| async {
        Body::from_stream(futures_util::stream::unfold(0, |n| async move {
            if n > 0 { std::future::pending::<()>().await; }
            Some((Ok::<_, std::io::Error>(axum::body::Bytes::from(vec![0x47u8; 188])), n + 1))
        }))
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let silent = format!("http://{}/live/me/pw/7.ts", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let refuses = provider(1).await;
    refuses.refusing.store(true, Ordering::SeqCst);
    for (url, by_the_other_door) in [(silent, false), (refuses.channel(7), true)] {
        let h = house();
        let entry = book(&h.state, &url, vec![], 60_000);
        let running = tokio::spawn(capture_stream(h.state.clone(), entry.clone(), None));
        tokio::time::sleep(Duration::from_millis(500)).await;
        // Home Assistant's delete took the entry away and left the recording running to its end.
        if by_the_other_door { h.state.dvr.external_delete(&entry.id).unwrap() } else { h.state.dvr.delete(&entry.id).unwrap() }
        tokio::time::timeout(Duration::from_secs(3), running).await.expect("it stops at once").unwrap();
        assert!(h.state.dvr.get(&entry.id).is_none() && !h.state.dvr.file_path(&entry.id).exists());
    }
}

/// Deleted, and the Companion restarted before it had gone. One that was left there by an older Companion is
/// not deleted behind anybody's back.
#[tokio::test]
async fn what_was_being_deleted_is_gone_after_a_restart_and_nothing_else_is() {
    let h = house();
    let dir = h.state.config.data_dir.clone();
    let recording = |n: u32| {
        let e = book(&h.state, &format!("http://p.example/live/me/pw/{n}.ts"), vec![], 60_000);
        h.state.dvr.update_status(&e.id, RecordingStatus::Recording, None, None);
        std::fs::write(h.state.dvr.file_path(&e.id), vec![1u8; 1000]).unwrap();
        e
    };
    let going = recording(7);
    let part = h.state.dvr.file_path(&going.id).with_file_name(format!("{}.part1.ts", going.id));
    std::fs::write(&part, vec![1u8; 1000]).unwrap();
    h.state.dvr.delete(&going.id).unwrap();
    let older = recording(8);
    h.state.dvr.update_status(&older.id, RecordingStatus::Cancelled, None, None);

    let again = DvrStore::open_with_places(&dir, vec![], None, Arc::new(crate::state::now_ms));
    assert_eq!(again.list().into_iter().map(|e| e.id).collect::<Vec<_>>(), [older.id.clone()]);
    assert!(!again.file_path(&going.id).exists() && !part.exists() && again.file_path(&older.id).exists());
    assert_eq!(again.used_bytes(), 1000);
}

/// Deleted in the moment its end was being written down, which brought it back as finished.
#[test]
fn a_recording_deleted_as_it_ends_is_not_brought_back() {
    let h = house();
    let entry = book(&h.state, "http://p.example/live/me/pw/7.ts", vec![], 60_000);
    h.state.dvr.update_status(&entry.id, RecordingStatus::Recording, None, None);
    std::fs::write(h.state.dvr.file_path(&entry.id), b"some of it").unwrap();
    h.state.dvr.delete(&entry.id).unwrap();
    h.state.dvr.finish_recording(&entry.id, RecordingStatus::Finished, 10, None);
    assert!(h.state.dvr.get(&entry.id).is_none() && !h.state.dvr.file_path(&entry.id).exists());
}

/// A total kept beside the list went below nothing when the recording that had just finished was deleted.
#[tokio::test]
async fn the_space_used_is_what_the_recordings_take() {
    let (p, h) = (provider(1).await, house());
    let entry = book(&h.state, &p.channel(7), vec![], 1_500);
    capture_stream(h.state.clone(), entry.clone(), None).await;
    let size = std::fs::metadata(h.state.dvr.file_path(&entry.id)).unwrap().len();
    assert!(size > 0);
    assert_eq!(h.state.dvr.used_bytes(), size);
    let another = book(&h.state, &p.channel(8), vec![], 1_500);
    capture_stream(h.state.clone(), another.clone(), None).await;
    let both = size + std::fs::metadata(h.state.dvr.file_path(&another.id)).unwrap().len();
    assert!(both > size);
    assert_eq!(h.state.dvr.used_bytes(), both);
    h.state.dvr.delete(&entry.id).unwrap();
    assert_eq!(h.state.dvr.used_bytes(), both - size);
    h.state.dvr.delete(&another.id).unwrap();
    assert_eq!(h.state.dvr.used_bytes(), 0);
}
