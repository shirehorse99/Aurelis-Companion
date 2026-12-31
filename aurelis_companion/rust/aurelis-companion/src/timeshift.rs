//! What a live channel has shown lately, kept on disk so that a television can pause it, go back and
//! catch up again. Every television is served from here, one at the newest end included: a paused one
//! stops reading, and carries on from the very next byte however long that was.

use crate::adverts;
use crate::state::WallClock;
use crate::ts_file::{after_header, body, clock_of, is_whole_picture, pid, read_time, starts, times, Clock, Key, Listener, Programme, PACKET, SECOND};
use axum::body::Bytes;
use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use tokio::sync::watch;

pub const SEGMENT_TARGET_DURATION_MS: i64 = 4_000; // 4 seconds per timeshift segment
/// The most one read hands over.
const BLOCK: u64 = 256 * 1024;
/// A television joining a channel already kept starts this far from its newest end, at a whole
/// picture: enough for its player to fill up at once.
pub const JOIN_BEHIND_MS: i64 = 3_000;
/// The furthest back a television starts because the channel comes in pieces with a wait between them.
const JOIN_MOST_BEHIND_MS: i64 = 15_000;
/// A wait between two pieces that a player notices, and for how long it is remembered.
const WAIT_MS: i64 = 1_000;
const WAITS_KEPT_MS: i64 = 60_000;
/// How far back a whole picture is looked for before starting without one.
const PICTURE_WITHIN_MS: i64 = 10_000;
/// A place in the stream is noted at every whole picture, and at least this often without one.
const MARK_EVERY_MS: i64 = 1_000;
/// Kept free on the disk whatever is being kept: the oldest part goes first.
pub const KEEP_FREE_BYTES: u64 = 3 * 1024 * 1024 * 1024;
const ROOM_CHECK_MS: i64 = 30_000;
/// However short of room, this much of a channel is kept, or a television at its newest end would
/// have the file deleted under it.
const FEWEST_SEGMENTS: usize = 8;

/// Free bytes on the disk that holds a folder.
pub type Room = Arc<dyn Fn(&Path) -> Result<u64, String> + Send + Sync>;

/// What a television is told about the part of a channel that is kept. The times are the channel's
/// own clock, laid along the wall clock from when it was opened: only their differences mean anything.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TimeshiftInfo {
    pub available: bool,
    pub key: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub duration_seconds: u64,
    pub segment_count: usize,
    pub total_bytes: u64,
    pub retention_minutes: u64,
    /// Where the asking player's stream began.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub player_start_ms: Option<i64>,
    /// How long ago that was.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub player_for_ms: Option<i64>,
    /// The advert breaks in what is kept that are over, oldest first.
    pub breaks: Vec<Break>,
    /// Why none can be found on this channel, when none can.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_breaks_because: Option<String>,
}

/// An advert break in what is kept, on the same clock as the rest: a player asked to start from its end
/// starts on the picture the programme came back with.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Break {
    pub start_ms: i64,
    pub end_ms: i64,
}

struct Segment {
    /// Its first byte's place in the whole stream.
    from: u64,
    bytes: u64,
    start_ms: i64,
    end_ms: i64,
    path: PathBuf,
}

/// A place the stream can be started from, and what the channel's clock said there.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Mark {
    pos: u64,
    at: i64,
    picture: bool,
    /// When the picture here is to be shown, by the stream's clock. It is sent a second or so before.
    shown: Option<i64>,
}

/// Follows the stream as it is written, for its clock, its tables and its whole pictures.
#[derive(Default)]
struct Scan {
    held: Vec<u8>,
    programme: Programme,
    clock: Clock,
    clocked: bool,
    epoch_ms: i64,
    now_ms: i64,
    tables: Vec<u8>,
    contents: Vec<u8>,
    contents_next: Vec<u8>,
    look: Option<(Mark, u8, Vec<u8>)>,
    listener: Listener,
}

impl Scan {
    /// The channel's clock now.
    fn at(&self) -> i64 {
        if self.clocked { self.epoch_ms + self.clock.now * 1000 / SECOND } else { self.now_ms }
    }

    fn feed(&mut self, end: u64, chunk: &[u8], now_ms: i64, marks: &mut VecDeque<Mark>) {
        self.now_ms = now_ms;
        self.held.extend_from_slice(chunk);
        let from = end - self.held.len() as u64;
        let held = std::mem::take(&mut self.held);
        let mut i = 0;
        // One byte more than a packet: where the next one starts is what shows this one is in step.
        while held.len() - i > PACKET {
            if held[i] != 0x47 || held[i + PACKET] != 0x47 {
                i += 1;
                continue;
            }
            self.packet(from + i as u64, &held[i..i + PACKET], marks);
            i += PACKET;
        }
        self.held = held[i..].to_vec();
        let at = self.at();
        if marks.back().is_none_or(|m| at - m.at >= MARK_EVERY_MS) && self.look.is_none() {
            marks.push_back(Mark { pos: from + i as u64, at, picture: false, shown: None });
        }
    }

