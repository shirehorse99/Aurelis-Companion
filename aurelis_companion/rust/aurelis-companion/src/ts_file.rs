//! Reads a finished television file (MPEG transport stream) from end to end: how long it runs, where it
//! can be cut, and where its sound falls silent. Nothing here decides anything; `adverts.rs` does.
//!
//! Only the sound is decoded. Decoding two hours of picture would keep a small server busy for ten
//! minutes; the sound of the same file takes seconds, and it is the sound that gives adverts away.

use std::io::Read;
use symphonia_codec_aac::AacDecoder;
use symphonia_core::codecs::audio::well_known::{CODEC_ID_AAC, CODEC_ID_MP2};
use symphonia_core::codecs::audio::{AudioCodecParameters, AudioDecoder, AudioDecoderOptions};
use symphonia_core::packet::PacketRef;
use symphonia_core::units::{Duration, Timestamp};

pub const PACKET: usize = 188;
/// Everything here is counted in the stream's own 90 kHz ticks.
pub const SECOND: i64 = 90_000;
const WRAP: i64 = 1 << 33;
/// A step longer than this is a join between two pieces of archive, not time passing.
const MAX_STEP: i64 = 10 * SECOND;
/// Quieter than this is silence: 60 dB below full scale. An advert's own silence is absolute.
const QUIET: f32 = 0.001;
/// Shorter gaps than this are speech.
const MIN_SILENCE: i64 = SECOND / 5;
/// The two wrappings AAC comes in: a provider's, and an aerial's HD channels'.
const ADTS: u8 = 0x0f;
const LATM: u8 = 0x11;

/// One packet, in step, and where it is in the file.
pub struct Packets<R> {
    from: R,
    buf: Vec<u8>,
    at: usize,
    offset: u64,
    ended: bool,
}

impl<R: Read> Packets<R> {
    pub fn new(from: R) -> Self {
        Self { from, buf: Vec::with_capacity(1024 * 1024), at: 0, offset: 0, ended: false }
    }

    /// The next packet and its place in the file. Bytes out of step are passed over.
    pub fn next(&mut self) -> std::io::Result<Option<(u64, [u8; PACKET])>> {
        loop {
            let left = self.buf.len() - self.at;
            if left <= PACKET && !self.ended {
                self.offset += self.at as u64;
                self.buf.drain(..self.at);
                self.at = 0;
                let had = self.buf.len();
                self.buf.resize(1024 * 1024, 0);
                let n = self.from.read(&mut self.buf[had..])?;
                self.buf.truncate(had + n);
                self.ended = n == 0;
                continue;
            }
            if left < PACKET {
                return Ok(None);
            }
            let b = &self.buf[self.at..];
            if b[0] == 0x47 && b.get(PACKET).is_none_or(|n| *n == 0x47) {
                let mut p = [0u8; PACKET];
                p.copy_from_slice(&b[..PACKET]);
                let offset = self.offset + self.at as u64;
                self.at += PACKET;
                return Ok(Some((offset, p)));
            }
            self.at += 1;
        }
    }
}

pub fn pid(p: &[u8]) -> u16 {
    (u16::from(p[1] & 0x1f) << 8) | u16::from(p[2])
}

/// Whether a new table or picture starts in this packet.
pub fn starts(p: &[u8]) -> bool {
    p[1] & 0x40 != 0
}

/// Where the packet's own bytes begin, or `PACKET` when it has none.
pub fn body(p: &[u8]) -> usize {
    match p[3] & 0x30 {
        0x10 => 4,
        0x30 => (5 + p[4] as usize).min(PACKET),
        _ => PACKET,
    }
}

pub fn clock_of(p: &[u8]) -> Option<i64> {
    (p[3] & 0x20 != 0 && p[4] >= 7 && p[5] & 0x10 != 0).then(|| {
        i64::from(p[6]) << 25 | i64::from(p[7]) << 17 | i64::from(p[8]) << 9 | i64::from(p[9]) << 1 | i64::from(p[10] >> 7)
    })
}

/// The five bytes of a time in a PES header.
pub fn read_time(b: &[u8]) -> i64 {
    i64::from(b[0] >> 1 & 7) << 30 | i64::from(b[1]) << 22 | i64::from(b[2] >> 1) << 15 | i64::from(b[3]) << 7 | i64::from(b[4] >> 1)
}

