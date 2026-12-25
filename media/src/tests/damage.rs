//! Protected and damaged tracks: never a file that lacks something without saying so.
#[cfg(windows)]
use super::join::check;
use super::*;
use crate::{join, join_unless};
use std::time::Instant;

/// Puts `extra` at the end of the box at `path` and makes everything around it fit.
pub fn put(data: &mut Vec<u8>, path: &[&str], extra: &[u8]) {
    let (mut from, mut to, mut sizes) = (0, data.len(), vec![]);
    for name in path {
        loop {
            assert!(from < to, "no {name}");
            let size = u32::from_be_bytes(data[from..from + 4].try_into().unwrap()) as usize;
            if &data[from + 4..from + 8] == name.as_bytes() {
                sizes.push(from);
                to = from + size;
                // What stands before the boxes inside
                from += match *name {
                    "stsd" => 16,
                    "avc1" => 86,
                    _ => 8,
                };
                break;
            }
            from += size;
        }
    }
    data.splice(to..to, extra.iter().copied());
    for at in sizes {
        let size = u32::from_be_bytes(data[at..at + 4].try_into().unwrap()) + extra.len() as u32;
        data[at..at + 4].copy_from_slice(&size.to_be_bytes());
    }
}

fn atom(kind: &str, body: &[u8]) -> Vec<u8> {
    [&(body.len() as u32 + 8).to_be_bytes(), kind.as_bytes(), body].concat()
}

const ENTRY: &[&str] = &["moov", "trak", "mdia", "minf", "stbl", "stsd", "avc1"];

#[test]
fn protection_in_any_piece() {
    let dir = Dir::new();
    let good = mp4_pieces(BOTH);
    let renamed = |data: &[u8], old: &[u8], new: &[u8]| {
        let mut data = data.to_vec();
        let at = data.windows(4).position(|w| w == old).unwrap();
        data[at..at + 4].copy_from_slice(new);
        data
    };
    let changed = |n: usize, path: &[&str], extra: &[u8]| {
        let mut p = good.clone();
        put(&mut p[n], path, extra);
        p
    };
    let before = |n: usize, piece: Vec<u8>| {
        let mut p = good.clone();
        p.insert(n, piece);
        p
    };
    let sinf = atom("sinf", &[atom("frma", b"avc1"), atom("schm", b"\0\0\0\0cenc\0\x01\0\0")].concat());
    let group = b"\0\0\0\0seig\0\0\0\x01\0\0\0\x01\0\x01\0\x01";
    let piff = [&[0xA2, 0x39, 0x4F, 0x52, 0x5A, 0x9B, 0x4F, 0x14, 0xA2, 0x44, 0x6C, 0x42, 0x7C, 0x64, 0x8D, 0xF4][..], &[0; 8]].concat();
    let mut second = good[0].clone();
    put(&mut second, ENTRY, &sinf);
    for (what, pieces) in [
        ("sinf", changed(0, ENTRY, &sinf)),
        ("pssh in the header", changed(0, &["moov"], &atom("pssh", &[0; 24]))),
        ("header of a later piece", before(3, renamed(&good[0], b"avc1", b"encv"))),
        ("sound in a later header", before(3, renamed(&good[0], b"mp4a", b"enca"))),
        ("sinf in a later header", before(5, second)),
        ("pssh between pieces", before(4, atom("pssh", &[0; 24]))),
        ("senc", changed(5, &["moof", "traf"], &atom("senc", &[0; 8]))),
        ("saiz", changed(2, &["moof", "traf"], &atom("saiz", &[0; 9]))),
        ("seig", changed(2, &["moof", "traf"], &atom("sbgp", group))),
        ("seig in the header", changed(0, &ENTRY[..5], &atom("sgpd", group))),
        ("uuid", changed(4, &["moof", "traf"], &atom("uuid", &piff))),
        ("pssh among the notes", changed(0, &["moov"], &atom("udta", &atom("pssh", &[0; 24])))),
        ("pssh among the facts", changed(0, &["moov"], &atom("meta", &[&[0; 4], &atom("pssh", &[0; 24])[..]].concat()))),
        ("iTunes", before(3, renamed(&good[0], b"mp4a", b"drms"))),
    ] {
        for name in ["a.mp4", "a.m4a"] {
            let r = dir.join(&[pieces.concat()], name);
            assert!(matches!(r, Err(Error::Protected)), "{what}: {r:?}");
        }
        // The same next to a track that is fine
        let r = dir.join(&[ts_pieces().concat(), pieces.concat()], "a.mp4");
        assert!(matches!(r, Err(Error::Protected)), "{what}: {r:?}");
    }

    let mut scrambled = ts_pieces();
    scrambled[3].chunks_mut(188).filter(|p| p[1] & 31 == 1).for_each(|p| p[3] |= 0x80);
    assert!(matches!(dir.join(&[scrambled.concat()], "a.mp4"), Err(Error::Protected)));
    // Encrypted for HLS, which the packets do not say.
    for (picture, sound) in [((0xDB, &[][..]), (0x0F, &[][..])), ((0x1B, b""), (0xCF, b"")), ((0x1B, b"\x0F\x04zavc"), (0x0F, b"")), ((0x1B, b""), (0x0F, b"\x05\x04apad"))] {
        let r = dir.join(&[announced(picture, sound)], "a.mp4");
        assert!(matches!(r, Err(Error::Protected)), "{picture:x?} {sound:x?}: {r:?}");
    }
}

