//! What a broadcaster sends about its channels, kept from a multiplex as it goes by: the guide (EIT), the
//! channels' names and kinds (SDT), their numbers (NIT), the time, and the American table that stands for all of them.
//!
//! Nothing is understood here beyond what it takes to keep each table once: the televisions have the one reader of
//! these tables, and two of them would in time disagree. They are handed back as the packets they came in, each
//! section once and the newest of it, so that a minute's listening is no more to send than a few seconds' was.

use std::collections::{HashMap, HashSet};

const PACKET: usize = 188;
const SYNC: u8 = 0x47;
const NIT: u16 = 0x10;
const SDT: u16 = 0x11;
const EIT: u16 = 0x12;
const TIME: u16 = 0x14;
const PSIP: u16 = 0x1FFB;
/// A section is at most this long, so anything longer is not one.
const MAX_SECTION: usize = 4096;
/// Far above what a whole country's week comes to; only damage or an odd network gets there.
const MAX_KEPT: usize = 24 * 1024 * 1024;

/// What tells one section from another: its packet id, table, subject, part, and for the guide whose channel it is.
type Which = (u16, u8, u16, u8, u32);

#[derive(Default)]
struct Joining {
    bytes: Vec<u8>,
    begun: bool,
}

#[derive(Default)]
pub struct Tables {
    /// The end of the last read, when it was not a whole packet.
    partial: Vec<u8>,
    joining: HashMap<u16, Joining>,
    at: HashMap<Which, usize>,
    sections: Vec<(u16, Vec<u8>)>,
    kept: usize,
}

/// What the guide in them comes to, for the Companion's page.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Counted {
    pub programmes: usize,
    pub channels: usize,
    /// When the last of them ends.
    pub until_ms: i64,
}

impl Tables {
    /// Takes the next of the stream, in pieces of any size. Says whether anything new was in it.
    pub fn accept(&mut self, piece: &[u8]) -> bool {
        let mut joined = std::mem::take(&mut self.partial);
        joined.extend_from_slice(piece);
        let (mut at, mut news) = (0, false);
        while at + PACKET <= joined.len() {
            // A stream begins anywhere in a packet, and 0x47 is an ordinary byte too: the next packet must start with one.
            let next = joined.get(at + PACKET);
            if joined[at] != SYNC || next.is_some_and(|b| *b != SYNC) {
                at += 1;
                continue;
            }
            news |= self.packet(&joined[at..at + PACKET]);
            at += PACKET;
        }
        self.partial = joined[at..].to_vec();
        news
    }

    fn packet(&mut self, p: &[u8]) -> bool {
        let pid = u16::from(p[1] & 0x1F) << 8 | u16::from(p[2]);
        if !matches!(pid, NIT | SDT | EIT | TIME | PSIP) {
            return false;
        }
        let from = match (p[3] >> 4) & 3 {
            1 => 4,
            3 => 5 + usize::from(p[4]),
            _ => return false,
        };
        // Bit 7 of the second byte: the receiver could not mend this one.
        if from >= PACKET || p[1] & 0x80 != 0 {
            self.joining.remove(&pid);
            return false;
        }
        let body = &p[from..];
        let mut whole = Vec::new();
        let j = self.joining.entry(pid).or_default();
        if p[1] & 0x40 != 0 {
            // The first byte says where the next section starts; what is before it ends the last one.
            let starts = 1 + usize::from(body[0]);
            if starts > body.len() {
                *j = Joining::default();
                return false;
            }
            if j.begun {
                j.bytes.extend_from_slice(&body[1..starts]);
                whole.append(&mut split(&mut j.bytes));
            }
            j.bytes = body[starts..].to_vec();
            j.begun = true;
        } else if j.begun {
            j.bytes.extend_from_slice(body);
        }
        whole.append(&mut split(&mut j.bytes));
        whole.into_iter().fold(false, |news, s| self.keep(pid, s) | news)
    }

    fn keep(&mut self, pid: u16, section: Vec<u8>) -> bool {
        let table = section[0];
        let long = section[1] & 0x80 != 0;
        // The time and its summer-time table carry no part number. The first has no check value either.
        let which = if long && section.len() >= 12 {
            if !intact(&section) {
                return false;
            }
            let whose = if pid == EIT { u32::from_be_bytes([section[8], section[9], section[10], section[11]]) } else { 0 };
            (pid, table, u16::from_be_bytes([section[3], section[4]]), section[6], whose)
        } else if pid == TIME {
            (pid, table, 0, 0, 0)
        } else {
            return false;
        };
        if let Some(i) = self.at.get(&which) {
            let held = &mut self.sections[*i].1;
            let news = *held != section && pid != TIME;
            self.kept = self.kept - held.len() + section.len();
            *held = section;
            return news;
        }
        if self.kept + section.len() > MAX_KEPT {
            return false;
        }
        self.kept += section.len();
        self.at.insert(which, self.sections.len());
        self.sections.push((pid, section));
        pid != TIME
    }

