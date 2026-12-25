//! Picture and sound stay in step, whatever the clocks of the pieces do.
use super::join::*;
use crate::{clips::*, mark::Mark};
use std::path::Path;

/// Sample number in the clip and time in the file, for all samples of `stream` that come from the clip.
fn found(out: &Path, stream: usize) -> Vec<(usize, i64)> {
    let same = |a: &Sample, b: &Sample| if stream == SOUND { a.data == b.data } else { slices(a) == slices(b) };
    let (r, n) = open_stream(out, stream);
    let (mut next, was) = (0, &clip().samples[stream]);
    let mut all = vec![];
    for s in samples(&r, n) {
        // Pieces may bring the same sample twice.
        if let Some(i) = (next..was.len()).chain(0..next).find(|i| same(&s, &was[*i])) {
            all.push((i, s.pts));
            next = i + 1;
        }
    }
    all
}

/// How far a sample has moved against the clip.
fn shift(stream: usize, (i, t): (usize, i64)) -> i64 {
    t - clip().samples[stream][i].pts
}

/// From second `from` of the clip on, sound and picture have moved by the same time. Returns how far the end has moved.
#[track_caller]
fn in_step(out: &Path, from: i64) -> i64 {
    let moved = |stream: usize| -> Vec<(i64, i64)> {
        let all = found(out, stream).into_iter().map(|x| (clip().samples[stream][x.0].pts, shift(stream, x)));
        // Pictures are not decoded in the order they are shown, so a border between pieces is not sharp.
        all.filter(|x| x.0 >= from * SECOND && (x.0 - 2 * SECOND).abs() > SECOND / 5).collect()
    };
    let (picture, sound) = (moved(PICTURE), moved(SOUND));
    assert!(picture.len() > 25 && sound.len() > 40, "{} pictures, {} sounds", picture.len(), sound.len());
    for (at, by) in &sound {
        let near = picture.iter().min_by_key(|p| (p.0 - at).abs()).unwrap();
        assert!((near.1 - by).abs() <= SECOND * 17 / 1000, "at {at} the picture moved by {}, the sound by {by}", near.1);
    }
    picture.last().unwrap().1
}

fn part(n: u32) -> Vec<u8> {
    Mark::Part(n).text().into_bytes()
}

fn zero(seconds: i64) -> Vec<u8> {
    Mark::Zero(seconds * SECOND).text().into_bytes()
}

/// The samples from second `from` to second `to`.
fn stretch(stream: usize, from: f64, to: f64) -> Vec<Sample> {
    let inside = |s: &&Sample| (from..to).contains(&(s.dts as f64 / SECOND as f64 + 1e-6));
    clip().samples[stream].iter().filter(inside).cloned().collect()
}

const ALL: std::ops::Range<u32> = 0..SECONDS;

#[test]
fn sound_that_overlaps_or_has_holes() {
    let dir = Dir::new();
    // Each piece brings five frames of the next one along, or lacks its last tenth.
    let pieces = |more: f64| -> Vec<u8> {
        ALL.flat_map(|n| {
            let from = n as f64;
            ts_of([&stretch(PICTURE, from, from + 1.0), &stretch(SOUND, from, from + 1.0 + more)], 900_000, false)
        })
        .collect()
    };
    check(&dir.join(&[pieces(0.107)], "over.mp4").unwrap(), BOTH, 0);

    let out = dir.join(&[pieces(-0.1)], "holes.mp4").unwrap();
    assert!(in_step(&out, 0).abs() < SECOND / 1000);
    // Players count frames, so there has to be something in the holes.
    let (r, n) = open_stream(&out, SOUND);
    let times: Vec<i64> = samples(&r, n).iter().map(|s| s.pts).collect();
    assert!(times.windows(2).all(|t| (t[1] - t[0] - 213_333).abs() < 100), "sound is not in one piece");
}

