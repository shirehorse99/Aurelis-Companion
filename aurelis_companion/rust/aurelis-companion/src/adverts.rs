//! Takes the adverts out of a downloaded programme, and what is not the programme off either end
//! (owner, 23 Dec 2026: "downloaded recordings - make sure these are commericial free", "and begining
//! and end point recording start/stop").
//!
//! An archive hands over a slot as it was broadcast: the end of the last break, the channel's trailers,
//! the programme with its breaks, and whatever followed. What gives a break away is its joins. An advert
//! is delivered to an exact length, 10, 20, 30, 40 or 60 seconds, and silent for its first and last few
//! pictures, so the silences in a break fall a whole number of tens of seconds apart to within a
//! hundredth of a second or two. The pauses in a programme do not.
//!
//! **Only what is certain goes.** One such gap is chance and proves nothing; a break is a run of them.
//! What cannot be placed on that measure (a trailer, the channel's own voice) stays in, because an advert
//! left in is a nuisance and a scene cut out is a loss nobody can see has happened.

use crate::ts_cut::{self, Keep};
use crate::ts_file::{self, Key, Reading, SECOND};
use std::io::{BufReader, BufWriter};
use std::path::Path;

/// A silence shorter than this is a pause, longer than this is not a join.
const JOIN: std::ops::RangeInclusive<i64> = SECOND * 3 / 10..=4 * SECOND;
/// How much of a join belongs to the adverts either side of it, together.
const HUSH: i64 = SECOND * 52 / 100;
const LONGEST_FADE: i64 = 10 * SECOND;
/// One picture: how far from its length an advert may measure. Real ones come within a hundredth of a second.
const NEAR: i64 = SECOND * 4 / 100;
const FIVE: i64 = 5 * SECOND;
/// The longest single advert looked for.
const LONGEST: i64 = 90 * SECOND;
/// Exact gaps in a row that make a break on their own. Three came up by chance in one made-up quiet film
/// of several hundred; a real break has eight or ten.
const SURE: u32 = 4;
/// Two runs this close are one break with something of the channel's own between them.
const APART: i64 = 25 * SECOND;
/// A break shorter or longer than this is something else.
const BREAK: std::ops::RangeInclusive<i64> = 55 * SECOND..=10 * 60 * SECOND;
/// Of the silences inside a break, this many in ten must end an exact gap: a quiet film has silences by
/// the dozen, and among enough of them some are bound to fall ten seconds apart.
const EXACT_IN_TEN: usize = 6;
/// A break that starts this soon after the file does, or ends this near its end, is not in the
/// programme but before it or after it. No advert is longer, so what is left over is part of one.
const EDGE: i64 = 60 * SECOND;
/// A download starts at its programme's listed time and is asked to go on a few minutes past the listed
/// end, for one that ran late (`runOnMin` on the television). So a break that is still going this close
/// to the listed end, or starts after it, is the one that followed the programme.
const LISTED_END: i64 = 60 * SECOND;
/// What may come after that break: the minutes asked for over, and no more. A longer stretch is the
/// rest of something that overran, and stays.
const RUN_ON: i64 = 7 * 60 * SECOND;
/// Where the programme is followed by the channel's own clips and no adverts, they are told by their
/// silences: this many, this close together, about the listed end, after a stretch with hardly any.
const CLIPS: usize = 3;
const CLIPS_FROM: i64 = 2 * 60 * SECOND;
const CLIPS_TO: i64 = 60 * SECOND;
const STILL: i64 = 10 * 60 * SECOND;
/// When more than this much in ten looks like adverts, the measure is wrong, not the programme.
const MOST_IN_TEN: i64 = 4;

/// A run of joins at advert lengths: the silences it starts and ends with, and how many gaps between are exact.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Run {
    pub first: (i64, i64),
    pub last: (i64, i64),
    pub exact: u32,
}