    /// Each section once, in the packets of an ordinary transport stream.
    pub fn packets(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.kept + self.kept / 20 + PACKET * self.sections.len());
        let mut counters: HashMap<u16, u8> = HashMap::new();
        for (pid, section) in &self.sections {
            let (mut rest, mut first) = (&section[..], true);
            while first || !rest.is_empty() {
                let counter = counters.entry(*pid).or_default();
                out.extend_from_slice(&[SYNC, (*pid >> 8) as u8 | if first { 0x40 } else { 0 }, *pid as u8, 0x10 | *counter]);
                *counter = (*counter + 1) & 15;
                let room = if first { out.push(0); 183 } else { 184 };
                let (now, later) = rest.split_at(rest.len().min(room));
                out.extend_from_slice(now);
                out.resize(out.len() + room - now.len(), 0xFF);
                (rest, first) = (later, false);
            }
        }
        out
    }

    /// Whether there is any sign of a broadcaster's tables here at all.
    pub fn is_empty(&self) -> bool {
        self.sections.iter().all(|(pid, _)| *pid == TIME)
    }

    pub fn counted(&self) -> Counted {
        let (mut programmes, mut channels, mut until_ms) = (HashSet::new(), HashSet::new(), 0);
        for (_, s) in self.sections.iter().filter(|(pid, s)| *pid == EIT && (0x4E..=0x6F).contains(&s[0]) && s.len() >= 18) {
            let whose = (u16::from_be_bytes([s[3], s[4]]), u32::from_be_bytes([s[8], s[9], s[10], s[11]]));
            let (mut at, end) = (14, s.len() - 4);
            while at + 12 <= end {
                let e = &s[at..at + 12];
                if let (Some(start), Some(lasts)) = (when(&e[2..7]), clock_ms(&e[7..10])) {
                    programmes.insert((whose, u16::from_be_bytes([e[0], e[1]])));
                    channels.insert(whose);
                    until_ms = until_ms.max(start + lasts);
                }
                at += 12 + (usize::from(e[10] & 0x0F) << 8 | usize::from(e[11]));
            }
        }
        Counted { programmes: programmes.len(), channels: channels.len(), until_ms }
    }
}

/// Takes the whole sections off the front of `bytes`. What is left is the start of one still to come, or nothing.
fn split(bytes: &mut Vec<u8>) -> Vec<Vec<u8>> {
    let (mut out, mut at) = (Vec::new(), 0);
    while at + 3 <= bytes.len() {
        let length = usize::from(bytes[at + 1] & 0x0F) << 8 | usize::from(bytes[at + 2]);
        // 0xFF is padding to the end of the packet.
        if bytes[at] == 0xFF || length == 0 || 3 + length > MAX_SECTION {
            bytes.clear();
            return out;
        }
        if at + 3 + length > bytes.len() {
            break;
        }
        out.push(bytes[at..at + 3 + length].to_vec());
        at += 3 + length;
    }
    bytes.drain(..at);
    out
}

/// CRC-32/MPEG-2, which comes to nothing over a section that arrived as it was sent.
fn intact(section: &[u8]) -> bool {
    section.iter().fold(u32::MAX, |crc, b| (0..8).fold(crc ^ u32::from(*b) << 24, |c, _| if c & 0x8000_0000 != 0 { c << 1 ^ 0x04C1_1DB7 } else { c << 1 })) == 0
}

fn clock_ms(bcd: &[u8]) -> Option<i64> {
    let two = |b: u8| (b >> 4 < 10 && b & 15 < 10).then(|| i64::from(b >> 4) * 10 + i64::from(b & 15));
    Some((two(bcd[0])? * 3600 + two(bcd[1])? * 60 + two(bcd[2])?) * 1000)
}

