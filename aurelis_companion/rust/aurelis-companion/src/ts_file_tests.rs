use super::*;

/// A frame of ITV1 HD's own sound as the aerial sends it (24 Dec 2026): its first bytes.
const REAL: [u8; 14] = [0x56, 0xe1, 0x52, 0x20, 0x00, 0x11, 0x90, 0x1f, 0xe7, 0xfa, 0x59, 0x08, 0xdc, 0xa4];

fn bits(of: &[(u32, usize)]) -> Vec<u8> {
    let mut all: String = of.iter().map(|(v, n)| format!("{v:0n$b}")).collect();
    while all.len() % 8 != 0 {
        all.push('0');
    }
    (0..all.len() / 8).map(|i| u8::from_str_radix(&all[i * 8..i * 8 + 8], 2).unwrap()).collect()
}

fn laid_out(of: &[(u32, usize)]) -> Option<Latm> {
    let mut of = of.to_vec();
    of.push((0, 32));
    Latm::read(&mut Bits { of: &bits(&of), at: 0 })
}

#[test]
fn a_real_channels_sound_says_what_it_is() {
    let f = loas(&REAL).unwrap();
    assert_eq!((f.len, f.header, f.samples), (3 + 338, 3, 1024));
    let mut b = Bits { of: &REAL[3..], at: 0 };
    assert_eq!(b.take(1), Some(0));
    assert_eq!(Latm::read(&mut b), Some(Latm { rate: 48_000, channels: 2 }));
}

#[test]
fn the_ways_it_can_be_laid_out() {
    // One programme, one layer, one frame at a time; then what it is; then how long, and nothing else.
    let start = [(0, 1), (1, 1), (0, 6), (0, 4), (0, 3)];
    let end = [(0, 3), (255, 8), (0, 1), (0, 1)];
    let with = |middle: &[(u32, usize)]| laid_out(&[&start[..], middle, &end[..]].concat());
    assert_eq!(with(&[(2, 5), (3, 4), (2, 4), (0, 3)]), Some(Latm { rate: 48_000, channels: 2 }));
    // With its upper half sent apart: the lower half's own rate is the one that counts.
    assert_eq!(with(&[(5, 5), (6, 4), (2, 4), (3, 4), (2, 5), (0, 3)]), Some(Latm { rate: 24_000, channels: 2 }));
    // A rate written out, a frame of another length, and another kind of sound altogether.
    assert_eq!(with(&[(2, 5), (15, 4), (44_100, 24), (1, 4), (0, 3)]), Some(Latm { rate: 44_100, channels: 1 }));
    assert_eq!(with(&[(2, 5), (3, 4), (2, 4), (4, 3)]), None);
    assert_eq!(with(&[(42, 5), (3, 4), (2, 4), (0, 3)]).map(|l| l.rate), None);
    // The newer way of writing it, which says how long the description is.
    let newer = [(1, 1), (0, 1), (0, 2), (9, 8), (1, 1), (0, 6), (0, 4), (0, 3), (0, 2), (16, 8), (2, 5), (3, 4), (2, 4), (0, 3)];
    assert_eq!(laid_out(&[&newer[..], &end[..]].concat()), Some(Latm { rate: 48_000, channels: 2 }));
    // More than one frame at a time.
    assert_eq!(laid_out(&[(0, 1), (1, 1), (1, 6), (0, 32)]), None);
}

#[test]
fn a_frame_that_follows_another_keeps_what_that_one_said() {
    let mut known = None;
    let first = [&[0x56, 0xe0, 9][..], &bits(&[(0, 1), (0, 1), (1, 1), (0, 6), (0, 4), (0, 3), (2, 5), (3, 4), (1, 4), (0, 3), (0, 3), (255, 8), (0, 1), (0, 1), (2, 8), (0xabcd, 16)])].concat();
    let next = [&[0x56, 0xe0, 3][..], &bits(&[(1, 1), (1, 8), (0x7e, 8)])].concat();
    assert_eq!(unwrap(&next, &mut known), None, "nothing has said what it is");
    assert_eq!(unwrap(&first, &mut known), Some(vec![0xab, 0xcd]));
    assert_eq!(unwrap(&next, &mut known), Some(vec![0x7e]));
    // One that says it is longer than it is.
    assert_eq!(unwrap(&[&[0x56, 0xe0, 3][..], &bits(&[(1, 1), (200, 8), (0, 8)])].concat(), &mut known), None);
}

/// Two minutes of reception as bad as it gets: whatever arrives, it is read or it is not, and the
/// Companion goes on. It would stop altogether for a fault in the decoder (`panic = "abort"`).
#[test]
fn damaged_sound_does_no_harm() {
    let mut seed = 11u64;
    let mut next = move || {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (seed >> 33) as usize
    };
    for kind in [ADTS, LATM] {
        let mut file = crate::adverts::tests::made_as(kind, 60.0, &[(20.0, 21.0)]);
        for _ in 0..file.len() / 400 {
            let at = next() % file.len();
            // The packets themselves stay in step, or nothing past them would be tried.
            if at % PACKET > 3 {
                file[at] = next() as u8;
            }
        }
        let _ = read(&file[..], |_| Ok(()));
    }
}

/// Every frame of a real file's sound, damaged at random and decoded, for `FUZZ_S` seconds on eight threads.
/// `READ_TS=<file> cargo test -p aurelis-companion --release no_damage_stops -- --ignored --nocapture`
#[test]
#[ignore]
fn no_damage_stops_the_decoder() {
    let file = std::fs::read(std::env::var("READ_TS").unwrap()).unwrap();
    let (mut programme, mut es) = (Programme::default(), Vec::new());
    for p in file.chunks_exact(PACKET).take(400_000) {
        if pid(p) == 0 || programme.tables == Some(pid(p)) {
            programme.read(p);
        } else if programme.sound.is_some_and(|s| s.0 == pid(p)) {
            es.extend_from_slice(&p[if starts(p) { after_header(p) } else { body(p) }..]);
        }
    }
    let kind = programme.sound.unwrap().1;
    let (mut frames, mut i) = (Vec::new(), 0);
    while let Some((skip, f)) = frame_at(&es[i..], kind) {
        i += skip;
        let Some(f) = f else { continue };
        if i + f.len > es.len() {
            break;
        }
        frames.push(es[i..i + f.len].to_vec());
        i += f.len;
    }
    let seconds = std::env::var("FUZZ_S").ok().and_then(|s| s.parse().ok()).unwrap_or(50);
    let until = std::time::Instant::now() + std::time::Duration::from_secs(seconds);
    let tried: u64 = std::thread::scope(|s| {
        let all: Vec<_> = (0..8u64).map(|n| {
            let frames = &frames;
            s.spawn(move || {
                let (mut seed, mut tried) = (n * 7919 + 1, 0);
                let mut next = move || {
                    seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                    (seed >> 33) as usize
                };
                while std::time::Instant::now() < until {
                    let (mut ear, mut out) = (Ear::default(), Reading::default());
                    for k in 0..2000 {
                        let mut f = frames[next() % frames.len()].clone();
                        for _ in 0..next() % 6 {
                            // Past its own header, so that it is still taken for a frame.
                            let at = 7 + next() % (f.len() - 7);
                            f[at] ^= 1 << (next() % 8);
                        }
                        ear.hear(&f, (k == 0).then_some(0), kind, &mut out);
                    }
                    tried += out.sound;
                }
                tried
            })
        }).collect();
        all.into_iter().map(|t| t.join().expect("a frame stopped it")).sum()
    });
    println!("{} real frames of kind {kind:#x}, {tried} damaged ones decoded", frames.len());
}
