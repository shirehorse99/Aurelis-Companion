//! The silences are those of a real ITV1 download (22 Dec 2026), whose opening break was looked at
//! picture by picture; the files are made here, a second of still picture at a time.

use super::*;
use crate::ts_file;

fn s(t: f64) -> i64 {
    (t * SECOND as f64) as i64
}

fn quiet(at: &[(f64, f64)]) -> Vec<(i64, i64)> {
    at.iter().map(|q| (s(q.0), s(q.1))).collect()
}

/// The end of a break, trailers, two adverts of ten seconds among longer ones, and the channel's own clip.
const OPENING: &[(f64, f64)] = &[
    (5.209, 7.364), (16.828, 17.342), (36.822, 37.337), (56.809, 57.342), (86.819, 87.340), (116.823, 117.339),
    (146.825, 147.337), (150.663, 151.179), (180.665, 181.177), (210.673, 211.182), (240.545, 241.180),
    (250.644, 252.657), (272.166, 272.532), (287.420, 288.417),
];

fn reading(to: f64, silences: &[(f64, f64)]) -> Reading {
    let keys = (0..(to / 2.0) as usize).map(|n| Key { at: s(n as f64 * 2.0), offset: n as u64 * 1000 }).collect();
    Reading { from: 0, to: s(to), keys, silences: quiet(silences), pictures: 1, sound: 1, ..Default::default() }
}

fn shifted(by: f64) -> Vec<(f64, f64)> {
    OPENING[..13].iter().map(|q| (q.0 + by, q.1 + by)).collect()
}

#[test]
fn a_real_break_is_found_from_its_first_join_to_its_last() {
    let found = breaks(&quiet(OPENING));
    assert_eq!(found.len(), 1);
    assert_eq!((found[0].first.0, found[0].last.1), (s(5.209), s(272.532)));
    assert!(found[0].exact >= 8, "{found:?}");
}

#[test]
fn a_file_that_opens_in_a_break_starts_after_it() {
    let r = reading(7200.0, OPENING);
    let p = plan(&r, None, false).unwrap();
    assert_eq!(p.keep.len(), 1);
    assert_eq!((p.breaks, p.after), (0, 0));
    // The picture before the last join: a moment of trailer rather than a missing first word.
    assert_eq!(p.keep[0].from.unwrap().at, s(272.0));
}

/// ITV1 HD off the aerial, 24 Dec 2026, 13:15:41. The channel's own signal in the same stream gave nine
/// adverts of 10, 30, 10, 10, 20, 30, 40, 30 and 30 seconds; two trailers of 30 followed them.
#[test]
fn a_break_that_begins_in_a_long_fade_has_its_first_advert_too() {
    let heard = [
        (84.112, 84.320), (102.851, 103.160), (137.261, 137.496), (374.253, 375.515), (380.032, 380.549), (409.891, 410.597),
        (437.397, 442.037), (451.485, 452.040), (481.541, 482.032), (491.499, 492.035), (501.405, 502.037), (521.520, 522.035),
        (551.456, 552.032), (591.520, 592.056), (621.536, 622.032), (651.547, 653.605), (682.995, 683.512), (713.037, 713.515),
        (738.899, 743.331), (765.275, 767.323), (789.219, 790.251), (802.920, 803.123), (854.861, 855.093), (869.696, 870.253),
    ];
    let found = breaks(&quiet(&heard));
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!((found[0].first.1, found[0].last.1), (s(442.037), s(713.515)));
    // A long silence at no such distance is the programme's own.
    let mut other = heard;
    other[6] = (436.0, 440.6);
    assert_eq!(breaks(&quiet(&other))[0].first.1, s(452.040));
}

#[test]
fn a_break_inside_the_programme_is_taken_out_and_nothing_else() {
    let r = reading(7200.0, &shifted(1500.0));
    let p = plan(&r, Some(s(7200.0)), false).unwrap();
    assert_eq!((p.breaks, p.before, p.after), (1, 0, 0));
    assert_eq!((p.keep[0].from, p.keep[0].to, p.keep[1].to), (None, s(1506.0), i64::MAX));
    assert_eq!(p.keep[1].from.unwrap().at, s(1772.0));
}

/// The first break inside the same programme, with its sponsor's ten seconds before it and after it.
#[test]
fn the_sponsors_clips_beside_a_break_go_with_it() {
    let inside: &[(f64, f64)] = &[
        (1480.524, 1482.417), (1492.396, 1494.187), (1513.678, 1514.246), (1543.630, 1544.193), (1573.580, 1574.176), (1583.697, 1584.177),
        (1603.644, 1604.185), (1623.694, 1624.217), (1653.662, 1654.179), (1683.662, 1684.281), (1703.638, 1705.657), (1725.092, 1726.417),
        (1736.396, 1739.308),
    ];
    let found = breaks(&quiet(inside));
    assert_eq!(found.len(), 1);
    assert_eq!((found[0].first.0, found[0].last.1), (s(1480.524), s(1739.308)));
    // A pause of the programme's own near a break is not a sponsor's clip.
    let mut near = inside.to_vec();
    near[0] = (1478.0, 1479.0);
    near[12] = (1741.0, 1742.0);
    let found = breaks(&quiet(&near));
    assert_eq!((found[0].first.0, found[0].last.1), (s(1492.396), s(1726.417)));
}

