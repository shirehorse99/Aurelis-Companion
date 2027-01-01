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
//! An advert left in is a nuisance and a scene cut out is a loss nobody can see has happened.
//!
//! A channel's own trailers keep to no such length. What ends them is the sponsor's clip or the channel's
//! sting, and those are known by being heard more than once in the file (`again.rs`). So a break that is
//! certain reaches as far as the clip that closes it ([`find`]); what opens a programme shows where it
//! starts, and heard again near the listed end, where it is over (owner, 1 Jan 2027: "some adverts which
//! are owned by the channel advertising new programs etc , these are still left in").

use crate::again::{self, Clip};
use crate::ts_cut::{self, Keep};
use crate::ts_file::{self, Key, Reading, SECOND};
use std::io::{BufReader, BufWriter};
use std::path::Path;

/// Raised when what can be told from the sound changes, so that what was looked through before is looked
/// through once more. 1: the channel's own clips, by being heard again (1 Jan 2027).
pub const RULES: u32 = 1;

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
/// How far after its last advert a break can go on to the clip that closes it. Three on Sky Documentaries went
/// 47, 57 and 57 seconds: trailers, and the sponsor.
const REACH: i64 = 90 * SECOND;
/// And how far before its first one the clip that opens it can begin.
const REACH_BACK: i64 = 30 * SECOND;
/// A run this close to a break, with such a clip at its other end, is the rest of it, and some of the stream
/// between them was lost: four seconds were, and a minute and a half of adverts stayed in.
const LOST: i64 = 45 * SECOND;
/// A clip of the channel's is heard about its breaks and nowhere else: some way after one, and never more than a
/// moment ([`LOST`]) before. One heard anywhere else is the programme's.
const ABOUT: i64 = 100 * SECOND;
/// Two clips this close follow on.
const NEXT: i64 = SECOND;
/// A programme starts no later than this into its file, and is over no longer than this before its listed
/// end: one was by 3 minutes 45.
const OPENING: i64 = 4 * 60 * SECOND;
const CLOSING: i64 = 8 * 60 * SECOND;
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

/// Whether two silences are a whole number of tens of seconds apart, as the joins of an advert are.
fn tens(a: (i64, i64), b: (i64, i64)) -> bool {
    fits(a, b) == Some(true)
}

/// How many silences between these times end an advert that began at another of them.
fn adverts_in(silences: &[(i64, i64)], from: i64, to: i64) -> usize {
    let here: Vec<_> = silences.iter().filter(|s| s.0 >= from && s.1 <= to).collect();
    (1..here.len()).filter(|j| here[..*j].iter().any(|a| tens(**a, *here[*j]))).count()
}

/// Whether what plays between two silences runs for a whole number of seconds. Everything a channel puts in
/// a break does: from the last advert's start to the sponsor's end was 66.97, 66.99 and 57.00.
fn whole_seconds(a: (i64, i64), b: (i64, i64)) -> bool {
    let long = b.0 - a.1 + HUSH;
    (long - (long + SECOND / 2) / SECOND * SECOND).abs() <= NEAR
}

/// What the sound says of a file.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Found {
    pub breaks: Vec<Run>,
    /// Where the clip that opens the programme ends.
    pub starts: Option<i64>,
    /// The silence the programme ends in, before the same clip closes it.
    pub over: Option<(i64, i64)>,
}