    fn packet(&mut self, pos: u64, p: &[u8], marks: &mut VecDeque<Mark>) {
        let id = pid(p);
        if id == 0 {
            self.programme.read(p);
            self.tables = p.to_vec();
            return;
        }
        if self.programme.tables == Some(id) {
            self.programme.read(p);
            if starts(p) && !self.contents_next.is_empty() {
                self.contents = std::mem::take(&mut self.contents_next);
            }
            // The list of what is in the stream is a packet or two; a stream that never starts a new
            // one is not collected for ever.
            if starts(p) || (!self.contents_next.is_empty() && self.contents_next.len() < 16 * PACKET) {
                self.contents_next.extend_from_slice(p);
            }
            return;
        }
        if self.programme.clock == Some(id) {
            if let Some(raw) = clock_of(p) {
                self.clock.tick(raw);
                if !self.clocked {
                    // Its clock takes over from the arrival times where those stand, so that time
                    // never runs backwards.
                    self.clocked = true;
                    self.epoch_ms = self.now_ms;
                }
            }
        }
        let when = || times(p).and_then(|(show, _)| self.clock.place(read_time(&p[show..])));
        if let Some((_, kind)) = self.programme.sound.filter(|s| s.0 == id) {
            let when = when();
            self.listener.hear(p, when, kind);
            return;
        }
        let Some((_, kind)) = self.programme.picture.filter(|v| v.0 == id) else { return };
        if starts(p) {
            let shown = when();
            self.settle(marks);
            self.look = Some((Mark { pos, at: self.at(), picture: true, shown }, kind, Vec::new()));
        }
        if let Some((_, _, seen)) = &mut self.look {
            seen.extend_from_slice(&p[if starts(p) { after_header(p) } else { body(p) }..]);
            if seen.len() >= 1024 {
                self.settle(marks);
            }
        }
    }

    fn settle(&mut self, marks: &mut VecDeque<Mark>) {
        if let Some((mark, kind, seen)) = self.look.take() {
            if is_whole_picture(&seen, kind) {
                marks.push_back(mark);
            }
        }
    }

    /// The breaks that are over, as places in what is kept. The sound gives the time a picture is shown;
    /// a player's place is counted from where the picture was sent, so each is taken from a picture.
    fn breaks(&self, marks: &VecDeque<Mark>) -> Vec<Break> {
        let Some(heard_to) = self.listener.now() else { return Vec::new() };
        let shown: Vec<(Key, i64)> = marks.iter().filter(|m| m.picture)
            .filter_map(|m| m.shown.map(|at| (Key { at, offset: m.pos }, m.at))).collect();
        let keys: Vec<Key> = shown.iter().map(|k| k.0).collect();
        let place = |at: i64| {
            let before = shown.partition_point(|k| k.0.at <= at).saturating_sub(1);
            shown.get(before).map(|(key, sent)| sent + (at - key.at) * 1000 / SECOND)
        };
        adverts::over(self.listener.silences(), heard_to).iter().filter_map(|b| {
            let start_ms = place(adverts::goes_out(b.first, &keys).0)?;
            let end_ms = place(adverts::comes_back(b.last, &keys)?.at)?;
            (end_ms > start_ms).then_some(Break { start_ms, end_ms })
        }).collect()
    }

    fn no_breaks_because(&self) -> Option<String> {
        if self.programme.sound.is_none() {
            return self.programme.unread.map(|name| format!("its sound is in a form that cannot be read here ({name})"));
        }
        (self.listener.now().is_some() && !self.listener.is_clear()).then(|| "too much of its sound could not be read".into())
    }

    /// What a player needs before anything else when it starts part of the way in.
    fn opening(&self) -> Vec<u8> {
        let contents = if self.contents.is_empty() { &self.contents_next } else { &self.contents };
        if self.tables.is_empty() || contents.is_empty() { Vec::new() } else { [&self.tables[..], contents].concat() }
    }
}

#[derive(Default)]
struct Inner {
    segments: VecDeque<Segment>,
    file: Option<File>,
    end: u64,
    kept: u64,
    next_seq: u64,
    scan: Scan,
    marks: VecDeque<Mark>,
    room_checked_ms: i64,
    came_ms: i64,
    /// The waits between pieces lately: when each was over, and how long it was.
    waits: VecDeque<(i64, i64)>,
}