/// The clip, with a program map that calls its streams something else: type and descriptors of each.
fn announced(picture: (u8, &[u8]), sound: (u8, &[u8])) -> Vec<u8> {
    let mut all = ts_pieces();
    for piece in &mut all {
        let entry = |(kind, about): (u8, &[u8]), number: u8| [&[kind, 0xE1, number, 0xF0, about.len() as u8], about].concat();
        let streams = [entry(picture, 0), entry(sound, 1)].concat();
        let map = [&[0, 2, 0xB0, streams.len() as u8 + 13, 0, 1, 0xC1, 0, 0, 0xE1, 0, 0xF0, 0][..], &streams, &[0; 4]].concat();
        piece[192..376].fill(0xFF);
        piece[192..192 + map.len()].copy_from_slice(&map);
    }
    all.concat()
}

/// What only looks like protection.
#[cfg(windows)]
#[test]
fn clear_videos_pass() {
    let dir = Dir::new();
    let mut good = mp4_pieces(BOTH);
    // The name of the encoder in the entry of the picture
    let at = good[0].windows(4).position(|w| w == b"avc1").unwrap() + 47;
    good[0][at..at + 20].copy_from_slice(b"Frencascope encsinfo");
    let notes = atom("udta", &atom("name", b"sinf encv enca pssh"));
    put(&mut good[0], &["moov"], &notes);
    good.insert(2, atom("abcd", &[0; 100_000]));
    check(&dir.join(&[good.concat()], "a.mp4").unwrap(), BOTH, 0);
    // Who gives out the keys, left over from a time when there were some
    let keys = [9, 4, 0x26, 0, 0xE1, 0x23];
    check(&dir.join(&[announced((0x1B, &keys), (0x0F, &keys))], "b.mp4").unwrap(), BOTH, 0);
}

/// Never a video without its picture or its sound, and the person hears why.
#[test]
fn formats_with_a_name() {
    let dir = Dir::new();
    let h264 = (0x1B, &[][..]);
    let aac = (0x0F, &[][..]);
    for (picture, sound, name) in [
        ((0x24, &[][..]), aac, "H.265"),
        ((0x33, b""), aac, "H.266"),
        ((0xEA, b""), aac, "VC-1"),
        ((0x06, b"\x05\x04AV01"), aac, "AV1"),
        ((0x06, b""), aac, "picture"),
        ((0x99, b""), aac, "picture"),
        (h264, (0x81, b""), "AC-3"),
        (h264, (0x06, b"\x05\x04Opus\x7F\x02\x80\x02"), "Opus"),
        (h264, (0x06, b"\x05\x04AC-3"), "AC-3"),
        (h264, (0x06, b"\x7A\x01\x00"), "E-AC-3"),
        (h264, (0x06, b""), "sound"),
        (h264, (0x82, b""), "sound"),
    ] {
        match dir.join(&[announced(picture, sound)], "a.mp4") {
            Err(Error::Unsupported(why)) => assert!(why.contains(name), "{name}: {why}"),
            r => panic!("{name}: {r:?}"),
        }
    }
    // The sound alone is fine without the picture.
    #[cfg(windows)]
    check(&dir.join(&[announced((0x33, b""), aac)], "a.m4a").unwrap(), &[SOUND], 0);
    // AC-3 can only be told by its first bytes when the map is silent.
    let mut dolby = announced(h264, (0x06, b""));
    for p in dolby.chunks_mut(188).filter(|p| p[1] == 0x41 && p[2] == 1) {
        let from = if p[3] & 0x20 != 0 { 5 + p[4] as usize } else { 4 };
        p[from + 3] = 0xBD;
        p[from + 14..from + 16].copy_from_slice(&[0x0B, 0x77]);
    }
    let r = dir.join(&[dolby], "a.mp4");
    assert!(matches!(&r, Err(Error::Unsupported(why)) if why.contains("AC-3")), "{r:?}");
}

