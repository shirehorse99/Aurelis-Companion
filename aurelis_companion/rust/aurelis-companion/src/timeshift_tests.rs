use super::*;
use crate::household::TempDir;
use std::sync::atomic::AtomicI64;
use std::time::Duration;

const START: i64 = 1_000_000;
const PLENTY: u64 = 100 * 1024 * 1024 * 1024;

struct Rig {
    dir: TempDir,
    now: Arc<AtomicI64>,
    kept: Arc<TimeshiftBuffer>,
}

fn rig(minutes: u64, free: u64) -> Rig {
    let (dir, now) = (TempDir::new(), Arc::new(AtomicI64::new(START)));
    let clock = now.clone();
    let kept = TimeshiftBuffer::with_room("a-channel-of-its-own", &dir.0, minutes, Arc::new(move || clock.load(Ordering::SeqCst)), Arc::new(move |_| Ok(free))).unwrap();
    Rig { dir, now, kept }
}

impl Rig {
    /// Writes the pieces as a provider sends them, `every` ms apart.
    fn write(&self, stream: &[u8], pieces: usize, every: i64) {
        for piece in stream.chunks(stream.len().div_ceil(pieces)) {
            self.kept.write_chunk(piece).unwrap();
            self.now.fetch_add(every, Ordering::SeqCst);
        }
    }
}

/// `seconds` of a made-up channel, in pieces of an uneven size.
fn channel(seconds: f64) -> Vec<u8> {
    crate::adverts::tests::made(seconds, &[])
}

async fn all_there_is(reader: &mut Reader) -> Vec<u8> {
    let mut out = Vec::new();
    while let Ok(Some(b)) = tokio::time::timeout(Duration::from_millis(200), reader.next()).await {
        out.extend_from_slice(&b);
    }
    out
}

#[tokio::test]
async fn a_television_gets_every_byte_as_it_comes() {
    let r = rig(60, PLENTY);
    let stream = channel(20.0);
    let (mut reader, started) = r.kept.read_live();
    assert_eq!(started, None, "from the very beginning");
    let (kept, sent, now) = (r.kept.clone(), stream.clone(), r.now.clone());
    let writing = tokio::spawn(async move {
        for piece in sent.chunks(7777) {
            kept.write_chunk(piece).unwrap();
            now.fetch_add(1000, Ordering::SeqCst);
            tokio::task::yield_now().await;
        }
        kept.finish();
    });
    let mut got = Vec::new();
    while let Some(b) = tokio::time::timeout(Duration::from_secs(5), reader.next()).await.expect("never waits on a finished channel") {
        got.extend_from_slice(&b);
    }
    writing.await.unwrap();
    assert!(r.kept.info().segment_count > 3);
    assert!(got == stream, "{} of {} bytes, or not the same ones", got.len(), stream.len());
}

/// The whole point: Play after a pause carries on from the next byte, however long it was.
#[tokio::test]
async fn a_paused_television_carries_on_where_it_stopped() {
    let r = rig(60, PLENTY);
    let stream = channel(120.0);
    let (mut reader, _) = r.kept.read_live();
    let (before, after) = stream.split_at(stream.len() / 10);
    r.write(before, 12, 1000);
    let mut got = reader.next().await.unwrap().to_vec();
    r.write(after, 108, 1000);
    got.extend(all_there_is(&mut reader).await);
    assert!(got == stream, "{} of {}", got.len(), stream.len());
}

#[tokio::test]
async fn paused_past_what_is_kept_it_goes_on_from_the_oldest_picture() {
    let r = rig(1, PLENTY);
    let stream = channel(200.0);
    let (mut reader, _) = r.kept.read_live();
    let (before, after) = stream.split_at(stream.len() / 20);
    r.write(before, 10, 1000);
    let first = all_there_is(&mut reader).await;
    r.write(after, 190, 1000);
    let rest = all_there_is(&mut reader).await;
    assert!(rest.len() < after.len());
    assert!(stream.ends_with(&rest));
    assert!(first.len() + rest.len() < stream.len());
    // It starts at a picture that needs no other, and at the start of a packet.
    assert_eq!((stream.len() - rest.len()) % PACKET, 0);
    assert!(starts(&rest) && is_whole_picture(&rest[after_header(&rest)..PACKET], 0x1b));
    let info = r.kept.info();
    assert!((55..=70).contains(&info.duration_seconds), "{info:?}");
}