enum Place {
    /// In this file, `left` bytes from there to the end of what is written in it.
    Here { from: u64, left: u64, path: PathBuf },
    /// No longer kept: the oldest place that is.
    Gone(u64),
    Newest,
}

pub struct TimeshiftBuffer {
    pub key: String,
    pub dir: PathBuf,
    pub retention_ms: u64,
    wall: WallClock,
    room: Room,
    inner: RwLock<Inner>,
    end_tx: watch::Sender<u64>,
    ended: AtomicBool,
}

/// Removes stale timeshift directories from previous server runs.
pub fn cleanup_stale_timeshift(data_dir: &Path) {
    let ts_dir = data_dir.join("timeshift");
    if ts_dir.exists() {
        let _ = fs::remove_dir_all(&ts_dir);
    }
}

impl TimeshiftBuffer {
    pub fn new(key: &str, data_dir: &Path, retention_minutes: u64, wall: WallClock) -> std::io::Result<Arc<Self>> {
        Self::with_room(key, data_dir, retention_minutes, wall, Arc::new(crate::host::free_disk_bytes))
    }

    pub fn with_room(key: &str, data_dir: &Path, retention_minutes: u64, wall: WallClock, room: Room) -> std::io::Result<Arc<Self>> {
        // A folder of its own each time: a television may still be reading what an earlier opening of
        // the same channel left.
        static OPENED: AtomicU64 = AtomicU64::new(0);
        let n = OPENED.fetch_add(1, Ordering::Relaxed);
        let dir = data_dir.join("timeshift").join(format!("{}-{n}", &key[..key.len().min(16)]));
        if dir.exists() {
            let _ = fs::remove_dir_all(&dir);
        }
        fs::create_dir_all(&dir)?;
        Ok(Arc::new(Self {
            key: key.to_string(),
            dir,
            retention_ms: retention_minutes.max(1) * 60 * 1000,
            wall,
            room,
            inner: RwLock::default(),
            end_tx: watch::channel(0).0,
            ended: AtomicBool::new(false),
        }))
    }

    pub fn write_chunk(&self, chunk: &[u8]) -> std::io::Result<()> {
        self.write_as_of((self.wall)(), chunk)
    }

    /// As [`TimeshiftBuffer::write_chunk`], for a piece that came at `now` and was held until this began.
    pub fn write_as_of(&self, now: i64, chunk: &[u8]) -> std::io::Result<()> {
        if self.ended.load(Ordering::SeqCst) || chunk.is_empty() {
            return Ok(());
        }
        let end = {
            let mut guard = self.inner.write().unwrap_or_else(|e| e.into_inner());
            let inner = &mut *guard;
            if inner.end == 0 {
                inner.scan.epoch_ms = now;
                inner.marks.push_back(Mark { pos: 0, at: now, picture: false, shown: None });
            }
            if inner.file.is_none() || inner.segments.back().is_none_or(|s| now - s.start_ms >= SEGMENT_TARGET_DURATION_MS) {
                let path = self.dir.join(format!("seg_{:08}.ts", inner.next_seq));
                inner.next_seq += 1;
                inner.file = Some(OpenOptions::new().create(true).append(true).open(&path)?);
                inner.segments.push_back(Segment { from: inner.end, bytes: 0, start_ms: now, end_ms: now, path });
                self.prune(inner, now);
            }
            if let Some(file) = &mut inner.file {
                file.write_all(chunk)?;
            }
            if inner.end > 0 && now - inner.came_ms >= WAIT_MS {
                inner.waits.push_back((now, now - inner.came_ms));
            }
            inner.came_ms = now;
            while inner.waits.front().is_some_and(|(over, _)| now - over > WAITS_KEPT_MS) {
                inner.waits.pop_front();
            }
            inner.end += chunk.len() as u64;
            inner.kept += chunk.len() as u64;
            if let Some(last) = inner.segments.back_mut() {
                last.bytes += chunk.len() as u64;
                last.end_ms = now;
            }
            inner.scan.feed(inner.end, chunk, now, &mut inner.marks);
            inner.end
        };
        self.end_tx.send_replace(end);
        Ok(())
    }