/// The breaks, each as far as the clips that open and close it, and where the programme starts and is over.
/// `cut` is for a file whose breaks were taken out before this was known: what was left of each is beside
/// the place it was taken from.
pub fn find(reading: &Reading, listed: Option<i64>, cut: bool) -> Found {
    let silences = &reading.silences;
    let mut found = breaks(silences);
    if cut {
        for seam in &reading.seams {
            // Half a silence from each side of the cut, and then the end of an advert and the silence after it.
            let Some(first) = silences.iter().find(|s| s.0 - NEAR <= *seam && *seam <= s.1 + NEAR).copied() else { continue };
            let last = silences.iter().rfind(|s| s.0 >= first.0 && s.0 <= seam + NEXT).copied().unwrap_or(first);
            if !found.iter().any(|b| b.first.0 <= first.0 && last.1 <= b.last.1) {
                found.push(Run { first, last, exact: 0 });
            }
        }
        found.sort_by_key(|b| b.first.0);
    }
    let end = listed.map(|l| reading.from + l);
    let lesser: Vec<Run> = runs(silences).into_iter().filter(|r| r.exact > 0).collect();
    // Two adverts in a row are not enough to cut by, but a clip beside them is no further from a break.
    let about = |t: i64| t - reading.from <= OPENING || end.is_some_and(|e| t >= e - CLOSING)
        || found.iter().chain(lesser.iter().filter(|r| r.exact > 1)).any(|b| t >= b.first.0 - LOST && t <= b.last.1 + ABOUT);
    let heard = again::clips(silences, &reading.print, about);
    let opening = opening(reading, &found, &heard);
    let (clips, its_own): (Vec<Clip>, Vec<Clip>) = heard.iter().cloned().partition(|c| c.heard.iter().all(|t| about(*t)));
    for b in &mut found {
        draw_in(b, silences, &its_own);
    }

    let was = found.clone();
    // A sponsor's clip touches a break somewhere. One that is only ever heard a minute away from any is a show's.
    let touches = |c: &Clip| c.heard.iter().any(|t| was.iter().chain(lesser.iter().filter(|r| r.exact > 1)).any(|b| t + c.length() >= b.first.0 - NEXT && *t <= b.last.1 + NEXT));
    let clips: Vec<Clip> = clips.into_iter().filter(touches).collect();
    let mut closing: Vec<Clip> = Vec::new();
    for b in &mut found {
        closing.extend(reach(b, &clips, &lesser));
    }
    // A sponsor has several clips, and may use none of them twice. Its others are cut like it and stand in the same place.
    for (b, twin) in found.iter_mut().zip(twins(&was, silences, &its_own)) {
        if let Some(c) = twin.filter(|c| c.after.0 > b.last.0 && c.after.0 - b.first.1 <= *BREAK.end()) {
            b.last = c.after;
            closing.push(c);
        }
    }
    for b in &mut found {
        if !closing.iter().any(|c| c.after == b.last) {
            let like: Vec<Clip> = closing.iter().flat_map(|c| again::cut_like(silences, c)).collect();
            reach(b, &like, &[]);
        }
    }
    closing.retain(|c| found.iter().any(|b| b.last == c.after));
    // A place where a break was cut, and nothing of it left.
    let found: Vec<Run> = found.into_iter().zip(&was).filter(|(b, was)| b.exact > 0 || b.last.0 > was.last.0).map(|(b, _)| b).collect();
    let mut whole: Vec<Run> = Vec::new();
    for b in found {
        match whole.last_mut().filter(|w| b.first.0 <= w.last.1) {
            Some(w) => w.last = w.last.max(b.last),
            None => whole.push(b),
        }
    }
    let over = opening.as_ref().zip(end).and_then(|((clip, _), end)| over_at(reading, clip, &closing, end));
    Found { breaks: whole, starts: opening.map(|o| o.1), over }
}

/// For each break, the clip that closes it where another break is closed by one cut to the same pattern: as long,
/// with as long a silence either side, and each of them over a whole number of seconds after its break's last
/// join. On Sky Documentaries one was 4.45 and the other 4.48, and both were over 57 seconds after it. Any one of
/// these can be chance; all of them together were never so in 3,900 made-up shows. An advert's ten seconds say nothing here.
fn twins(breaks: &[Run], silences: &[(i64, i64)], its_own: &[Clip]) -> Vec<Option<Clip>> {
    let beyond: Vec<Vec<Clip>> = breaks.iter().map(|b| {
        silences.windows(2).filter(|w| w[0].0 >= b.last.0 && w[0].0 - b.last.1 <= REACH)
            .filter(|w| again::LENGTH.contains(&(w[1].0 - w[0].1)) && whole_seconds(w[0], w[1]) && !tens(w[0], w[1]) && whole_seconds(b.last, w[1]))
            .map(|w| Clip { before: w[0], after: w[1], heard: vec![w[0].1] })
            .filter(|c| !its_own.iter().any(|o| o.heard.iter().any(|t| (t - c.before.1).abs() <= SECOND / 3)))
            .collect()
    }).collect();
    (0..breaks.len()).map(|i| {
        let others = || beyond.iter().enumerate().filter(move |(j, _)| *j != i).flat_map(|(_, c)| c);
        beyond[i].iter().rfind(|c| others().any(|o| o.before != c.before && o.is_cut_like(c))).cloned()
    }).collect()
}