/// The channel's own clock says where in it a place is. One that comes in bursts, as they do, or all
/// at once after a drop, is not measured by when it came.
#[tokio::test]
async fn going_back_goes_by_the_channels_own_clock() {
    let r = rig(60, PLENTY);
    // Two minutes of it in twelve seconds.
    r.write(&channel(120.0), 240, 50);
    let info = r.kept.info();
    assert!((118..=120).contains(&info.duration_seconds), "{info:?}");
    for back in [10_000, 47_300, 90_000] {
        let (mut reader, at) = r.kept.read_from(info.end_ms - back);
        // There is a whole picture every two seconds.
        assert!((0..=2_100).contains(&(info.end_ms - back - at)), "{back}: {at} {info:?}");
        let got = all_there_is(&mut reader).await;
        // The tables first, so that the player knows what it is being given, then that picture.
        assert_eq!((pid(&got), pid(&got[PACKET..])), (0, 0x1000));
        let picture = &got[2 * PACKET..];
        assert!(starts(picture) && is_whole_picture(&picture[after_header(picture)..PACKET], 0x1b));
        let left = crate::ts_file::read(std::io::Cursor::new(got.clone()), |_| Ok(())).unwrap();
        let seconds = (left.to - left.from) as f64 / SECOND as f64;
        assert!((seconds - (info.end_ms - at) as f64 / 1000.0).abs() < 1.5, "{back}: {seconds} s left of it");
    }
    // Further back than there is: the beginning, and as it came.
    let (mut reader, at) = r.kept.read_from(0);
    assert_eq!(at, info.start_ms);
    assert!(all_there_is(&mut reader).await.len() > 1_000_000);
}

/// A paused television is told of the adverts in what it will go on with, and going to the end of one
/// starts on the very picture the programme comes back with.
#[tokio::test]
async fn the_breaks_in_what_is_kept_are_found_once_they_are_over() {
    let r = rig(60, PLENTY);
    // A break of 30, 30, 20 and 10 seconds from 80 s in, with half a second of silence about each join.
    let stream = crate::adverts::tests::made_as(0x11, 320.0, &crate::adverts::tests::JOINS);
    let at = |s: f64| (stream.len() as f64 * s / 320.0) as usize / PACKET * PACKET;
    r.write(&stream[..at(262.0)], 262, 1000);
    assert_eq!(r.kept.info().breaks, [], "another advert may still follow");
    r.write(&stream[at(262.0)..], 58, 1000);
    let info = r.kept.info();
    assert_eq!(info.no_breaks_because, None);
    let [found] = info.breaks[..] else { panic!("{info:?}") };
    assert!((found.start_ms - info.start_ms - 80_000).abs() < 100 && (found.end_ms - info.start_ms - 170_000).abs() < 100, "{info:?}");
    let (mut reader, from) = r.kept.read_from(found.end_ms);
    assert_eq!(from, found.end_ms);
    let got = all_there_is(&mut reader).await;
    let picture = &got[2 * PACKET..3 * PACKET];
    let body = &picture[after_header(picture)..];
    assert_eq!(body[5..9].iter().fold(0, |n, b| n << 6 | u32::from(b & 63)), 170 * 25);
    let told = serde_json::to_value(&info).unwrap();
    assert_eq!(told["breaks"][0]["endMs"], found.end_ms);
}

/// What is no longer kept is no longer told of, and a channel that cannot be listened to says so.
#[tokio::test]
async fn a_break_goes_with_the_part_it_was_in() {
    let r = rig(3, PLENTY);
    r.write(&crate::adverts::tests::made(420.0, &crate::adverts::tests::JOINS), 420, 1000);
    assert_eq!(r.kept.info().breaks, []);
    assert!(r.kept.inner.read().unwrap().scan.listener.silences().is_empty());
    let r = rig(3, PLENTY);
    r.write(&crate::adverts::tests::made_as(0x81, 20.0, &[]), 20, 1000);
    assert!(r.kept.info().no_breaks_because.unwrap().contains("Dolby Digital"));
}

#[tokio::test]
async fn a_second_television_joins_a_little_behind_at_a_whole_picture() {
    let r = rig(60, PLENTY);
    r.write(&channel(60.0), 60, 1000);
    let (mut reader, at) = r.kept.read_live();
    let behind = r.kept.info().end_ms - at.unwrap();
    assert!((JOIN_BEHIND_MS..=JOIN_BEHIND_MS + 2_100).contains(&behind), "{behind}");
    let got = all_there_is(&mut reader).await;
    assert_eq!(pid(&got), 0);
}

/// Ten seconds at once, every ten seconds, as one provider sends its channels (`.246`, 23 and 31 Dec 2026).
/// A picture that starts now must last until the next ten come, whenever it is started.
#[tokio::test]
async fn a_television_joins_far_enough_back_to_last_until_the_next_piece() {
    let r = rig(60, PLENTY);
    r.write(&channel(120.0), 12, 10_000);
    let last = r.now.load(Ordering::SeqCst) - 10_000;
    for since in [100, 2_000, 5_000, 9_900] {
        r.now.store(last + since, Ordering::SeqCst);
        let (_, at) = r.kept.read_live();
        let behind = r.kept.scan_at() - at.unwrap();
        let next_in = 10_000 - since;
        assert!(behind >= next_in + 2_000 && behind <= next_in + JOIN_BEHIND_MS + 2_100, "{since} ms after a piece: {behind}");
    }
    // It sends evenly now: a minute later nobody is kept further back than need be.
    r.now.store(last + 10_000, Ordering::SeqCst);
    r.write(&channel(70.0), 140, 500);
    let (_, at) = r.kept.read_live();
    let behind = r.kept.scan_at() - at.unwrap();
    assert!((JOIN_BEHIND_MS..=JOIN_BEHIND_MS + 2_600).contains(&behind), "{behind}");
    // A stream that was silent for a minute does not put anybody a minute back.
    r.now.fetch_add(60_000, Ordering::SeqCst);
    r.write(&channel(20.0), 20, 100);
    let (_, at) = r.kept.read_live();
    assert!(r.kept.scan_at() - at.unwrap() <= JOIN_MOST_BEHIND_MS + 2_100);
}