/// Where the times stand in a packet that starts a PES: the show time, and the decode time when it has its own.
pub fn times(p: &[u8]) -> Option<(usize, Option<usize>)> {
    let b = body(p);
    if !starts(p) || b + 14 > PACKET || p[b..b + 3] != [0, 0, 1] || p[b + 6] & 0xc0 != 0x80 || p[b + 7] & 0x80 == 0 {
        return None;
    }
    let decode = (p[b + 7] & 0x40 != 0 && b + 19 <= PACKET).then_some(b + 14);
    Some((b + 9, decode))
}

/// Where the stream's own bytes start in a packet that starts a PES.
pub fn after_header(p: &[u8]) -> usize {
    let b = body(p);
    if b + 9 > PACKET { PACKET } else { (b + 9 + p[b + 8] as usize).min(PACKET) }
}

/// The stream's clock as one unbroken line from nought, over joins and past its wrap.
#[derive(Default, Clone)]
pub struct Clock {
    raw: Option<i64>,
    pub now: i64,
    /// Where it first jumped, if it has: something is missing there, or another piece begins.
    pub joined: Option<i64>,
}

impl Clock {
    pub fn tick(&mut self, raw: i64) {
        if let Some(last) = self.raw {
            let step = (raw - last).rem_euclid(WRAP);
            if step <= MAX_STEP {
                self.now += step;
            } else {
                self.joined.get_or_insert(self.now);
            }
        }
        self.raw = Some(raw);
    }

    /// Where a time written in the stream falls on the line; none when it belongs to another piece of it.
    pub fn place(&self, raw: i64) -> Option<i64> {
        let ahead = (raw - self.raw? + WRAP / 2).rem_euclid(WRAP) - WRAP / 2;
        (ahead.abs() <= MAX_STEP).then_some(self.now + ahead)
    }
}

/// What the file says is in it.
#[derive(Default, Clone, Debug, PartialEq)]
pub struct Programme {
    pub tables: Option<u16>,
    pub clock: Option<u16>,
    pub picture: Option<(u16, u8)>,
    pub sound: Option<(u16, u8)>,
    /// A soundtrack that is there but cannot be read, by name.
    pub unread: Option<&'static str>,
}

impl Programme {
    /// Reads the two tables that say which packets are which, as they go by.
    pub fn read(&mut self, p: &[u8]) {
        let b = body(p);
        if !starts(p) || b >= PACKET {
            return;
        }
        let t = &p[(b + 1 + p[b] as usize).min(PACKET)..];
        let len = |t: &[u8]| (3 + ((t[1] as usize & 0x0f) << 8 | t[2] as usize)).saturating_sub(4).min(t.len());
        if pid(p) == 0 && t.len() > 12 && t[0] == 0 {
            for e in t[8..len(t).max(8)].chunks_exact(4) {
                if e[0] != 0 || e[1] != 0 {
                    self.tables = Some(u16::from(e[2] & 0x1f) << 8 | u16::from(e[3]));
                    break;
                }
            }
        } else if self.tables == Some(pid(p)) && t.len() > 12 && t[0] == 2 {
            self.clock = Some(u16::from(t[8] & 0x1f) << 8 | u16::from(t[9]));
            let end = len(t);
            let mut i = 12 + ((t[10] as usize & 0x0f) << 8 | t[11] as usize);
            let (mut picture, mut sound, mut unread) = (None, None, None);
            while i + 5 <= end {
                let (kind, id) = (t[i], u16::from(t[i + 1] & 0x1f) << 8 | u16::from(t[i + 2]));
                match kind {
                    0x01 | 0x02 | 0x1b | 0x24 => picture = picture.or(Some((id, kind))),
                    0x03 | 0x04 | ADTS | LATM => sound = sound.or(Some((id, kind))),
                    0x81 | 0x87 | 0x06 => unread = unread.or(Some("Dolby Digital")),
                    _ => {}
                }
                i += 5 + ((t[i + 3] as usize & 0x0f) << 8 | t[i + 4] as usize);
            }
            (self.picture, self.sound) = (picture, sound);
            self.unread = if sound.is_none() { unread } else { None };
        }
    }
}