/// A list says where the clock starts anew.
#[test]
fn parts_with_their_own_clock() {
    let dir = Dir::new();
    for jump in [8.0, 10.0, 0.3, -0.24, -9.5, 5000.0] {
        let start = |n: u32| if n < 2 { 10.0 } else { 10.0 + jump };
        let ts = |streams: &[usize]| -> Vec<u8> {
            let piece = |n| clip().ts_piece(streams, n, (start(n) * 90_000.0) as i64, false);
            ALL.flat_map(|n| if n == 2 { [part(1), piece(n)].concat() } else { piece(n) }).collect()
        };
        let mp4 = |streams: &[usize]| -> Vec<u8> {
            let piece = |n| clip().mp4_piece(streams, n, [start(n); 2]);
            let pieces = ALL.flat_map(|n| if n == 2 { [part(1), piece(n)].concat() } else { piece(n) });
            clip().mp4_header(streams).into_iter().chain(pieces).collect()
        };
        for (kind, tracks) in [
            ("ts", vec![ts(BOTH)]),
            ("mp4", vec![mp4(BOTH)]),
            ("two ts", vec![ts(&[PICTURE]), ts(&[SOUND])]),
            ("mixed", vec![mp4(&[PICTURE]), ts(&[SOUND])]),
        ] {
            println!("{kind} {jump}");
            check(&dir.join(&tracks, "a.mp4").unwrap(), BOTH, 0);
        }
    }
}

/// The first pieces of the sound are missing, so it starts in the second part.
#[test]
fn sound_that_starts_with_a_later_part() {
    let dir = Dir::new();
    let start = |n: u32| if n < 2 { 10 } else { 500 };
    let piece = |stream, n| clip().ts_piece(&[stream], n, start(n) * 90_000, false);
    let picture: Vec<u8> = ALL.flat_map(|n| [if n == 2 { part(1) } else { vec![] }, piece(PICTURE, n)].concat()).collect();
    let sound: Vec<u8> = part(1).into_iter().chain((2..SECONDS).flat_map(|n| piece(SOUND, n))).collect();
    let out = dir.join(&[picture.clone(), sound], "a.mp4").unwrap();
    assert!(in_step(&out, 2).abs() < SECOND / 40);
    assert_eq!(found(&out, SOUND).len(), stretch(SOUND, 2.0, 5.0).len());
    let mp4: Vec<u8> = clip().mp4_header(&[SOUND]).into_iter().chain((2..SECONDS).flat_map(|n| clip().mp4_piece(&[SOUND], n, [500.0; 2]))).collect();
    assert!(in_step(&dir.join(&[picture, [part(1), mp4].concat()], "b.mp4").unwrap(), 2).abs() < SECOND / 40);
}

/// The note about it lies right behind a piece that was cut short.
#[test]
fn parts_after_a_piece_that_was_cut() {
    let dir = Dir::new();
    let start = |n: u32| 900_000 + if n < 2 { 0 } else { 8 * 90_000 };
    let mut ts: Vec<_> = ALL.map(|n| clip().ts_piece(BOTH, n, start(n), false)).collect();
    let mut sound: Vec<Vec<u8>> = clip().samples[SOUND].chunks(47).map(|c| c.iter().flat_map(|s| adts(&s.data)).collect()).collect();
    for pieces in [&mut ts, &mut sound] {
        for less in [100, 1] {
            let end = pieces[1].len() - less;
            pieces[1].truncate(end);
            let all = [&pieces[..2].concat(), &part(1)[..], &pieces[2..].concat()].concat();
            let out = dir.join(&[all], "a.mp4").unwrap();
            let last = *found(&out, SOUND).last().unwrap();
            assert!(last.0 > 200 && shift(SOUND, last).abs() < SECOND / 20, "{last:?} {}", shift(SOUND, last));
        }
    }
    in_step(&dir.join(&[[&ts[..2].concat(), &part(1)[..], &ts[2..].concat()].concat()], "b.mp4").unwrap(), 3);
}

/// Lists that forget to say it: nothing may end up out of step.
#[test]
fn jumps_that_nobody_announced() {
    let dir = Dir::new();
    for jump in [8.0, 9.96, 9.98, 10.0, 10.02, 12.0, -0.22, -0.24, -0.25, -0.26, -0.6, -5.0] {
        let start = |n: u32| 900_000 + if n < 2 { 0 } else { (jump * 90_000.0) as i64 };
        let ts = |streams: &[usize]| -> Vec<u8> { ALL.flat_map(|n| clip().ts_piece(streams, n, start(n), false)).collect() };
        for (kind, tracks) in [("one", vec![ts(BOTH)]), ("two", vec![ts(&[PICTURE]), ts(&[SOUND])])] {
            println!("{kind} {jump}");
            let out = dir.join(&tracks, "a.mp4").unwrap();
            in_step(&out, 0);
            in_step(&out, 3);
        }
    }
}