/// One piece with millions of samples, each of them a byte.
#[test]
fn too_many_samples_in_a_piece() {
    let dir = Dir::new();
    let words = |w: &[u32]| w.iter().flat_map(|w| w.to_be_bytes()).collect::<Vec<_>>();
    let run = atom("trun", &words(&[0, 1 << 20]));
    let traf = [atom("tfhd", &words(&[0x20010, 1, 1])), run.repeat(3)].concat();
    let piece = [atom("moof", &atom("traf", &traf)), atom("mdat", &vec![0; 4 << 20])].concat();
    let r = dir.join(&[[clip().mp4_header(&[PICTURE]), piece].concat()], "a.mp4");
    assert!(matches!(r, Err(Error::Unsupported(_))), "{r:?}");
}

#[test]
fn pieces_that_are_not_video() {
    let dir = Dir::new();
    let page = b"<!doctype html><title>Error</title>".repeat(20);
    let frames: Vec<Vec<u8>> = clip().samples[SOUND].chunks(47).map(|c| c.iter().flat_map(|s| adts(&s.data)).collect()).collect();
    for (what, good) in [("mp4", mp4_pieces(BOTH)), ("ts", ts_pieces()), ("adts", frames)] {
        let fails = |pieces: &[Vec<u8>], how: &str| {
            let r = dir.join(&[pieces.concat()], "a.mp4");
            assert!(matches!(r, Err(Error::Unsupported(_))), "{what}, {how}: {r:?}");
        };
        let mut p = good.clone();
        p[3] = page.clone();
        fails(&p, "a page instead of a piece");
        p[3] = page.repeat(100);
        fails(&p, "a long page");
        if what != "mp4" {
            continue;
        }
        // A size of zero means "up to the end", and a sample may not take from the next piece.
        let at = |p: &[u8], name: &[u8]| p.windows(4).position(|w| w == name).unwrap();
        for name in [b"moof", b"traf", b"tfhd", b"trun"] {
            for size in [0, 8] {
                let mut p = good.clone();
                let at = at(&p[2], name);
                p[2][at - 4..at].copy_from_slice(&u32::to_be_bytes(size));
                fails(&p, &format!("{} says {size}", name.escape_ascii()));
            }
        }
        for more in [2, 100] {
            let mut p = good.clone();
            let run = p[2].windows(4).rposition(|w| w == b"trun").unwrap();
            let count = u32::from_be_bytes(p[2][run + 8..run + 12].try_into().unwrap()) as usize;
            let last = run + 16 + (count - 1) * 16 + 4;
            let size = u32::from_be_bytes(p[2][last..last + 4].try_into().unwrap());
            p[2][last..last + 4].copy_from_slice(&(size + more).to_be_bytes());
            fails(&p, "a sample that is too long");
        }
        for n in [3, 5] {
            for keep in [200, 1000, 5000] {
                let mut p = good.clone();
                p[n].truncate(keep);
                fails(&p, "a piece cut short");
            }
        }
    }
}