/// The minutes asked for past the listed end: the break, then the news.
#[test]
fn what_follows_the_programme_goes_with_the_break_that_followed_it() {
    let r = reading(7520.0, &shifted(6980.0));
    let p = plan(&r, Some(s(7200.0)), false).unwrap();
    assert_eq!((p.keep.len(), p.breaks), (1, 0));
    assert_eq!(p.keep[0].to, s(6986.0));
    // Told nothing of when it should have ended, the news stays: only the break is certain.
    assert_eq!(plan(&r, None, false).unwrap().keep.len(), 2);
    // A break well before the listed end has more programme after it, however little.
    let early = reading(7520.0, &shifted(6800.0));
    assert_eq!(plan(&early, Some(s(7200.0)), false).unwrap().keep.len(), 2);
    // Something that ran on for a quarter of an hour is not the minutes asked for over.
    let late = reading(8200.0, &shifted(6980.0));
    assert_eq!(plan(&late, Some(s(7200.0)), false).unwrap().keep.len(), 2);
}

/// The same download's other end: credits, a sponsor's clip, a trailer, the channel's own picture, the news.
const CLOSING: &[(f64, f64)] = &[
    (277.470, 280.297), (285.276, 285.561), (303.959, 305.355), (324.300, 326.302), (418.489, 419.796), (572.769, 572.974),
];

#[test]
fn the_next_programme_goes_even_with_no_adverts_before_it() {
    let closing = |by: f64| -> Vec<(f64, f64)> { CLOSING.iter().map(|q| (q.0 + by, q.1 + by)).collect() };
    let r = reading(7528.0, &closing(6910.0));
    let p = plan(&r, Some(s(7200.0)), false).unwrap();
    assert_eq!((p.breaks, p.before, p.keep.len()), (0, 0, 1));
    // On the end of the credits: what follows is a sponsor's five seconds, to the hundredth.
    assert_eq!(p.keep[0].to, s(7190.0));
    // Had it not been, the first of the silences might be the last scene's own, and is left alone.
    let mut other = closing(6910.0);
    other[0] = (7186.0, 7189.0);
    let p = plan(&reading(7528.0, &other), Some(s(7200.0)), false).unwrap();
    assert!((p.keep[0].to - s(7195.42)).abs() < SECOND / 5, "{:?}", p.keep);
    // With no listed end, or far from it, nothing is known.
    assert!(plan(&r, None, false).is_err());
    assert!(plan(&reading(7528.0, &closing(6500.0)), Some(s(7200.0)), false).is_err());
    // A last act with silences of its own says nothing about where it ends.
    let mut quiet_act = vec![(6800.0, 6800.6), (6950.0, 6951.0)];
    quiet_act.extend(closing(6910.0));
    assert!(plan(&reading(7528.0, &quiet_act), Some(s(7200.0)), false).is_err());
    // Nor does one pause and the end of the credits.
    assert!(plan(&reading(7528.0, &closing(6910.0)[..2]), Some(s(7200.0)), false).is_err());
}

#[test]
fn a_file_that_ends_in_a_break_ends_before_it() {
    let r = reading(7200.0, &shifted(6910.0));
    let p = plan(&r, None, false).unwrap();
    assert_eq!((p.keep.len(), p.keep[0].to), (1, s(6916.0)));
    assert!(p.after > s(280.0));
}

/// Silences by the dozen, at no particular lengths, as a quiet film has them. Some pairs fall ten
/// seconds apart by chance, and none of it may be cut.
#[test]
fn a_quiet_film_is_left_alone() {
    let mut seed = 7u64;
    let mut next = |below: f64| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (seed >> 33) as f64 / (1u64 << 31) as f64 * below
    };
    for film in 0..2000 {
        let every = if film % 4 == 0 { 40.0 + (film % 300) as f64 } else { 3.0 + (film % 20) as f64 };
        let (mut at, mut silences) = (0.0, Vec::new());
        while at < 7400.0 {
            at += 0.5 + next(every * 2.0);
            let long = 0.3 + next(2.0);
            silences.push((at, at + long));
            at += long;
        }
        let r = reading(7520.0, &silences);
        assert_eq!(plan(&r, Some(s(7200.0)), false), Err("no advert breaks were found".into()), "film {film}: {:?}", breaks(&r.silences));
    }
}

#[test]
fn two_pauses_ten_seconds_apart_are_not_a_break() {
    let r = reading(3600.0, &[(600.0, 600.5), (610.0, 610.5), (620.0, 620.5)]);
    assert!(plan(&r, None, false).is_err());
}