/// A break ends at its last certain join where what follows is the programme's own: a pause a loose fit from
/// the last advert, and then a sting heard all through the show, had been enough to take a minute with them.
fn draw_in(b: &mut Run, silences: &[(i64, i64)], its_own: &[Clip]) {
    let places: Vec<(i64, i64)> = its_own.iter().flat_map(|c| c.heard.iter().map(|t| (*t, *t + c.length()))).collect();
    let beside = |s: &(i64, i64)| places.iter().any(|p| (p.0 - s.1).abs() <= SECOND / 3 || (p.1 - s.0).abs() <= SECOND / 3);
    let joins: Vec<(i64, i64)> = silences.iter().copied().filter(|s| s.0 >= b.first.0 && s.1 <= b.last.1 && !beside(s)).collect();
    let sure: Vec<(i64, i64)> = (0..joins.len()).filter(|i| (0..joins.len()).any(|j| tens(joins[*i.min(&j)], joins[*i.max(&j)]))).map(|i| joins[i]).collect();
    let (Some(first), Some(last)) = (sure.first(), sure.last()) else { return };
    if places.iter().any(|p| p.1 > last.1 && p.0 < b.last.1) {
        b.last = *last;
    }
    if places.iter().any(|p| p.0 < first.0 && p.1 > b.first.0) {
        b.first = *first;
    }
}

/// Takes a break as far as the channel's own clips either side of it. The one it ends with, if any.
fn reach(b: &mut Run, clips: &[Clip], lesser: &[Run]) -> Option<Clip> {
    let was = *b;
    let (mut first, mut last) = (b.first, b.last);
    // The far side of something lost.
    for r in lesser {
        if r.first.0 < first.0 && r.last.0 <= first.0 && first.0 - r.last.1 <= LOST {
            let opens = clips.iter().filter(|c| c.before.0 >= r.first.0 - REACH_BACK && c.before.0 <= r.first.1 + REACH_BACK && c.after.0 <= r.last.1);
            first = opens.map(|c| c.before).min().unwrap_or(first);
        }
        if r.last.0 > last.0 && r.first.0 >= last.0 && r.first.0 - last.1 <= LOST && clips.iter().any(|c| c.before.0 >= r.last.0 && c.before.0 - r.last.1 <= REACH) {
            last = r.last;
        }
    }
    let after = |last: (i64, i64), far: i64| clips.iter().rev().find(|c| {
        c.after.1 > last.1 && c.before.1 >= last.0 && c.before.0 - last.1 <= far && (c.before.0 - last.1 <= NEXT || whole_seconds(last, c.after))
    });
    let mut ends = after(last, REACH);
    while let Some(c) = ends.and_then(|c| after(c.after, NEXT)) {
        ends = Some(c);
    }
    last = ends.map_or(last, |c| c.after);
    while let Some(c) = clips.iter().find(|c| {
        c.before.0 < first.0 && c.after.0 <= first.1 && first.0 - c.after.1 <= REACH_BACK && (first.0 - c.after.1 <= NEXT || whole_seconds(c.before, first))
    }) {
        first = c.before;
    }
    if last.0 - first.1 > *BREAK.end() {
        return None;
    }
    (b.first, b.last) = (first, last);
    ends.filter(|_| b.last != was.last).cloned()
}

/// The last clip before the programme starts, and where it ends: two of the channel's own, one straight after
/// the other, with an advert before them. The same two open a break, so not with adverts after them.
fn opening(reading: &Reading, found: &[Run], heard: &[Clip]) -> Option<(Clip, i64)> {
    let places: Vec<(i64, i64, &Clip)> = heard.iter().flat_map(|c| c.heard.iter().map(move |t| (*t, t + c.length(), c)))
        .filter(|p| p.0 - reading.from <= OPENING).collect();
    places.iter().filter(|b| {
        let follows = places.iter().any(|a| (-NEXT / 5..=NEXT).contains(&(b.0 - a.1)) && adverts_in(&reading.silences, reading.from, a.0 + NEAR) > 0);
        follows && adverts_in(&reading.silences, b.1 - NEAR, b.1 + REACH) == 0
            && !found.iter().any(|f| f.first.0 - reading.from > EDGE && f.first.0 <= b.1 + REACH)
    }).max_by_key(|b| b.1).map(|b| (b.2.clone(), b.1))
}