#[test]
fn streams_that_cannot_be_read() {
    let dir = Dir::new();
    let fails = |data: Vec<u8>, what: &str| {
        let r = dir.join(&[data], "a.mp4");
        assert!(matches!(r, Err(Error::Unsupported(_))), "{what}: {r:?}");
    };
    // The SPS ends after four bytes.
    let short = |s: &Sample| {
        let cut = |n: &[u8]| [&[0, 0, 0, 1][..], if n[0] & 31 == 7 { &n[..5] } else { n }].concat();
        Sample { data: nals(&s.data).into_iter().flat_map(cut).collect(), ..s.clone() }
    };
    let pictures: Vec<_> = clip().samples[PICTURE].iter().map(short).collect();
    fails(ts_of([&pictures, &clip().samples[SOUND]], 900_000, false), "SPS");

    // Something else where AAC should be
    let mut odd = ts_pieces().concat();
    for p in odd.chunks_mut(188).filter(|p| p[1] & 31 == 1 && p[2] == 1) {
        let from = if p[3] & 0x20 != 0 { 5 + p[4] as usize } else { 4 } + if p[1] & 0x40 != 0 { 14 } else { 0 };
        p[from.min(188)..].iter_mut().for_each(|b| *b ^= 0x5A);
    }
    fails(odd, "sound");

    // From the third second on 44.1 kHz, after a whole frame or after one that was cut.
    for keep in [None, Some(150)] {
        let mut data = vec![];
        for (n, some) in clip().samples[SOUND].chunks(47).enumerate() {
            let mut frames: Vec<_> = some.iter().map(|s| adts(&s.data)).collect();
            if n >= 2 {
                frames.iter_mut().for_each(|f| f[2] = 0x50);
            }
            if let (1, Some(keep), Some(f)) = (n, keep, frames.last_mut()) {
                f.truncate(keep);
            }
            data.extend(frames.concat());
        }
        fails(data, "44.1 kHz");
    }
}

/// Tiny frames that claim to last nine seconds each. The holes between them would take gigabytes.
#[test]
fn frames_that_last_for_days() {
    let dir = Dir::new();
    let frame = Sample { data: vec![0x21; 8], ..Default::default() };
    let apart = |i: i64| Sample { pts: i * 9 * SECOND, dts: i * 9 * SECOND, ..frame.clone() };
    let all: Vec<_> = (0..30_000).map(apart).collect();
    let r = dir.join(&[ts_of([&[], &all], 0, false)], "a.m4a");
    assert!(matches!(r, Err(Error::Unsupported(_))), "{r:?}");
}

#[test]
fn places_to_write_to() {
    let dir = Dir::new();
    let (from, out) = (dir.0.join("from"), dir.0.join("out.mp4"));
    fs::write(&from, ts_pieces().concat()).unwrap();
    fs::write(&out, "mine").unwrap();
    assert!(join(&[dir.0.join("missing")], &out).is_err());
    assert_eq!(fs::read(&out).unwrap(), b"mine");
    let mut rights = fs::metadata(&out).unwrap().permissions();
    rights.set_readonly(true);
    fs::set_permissions(&out, rights.clone()).unwrap();
    assert!(matches!(join(&[from.clone()], &out), Err(Error::Io(_))));
    assert_eq!(fs::read(&out).unwrap(), b"mine");
    #[expect(clippy::permissions_set_readonly_false)]
    rights.set_readonly(false);
    fs::set_permissions(&out, rights).unwrap();

    let started = Instant::now();
    fs::create_dir(dir.0.join("folder.mp4")).unwrap();
    assert!(matches!(join(&[from.clone()], &dir.0.join("folder.mp4")), Err(Error::Io(_))));
    assert!(matches!(join(&[from], &dir.0.join("none/a.mp4")), Err(Error::Io(_))));
    assert!(started.elapsed().as_secs() < 2);
}

#[test]
fn long_paths() {
    let dir = Dir::new();
    let deep = dir.0.join("d".repeat(120)).join("e".repeat(120));
    fs::create_dir_all(&deep).unwrap();
    for (name, data) in [("ts", ts_pieces().concat()), ("mp4", mp4_pieces(BOTH).concat())] {
        let (from, out) = (deep.join(name), deep.join(format!("{name}.mp4")));
        fs::write(&from, data).unwrap();
        join(&[from], &out).unwrap();
        // Windows' own reader needs a short one.
        let short = dir.0.join("short.mp4");
        fs::rename(&out, &short).unwrap();
        #[cfg(windows)]
        check(&short, BOTH, 0);
    }
}