    fn prune(&self, inner: &mut Inner, now: i64) {
        let mut short = 0;
        if now - inner.room_checked_ms >= ROOM_CHECK_MS {
            inner.room_checked_ms = now;
            short = (self.room)(&self.dir).map_or(0, |free| KEEP_FREE_BYTES.saturating_sub(free));
        }
        let too_old = now.saturating_sub(self.retention_ms as i64);
        while inner.segments.len() > 1 {
            let old = &inner.segments[0];
            let for_room = short > 0 && inner.segments.len() > FEWEST_SEGMENTS;
            if old.end_ms >= too_old && !for_room {
                break;
            }
            short = short.saturating_sub(old.bytes);
            inner.kept -= old.bytes;
            let _ = fs::remove_file(&old.path);
            inner.segments.pop_front();
        }
        let oldest = inner.segments.front().map_or(0, |s| s.from);
        while inner.marks.front().is_some_and(|m| m.pos < oldest) {
            inner.marks.pop_front();
        }
        if let Some(from) = inner.marks.iter().find_map(|m| m.shown) {
            inner.scan.listener.forget_before(from);
        }
    }

    pub fn info(&self) -> TimeshiftInfo {
        let inner = self.inner.read().unwrap_or_else(|e| e.into_inner());
        let (start_ms, end_ms) = Self::ends(&inner);
        TimeshiftInfo {
            available: inner.end > 0,
            key: self.key.clone(),
            start_ms,
            end_ms,
            duration_seconds: (end_ms - start_ms).max(0) as u64 / 1000,
            segment_count: inner.segments.len(),
            total_bytes: inner.kept,
            retention_minutes: self.retention_ms / (60 * 1000),
            player_start_ms: None,
            player_for_ms: None,
            breaks: inner.scan.breaks(&inner.marks),
            no_breaks_because: inner.scan.no_breaks_because(),
        }
    }

    fn ends(inner: &Inner) -> (i64, i64) {
        let end = if inner.end == 0 { 0 } else { inner.scan.at() };
        (inner.marks.front().map_or(end, |m| m.at), end)
    }

    pub fn buffer_seconds(&self) -> u64 {
        let (from, to) = Self::ends(&self.inner.read().unwrap_or_else(|e| e.into_inner()));
        (to - from).max(0) as u64 / 1000
    }

    /// Where its newest end is, on the channel's clock.
    pub fn end_ms(&self) -> i64 {
        Self::ends(&self.inner.read().unwrap_or_else(|e| e.into_inner())).1
    }

    /// When the channel's clock began, once anything has come.
    pub fn epoch_ms(&self) -> Option<i64> {
        let inner = self.inner.read().unwrap_or_else(|e| e.into_inner());
        (inner.end > 0).then_some(inner.scan.epoch_ms)
    }

    /// When a place in the channel went out, by the channel's clock.
    pub fn at_of(&self, pos: u64) -> Option<i64> {
        let inner = self.inner.read().unwrap_or_else(|e| e.into_inner());
        let before = inner.marks.partition_point(|m| m.pos <= pos);
        before.checked_sub(1).and_then(|i| inner.marks.get(i)).or(inner.marks.front()).map(|m| m.at)
    }

    #[cfg(test)]
    fn scan_at(&self) -> i64 {
        self.inner.read().unwrap().scan.at()
    }

    /// A reader for a television that wants the channel as it goes out, and where on the channel's
    /// clock it starts (none: at the very beginning).
    ///
    /// It starts a little behind the newest, and further back by what may be left of a wait for the next
    /// piece, going by the longest there has lately been: or its picture would stop until that came.
    pub fn read_live(self: &Arc<Self>) -> (Reader, Option<i64>) {
        let start = {
            let inner = self.inner.read().unwrap_or_else(|e| e.into_inner());
            let at = inner.scan.at();
            let longest = inner.waits.iter().map(|(_, wait)| *wait).max().unwrap_or(0);
            let left_of_it = (longest - ((self.wall)() - inner.came_ms).max(0)).max(0);
            let behind = (JOIN_BEHIND_MS + left_of_it).min(JOIN_MOST_BEHIND_MS);
            let whole = inner.segments.front().is_none_or(|s| s.from == 0);
            (!whole || (inner.end > 0 && at - inner.scan.epoch_ms > behind)).then_some(at - behind)
        };
        match start {
            Some(at) => {
                let (reader, from) = self.read_from(at);
                (reader, Some(from))
            }
            None => (self.reader(0, Vec::new()), None),
        }
    }