#[test]
fn starts_far_apart() {
    let dir = Dir::new();
    let ts = |stream, start| ALL.flat_map(|n| clip().ts_piece(&[stream], n, start, false)).collect::<Vec<u8>>();
    let mp4 = |stream: usize, start: f64| -> Vec<u8> {
        let pieces = ALL.flat_map(|n| clip().mp4_piece(&[stream], n, [start; 2]));
        clip().mp4_header(&[stream]).into_iter().chain(pieces).collect()
    };
    // The first six seconds have no sound, or no picture.
    let late = |out: &Path, stream: usize| {
        let all = found(out, stream);
        assert_eq!((all[0].0, all[1].0), (0, 1));
        // Until the others come, the first picture stands still.
        assert!(stream == SOUND || shift(stream, all[0]) == 0);
        let first = all[1];
        assert!((shift(stream, first) - 6 * SECOND).abs() < SECOND / 40, "{}", shift(stream, first));
        assert!(shift(1 - stream, found(out, 1 - stream)[0]).abs() < SECOND / 40);
    };
    late(&dir.join(&[ts(PICTURE, 900_000), ts(SOUND, 1_440_000)], "a.mp4").unwrap(), SOUND);
    let out = dir.join(&[ts(PICTURE, 1_440_000), ts(SOUND, 900_000)], "b.mp4").unwrap();
    late(&out, PICTURE);
    // Players add the start of the first picture to the length of all of them.
    let file = std::fs::read(&out).unwrap();
    let after = |name: &[u8], skip: usize| {
        let at = file.windows(4).position(|w| w == name).unwrap() + 4 + skip;
        u32::from_be_bytes(file[at..at + 4].try_into().unwrap())
    };
    assert_eq!((after(b"mdhd", 28), after(b"ctts", 8), after(b"ctts", 12)), (11 * 90_000, 1, 3000));
    assert!(!file.windows(4).any(|w| w == b"elst"), "Windows would ignore it");
    late(&dir.join(&[mp4(PICTURE, 0.0), mp4(SOUND, 6.0)], "c.mp4").unwrap(), SOUND);
    // The clock of MPEG-TS starts from zero between the first picture and the first sound.
    check(&dir.join(&[ts(BOTH[0], -3000), ts(SOUND, -3000)], "d.mp4").unwrap(), BOTH, 0);
    let both: Vec<u8> = ALL.flat_map(|n| clip().ts_piece(BOTH, n, -3000, false)).collect();
    check(&dir.join(&[both], "e.mp4").unwrap(), BOTH, 0);
    // Nothing says so, but these two can't belong together the way they are.
    check(&dir.join(&[mp4(PICTURE, 0.0), mp4(SOUND, 5000.0)], "own.mp4").unwrap(), BOTH, 0);
    check(&dir.join(&[mp4(PICTURE, 5000.0), mp4(SOUND, 10.0)], "own.mp4").unwrap(), BOTH, 0);
    // DASH tracks say what time they call the start.
    let with = |seconds, track| [zero(seconds), track].concat();
    check(&dir.join(&[mp4(PICTURE, 0.0), with(3, mp4(SOUND, 3.0))], "f.mp4").unwrap(), BOTH, 0);
    check(&dir.join(&[with(700, mp4(PICTURE, 700.0)), with(3, mp4(SOUND, 3.0))], "g.mp4").unwrap(), BOTH, 0);
}

/// Pictures that are far apart, with sound for one second only: 16 seconds each when the writer waited for it.
#[test]
fn few_pictures() {
    let dir = Dir::new();
    let pictures = &clip().samples[PICTURE];
    let one = |i: i64| Sample { dts: i * 99_000_000, pts: i * 99_000_000, ..pictures[if i == 0 { 0 } else { 1 }].clone() };
    let all: Vec<_> = (0..1600).map(one).collect();
    let started = std::time::Instant::now();
    dir.join(&[ts_of([&all, &stretch(SOUND, 0.0, 1.0)], 900_000, false)], "a.mp4").unwrap();
    assert!(started.elapsed().as_secs() < 5, "{:?}", started.elapsed());
}