/// How well the gap between two silences fits an advert: Some(true) a whole number of tens of seconds,
/// Some(false) an odd five, which sponsors' clips and shorter adverts run to, or tens by a looser measure.
fn fits(a: (i64, i64), b: (i64, i64)) -> Option<bool> {
    let fives = |gap: i64, near: i64| {
        let n = (gap + FIVE / 2) / FIVE;
        (n > 0 && gap <= LONGEST + near && (gap - n * FIVE).abs() <= near).then_some(n % 2 == 0)
    };
    // The next advert's sound may start late or this one's end early, so either edge will do.
    let edge = fives(b.1 - a.1, NEAR).max(fives(b.0 - a.0, NEAR));
    // One edge of each is all there is when both did: good enough to go on with, not to count.
    edge.or_else(|| fives(b.0 - a.1 + HUSH, 2 * NEAR).map(|_| false))
}

/// Whether what plays between two silences is a sponsor's clip: 5, 10, 15 or 20 seconds of sound, exactly.
/// Three on one ITV1 programme were 9.98, 9.98 and 4.98 seconds. Only asked of what is beside a break or
/// the end of the credits: on its own it would prove nothing.
fn sponsor(a: (i64, i64), b: (i64, i64)) -> bool {
    let (gap, n) = (b.0 - a.1, (b.0 - a.1 + FIVE / 2) / FIVE);
    (1..=4).contains(&n) && (gap - n * FIVE).abs() <= NEAR
}

/// Whether a silence too long to be a join is the one a programme fades out in, or comes back from: the edge
/// it shares with the break is a whole number of tens of seconds from the next join. One ITV1 programme was
/// silent for 4.64 seconds before its first advert, which ran 10.00 (24 Dec 2026). As with a sponsor's clip,
/// it is only asked of what is beside a break.
fn faded(long: (i64, i64), gap: i64) -> bool {
    let n = (gap + FIVE) / (2 * FIVE);
    (*JOIN.end()..=LONGEST_FADE).contains(&(long.1 - long.0)) && n > 0 && gap <= LONGEST + NEAR && (gap - n * 2 * FIVE).abs() <= NEAR
}

/// Every run of joins in the file, in order, however short.
pub fn runs(silences: &[(i64, i64)]) -> Vec<Run> {
    let joins: Vec<(i64, i64)> = silences.iter().copied().filter(|s| JOIN.contains(&(s.1 - s.0))).collect();
    // The best run that ends at each join: its score, its exact gaps, and the join before.
    let mut best: Vec<(u32, u32, Option<usize>)> = Vec::with_capacity(joins.len());
    for (j, b) in joins.iter().enumerate() {
        let mut top = (0, 0, None);
        for i in (0..j).rev().take_while(|i| b.0 - joins[*i].1 <= LONGEST) {
            if let Some(exact) = fits(joins[i], *b) {
                let score = best[i].0 + if exact { 5 } else { 2 };
                if score > top.0 {
                    top = (score, best[i].1 + u32::from(exact), Some(i));
                }
            }
        }
        best.push(top);
    }
    let mut taken = vec![false; joins.len()];
    let mut out = Vec::new();
    let mut order: Vec<usize> = (0..joins.len()).filter(|j| best[*j].2.is_some()).collect();
    order.sort_by_key(|j| std::cmp::Reverse(best[*j].0));
    for end in order {
        let (mut at, mut exact) = (end, 0);
        while let Some(i) = best[at].2.filter(|i| !taken[*i] && !taken[at]) {
            exact += u32::from(fits(joins[i], joins[at]) == Some(true));
            at = i;
        }
        if at != end {
            taken[at..=end].fill(true);
            out.push(Run { first: joins[at], last: joins[end], exact });
        }
    }
    out.sort_by_key(|r| r.first.0);
    out
}