/// A place the picture can be started from.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Key {
    pub at: i64,
    pub offset: u64,
}

#[derive(Debug, Default)]
pub struct Reading {
    /// The first and last picture.
    pub from: i64,
    pub to: i64,
    pub keys: Vec<Key>,
    /// Where the sound falls silent, and where it comes back.
    pub silences: Vec<(i64, i64)>,
    pub pictures: u64,
    /// Sound that could not be decoded, in frames of about a fiftieth of a second.
    pub bad_sound: u64,
    pub sound: u64,
    /// Where its clock first jumps. A player counts the jump as time and this does not, so past it the
    /// two no longer agree on where anything is.
    pub joined: Option<i64>,
    /// How loud it was at its loudest in each tenth of a second, 1.0 being as loud as can be, and when the
    /// first of them began. Empty unless asked for.
    pub levels: Vec<f32>,
    pub levels_from: i64,
    pub print: Print,
    /// Where one piece of sound does not follow on from the last to the thousandth of a second: something was
    /// lost there, or cut out. A file that has had its breaks taken out has one at seven cuts in eight.
    pub seams: Vec<i64>,
}

/// How strong the sound was in each fiftieth of a second, in half decibels above silence: enough to know
/// a clip again when it comes round, in 180 KB an hour.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Print {
    pub from: i64,
    pub steps: Vec<u8>,
}

/// One step of a [`Print`].
pub const STEP: i64 = SECOND / 50;

/// As [`read`], keeping the levels too.
pub fn read_with_levels(from: impl Read, go_on: impl FnMut(u64) -> Result<(), String>) -> Result<Reading, String> {
    read_as(from, Ear { measures: true, prints: true, ..Default::default() }, go_on)
}

/// Reads the whole file. `go_on` is asked every few megabytes, and says why to stop.
pub fn read(from: impl Read, go_on: impl FnMut(u64) -> Result<(), String>) -> Result<Reading, String> {
    read_as(from, Ear { prints: true, ..Default::default() }, go_on)
}

fn read_as(from: impl Read, mut ear: Ear, mut go_on: impl FnMut(u64) -> Result<(), String>) -> Result<Reading, String> {
    let mut packets = Packets::new(from);
    let mut programme = Programme::default();
    let mut clock = Clock::default();
    let mut out = Reading { from: i64::MAX, to: i64::MIN, ..Default::default() };
    let mut look = Look::default();
    let mut asked = 0u64;
    while let Some((offset, p)) = packets.next().map_err(|e| format!("the file could not be read: {e}"))? {
        if offset - asked >= 4 * 1024 * 1024 {
            asked = offset;
            go_on(offset)?;
        }
        let id = pid(&p);
        if id == 0 || programme.tables == Some(id) {
            programme.read(&p);
            continue;
        }
        if programme.clock == Some(id) {
            if let Some(raw) = clock_of(&p) {
                clock.tick(raw);
            }
        }
        let when = times(&p).and_then(|(show, _)| clock.place(read_time(&p[show..])));
        if let Some((_, kind)) = programme.picture.filter(|v| v.0 == id) {
            if starts(&p) {
                look.settle(&mut out.keys);
                if let Some(at) = when {
                    out.pictures += 1;
                    out.from = out.from.min(at);
                    out.to = out.to.max(at);
                    look = Look { at: Some(Key { at, offset }), kind, seen: Vec::new() };
                }
                look.add(&p[after_header(&p)..], &mut out.keys);
            } else {
                look.add(&p[body(&p)..], &mut out.keys);
            }
        } else if let Some((_, kind)) = programme.sound.filter(|s| s.0 == id) {
            let start = if starts(&p) { after_header(&p) } else { body(&p) };
            ear.hear(&p[start..], when, kind, &mut out);
        }
    }
    look.settle(&mut out.keys);
    ear.stop(&mut out);
    out.joined = clock.joined;
    if out.pictures == 0 {
        return Err("no picture was found in the file".into());
    }
    if out.sound == 0 {
        return Err(match programme.unread {
            Some(name) => format!("its sound is in a form that cannot be read here ({name})"),
            None => "no sound was found in the file".into(),
        });
    }
    if out.bad_sound * 50 > out.sound {
        return Err("too much of its sound could not be read".into());
    }
    Ok(out)
}