    /// A reader from a time on the channel's clock: the last whole picture before it, or the oldest
    /// that is kept. Returns where it really starts.
    pub fn read_from(self: &Arc<Self>, at_ms: i64) -> (Reader, i64) {
        let (mark, opening) = {
            let inner = self.inner.read().unwrap_or_else(|e| e.into_inner());
            let before = inner.marks.partition_point(|m| m.at <= at_ms);
            let picture = inner.marks.range(..before).rev().take_while(|m| at_ms - m.at <= PICTURE_WITHIN_MS).find(|m| m.picture);
            // Before anything that is kept: the first whole picture that is, if it is near the start.
            let first = || {
                let oldest = inner.marks.front()?;
                inner.marks.iter().take_while(|m| m.at - oldest.at <= PICTURE_WITHIN_MS).find(|m| m.picture).or(Some(oldest))
            };
            let mark = picture.or_else(|| before.checked_sub(1).and_then(|i| inner.marks.get(i))).or_else(first).copied();
            (mark.unwrap_or(Mark { pos: inner.segments.front().map_or(0, |s| s.from), at: at_ms, picture: false, shown: None }), inner.scan.opening())
        };
        (self.reader(mark.pos, if mark.pos == 0 { Vec::new() } else { opening }), mark.at)
    }

    fn reader(self: &Arc<Self>, pos: u64, opening: Vec<u8>) -> Reader {
        Reader { buffer: self.clone(), pos, opening, open: None, end: self.end_tx.subscribe() }
    }

    fn place(&self, pos: u64) -> Place {
        let inner = self.inner.read().unwrap_or_else(|e| e.into_inner());
        if pos >= inner.end {
            return Place::Newest;
        }
        let after = inner.segments.partition_point(|s| s.from <= pos);
        match after.checked_sub(1).and_then(|i| inner.segments.get(i)) {
            Some(s) => Place::Here { from: s.from, left: s.from + s.bytes - pos, path: s.path.clone() },
            None => {
                let oldest = inner.segments.front().map_or(inner.end, |s| s.from);
                Place::Gone(inner.marks.iter().find(|m| m.picture && m.pos >= oldest).map_or(oldest, |m| m.pos))
            }
        }
    }

    /// Nothing more is coming. Televisions behind the newest end still get what is left; the folder
    /// goes with the last of them.
    pub fn finish(&self) {
        self.ended.store(true, Ordering::SeqCst);
        self.end_tx.send_modify(|_| {});
    }

    /// Ends it for everybody at once, and deletes it.
    pub fn close(&self) {
        self.finish();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl Drop for TimeshiftBuffer {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// One television's place in the kept part of a channel.
pub struct Reader {
    buffer: Arc<TimeshiftBuffer>,
    pos: u64,
    opening: Vec<u8>,
    open: Option<(u64, Arc<File>)>,
    end: watch::Receiver<u64>,
}

impl Reader {
    /// How far into the channel it has read.
    pub fn pos(&self) -> u64 {
        self.pos
    }

    /// The next piece, waiting for it at the newest end. None once the channel has stopped coming
    /// and everything kept of it has been read.
    pub async fn next(&mut self) -> Option<Bytes> {
        if !self.opening.is_empty() {
            return Some(Bytes::from(std::mem::take(&mut self.opening)));
        }
        loop {
            // In this order, or an ending between the two would never be seen.
            self.end.borrow_and_update();
            let ended = self.buffer.ended.load(Ordering::SeqCst);
            match self.buffer.place(self.pos) {
                Place::Newest if ended => return None,
                Place::Newest => self.end.changed().await.ok()?,
                Place::Gone(oldest) => {
                    eprintln!("live rewind {}: a television was further back than is kept; it goes on from the oldest part", self.buffer.key);
                    self.pos = oldest;
                }
                Place::Here { from, left, path } => {
                    let (pos, known) = (self.pos, self.open.take().filter(|(f, _)| *f == from).map(|(_, file)| file));
                    let read = tokio::task::spawn_blocking(move || -> std::io::Result<(Arc<File>, Vec<u8>)> {
                        let file = match known {
                            Some(file) => file,
                            None => Arc::new(File::open(path)?),
                        };
                        let mut bytes = vec![0; left.min(BLOCK) as usize];
                        file.read_exact_at(&mut bytes, pos - from)?;
                        Ok((file, bytes))
                    }).await.ok()?;
                    match read {
                        Ok((file, bytes)) => {
                            self.open = Some((from, file));
                            self.pos += bytes.len() as u64;
                            return Some(Bytes::from(bytes));
                        }
                        // Deleted between finding it and opening it: look again. With the whole
                        // folder gone there is nothing to look for.
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound && self.buffer.dir.exists() => tokio::task::yield_now().await,
                        Err(e) => {
                            if !ended {
                                eprintln!("live rewind {}: the kept part cannot be read: {e}", self.buffer.key);
                            }
                            return None;
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "timeshift_tests.rs"]
mod tests;
