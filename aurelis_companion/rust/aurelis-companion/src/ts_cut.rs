//! Writes a television file again without the stretches that are not wanted.
//!
//! Nothing is decoded or made again: the picture and sound that stay are the bytes that came, with only
//! their times moved up to close the gaps, so what is left is as good as it was and plays as one piece.

use crate::ts_file::{body, clock_of, pid, read_time, starts, times, Clock, Key, Packets, Programme, Reading, SECOND};
use std::collections::HashMap;
use std::io::{Read, Write};

/// A stretch that stays: from the picture at `from` (none: the start of the file) to the time `to`, and
/// exactly to the picture at `end` where the next thing starts on one that needs no other.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Keep {
    pub from: Option<Key>,
    pub to: i64,
    pub end: Option<Key>,
}

/// Room before the first picture for its clock, so no time comes out below nought.
const LEAD: i64 = 10 * SECOND;

/// How far each stretch moves: its times less this are its times in the new file.
pub fn shifts(keep: &[Keep], first: i64) -> Vec<i64> {
    let mut at = first;
    keep.iter().map(|k| {
        let from = k.from.map_or(first, |f| f.at);
        let shift = from - at;
        at += k.to - from;
        shift
    }).collect()
}

/// How long what stays runs for.
pub fn length(keep: &[Keep], reading: &Reading) -> i64 {
    keep.iter().map(|k| k.to.min(reading.to) - k.from.map_or(reading.from, |f| f.at)).sum()
}

#[derive(Clone, Copy, PartialEq)]
enum Take {
    Drop,
    /// As part of the stretch with this number.
    In(usize),
}

pub fn cut(from: impl Read, mut to: impl Write, reading: &Reading, keep: &[Keep], mut go_on: impl FnMut(u64) -> Result<(), String>) -> Result<(), String> {
    let shifts = shifts(keep, reading.from);
    let mut packets = Packets::new(from);
    let mut programme = Programme::default();
    let mut clock = Clock::default();
    let mut taking: HashMap<u16, Take> = HashMap::new();
    let mut count: HashMap<u16, u8> = HashMap::new();
    let mut tables: [Option<[u8; 188]>; 2] = [None, None];
    // The stretch the picture is in, and whether it has begun and not ended.
    let mut stretch = 0;
    let mut showing = keep.first().is_some_and(|k| k.from.is_none());
    let mut asked = 0u64;
    let written = |e: std::io::Error| format!("the new file could not be written: {e}");

    while let Some((offset, mut p)) = packets.next().map_err(|e| format!("the file could not be read: {e}"))? {
        if offset - asked >= 4 * 1024 * 1024 {
            asked = offset;
            go_on(offset)?;
        }
        let id = pid(&p);
        if id == 0x1fff {
            continue;
        }
        if id == 0 || programme.tables == Some(id) {
            programme.read(&p);
            if starts(&p) {
                tables[usize::from(id != 0)] = Some(p);
            }
            if showing {
                number(&mut p, &mut count);
                to.write_all(&p).map_err(written)?;
            }
            continue;
        }
        if programme.clock == Some(id) {
            if let Some(raw) = clock_of(&p) {
                clock.tick(raw);
            }
        }
        let when = times(&p);
        let show = when.and_then(|(t, _)| clock.place(read_time(&p[t..])));
        let picture = programme.picture.is_some_and(|v| v.0 == id);
        if picture && starts(&p) {
            let decode = when.and_then(|(_, d)| d).and_then(|d| clock.place(read_time(&p[d..]))).or(show);
            if showing && ends(&keep[stretch], keep.get(stretch + 1), offset, decode) {
                showing = false;
                stretch += 1;
            }
            if !showing && keep.get(stretch).is_some_and(|k| k.from.is_some_and(|f| f.offset == offset)) {
                showing = true;
                for t in tables.iter().flatten() {
                    let mut t = *t;
                    number(&mut t, &mut count);
                    to.write_all(&t).map_err(written)?;
                }
            }
            // Pictures sent after the first but shown before it lean on ones that have gone.
            let early = keep.get(stretch).and_then(|k| k.from).is_some_and(|f| show.is_some_and(|s| s < f.at));
            taking.insert(id, if showing && !early { Take::In(stretch) } else { Take::Drop });
        } else if starts(&p) && when.is_some() {
            let take = show.and_then(|s| keep.iter().position(|k| k.from.is_none_or(|f| s >= f.at) && s < k.to));
            taking.insert(id, take.map_or(Take::Drop, Take::In));
        }
        // A packet with no picture or sound in it, only the clock, goes with the picture around it.
        let take = if body(&p) >= 188 || !taking.contains_key(&id) {
            if showing { Take::In(stretch) } else { Take::Drop }
        } else {
            taking[&id]
        };
        let Take::In(n) = take else { continue };
        let shift = shifts[n] - LEAD;
        if let Some((t, d)) = when {
            match show {
                Some(s) => {
                    write_time(&mut p[t..], s - shift);
                    if let Some(d) = d {
                        let decode = clock.place(read_time(&p[d..])).unwrap_or(s);
                        write_time(&mut p[d..], decode - shift);
                    }
                }
                None => continue,
            }
        }
        if programme.clock == Some(id) && clock_of(&p).is_some() {
            write_clock(&mut p, clock.now - shift);
        }
        number(&mut p, &mut count);
        to.write_all(&p).map_err(written)?;
    }
    to.flush().map_err(written)
}

/// Whether the picture starting here is the first that does not belong to `now`.
fn ends(now: &Keep, next: Option<&Keep>, offset: u64, decode: Option<i64>) -> bool {
    match now.end {
        Some(key) => offset >= key.offset,
        None => decode.is_some_and(|d| d >= now.to) || next.and_then(|n| n.from).is_some_and(|f| offset >= f.offset),
    }
}

/// Each kind of packet counts from 0 to 15 and round again; a gap reads as a loss.
fn number(p: &mut [u8; 188], count: &mut HashMap<u16, u8>) {
    let came = p[3] & 0x0f;
    let has_body = p[3] & 0x10 != 0;
    let c = count.entry(pid(p)).and_modify(|c| if has_body { *c = (*c + 1) & 0x0f }).or_insert(came);
    p[3] = p[3] & 0xf0 | *c;
}

fn write_time(b: &mut [u8], t: i64) {
    let t = t.rem_euclid(1 << 33);
    b[0] = b[0] & 0xf1 | (t >> 29 & 0x0e) as u8;
    b[1] = (t >> 22) as u8;
    b[2] = (t >> 14) as u8 | 1;
    b[3] = (t >> 7) as u8;
    b[4] = (t << 1) as u8 | 1;
}

fn write_clock(p: &mut [u8; 188], t: i64) {
    let t = t.rem_euclid(1 << 33);
    p[6] = (t >> 25) as u8;
    p[7] = (t >> 17) as u8;
    p[8] = (t >> 9) as u8;
    p[9] = (t >> 1) as u8;
    p[10] = p[10] & 0x7f | (t << 7) as u8;
}