/// The breaks: runs that cannot be chance, with any shorter one right beside them.
pub fn breaks(silences: &[(i64, i64)]) -> Vec<Run> {
    let mut out: Vec<Run> = Vec::new();
    let all = runs(silences);
    for (i, r) in all.iter().enumerate() {
        let beside = |o: &Run| o.exact >= SURE && (r.first.0 - o.last.1).max(o.first.0 - r.last.1) <= APART;
        if r.exact < SURE && !(r.exact > 0 && (i.checked_sub(1).is_some_and(|p| beside(&all[p])) || all.get(i + 1).is_some_and(beside))) {
            continue;
        }
        match out.last_mut().filter(|o| r.first.0 - o.last.1 <= APART) {
            Some(o) => { o.last = r.last; o.exact += r.exact; }
            None => out.push(*r),
        }
    }
    out.retain(|b| {
        let within = silences.iter().filter(|s| JOIN.contains(&(s.1 - s.0)) && s.0 >= b.first.0 && s.1 <= b.last.1).count();
        b.exact as usize * 10 >= (within - 1) * EXACT_IN_TEN && BREAK.contains(&(b.last.0 - b.first.1))
    });
    for b in &mut out {
        if let Some(s) = silences.iter().rev().find(|s| s.1 <= b.first.0).filter(|s| sponsor(**s, b.first) || faded(**s, b.first.1 - s.1)) {
            b.first = *s;
        }
        if let Some(s) = silences.iter().find(|s| s.0 >= b.last.1).filter(|s| sponsor(b.last, **s) || faded(**s, s.0 - b.last.0)) {
            b.last = *s;
        }
    }
    out
}

/// The breaks of something still coming in that are over: heard for so long after that nothing more can
/// belong to them.
pub fn over(silences: &[(i64, i64)], heard_to: i64) -> Vec<Run> {
    let mut found = breaks(silences);
    found.retain(|b| heard_to - b.last.1 >= LONGEST + *JOIN.end());
    found
}

/// What stays of a file, and what went.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub keep: Vec<Keep>,
    /// Breaks taken from inside the programme.
    pub breaks: u32,
    /// How much came off before it and after it.
    pub before: i64,
    pub after: i64,
}

/// What to keep, or why the file is left as it is. `listed` is how long the programme was to run for.
pub fn plan(reading: &Reading, listed: Option<i64>) -> Result<Plan, String> {
    let found = breaks(&reading.silences);
    let mut plan = Plan { keep: Vec::new(), breaks: 0, before: 0, after: 0 };
    let mut from: Option<Key> = None;
    let mut open = true;
    for b in &found {
        let back = comes_back(b.last, &reading.keys);
        if b.first.0 - reading.from <= EDGE {
            let Some(key) = back else { continue };
            plan.before = key.at - reading.from;
            from = Some(key);
            continue;
        }
        let (to, end) = goes_out(b.first, &reading.keys);
        let left = reading.to - b.last.1;
        let over = listed.is_some_and(|l| b.last.1 - reading.from >= l - LISTED_END && left <= RUN_ON);
        if left <= EDGE || over {
            plan.after = reading.to - to;
            plan.keep.push(Keep { from, to, end });
            open = false;
            break;
        }
        // With nowhere to start the picture again, the break stays.
        let Some(key) = back.filter(|k| k.at > to) else { continue };
        plan.keep.push(Keep { from, to, end });
        plan.breaks += 1;
        from = Some(key);
    }
    if let Some(next) = listed.filter(|_| open).and_then(|l| next_programme(reading, &found, reading.from + l)) {
        let (to, end) = goes_out(next, &reading.keys);
        if from.is_none_or(|f| f.at < to) && reading.to - to > EDGE {
            plan.after = reading.to - to;
            plan.keep.push(Keep { from, to, end });
            open = false;
        }
    }
    if open {
        plan.keep.push(Keep { from, to: i64::MAX, end: None });
    }
    let whole = reading.to - reading.from;
    let gone = whole - ts_cut::length(&plan.keep, reading);
    if gone * 10 > whole * MOST_IN_TEN {
        return Err(format!("{} of its {} minutes looked like adverts, which cannot be right", gone / SECOND / 60, whole / SECOND / 60));
    }
    if gone <= 0 {
        return Err(if found.is_empty() { "no advert breaks were found" } else { "the breaks could not be cut cleanly" }.into());
    }
    Ok(plan)
}