/// Whether these first bytes of a picture are of one that needs no other to be shown.
pub fn is_whole_picture(seen: &[u8], kind: u8) -> bool {
    seen.windows(4).any(|w| w[..3] == [0, 0, 1] && match kind {
        0x1b => matches!(w[3] & 0x1f, 5 | 7),
        0x24 => matches!(w[3] >> 1 & 0x3f, 16..=21 | 32 | 33),
        _ => w[3] == 0xb3,
    })
}

/// Looks at the first bytes of a picture for the marks of one that needs no other.
#[derive(Default)]
struct Look {
    at: Option<Key>,
    kind: u8,
    seen: Vec<u8>,
}

impl Look {
    fn add(&mut self, bytes: &[u8], keys: &mut Vec<Key>) {
        if self.at.is_some() {
            self.seen.extend_from_slice(bytes);
            if self.seen.len() >= 1024 {
                self.settle(keys);
            }
        }
    }

    fn settle(&mut self, keys: &mut Vec<Key>) {
        let Some(key) = self.at.take() else { return };
        if is_whole_picture(&self.seen, self.kind) {
            keys.push(key);
        }
        self.seen.clear();
    }
}

/// The same for a channel as it comes in, for as long as it does.
#[derive(Default)]
pub struct Listener {
    ear: Ear,
    heard: Reading,
}

impl Listener {
    /// A packet of the channel's sound. `when` is the time it says it begins at, on the channel's clock.
    pub fn hear(&mut self, p: &[u8], when: Option<i64>, kind: u8) {
        self.ear.hear(&p[if starts(p) { after_header(p) } else { body(p) }..], when, kind, &mut self.heard);
        // A frame is kept until the whole of it has come, which is never where nothing here is a frame.
        if self.ear.held.len() > 64 * 1024 {
            self.ear.held.clear();
            self.ear.due = None;
        }
    }

    pub fn silences(&self) -> &[(i64, i64)] {
        &self.heard.silences
    }

    /// How far it has listened, on the channel's clock.
    pub fn now(&self) -> Option<i64> {
        self.ear.now.map(|n| n as i64)
    }

    pub fn forget_before(&mut self, at: i64) {
        let gone = self.heard.silences.partition_point(|s| s.1 < at);
        self.heard.silences.drain(..gone);
    }

    /// Whether what has come so far could be made out.
    pub fn is_clear(&self) -> bool {
        self.heard.sound > 0 && self.heard.bad_sound * 50 <= self.heard.sound
    }
}

/// Follows the sound, frame by frame, for silence.
#[derive(Default)]
struct Ear {
    held: Vec<u8>,
    /// The time the next packet of sound begins at, and where in `held` it does.
    due: Option<(usize, i64)>,
    now: Option<f64>,
    decoder: Option<(u32, u8, Box<dyn AudioDecoder>)>,
    /// What the last frame of an aerial's AAC said the ones after it are.
    latm: Option<Latm>,
    samples: Vec<f32>,
    quiet_from: Option<f64>,
    /// Whether it keeps how loud everything was.
    measures: bool,
    /// Whether it keeps a [`Print`], and the step of it that is being added up: which, the sum and how many.
    prints: bool,
    adding: (usize, f64, u32),
}

/// Further on than this from the last one is the clock jumping, not time passing.
const LEVELS_APART: usize = 6000;

impl Ear {
    fn add_to_print(&mut self, at: f64, part: &[f32], out: &mut Reading) {
        if out.print.steps.is_empty() && self.adding.2 == 0 {
            out.print.from = at as i64;
        }
        let step = ((at - out.print.from as f64) / STEP as f64).max(0.0) as usize;
        if step != self.adding.0 {
            self.end_step(out);
            self.adding = (step, 0.0, 0);
        }
        self.adding.1 += part.iter().map(|s| f64::from(*s) * f64::from(*s)).sum::<f64>();
        self.adding.2 += part.len() as u32;
    }