#[test]
fn a_file_that_seems_mostly_adverts_is_not_believed() {
    let joins: Vec<(f64, f64)> = (0..20).map(|n| (100.0 + n as f64 * 30.0, 100.5 + n as f64 * 30.0)).collect();
    let mut found = joins.clone();
    found.extend(joins.iter().map(|j| (j.0 + 700.0, j.1 + 700.0)));
    let r = reading(1500.0, &found);
    assert!(plan(&r, None, false).unwrap_err().contains("cannot be right"));
}

// ---- What is heard again ----

/// A sound of its own for each number: the same every time it is heard, and like no other.
fn sound(of: u64, step: usize) -> u8 {
    let mix = |mut x: u64| { x = (x ^ x >> 30).wrapping_mul(0xbf58476d1ce4e5b9); x = (x ^ x >> 27).wrapping_mul(0x94d049bb133111eb); x ^ x >> 31 };
    // Loud and soft in turns of a fifth of a second or so, as speech is, with a flicker on top.
    let slow = |n: usize| (mix(of.wrapping_mul(7919).wrapping_add(n as u64)) % 60) as f32;
    let (n, part) = (step / 10, (step % 10) as f32 / 10.0);
    (55.0 + slow(n) * (1.0 - part) + slow(n + 1) * part + (mix(of << 20 ^ step as u64) % 6) as f32) as u8
}

/// A reading with its sound: the programme's own throughout, but for the clips, each (starts at, runs for, which).
fn heard(to: f64, silences: &[(f64, f64)], clips: &[(f64, f64, u64)]) -> Reading {
    let mut r = reading(to, silences);
    r.silences.sort();
    let at = |t: f64| (t * 50.0).round() as usize;
    r.print.steps = (0..at(to)).map(|n| sound(1, n)).collect();
    for (from, long, which) in clips {
        for n in at(*from)..at(from + long).min(r.print.steps.len()) {
            r.print.steps[n] = sound(*which, n - at(*from));
        }
    }
    for (from, to) in silences {
        r.print.steps[at(*from)..at(*to)].fill(0);
    }
    r
}

const SPONSOR: u64 = 11;
const IDENT: u64 = 12;
const STING: u64 = 13;
const OPENS: u64 = 14;
const OTHER: u64 = 15;

/// What a file is made of: pieces one after the other, each a length and, for a clip, which, with the
/// silence after it. Lengths are of the sound alone, to the hundredth, as they were measured.
fn laid_out(pieces: &[(f64, u64, f64)]) -> (f64, Vec<(f64, f64)>, Vec<(f64, f64, u64)>) {
    let (mut at, mut silences, mut clips) = (0.0, Vec::new(), Vec::new());
    for (n, (long, which, quiet)) in pieces.iter().enumerate() {
        clips.push((at, *long, if *which == 0 { 1000 + n as u64 } else { *which }));
        at += long;
        if *quiet > 0.0 {
            silences.push((at, at + quiet));
        }
        at += quiet;
    }
    (at, silences, clips)
}

/// Sky Documentaries, 30 Dec 2026, 23:00, as its clips were measured: the end of the last programme's break,
/// the sponsor and the sting; two breaks, each closed by 52 seconds of the channel's own trailers and a
/// sponsor; and an end nearly four minutes early, with a trailer of four minutes after the adverts.
fn an_evening() -> Vec<(f64, u64, f64)> {
    vec![
        (7.21, 0, 0.50), (9.10, 0, 0.66), (29.80, 0, 0.20), (29.37, 0, 0.72), (19.57, 0, 0.58), (14.45, OPENS, 0.35), (4.91, STING, 0.21),
        (1290.0, 0, 1.24),
        (4.48, SPONSOR, 0.65), (4.53, IDENT, 0.35), (29.44, 0, 0.55), (29.47, 0, 0.52), (29.48, 0, 0.52), (19.48, 0, 0.52), (9.48, 0, 0.52), (29.48, 0, 0.74),
        (9.51, 0, 0.25), (52.00, 0, 0.24), (4.45, OTHER, 1.35),
        (1100.0, 0, 1.24),
        (4.48, SPONSOR, 0.65), (4.53, IDENT, 0.35), (29.47, 0, 0.52), (29.48, 0, 0.52), (19.48, 0, 0.52), (29.48, 0, 0.52), (9.48, 0, 0.52), (19.48, 0, 0.79),
        (9.50, 0, 0.25), (52.00, 0, 0.24), (4.48, SPONSOR, 1.32),
        (480.0, 0, 1.96),
        (4.90, STING, 0.29), (14.32, 0, 0.83), (4.42, IDENT, 0.42), (29.34, 0, 0.67), (9.50, 0, 0.49), (19.49, 0, 0.27), (49.96, 0, 0.35), (240.61, 0, 0.51),
        (4.13, 0, 0.45), (20.0, 0, 0.0), (14.45, OPENS, 0.35), (4.91, STING, 0.25),
        (120.0, 0, 0.0),
    ]
}