/// The longest break a television will take ([`mark`]), and how much must be left after one: a skip that
/// lands on the end of the file ends the programme.
const LONGEST_MARKED: i64 = 8 * 60 * SECOND;
const LEFT_AFTER: i64 = 12 * SECOND;

/// Where the breaks are in a recording that is left whole, for whoever watches it to pass over: in
/// milliseconds from its start, each ending on the picture the programme comes back with.
pub fn mark(from: impl std::io::Read, mut go_on: impl FnMut() -> Result<(), String>) -> Result<Vec<(i64, i64)>, String> {
    let reading = ts_file::read(from, |_| go_on())?;
    let ms = |t: i64| (t - reading.from) / (SECOND / 1000);
    let found = breaks(&reading.silences);
    let marked: Vec<(i64, i64)> = found.iter().filter_map(|b| {
        let start = if b.first.0 - reading.from <= EDGE { reading.from } else { goes_out(b.first, &reading.keys).0 };
        let end = comes_back(b.last, &reading.keys)?.at;
        let sure = end > start && end - start <= LONGEST_MARKED && reading.to - end >= LEFT_AFTER;
        (sure && reading.joined.is_none_or(|at| end < at)).then(|| (ms(start), ms(end)))
    }).collect();
    let gone: i64 = marked.iter().map(|m| m.1 - m.0).sum();
    if gone * 10 > ms(reading.to) * MOST_IN_TEN {
        return Err(format!("{} of its {} minutes looked like adverts, which cannot be right", gone / 60_000, ms(reading.to) / 60_000));
    }
    if marked.is_empty() {
        return Err(match reading.joined {
            Some(_) if !found.is_empty() => "it was interrupted, and a player could not be told where they are",
            _ => "no advert breaks were found",
        }.into());
    }
    Ok(marked)
}

/// The silence that something else begins after, for a programme with no adverts after it.
///
/// Its credits end in a silence, and each clip after them in another. Unless the first of them is a
/// sponsor's, to the hundredth of a second, it is the second silence that is taken and not the first:
/// one may be the last scene's own, and the ending is not worth a trailer.
fn next_programme(reading: &Reading, breaks: &[Run], end: i64) -> Option<(i64, i64)> {
    let own: Vec<(i64, i64)> = reading.silences.iter().copied()
        .filter(|s| !breaks.iter().any(|b| s.0 >= b.first.0 && s.1 <= b.last.1)).collect();
    (0..own.len()).filter(|i| own[*i].0 >= end - CLIPS_FROM && own[*i].0 <= end + CLIPS_TO).find_map(|i| {
        let clips = 1 + own[i..].windows(2).take_while(|w| w[1].0 - w[0].1 <= APART).count();
        let before = own[..i].iter().filter(|s| s.1 >= own[i].0 - STILL).count();
        (clips >= CLIPS && before <= 1 && reading.to - own[i].1 <= RUN_ON + CLIPS_FROM).then(|| if sponsor(own[i], own[i + 1]) { own[i] } else { own[i + 1] })
    })
}

/// Where the programme leaves off for a break that starts with this silence.
pub fn goes_out(silence: (i64, i64), keys: &[Key]) -> (i64, Option<Key>) {
    let at = silence.0.max(silence.1 - HUSH / 2);
    let at = if silence.1 - silence.0 < HUSH { (silence.0 + silence.1) / 2 } else { at };
    // The first advert mostly begins on a picture of its own.
    match keys.iter().filter(|k| k.at >= silence.0 && k.at <= silence.1).min_by_key(|k| (k.at - at).abs()) {
        Some(k) => (k.at, Some(*k)),
        None => (at, None),
    }
}

/// The picture the programme comes back on after a break that ends with this silence. Where none
/// starts there, the last before it: the tail of an advert rather than the loss of the first words.
pub fn comes_back(silence: (i64, i64), keys: &[Key]) -> Option<Key> {
    let at = silence.0 + HUSH / 2;
    keys.iter().filter(|k| k.at >= silence.0 && k.at <= silence.1).min_by_key(|k| (k.at - at).abs())
        .or_else(|| keys.iter().rev().find(|k| k.at < silence.0))
        .copied()
}