    fn end_step(&mut self, out: &mut Reading) {
        let (step, sum, n) = self.adding;
        if n > 0 && step >= out.print.steps.len() && step < out.print.steps.len() + LEVELS_APART * 5 {
            out.print.steps.resize(step, 0);
            out.print.steps.push((20.0 * (sum / f64::from(n)).max(1e-12).log10() + 120.0) as u8);
        }
    }

    fn measure(at: f64, part: &[f32], out: &mut Reading) {
        if out.levels.is_empty() {
            out.levels_from = at as i64;
        }
        let tenth = ((at - out.levels_from as f64) / (SECOND / 10) as f64).max(0.0) as usize;
        if tenth < out.levels.len() + LEVELS_APART {
            if tenth >= out.levels.len() {
                out.levels.resize(tenth + 1, 0.0);
            }
            out.levels[tenth] = part.iter().fold(out.levels[tenth], |m, s| m.max(s.abs()));
        }
    }

    fn hear(&mut self, bytes: &[u8], when: Option<i64>, kind: u8, out: &mut Reading) {
        if let Some(at) = when {
            self.due = Some((self.held.len(), at));
        }
        self.held.extend_from_slice(bytes);
        let mut i = 0;
        while let Some((skip, frame)) = frame_at(&self.held[i..], kind) {
            i += skip;
            let Some(frame) = frame else { continue };
            if self.held.len() < i + frame.len {
                break;
            }
            if let Some((_, at)) = self.due.take_if(|d| d.0 <= i) {
                if self.now.is_some_and(|n| (at as f64 - n).abs() > (SECOND / 1000) as f64) {
                    out.seams.push(at);
                }
                self.now = Some(at as f64);
            }
            if let Some(now) = self.now {
                let whole = &self.held[i..i + frame.len];
                let sound = if kind == LATM { unwrap(whole, &mut self.latm) } else { Some(whole[frame.header..].to_vec()) };
                match (sound, if kind == LATM { self.latm.map(|l| (l.rate, l.channels)) } else { Some((frame.rate, frame.channels)) }) {
                    (Some(sound), Some((rate, channels))) => {
                        self.frame(&sound, rate, channels, frame.samples, now, kind, out);
                        self.now = Some(now + frame.samples as f64 * SECOND as f64 / f64::from(rate));
                    }
                    _ => {
                        out.sound += 1;
                        out.bad_sound += 1;
                        self.loud(now, out);
                    }
                }
            }
            i += frame.len;
        }
        self.held.drain(..i);
        if let Some(d) = &mut self.due {
            d.0 = d.0.saturating_sub(i);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn frame(&mut self, sound: &[u8], rate: u32, channels: u8, samples: usize, now: f64, kind: u8, out: &mut Reading) {
        out.sound += 1;
        if self.decoder.as_ref().is_none_or(|d| (d.0, d.1) != (rate, channels)) {
            self.decoder = decoder(rate, channels, kind).map(|d| (rate, channels, d));
        }
        let packet = PacketRef::new(0, Timestamp::default(), Duration::default(), sound);
        let heard = self.decoder.as_mut().and_then(|(_, _, d)| d.decode_ref(&packet).ok().map(|b| b.copy_to_vec_interleaved(&mut self.samples)));
        if heard.is_none() {
            out.bad_sound += 1;
            self.loud(now, out);
            return;
        }
        let samples_heard = std::mem::take(&mut self.samples);
        let channels = (samples_heard.len() / samples.max(1)).max(1);
        let step = 128 * channels;
        for (n, part) in samples_heard.chunks(step).enumerate() {
            let at = now + (n * 128) as f64 * SECOND as f64 / f64::from(rate);
            if self.measures {
                Self::measure(at, part, out);
            }
            if self.prints {
                self.add_to_print(at, part, out);
            }
            if part.iter().all(|s| s.abs() < QUIET) {
                self.quiet_from.get_or_insert(at);
            } else {
                self.loud(at, out);
            }
        }
        self.samples = samples_heard;
    }

    fn loud(&mut self, at: f64, out: &mut Reading) {
        if let Some(from) = self.quiet_from.take() {
            if at - from >= MIN_SILENCE as f64 {
                out.silences.push((from as i64, at as i64));
            }
        }
    }

    fn stop(&mut self, out: &mut Reading) {
        if let Some(now) = self.now {
            self.loud(now, out);
        }
        self.end_step(out);
    }
}

struct Frame {
    len: usize,
    header: usize,
    rate: u32,
    channels: u8,
    samples: usize,
}

/// The next frame of sound: how many bytes to pass over to reach it, and what it is. None: more is needed.
fn frame_at(b: &[u8], kind: u8) -> Option<(usize, Option<Frame>)> {
    let at = b.windows(2).position(|w| match kind {
        ADTS => w[0] == 0xff && w[1] & 0xf6 == 0xf0,
        LATM => is_loas(w),
        _ => w[0] == 0xff && w[1] & 0xe6 == 0xe4,
    });
    let Some(at) = at else {
        return (b.len() > 1).then(|| (b.len() - 1, None)).filter(|s| s.0 > 0);
    };
    let h = &b[at..];
    if h.len() < 7 {
        return if at > 0 { Some((at, None)) } else { None };
    }
    let frame = match kind {
        ADTS => adts(h),
        LATM => loas(h),
        _ => mp2(h),
    };
    Some(match frame {
        Some(f) => (at, Some(f)),
        None => (at + 1, None),
    })
}

const RATES: [u32; 13] = [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350];

fn adts(h: &[u8]) -> Option<Frame> {
    let len = (h[3] as usize & 3) << 11 | (h[4] as usize) << 3 | h[5] as usize >> 5;
    let header = if h[1] & 1 == 1 { 7 } else { 9 };
    (len > header && h[6] & 3 == 0).then_some(())?;
    Some(Frame { len, header, rate: *RATES.get(h[2] as usize >> 2 & 15)?, channels: (h[2] & 1) << 2 | h[3] >> 6, samples: 1024 })
}

fn is_loas(w: &[u8]) -> bool {
    w[0] == 0x56 && w[1] & 0xe0 == 0xe0
}

/// A frame of an aerial's AAC. What rate it is and how many channels it has are inside it ([`unwrap`]).
fn loas(h: &[u8]) -> Option<Frame> {
    let len = 3 + ((h[1] as usize & 0x1f) << 8 | h[2] as usize);
    // Its mark is short enough to turn up inside the sound; the next frame's stands right behind a real one.
    h.get(len..len + 2).is_none_or(is_loas).then_some(Frame { len, header: 3, rate: 0, channels: 0, samples: 1024 })
}

/// Reads bits, first to last, and says when there are no more.
struct Bits<'a> {
    of: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    fn take(&mut self, n: usize) -> Option<u32> {
        let mut v = 0;
        for _ in 0..n {
            v = v << 1 | u32::from(self.of.get(self.at / 8)? >> (7 - self.at % 8) & 1);
            self.at += 1;
        }
        Some(v)
    }

    /// A number that says first how many bytes it takes.
    fn number(&mut self) -> Option<usize> {
        let bytes = self.take(2)? as usize + 1;
        self.take(bytes * 8).map(|n| n as usize)
    }

    fn rate(&mut self) -> Option<u32> {
        match self.take(4)? {
            15 => self.take(24),
            n => RATES.get(n as usize).copied(),
        }
    }

    fn kind(&mut self) -> Option<u32> {
        match self.take(5)? {
            31 => Some(32 + self.take(6)?),
            n => Some(n),
        }
    }
}

/// How an aerial's AAC is laid out: one programme, one layer, one frame at a time, which is all a
/// television channel is sent as. Anything else is not read.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Latm {
    rate: u32,
    channels: u8,
}