/// A day counted from 17 November 1858, and a time of day. All ones where a programme has no time.
fn when(t: &[u8]) -> Option<i64> {
    let day = i64::from(u16::from_be_bytes([t[0], t[1]]));
    (day != 0xFFFF).then_some(())?;
    Some((day - 40_587) * 86_400_000 + clock_ms(&t[2..5])?)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Freeview's own tables from the household's aerial, which the televisions' reader is tested on too.
    pub fn freeview() -> Vec<u8> {
        std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/../../core/domain/src/test/resources/dvb/freeview_si.ts")).expect("the sample")
    }

    fn read(stream: &[u8], piece: usize) -> Tables {
        let mut t = Tables::default();
        for p in stream.chunks(piece) {
            t.accept(p);
        }
        t
    }

    #[test]
    fn a_stream_read_in_any_pieces_gives_the_same_tables_once() {
        let stream = freeview();
        let whole = read(&stream, stream.len());
        let c = whole.counted();
        assert!(c.programmes > 100 && c.channels > 5 && c.until_ms > 1_700_000_000_000, "{c:?}");
        for piece in [1, 187, 188, 1_316, 65_536] {
            let t = read(&stream, piece);
            assert_eq!((t.counted(), t.packets()), (c, whole.packets()), "in pieces of {piece}");
        }
        let (mut again, from_the_middle) = (read(&stream, 4_096), read(&stream[100..], 4_096));
        assert!(!again.accept(&stream), "heard a second time, nothing is new");
        assert_eq!(again.packets().len(), whole.packets().len(), "and nothing is kept twice");
        assert!(from_the_middle.counted().programmes > 100);
    }

    #[test]
    fn what_is_handed_on_reads_as_what_was_heard() {
        let heard = read(&freeview(), 9_999);
        let sent = heard.packets();
        assert_eq!(sent.len() % PACKET, 0);
        let again = read(&sent, 1_000);
        assert_eq!(again.sections, heard.sections);
        assert_eq!(again.packets(), sent);
    }

    /// Writes what the Companion would send of that sample, for the televisions' own test of it (`AerialTablesFromCompanionTest`).
    #[test]
    fn the_televisions_sample_is_what_is_sent_today() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../core/domain/src/test/resources/dvb/freeview_si_from_companion.ts");
        let sent = read(&freeview(), 65_536).packets();
        if std::env::var_os("WRITE_SAMPLES").is_some() {
            std::fs::write(path, &sent).unwrap();
        }
        assert!(std::fs::read(path).is_ok_and(|held| held == sent), "run this test with WRITE_SAMPLES=1 after a change");
    }

    #[test]
    fn a_damaged_part_is_left_out_and_the_rest_kept() {
        let mut stream = freeview();
        let sound = read(&stream, 188).sections.len();
        // One byte wrong in each of a few packets, and a stretch lost.
        for n in [40, 90, 200] {
            stream[n * PACKET + 60] ^= 0xFF;
        }
        stream.drain(300 * PACKET + 17..301 * PACKET + 50);
        let t = read(&stream, 188);
        assert!(t.sections.len() <= sound && t.sections.len() * 10 > sound * 8, "{} of {sound}", t.sections.len());
        assert!(t.sections.iter().all(|(pid, s)| *pid == TIME || intact(s)));
    }

    #[test]
    fn a_newer_part_takes_the_older_ones_place() {
        fn section(version: u8, name: u8) -> Vec<u8> {
            let mut s = vec![0x4E, 0xF0, 0, 0, 7, 0xC1 | version << 1, 0, 0, 0, 1, 0, 2, 0, 0x4E];
            s.extend([0, 1, 0xEA, 0x60, 0x20, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, name]);
            s.extend(vec![0xAA; usize::from(name)]);
            s[2] = (s.len() + 4 - 3) as u8;
            let crc = s.iter().fold(u32::MAX, |crc, b| (0..8).fold(crc ^ u32::from(*b) << 24, |c, _| if c & 0x8000_0000 != 0 { c << 1 ^ 0x04C1_1DB7 } else { c << 1 }));
            s.extend(crc.to_be_bytes());
            s
        }
        let mut t = Tables::default();
        assert!(t.keep(EIT, section(1, 3)) && !t.keep(EIT, section(1, 3)) && t.keep(EIT, section(2, 5)));
        assert_eq!(t.sections, vec![(EIT, section(2, 5))]);
        // 20:00 on day 60000, which is 25 February 2023, for an hour.
        assert_eq!(t.counted(), Counted { programmes: 1, channels: 1, until_ms: 1_677_358_800_000 });
    }

    #[test]
    fn nonsense_is_nothing() {
        let t = read(&(0..200_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect::<Vec<_>>(), 1_000);
        assert!(t.is_empty() && t.packets().is_empty());
        assert!(read(&[SYNC; 20_000], 777).is_empty());
    }
}