/// What came of looking through a file.
#[derive(Debug, Clone, PartialEq)]
pub struct Tidied {
    pub breaks: u32,
    /// All in milliseconds.
    pub removed: i64,
    pub before: i64,
    pub after: i64,
    pub length: i64,
    pub bytes: u64,
}

/// Looks through `path` and writes what is worth keeping to `new`, or says why it was left alone. The
/// file at `path` is not touched, and `new` is only whole when this succeeds.
pub fn tidy(path: &Path, new: &Path, listed_ms: i64, mut go_on: impl FnMut() -> Result<(), String>) -> Result<Tidied, String> {
    let open = || std::fs::File::open(path).map_err(|e| format!("the file could not be opened: {e}"));
    let reading = ts_file::read(open()?, |_| go_on())?;
    let plan = plan(&reading, (listed_ms > 0).then_some(listed_ms * (SECOND / 1000)))?;
    let out = std::fs::File::create(new).map_err(|e| format!("no new file could be made: {e}"))?;
    ts_cut::cut(BufReader::with_capacity(1 << 20, open()?), BufWriter::with_capacity(1 << 20, &out), &reading, &plan.keep, |_| go_on())?;
    out.sync_all().map_err(|e| format!("the new file could not be written: {e}"))?;

    // What was written is read back before anything relies on it.
    let written = ts_file::read(std::fs::File::open(new).map_err(|e| format!("the new file could not be opened: {e}"))?, |_| go_on())?;
    let (want, got) = (ts_cut::length(&plan.keep, &reading), written.to - written.from);
    if (want - got).abs() > 2 * SECOND {
        return Err(format!("the new file came out at {} s, not {} s", got / SECOND, want / SECOND));
    }
    let ms = |t: i64| t / (SECOND / 1000);
    Ok(Tidied {
        breaks: plan.breaks,
        removed: ms(reading.to - reading.from - got),
        before: ms(plan.before),
        after: ms(plan.after),
        length: ms(got),
        bytes: out.metadata().map_or(0, |m| m.len()),
    })
}

#[cfg(test)]
mod look {
    use super::*;
    /// `READ_TS=<file> cargo test -p aurelis-companion --release finds_the_breaks_of -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn finds_the_breaks_of_a_real_file() {
        let r = crate::ts_file::read(std::fs::File::open(std::env::var("READ_TS").unwrap()).unwrap(), |_| Ok(())).unwrap();
        let s = |t: i64| t as f64 / SECOND as f64;
        println!("{:.1} to {:.1}, {} silences, {} joins", s(r.from), s(r.to), r.silences.len(), r.silences.iter().filter(|x| JOIN.contains(&(x.1 - x.0))).count());
        for x in runs(&r.silences) { println!("run   {:.2} to {:.2} exact {}", s(x.first.0), s(x.last.1), x.exact); }
        for x in breaks(&r.silences) { println!("BREAK {:.2} to {:.2} exact {}", s(x.first.0), s(x.last.1), x.exact); }
        let listed: i64 = std::env::var("LISTED_S").ok().and_then(|l| l.parse().ok()).unwrap_or(0);
        match plan(&r, (listed > 0).then_some(listed * SECOND)) {
            Ok(p) => for k in &p.keep { println!("KEEP from {:?} to {:.2} key {}", k.from.map(|f| s(f.at)), s(k.to.min(r.to)), k.end.is_some()); },
            Err(why) => println!("LEFT: {why}"),
        }
        if let Ok(new) = std::env::var("NEW_TS") {
            let began = std::time::Instant::now();
            println!("{:?} in {:.1} s", tidy(Path::new(&std::env::var("READ_TS").unwrap()), Path::new(&new), listed * 1000, || Ok(())), began.elapsed().as_secs_f64());
        }
        if std::env::var("ALL").is_ok() { for x in &r.silences { println!("silence {:.3} {:.3} {:.3}", s(x.0), s(x.1), s(x.1 - x.0)); } }
    }
}

#[cfg(test)]
#[path = "adverts_tests.rs"]
pub mod tests;