/// Where the programme is in [`an_evening`]: its three parts.
fn parts(pieces: &[(f64, u64, f64)]) -> Vec<(f64, f64)> {
    let mut at = 0.0;
    pieces.iter().filter_map(|(long, _, quiet)| {
        let from = at;
        at += long + quiet;
        (*long > 400.0).then_some((from, from + long))
    }).collect()
}

#[test]
fn the_channels_own_trailers_go_with_the_break_they_are_in() {
    let pieces = an_evening();
    let (to, silences, clips) = laid_out(&pieces);
    let r = heard(to, &silences, &clips);
    let want = parts(&pieces);
    let p = plan(&r, Some(s(want[2].1 + 225.0)), false).unwrap();
    assert_eq!((p.keep.len(), p.breaks), (3, 2), "{:?}", find(&r, None, false));
    for (k, (from, to)) in p.keep.iter().zip(&want) {
        // Two seconds are what a start can be early by: it is on the last whole picture before the first word.
        let early = s(*from) - k.from.unwrap().at;
        assert!((0..=s(2.1)).contains(&early), "starts {early} early: {k:?} for {from}");
        let late = k.to - s(*to);
        assert!((0..=s(2.0)).contains(&late), "ends {late} late: {k:?} for {to}");
    }

    // Without the sound to go by, they stay, as they did.
    let deaf = Reading { print: Default::default(), ..reading(to, &silences) };
    let p = plan(&deaf, Some(s(want[2].1 + 225.0)), false).unwrap();
    assert!(crate::ts_cut::length(&p.keep, &deaf) > s(want.iter().map(|w| w.1 - w.0).sum::<f64>() + 500.0), "{p:?}");
}

/// Four seconds of the stream were missing in the middle of the 23:22 break, so its first minute and a
/// half was no part of the run that made it certain.
#[test]
fn a_break_with_a_piece_missing_goes_whole() {
    let mut pieces = an_evening();
    // Where two adverts met, with no silence left between them.
    pieces.splice(11..13, [(35.9, 0, 0.52)]);
    pieces.splice(12..12, [(29.48, 0, 0.52), (19.48, 0, 0.52)]);
    let (to, silences, clips) = laid_out(&pieces);
    let r = heard(to, &silences, &clips);
    let want = parts(&pieces);
    let p = plan(&r, Some(s(want[2].1 + 225.0)), false).unwrap();
    assert_eq!(p.breaks, 2);
    assert!(p.keep[0].to - s(want[0].1) <= s(1.3), "{:?} for {want:?}", p.keep);
}

/// The 22:00 episode: the sponsor used one clip at the first break and another at the second, so neither was
/// heard again. Both breaks had been cut, each with less than a second of its last advert left.
#[test]
fn a_sponsor_that_uses_each_of_its_clips_once_is_known_by_their_cut() {
    let silences = [
        (29.117, 29.648), (59.136, 59.648), (69.168, 69.411), (98.776, 99.411), (139.107, 139.464),
        (1012.664, 1013.803), (1014.579, 1015.139), (1024.621, 1024.912), (1064.637, 1064.936), (1066.896, 1067.149), (1071.603, 1072.968),
        (2510.968, 2511.621), (2511.853, 2512.339), (2521.821, 2522.115), (2551.837, 2552.112), (2564.096, 2564.339), (2568.819, 2570.136),
    ];
    let mut r = heard(3300.0, &silences, &[]);
    r.seams = vec![s(1013.8), s(2511.6), s(700.0)];
    let found = find(&r, None, true).breaks;
    let want = [(1012.664, 1072.968), (2510.968, 2570.136)];
    assert_eq!(found.len(), 2, "{found:?}");
    for (b, (from, to)) in found.iter().zip(want) {
        assert!((b.first.0 - s(from)).abs() < s(0.03) && (b.last.1 - s(to)).abs() < s(0.03), "{b:?} for {from} to {to}");
    }

    // One on its own could be anything, and so could two that are not cut alike.
    r.silences.truncate(13);
    assert_eq!(find(&r, None, true).breaks, vec![]);
    let mut unlike = silences;
    unlike[16].0 -= 0.1;
    unlike[16].1 += 0.3;
    let mut r = heard(3300.0, &unlike, &[]);
    r.seams = vec![s(1013.8), s(2511.6)];
    assert_eq!(find(&r, None, true).breaks, vec![]);
}

/// The two recordings this was told from had had their breaks taken out already, by what was known then.
#[test]
fn what_was_left_of_a_break_that_was_cut_goes_too() {
    let mut pieces = an_evening();
    // What stayed: from the last advert on, and the first break's first two adverts as well.
    pieces.drain(20..28);
    pieces.drain(12..16);
    let (to, silences, clips) = laid_out(&pieces);
    let mut r = heard(to, &silences, &clips);
    let want = parts(&pieces);
    let seam = |n: usize| pieces[..n].iter().map(|p| p.0 + p.2).sum::<f64>();
    r.seams = vec![s(seam(12) - 0.2), s(seam(16) - 0.2), s(700.0)];
    let listed = Some(s(want[2].1 + 225.0));
    let p = plan(&r, listed, true).unwrap();
    assert_eq!((p.keep.len(), p.breaks), (3, 2), "{:?} of {want:?}", find(&r, listed, true));
    for (k, (from, to)) in p.keep.iter().zip(&want) {
        assert!((0..=s(2.1)).contains(&(s(*from) - k.from.unwrap().at)) && (0..=s(2.0)).contains(&(k.to - s(*to))), "{k:?} for {from} to {to}");
    }
}

