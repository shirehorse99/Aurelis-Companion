//! What is heard more than once in a recording.
//!
//! A sponsor's clip stands at each end of a break, a channel's sting before and after its programmes, and
//! an advert comes round again. A programme does not repeat itself to a fiftieth of a second. So a clip
//! between two silences that is heard elsewhere in the same file is the channel's, whatever its length:
//! Sky Documentaries' sponsor matched itself at 0.98 in two episodes, and nothing else came above 0.67
//! (1 Jan 2027). Only how strong the sound is, is compared ([`Print`]), so it costs next to nothing.

use crate::ts_file::{Print, SECOND, STEP};

/// A sponsor's or a channel's own clip is no shorter and no longer than this.
pub const LENGTH: std::ops::RangeInclusive<i64> = 4 * SECOND..=31 * SECOND;
/// How alike two stretches of sound must be to be the same one.
const ALIKE: f32 = 0.9;
/// The same, when first looked for in tenths of a second and not in step.
const ROUGHLY: f32 = 0.7;
/// In half decibels squared: a clip as even as this, a held note, would be like any other.
const EVEN: f32 = 36.0;
const TENTH: usize = (SECOND / 10 / STEP) as usize;
/// More clips than this about its breaks is a film full of pauses, and looking for each would take minutes.
const MOST: usize = 200;

/// A clip between two silences, and where it is heard: each time it begins, this time among them.
#[derive(Debug, Clone, PartialEq)]
pub struct Clip {
    pub before: (i64, i64),
    pub after: (i64, i64),
    pub heard: Vec<i64>,
}

impl Clip {
    pub fn length(&self) -> i64 {
        self.after.0 - self.before.1
    }

    /// Cut to the same pattern: as long, with as long a silence either side. A sponsor has several clips,
    /// and its others take the same place at a break.
    pub fn is_cut_like(&self, other: &Clip) -> bool {
        let like = |a: i64, b: i64| (a - b).abs() <= SECOND * 6 / 100;
        let long = |s: (i64, i64)| s.1 - s.0;
        like(self.length(), other.length()) && like(long(self.before), long(other.before)) && like(long(self.after), long(other.after))
    }
}

/// Sound as numbers to compare, with what is needed to know the mean and the spread of any stretch of it.
struct Track {
    steps: Vec<f32>,
    sums: Vec<(f64, f64)>,
}

impl Track {
    fn new(steps: Vec<f32>) -> Self {
        let mut sums = Vec::with_capacity(steps.len() + 1);
        let (mut one, mut two) = (0.0, 0.0);
        sums.push((one, two));
        for s in &steps {
            one += f64::from(*s);
            two += f64::from(*s) * f64::from(*s);
            sums.push((one, two));
        }
        Self { steps, sums }
    }

    /// The mean, and the sum of squares about it.
    fn about(&self, at: usize, n: usize) -> (f32, f32) {
        let (a, b) = (self.sums[at], self.sums[at + n]);
        let mean = (b.0 - a.0) / n as f64;
        (mean as f32, (b.1 - a.1 - mean * mean * n as f64) as f32)
    }

    /// How alike the `n` steps from `a` and from `b` are, one being exactly so.
    fn alike(&self, a: usize, b: usize, n: usize) -> f32 {
        let ((ma, sa), (mb, sb)) = (self.about(a, n), self.about(b, n));
        if sa < EVEN * n as f32 / 4.0 || sb < EVEN * n as f32 / 4.0 {
            return 0.0;
        }
        let both: f32 = self.steps[a..a + n].iter().zip(&self.steps[b..b + n]).map(|(x, y)| x * y).sum();
        (both - ma * mb * n as f32) / (sa * sb).sqrt()
    }
}

/// Every clip between two silences next to each other that is heard at least twice, anywhere. Only those that
/// begin where `wanted` says are looked for: each is compared with the whole file, and a film of three hours
/// has hundreds.
pub fn clips(silences: &[(i64, i64)], print: &Print, wanted: impl Fn(i64) -> bool) -> Vec<Clip> {
    let all: Vec<Clip> = silences.windows(2)
        .map(|w| Clip { before: w[0], after: w[1], heard: vec![w[0].1] })
        .filter(|c| LENGTH.contains(&c.length()) && wanted(c.before.1)).collect();
    if all.len() > MOST {
        return Vec::new();
    }
    let fine = Track::new(print.steps.iter().map(|s| f32::from(*s)).collect());
    let rough = Track::new(print.steps.chunks_exact(TENTH).map(|c| c.iter().map(|s| f32::from(*s)).sum::<f32>() / TENTH as f32).collect());
    all.into_iter().filter_map(|mut clip| {
        // A little in from each end: the edges of a silence are not always heard at the same instant.
        let from = ((clip.before.1 - print.from) / STEP + 5).max(0) as usize;
        let n = (clip.length() / STEP - 15) as usize;
        if from + n > fine.steps.len() || fine.about(from, n).1 < EVEN * n as f32 {
            return None;
        }
        let (slow, slow_n) = (from.div_ceil(TENTH), n / TENTH - 1);
        let lead = (slow * TENTH - from) as i64;
        let mut best: Option<(i64, f32)> = None;
        let mut found = Vec::new();
        for at in 0..rough.steps.len().saturating_sub(slow_n) {
            if at.abs_diff(slow) < slow_n || slow + slow_n > rough.steps.len() || rough.alike(slow, at, slow_n) < ROUGHLY {
                continue;
            }
            let near = (at * TENTH) as i64 - lead;
            let here = (near - TENTH as i64..=near + TENTH as i64).filter(|k| *k >= 0 && *k as usize + n <= fine.steps.len())
                .map(|k| (k, fine.alike(from, k as usize, n))).max_by(|a, b| a.1.total_cmp(&b.1));
            let Some(here) = here.filter(|h| h.1 >= ALIKE) else { continue };
            match &mut best {
                Some(b) if here.0 - b.0 < n as i64 => if here.1 > b.1 { *b = here },
                _ => found.extend(best.replace(here)),
            }
        }
        found.extend(best);
        clip.heard.extend(found.iter().map(|(k, _)| print.from + (k - 5) * STEP));
        clip.heard.sort_unstable();
        (clip.heard.len() > 1).then_some(clip)
    }).collect()
}

/// Every clip between two silences, heard again or not, that is cut like `other`.
pub fn cut_like(silences: &[(i64, i64)], other: &Clip) -> Vec<Clip> {
    silences.windows(2).map(|w| Clip { before: w[0], after: w[1], heard: vec![w[0].1] }).filter(|c| c.is_cut_like(other)).collect()
}