/// What was held of it before this began is put in place with the times it came at.
#[test]
fn pieces_that_came_before_this_began_are_kept_as_of_when_they_came() {
    let r = rig(60, PLENTY);
    for (n, piece) in channel(20.0).chunks(channel(20.0).len().div_ceil(20)).enumerate() {
        r.kept.write_as_of(START - 20_000 + n as i64 * 1000, piece).unwrap();
    }
    assert_eq!(r.kept.epoch_ms(), Some(START - 20_000));
    let info = r.kept.info();
    assert!((START - 2_000..=START).contains(&info.end_ms), "{} of {START}", info.end_ms);
}

/// Radio in a stream, or a kind of picture that cannot be read: places go by the clock alone, and one
/// with no clock by when it came.
#[tokio::test]
async fn a_stream_that_cannot_be_read_can_still_be_paused_and_rewound() {
    let r = rig(60, PLENTY);
    let noise: Vec<u8> = (0..600_000u32).map(|n| (n % 251) as u8).collect();
    r.write(&noise, 60, 1000);
    let info = r.kept.info();
    assert!((57..=60).contains(&info.duration_seconds), "{info:?}");
    let (mut reader, at) = r.kept.read_from(info.end_ms - 30_000);
    assert!((info.end_ms - 32_000..=info.end_ms - 30_000).contains(&at));
    let got = all_there_is(&mut reader).await;
    assert!((290_000..=330_000).contains(&got.len()), "{}", got.len());
}

#[tokio::test]
async fn a_full_disk_shortens_what_is_kept_and_never_deletes_the_newest() {
    let r = rig(60, 0);
    let (mut reader, _) = r.kept.read_live();
    for _ in 0..200 {
        r.kept.write_chunk(&[0x47; 1880]).unwrap();
        r.now.fetch_add(1000, Ordering::SeqCst);
        // One that keeps up never loses anything.
        assert_eq!(reader.next().await.unwrap().len(), 1880);
    }
    let info = r.kept.info();
    assert!(info.segment_count < FEWEST_SEGMENTS + 9, "{info:?}");
    assert!(info.segment_count >= FEWEST_SEGMENTS, "{info:?}");
}

#[tokio::test]
async fn a_channel_that_stops_is_still_there_for_whoever_was_behind() {
    let r = rig(60, PLENTY);
    let stream = channel(30.0);
    let (mut reader, _) = r.kept.read_live();
    r.write(&stream, 30, 1000);
    r.kept.finish();
    r.kept.write_chunk(b"after the end").unwrap();
    let mut got = Vec::new();
    while let Some(b) = reader.next().await {
        got.extend_from_slice(&b);
    }
    assert!(got == stream);
    // And the disk is given back with the last of them.
    let folder = r.kept.dir.clone();
    assert!(folder.exists());
    let Rig { dir, kept, .. } = r;
    drop(kept);
    assert!(folder.exists());
    drop(reader);
    assert!(!folder.exists());
    drop(dir);
}

#[tokio::test]
async fn an_unpaired_companion_deletes_it_under_whoever_is_reading() {
    let r = rig(60, PLENTY);
    r.write(&channel(30.0), 30, 1000);
    let (mut reader, _) = r.kept.read_from(0);
    assert_eq!(reader.next().await.unwrap().len(), 2 * PACKET, "the tables");
    r.kept.close();
    assert!(tokio::time::timeout(Duration::from_secs(2), reader.next()).await.expect("ends").is_none());
}

/// `READ_TS=<file> cargo test -p aurelis-companion --release what_a_real_channel_gives -- --ignored --nocapture`: the breaks the live
/// listener finds in a recording of a channel, given to it as a channel is, and when it first says each.
#[test]
#[ignore]
fn what_a_real_channel_gives() {
    use std::io::Read;
    let mut file = std::fs::File::open(std::env::var("READ_TS").unwrap()).unwrap();
    let (mut scan, mut marks, mut end, mut said) = (Scan::default(), VecDeque::new(), 0u64, 0);
    let mut chunk = vec![0u8; 16 * 1024];
    loop {
        let n = file.read(&mut chunk).unwrap();
        if n == 0 { break; }
        end += n as u64;
        scan.feed(end, &chunk[..n], end as i64 / 420, &mut marks);
        let found = scan.breaks(&marks);
        if found.len() != said {
            said = found.len();
            println!("at {:.0} s: {:?}", scan.at() as f64 / 1000.0, found);
        }
    }
    println!("heard to {:?}, clear {}, {:?}", scan.listener.now().map(|t| t / SECOND), scan.listener.is_clear(), scan.no_breaks_because());
    println!("{} silences, {} marks, the first sent at {:?}", scan.listener.silences().len(), marks.len(), marks.iter().find(|m| m.picture));
}