/// A quiz's stings, a scene played twice, a part that opens with its titles: heard again, and the programme's.
#[test]
fn what_a_programme_plays_twice_is_not_taken_for_the_channels() {
    let mut seed: u64 = std::env::var("SEED").ok().and_then(|s| s.parse().ok()).unwrap_or(11);
    let mut next = |below: f64| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (seed >> 33) as f64 / (1u64 << 31) as f64 * below
    };
    let shows: Vec<Vec<(f64, u64, f64)>> = (0..300).map(|show| {
        // Four parts, each with a few pauses and stings of 5 to 20 seconds, the break between them real.
        let mut pieces: Vec<(f64, u64, f64)> = Vec::new();
        for part in 0..4 {
            for _ in 0..3 + show % 4 {
                pieces.push((30.0 + next(150.0), 0, 0.3 + next(1.0)));
                // Every fifth show's has the same silence after it each time, as if it came off a tape.
                let quiet = if show % 5 == 0 { 0.52 } else { 0.3 + next(1.0) };
                pieces.push((4.0 + (show % 3) as f64 * 5.0 + 0.48, 20 + show % 2 * (next(2.0) as u64), quiet));
            }
            pieces.push((60.0 + next(200.0), 0, 0.52));
            if part < 3 {
                pieces.extend([30.0, 30.0, 20.0, 10.0, 30.0, 40.0].map(|a| (a - 0.52, 0, 0.52)));
            }
        }
        pieces
    }).collect();
    // How many seconds of the programme go, by its sound and by its lengths alone.
    let judge = |pieces: &Vec<(f64, u64, f64)>| {
        let (to, silences, clips) = laid_out(pieces);
        let gone = |r: &Reading| (r.to - crate::ts_cut::length(&plan(r, Some(s(to)), false).unwrap().keep, r)) as f64 / SECOND as f64 - 3.0 * 160.0;
        (gone(&heard(to, &silences, &clips)), gone(&reading(to, &silences)))
    };
    // Comparing sound takes a second a show in a build that is not made for speed, so on every core at once.
    let gone: Vec<(f64, f64)> = std::thread::scope(|scope| {
        let some = shows.len().div_ceil(std::thread::available_parallelism().map_or(4, |n| n.get()));
        let at_work: Vec<_> = shows.chunks(some).map(|c| scope.spawn(move || c.iter().map(judge).collect::<Vec<_>>())).collect();
        at_work.into_iter().flat_map(|w| w.join().unwrap()).collect()
    });
    if let Some(show) = std::env::var("SHOW").ok().and_then(|s| s.parse::<usize>().ok()) {
        let (to, silences, clips) = laid_out(&shows[show]);
        let r = heard(to, &silences, &clips);
        let t = |x: i64| x as f64 / SECOND as f64;
        println!("gone {:?}", gone[show]);
        for w in &shows[show] { println!("piece {w:?}"); }
        for x in &silences { println!("sil {:.2} {:.2}", x.0, x.1); }
        for b in breaks(&r.silences) { println!("BREAK {:.2} {:.2} {}", t(b.first.0), t(b.last.1), b.exact); }
        for b in find(&r, Some(s(to)), false).breaks { println!("FOUND {:.2} {:.2}", t(b.first.0), t(b.last.1)); }
        for c in crate::again::clips(&r.silences, &r.print, |_| true) { println!("clip {:.2} {:.2} at {:?}", t(c.before.1), t(c.after.0), c.heard.iter().map(|h| t(*h) as i64).collect::<Vec<_>>()); }
    }
    println!("by their lengths alone {} of 300 lost some", gone.iter().filter(|g| g.1 > 4.0).count());
    let lost: Vec<_> = gone.iter().enumerate().filter(|(_, g)| g.0 > 4.0).map(|(show, g)| (show, g.0 as i64)).collect();
    assert!(lost.is_empty(), "{} of 300 lost some of the programme: {lost:?}", lost.len());
}