impl Latm {
    fn read(b: &mut Bits) -> Option<Self> {
        let newer = b.take(1)? == 1;
        if newer {
            (b.take(1)? == 0).then_some(())?;
            b.number()?;
        }
        // The same timing throughout; then one frame, one programme, one layer, each written less one.
        b.take(1)?;
        (b.take(6)? == 0 && b.take(4)? == 0 && b.take(3)? == 0).then_some(())?;
        let end = if newer { Some(b.number()? + b.at) } else { None };
        let mut kind = b.kind()?;
        let rate = b.rate()?;
        let channels = b.take(4)? as u8;
        // The upper half of the sound is sent apart, for those who want it. The lower half is enough here.
        if kind == 5 || kind == 29 {
            b.rate()?;
            kind = b.kind()?;
        }
        (kind == 2 && b.take(1)? == 0).then_some(())?;
        if b.take(1)? == 1 {
            b.take(14)?;
        }
        b.take(1)?;
        b.at = end.unwrap_or(b.at);
        // How long each frame is stands before it, and nothing else does.
        (b.take(3)? == 0).then_some(())?;
        b.take(8)?;
        if b.take(1)? == 1 {
            if newer {
                b.number()?;
            } else {
                while b.take(9)? >> 8 == 1 {}
            }
        }
        if b.take(1)? == 1 {
            b.take(8)?;
        }
        Some(Self { rate, channels })
    }
}