#[test]
fn gives_up_when_told() {
    let dir = Dir::new();
    let (from, out) = (dir.0.join("a"), dir.0.join("b.mp4"));
    fs::write(&from, ts_pieces().concat()).unwrap();
    let asked = std::cell::Cell::new(0);
    let stop = || {
        asked.set(asked.get() + 1);
        asked.get() > 100
    };
    let e = join_unless(&stop, &[from], &out).unwrap_err();
    assert!(matches!(e, Error::Io(e) if e.kind() == std::io::ErrorKind::Interrupted));
    assert!(!out.exists());
}

#[test]
fn refuses_what_it_cannot_join() {
    let dir = Dir::new();
    let both = mp4_pieces(BOTH);
    let fails = |data: Vec<u8>, name: &str| dir.join(&[data], name).unwrap_err();
    assert!(matches!(fails(vec![], "a.mp4"), Error::NotMedia | Error::Unsupported(_)));
    assert!(matches!(fails(b"<!doctype html><title>Sign in</title>".repeat(50), "a.mp4"), Error::NotMedia));
    assert!(matches!(fails(both[1..].concat(), "a.mp4"), Error::Unsupported(_)));
    assert!(matches!(fails(mp4_pieces(&[PICTURE]).concat(), "a.m4a"), Error::Unsupported(_)));
    assert!(matches!(join(&[], &dir.0.join("a.mp4")), Err(Error::NotMedia)));
    assert!(matches!(join(&[dir.0.join("missing")], &dir.0.join("a.mp4")), Err(Error::Io(_))));

    let with = |old: &[u8], new: &[u8]| {
        let mut data = both.concat();
        let at = data.windows(4).position(|w| w == old).unwrap();
        data[at..at + 4].copy_from_slice(new);
        data
    };
    assert!(matches!(fails(with(b"avc1", b"encv"), "a.mp4"), Error::Protected));
    // Never a file that silently lacks its picture or its sound.
    assert!(matches!(fails(with(b"avc1", b"vp08"), "a.mp4"), Error::Unsupported(_)));
    // These have a place in MP4, and are copied as they are.
    for name in [b"vp09", b"av01"] {
        dir.join(&[with(b"avc1", name)], "a.mp4").unwrap();
    }
    assert!(matches!(fails(with(b"mp4a", b"ec-3"), "a.mp4"), Error::Unsupported(_)));
}

/// Broken input may give an error or a file with holes, but never a panic or a half written file.
#[test]
fn survives_broken_input() {
    let dir = Dir::new();
    let mut seed = 1u64;
    let mut random = |n: usize| {
        seed = seed.wrapping_mul(0x5851F42D4C957F2D).wrapping_add(0x14057B7EF767814F);
        (seed >> 33) as usize % n
    };
    // Packets that say they are shorter than their own header.
    let mut short = ts_pieces().concat();
    for at in 0..short.len() - 6 {
        if short[at..at + 4] == [0, 0, 1, 0xE0] {
            short[at + 5] = 1;
        }
    }
    let _ = dir.join(&[short], "a.mp4");
    let sound = clip().samples[SOUND].iter().flat_map(|s| adts(&s.data)).collect();
    for good in [ts_pieces().concat(), mp4_pieces(BOTH).concat(), clip().file.clone(), sound] {
        for round in 0..60 {
            let mut bad = good.clone();
            for _ in 0..1 + random(20) {
                // Anywhere, at the start, or at the end, where whole files have their tables.
                let at = match round % 4 {
                    0 | 2 => random(bad.len()),
                    1 => random(2000),
                    _ => bad.len() - 1 - random(4000),
                };
                bad[at] = random(256) as u8;
            }
            if round % 3 == 0 {
                bad.truncate(random(good.len()));
            }
            if round % 5 == 0 {
                let at = random(bad.len().max(1)).min(bad.len());
                bad.drain(at..(at + random(1000)).min(bad.len()));
            }
            if let Ok(out) = dir.join(&[bad], "a.mp4") {
                // Broken times may leave holes, but not hours of silence.
                assert!(fs::metadata(out).unwrap().len() < 10 << 20);
            }
        }
    }
}