/// Three hours with a pause every quarter of a minute and a break every half hour: it is read on a small computer
/// that has televisions to serve. Counted and not timed, so that a busy machine does not fail it.
#[test]
fn a_long_film_full_of_pauses_is_not_compared_clip_by_clip() {
    let mut pieces = Vec::new();
    for _ in 0..6 {
        pieces.extend((0..110).map(|n| (10.3 + (n * 7 % 11) as f64 * 1.17, 0, 0.31 + (n % 7) as f64 * 0.13)));
        pieces.push((100.0, 0, 0.52));
        pieces.extend([30.0, 30.0, 20.0, 10.0, 30.0, 40.0].map(|a| (a - 0.52, 0, 0.52)));
        pieces.push((100.0, 0, 0.4));
    }
    let (to, silences, clips) = laid_out(&pieces);
    let r = heard(to, &silences, &clips);
    let asked = std::cell::Cell::new(0);
    let none = crate::again::clips(&r.silences, &r.print, |t| {
        let near = breaks(&r.silences).iter().any(|b| t >= b.first.0 - ABOUT && t <= b.last.1 + ABOUT);
        asked.set(asked.get() + i32::from(near));
        near
    });
    assert!(none.is_empty(), "{none:?}");
    assert!(asked.get() < 200, "{} clips", asked.get());
    let began = std::time::Instant::now();
    let p = plan(&r, None, false).unwrap();
    println!("three hours in {:.1} s", began.elapsed().as_secs_f64());
    assert_eq!(p.breaks, 6);
}

// ---- Whole files ----

const PICTURE: u16 = 0x100;
const SOUND: u16 = 0x101;

struct Made {
    out: Vec<u8>,
    count: std::collections::HashMap<u16, u8>,
}

impl Made {
    fn packet(&mut self, pid: u16, start: bool, clock: Option<i64>, body: &[u8]) {
        let n = self.count.entry(pid).and_modify(|c| *c = (*c + 1) & 15).or_insert(0);
        let mut p = vec![0x47, u8::from(start) << 6 | (pid >> 8) as u8, pid as u8, 0x10 | *n];
        let room = 184 - body.len();
        if room > 0 {
            p[3] |= 0x20;
            p.push(room as u8 - 1);
            if room > 1 {
                p.push(if clock.is_some() { 0x10 } else { 0 });
            }
            if let Some(c) = clock {
                p.extend([(c >> 25) as u8, (c >> 17) as u8, (c >> 9) as u8, (c >> 1) as u8, (c << 7) as u8 | 0x7e, 0]);
            }
            p.resize(188 - body.len(), 0xff);
        }
        p.extend_from_slice(body);
        assert_eq!(p.len(), 188);
        self.out.extend(p);
    }

    fn stream(&mut self, pid: u16, at: i64, body: &[u8]) {
        let t = |t: i64| [0x21 | (t >> 29 & 14) as u8, (t >> 22) as u8, (t >> 14) as u8 | 1, (t >> 7) as u8, (t << 1) as u8 | 1];
        let mut pes = vec![0, 0, 1, if pid == PICTURE { 0xe0 } else { 0xc0 }, 0, 0, 0x80, 0x80, 5];
        pes.extend(t(at));
        pes.extend_from_slice(body);
        let mut first = true;
        for part in pes.chunks(170) {
            self.packet(pid, first, (first && pid == PICTURE).then_some(at - SECOND / 2), part);
            first = false;
        }
    }
}

/// A silent frame of mono AAC, and one with a tone in it, as an encoder writes them.
fn aac(body: &[u8]) -> Vec<u8> {
    let len = body.len() + 7;
    let mut f = vec![0xff, 0xf1, 0x4c, 0x40 | (len >> 11) as u8, (len >> 3) as u8, (len << 5) as u8 | 0x1f, 0xfc];
    f.extend_from_slice(body);
    f
}

const SILENT: &[u8] = &[0x00, 0xc8, 0x00, 0x80, 0x23, 0x80];
const TONE: &[u8] = &[
    0x00, 0xf2, 0x2e, 0x8a, 0xfa, 0x11, 0x0e, 0x8c, 0x42, 0xcc, 0xcc, 0xac, 0xde, 0xff, 0xf1, 0xff, 0xed, 0xff, 0xfe, 0xff, 0xd2, 0x5c,
    0xbb, 0x9f, 0x6f, 0xde, 0x47, 0x97, 0xf5, 0xb8, 0xd0, 0xd7, 0x45, 0x14, 0x2e, 0x8a, 0x28, 0xa1, 0x08, 0x04, 0x28, 0xa2, 0x8a, 0x28,
    0xa2, 0x83, 0x51, 0x45, 0x14, 0x51, 0x45, 0x00, 0x03, 0x51, 0x45, 0x14, 0x51, 0x41, 0xa8, 0xa2, 0x80, 0x17, 0x58, 0x1c,
];
const PAT: &[u8] = &[0, 0, 0xb0, 13, 0, 1, 0xc1, 0, 0, 0, 1, 0xf0, 0, 0, 0, 0, 0];
const PMT: &[u8] = &[0, 2, 0xb0, 23, 0, 1, 0xc1, 0, 0, 0xe1, 0, 0xf0, 0, 0x1b, 0xe1, 0, 0xf0, 0, 0x0f, 0xe1, 1, 0xf0, 0, 0, 0, 0, 0];
/// Half a second of silence about each join, as adverts are delivered with.
pub const JOINS: [(f64, f64); 5] = [(79.75, 80.27), (109.75, 110.27), (139.75, 140.27), (159.75, 160.27), (169.75, 170.27)];
/// The clock goes past its end and starts again on the way.
const FIRST: i64 = (1 << 33) - 100 * SECOND;