/// The silence before the clip that opened the programme is heard again about its listed end, with adverts
/// after it and nothing that brings a programme back from a break.
fn over_at(reading: &Reading, clip: &Clip, closing: &[Clip], end: i64) -> Option<(i64, i64)> {
    let places: Vec<i64> = clip.heard.iter().copied().filter(|t| *t >= end - CLOSING).collect();
    places.iter().filter(|t| **t <= end + LISTED_END).find_map(|t| {
        let next = places.iter().copied().find(|n| n > t).unwrap_or(reading.to);
        let back = closing.iter().flat_map(|c| {
            let like = again::cut_like(&reading.silences, c);
            c.heard.iter().copied().chain(like.into_iter().map(|l| l.before.1)).collect::<Vec<_>>()
        }).any(|b| b > t + EDGE && b < next);
        let before = reading.silences.iter().copied().find(|s| (s.1 - t).abs() <= SECOND / 3)?;
        (!back && adverts_in(&reading.silences, *t, t + 3 * 60 * SECOND) >= 2).then_some(before)
    })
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

/// What to keep, or why the file is left as it is. `listed` is how long the programme was to run for, and
/// `cut` whether its breaks were taken out once before.
pub fn plan(reading: &Reading, listed: Option<i64>, cut: bool) -> Result<Plan, String> {
    let Found { breaks: found, starts, over } = find(reading, listed, cut);
    let mut plan = Plan { keep: Vec::new(), breaks: 0, before: 0, after: 0 };
    let mut from: Option<Key> = starts.and_then(|at| starts_on(at, reading));
    plan.before = from.map_or(0, |k| k.at - reading.from);
    let (began, mut open) = (from, true);
    for b in found.iter().filter(|b| began.is_none_or(|f| b.first.0 > f.at) && over.is_none_or(|o| b.first.0 < o.0)) {
        let back = comes_back(b.last, &reading.keys);
        if began.is_none() && b.first.0 - reading.from <= EDGE {
            let Some(key) = back else { continue };
            plan.before = key.at - reading.from;
            from = Some(key);
            continue;
        }
        let (to, end) = goes_out(b.first, &reading.keys);
        let left = reading.to - b.last.1;
        let last = listed.is_some_and(|l| b.last.1 - reading.from >= l - LISTED_END && left <= RUN_ON);
        if left <= EDGE || last {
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
    if let Some(end) = over.filter(|_| open) {
        let (to, end) = goes_out(end, &reading.keys);
        plan.after = reading.to - to;
        plan.keep.push(Keep { from, to, end });
        open = false;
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
    let found = find(&reading, None, false).breaks;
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

/// The picture a programme starts on, where the clip before it ends at `at`.
fn starts_on(at: i64, reading: &Reading) -> Option<Key> {
    match reading.silences.iter().find(|s| (s.0 - at).abs() <= SECOND / 3) {
        Some(s) => comes_back(*s, &reading.keys),
        None => reading.keys.iter().rev().find(|k| k.at <= at + NEAR).copied(),
    }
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
///
/// `cut` is for one whose breaks have been taken out before. `listed_ms` is then what is left of its time, or
/// nought when its end is as it should be already.
pub fn tidy(path: &Path, new: &Path, listed_ms: i64, cut: bool, mut go_on: impl FnMut() -> Result<(), String>) -> Result<Tidied, String> {
    let open = || std::fs::File::open(path).map_err(|e| format!("the file could not be opened: {e}"));
    let reading = ts_file::read(open()?, |_| go_on())?;
    let plan = plan(&reading, (listed_ms > 0).then_some(listed_ms * (SECOND / 1000)), cut)?;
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
        let cut = std::env::var("CUT").is_ok();
        let told = find(&r, (listed > 0).then_some(listed * SECOND), cut);
        for x in &told.breaks { println!("FOUND {:.2} to {:.2}", s(x.first.0), s(x.last.1)); }
        println!("starts {:?} over {:?}", told.starts.map(s), told.over.map(|o| s(o.1)));
        match plan(&r, (listed > 0).then_some(listed * SECOND), cut) {
            Ok(p) => for k in &p.keep { println!("KEEP from {:?} to {:.2} key {}", k.from.map(|f| s(f.at)), s(k.to.min(r.to)), k.end.is_some()); },
            Err(why) => println!("LEFT: {why}"),
        }
        if let Ok(new) = std::env::var("NEW_TS") {
            let began = std::time::Instant::now();
            println!("{:?} in {:.1} s", tidy(Path::new(&std::env::var("READ_TS").unwrap()), Path::new(&new), listed * 1000, cut, || Ok(())), began.elapsed().as_secs_f64());
        }
        if std::env::var("ALL").is_ok() { for x in &r.silences { println!("silence {:.3} {:.3} {:.3}", s(x.0), s(x.1), s(x.1 - x.0)); } }
    }
}

#[cfg(test)]
#[path = "adverts_tests.rs"]
pub mod tests;