/// The sound inside a frame of an aerial's AAC, which begins at any bit of a byte.
fn unwrap(frame: &[u8], laid_out: &mut Option<Latm>) -> Option<Vec<u8>> {
    let mut b = Bits { of: frame.get(3..)?, at: 0 };
    if b.take(1)? == 0 {
        *laid_out = Latm::read(&mut b);
    }
    laid_out.as_ref()?;
    let mut len = 0;
    loop {
        let part = b.take(8)? as usize;
        len += part;
        if part < 255 {
            break;
        }
    }
    (0..len).map(|_| b.take(8).map(|v| v as u8)).collect()
}

fn mp2(h: &[u8]) -> Option<Frame> {
    const RATES: [u32; 3] = [44100, 48000, 32000];
    const KBITS: [usize; 15] = [0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384];
    const HALF: [usize; 15] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];
    let full = h[1] & 0x08 != 0;
    let rate = *RATES.get(h[2] as usize >> 2 & 3)? / if full { 1 } else { 2 };
    let kbits = *if full { &KBITS } else { &HALF }.get(h[2] as usize >> 4)?;
    (kbits > 0).then_some(())?;
    let len = 144_000 * kbits / rate as usize + (h[2] as usize >> 1 & 1);
    Some(Frame { len, header: 0, rate, channels: if h[3] >> 6 == 3 { 1 } else { 2 }, samples: 1152 })
}

fn decoder(rate: u32, channels: u8, kind: u8) -> Option<Box<dyn AudioDecoder>> {
    use symphonia_core::audio::layouts::{CHANNEL_LAYOUT_MONO, CHANNEL_LAYOUT_STEREO};
    let is_aac = matches!(kind, ADTS | LATM);
    let mut params = AudioCodecParameters::new();
    params.for_codec(if is_aac { CODEC_ID_AAC } else { CODEC_ID_MP2 }).with_sample_rate(rate);
    params.with_channels(match channels {
        1 => CHANNEL_LAYOUT_MONO,
        2 => CHANNEL_LAYOUT_STEREO,
        _ => return None,
    });
    let how = AudioDecoderOptions::default();
    if is_aac {
        Some(Box::new(AacDecoder::try_new(&params, &how).ok()?))
    } else {
        Some(Box::new(symphonia_bundle_mp3::MpaDecoder::try_new(&params, &how).ok()?))
    }
}

#[cfg(test)]
#[path = "ts_file_tests.rs"]
mod tests;

#[cfg(test)]
mod look {
    /// `READ_TS=<file> cargo test -p aurelis-companion --release reads_a_real_file -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn reads_a_real_file() {
        let path = std::env::var("READ_TS").unwrap();
        let began = std::time::Instant::now();
        let r = super::read(std::fs::File::open(path).unwrap(), |_| Ok(())).unwrap();
        let s = |t: i64| t as f64 / 90_000.0;
        println!("{:.1} s to read; {:.2} to {:.2}; {} pictures, {} keys, {} sound frames, {} bad",
            began.elapsed().as_secs_f64(), s(r.from), s(r.to), r.pictures, r.keys.len(), r.sound, r.bad_sound);
        for (a, b) in &r.silences {
            println!("silence {:.3} {:.3} {:.3}", s(*a), s(*b), s(b - a));
        }
        for k in r.keys.iter().take(12) {
            println!("key {:.3} {}", s(k.at), k.offset);
        }
    }
}