/// The same frame as an aerial's HD channels wrap it: every one says afresh what it is.
fn latm(body: &[u8]) -> Vec<u8> {
    let mut bits = String::from("0");
    for (value, wide) in [(0, 1), (1, 1), (0, 6), (0, 4), (0, 3), (2, 5), (3, 4), (1, 4), (0, 3), (0, 3), (255, 8), (0, 1), (0, 1), (body.len(), 8)] {
        bits += &format!("{value:0wide$b}");
    }
    body.iter().for_each(|b| bits += &format!("{b:08b}"));
    while bits.len() % 8 != 0 {
        bits.push('0');
    }
    let whole: Vec<u8> = (0..bits.len() / 8).map(|i| u8::from_str_radix(&bits[i * 8..i * 8 + 8], 2).unwrap()).collect();
    [&[0x56, 0xe0 | (whole.len() >> 8) as u8, whole.len() as u8], &whole[..]].concat()
}

/// `seconds` of 25 pictures a second, one in 50 needing no other, with the sound silent where told.
pub fn made(seconds: f64, silences: &[(f64, f64)]) -> Vec<u8> {
    made_as(0x0f, seconds, silences)
}

/// As [`made`], with its sound wrapped as `kind`: 0x0f as a provider sends it, 0x11 as an aerial does.
pub fn made_as(kind: u8, seconds: f64, silences: &[(f64, f64)]) -> Vec<u8> {
    let mut m = Made { out: Vec::new(), count: Default::default() };
    let mut heard = 0u32;
    for n in 0..(seconds * 25.0) as u32 {
        let at = f64::from(n) / 25.0;
        if n % 10 == 0 {
            for (pid, table) in [(0, PAT), (0x1000, PMT)] {
                let mut body = table.to_vec();
                if pid != 0 {
                    body[18] = kind;
                }
                body.resize(184, 0xff);
                m.packet(pid, true, None, &body);
            }
        }
        let whole = n % 50 == 0;
        let mut body = vec![0, 0, 0, 1, if whole { 0x65 } else { 0x41 }];
        // In sixes of bits, so that no number looks like the start of a picture.
        body.extend([18, 12, 6, 0].map(|by| 0x40 | (n >> by & 63) as u8));
        body.resize(if whole { 900 } else { 300 }, 0x55);
        m.stream(PICTURE, (FIRST + s(at)) & ((1 << 33) - 1), &body);
        while f64::from(heard) * 1024.0 / 48000.0 < at {
            let t = f64::from(heard) * 1024.0 / 48000.0;
            let quiet = silences.iter().any(|q| t >= q.0 && t < q.1);
            m.stream(SOUND, (FIRST + s(t)) & ((1 << 33) - 1), &if kind == 0x11 { latm(if quiet { SILENT } else { TONE }) } else { aac(if quiet { SILENT } else { TONE }) });
            heard += 1;
        }
    }
    m.out
}

/// The numbers written in the pictures of a file, in the order they come, each with its time.
fn pictures(file: &[u8]) -> Vec<(u32, i64)> {
    file.chunks(188).filter(|p| ts_file::pid(p) == PICTURE && ts_file::starts(p)).map(|p| {
        let at = p.windows(4).position(|w| w == [0, 0, 0, 1]).unwrap();
        let (t, _) = ts_file::times(p).unwrap();
        (p[at + 5..at + 9].iter().fold(0, |n, b| n << 6 | u32::from(b & 63)), ts_file::read_time(&p[t..]))
    }).collect()
}

fn folder(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("aurelis-adverts-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn a_file_is_read_for_its_length_its_silences_and_its_whole_pictures() {
    let r = ts_file::read(&made(150.0, &[(20.0, 20.6), (130.0, 131.0)])[..], |_| Ok(())).unwrap();
    assert_eq!((r.pictures, r.keys.len(), r.bad_sound), (3750, 75, 0));
    assert!((r.to - r.from - s(149.96)).abs() < 10, "{}", r.to - r.from);
    assert_eq!(r.silences.len(), 2, "{:?}", r.silences);
    // Counted from the first picture, across the clock's restart, to a fortieth of a second.
    let near = |t: i64, want: f64| (t - r.from - s(want)).abs() < SECOND / 25;
    assert!(near(r.silences[0].0, 20.0) && near(r.silences[1].1, 131.0), "{:?} from {}", r.silences, r.from);
}

#[test]
fn an_aerials_hd_sound_is_read_to_the_same_silences() {
    let quiet = [(20.0, 20.6), (130.0, 131.0)];
    let read = |kind| ts_file::read(&made_as(kind, 150.0, &quiet)[..], |_| Ok(())).unwrap();
    let (provider, aerial) = (read(0x0f), read(0x11));
    assert_eq!((aerial.pictures, aerial.sound, aerial.bad_sound), (provider.pictures, provider.sound, 0));
    assert_eq!(aerial.silences, provider.silences);
    assert_eq!(breaks(&ts_file::read(&made_as(0x11, 320.0, &JOINS)[..], |_| Ok(())).unwrap().silences).len(), 1);
}

#[test]
fn a_programme_comes_back_whole_and_unbroken_without_its_break() {
    // 80 s of programme, a break of 30, 30, 20 and 10 seconds, and 150 s more.
    let file = made(320.0, &JOINS);
    let dir = folder("whole");
    let (old, new) = (dir.join("a.ts"), dir.join("a.cut"));
    std::fs::write(&old, &file).unwrap();
    let done = tidy(&old, &new, 320_000, false, || Ok(())).unwrap();
    assert_eq!((done.breaks, done.before, done.after), (1, 0, 0));
    assert!((done.removed - 90_000).abs() < 1000, "{done:?}");

    let cut = std::fs::read(&new).unwrap();
    assert_eq!(done.bytes, cut.len() as u64);
    let shown = pictures(&cut);
    let numbers: Vec<u32> = shown.iter().map(|p| p.0).collect();
    let want: Vec<u32> = (0..2000).chain(4250..8000).collect();
    assert_eq!(numbers, want);
    for w in shown.windows(2) {
        assert!((w[1].1 - w[0].1 - SECOND / 25).abs() <= 2, "a gap between {w:?}");
    }
    // Every kind of packet counts on without a break, and the clock only goes forward.
    let (mut last, mut clock) = (std::collections::HashMap::new(), 0);
    for p in cut.chunks(188) {
        assert_eq!(p[0], 0x47);
        if let Some(before) = last.insert(ts_file::pid(p), p[3] & 15) {
            assert_eq!(p[3] & 15, (before + 1) & 15);
        }
        if let Some(c) = ts_file::clock_of(p) {
            assert!(c > clock && c - clock < SECOND || clock == 0, "{clock} then {c}");
            clock = c;
        }
    }
    // Picture and sound still keep step: the sound that came at a picture's time still does.
    let r = ts_file::read(&cut[..], |_| Ok(())).unwrap();
    assert_eq!(r.silences.len(), 1, "{:?}", r.silences); // half of the first join and half of the last
    assert_eq!(std::fs::read(&old).unwrap(), file, "the file it came from is not touched");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_file_with_no_breaks_or_no_sound_that_can_be_read_is_left_and_says_why() {
    let dir = folder("left");
    let (old, new) = (dir.join("a.ts"), dir.join("a.cut"));
    std::fs::write(&old, made(60.0, &[])).unwrap();
    assert_eq!(tidy(&old, &new, 60_000, false, || Ok(())), Err("no advert breaks were found".into()));
    assert!(!new.exists());

    let mut dolby = made(10.0, &[]);
    for p in dolby.chunks_mut(188).filter(|p| ts_file::pid(p) == 0x1000) {
        p[4 + 18] = 0x81;
    }
    std::fs::write(&old, dolby).unwrap();
    assert!(tidy(&old, &new, 10_000, false, || Ok(())).unwrap_err().contains("Dolby Digital"));
    std::fs::write(&old, b"nothing").unwrap();
    assert!(tidy(&old, &new, 10_000, false, || Ok(())).is_err());
    std::fs::remove_dir_all(dir).unwrap();
}

/// A player counts what is missing as time gone by, so past the first gap nothing can be placed for it.
#[test]
fn a_recording_is_marked_only_as_far_as_a_player_would_agree() {
    let whole = made(320.0, &JOINS);
    let marked = mark(&whole[..], || Ok(())).unwrap();
    assert_eq!(marked.len(), 1);
    // Another piece after it, whose clock begins again, with a break of its own.
    let both = [&whole[..], &whole[..]].concat();
    assert_eq!(mark(&both[..], || Ok(())), Ok(marked));
    let after = [&made(30.0, &[])[..], &whole[..]].concat();
    assert!(mark(&after[..], || Ok(())).unwrap_err().contains("interrupted"));
    // One it ends in is not marked: there is nothing after it to go on to.
    let cut = &whole[..(whole.len() as f64 * 172.0 / 320.0) as usize / 188 * 188];
    assert!(mark(cut, || Ok(())).is_err());
}

#[test]
fn being_stopped_part_way_leaves_the_file_as_it_was() {
    let dir = folder("stopped");
    let (old, new) = (dir.join("a.ts"), dir.join("a.cut"));
    let file = made(240.0, &JOINS);
    std::fs::write(&old, &file).unwrap();
    assert_eq!(tidy(&old, &new, 240_000, false, || Err("it was stopped".into())), Err("it was stopped".into()));
    assert_eq!(std::fs::read(&old).unwrap(), file);
    std::fs::remove_dir_all(dir).unwrap();
}
