//! `join` with real media, checked by what Windows reads and shows of the joined file.
use crate::{Error, clips::*, join, join_unless, mark::Mark};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        OnceLock,
        atomic::{AtomicU32, Ordering},
    },
};
use windows::{
    Win32::{Media::MediaFoundation::*, System::Com::StructuredStorage::PROPVARIANT},
    core::GUID,
};

pub struct Dir(pub PathBuf);

impl Dir {
    pub fn new() -> Dir {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!("swath-media-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        fs::create_dir_all(&dir).unwrap();
        Dir(dir)
    }

    /// Names say nothing about the content, and have characters that mean something in an address.
    pub fn join(&self, tracks: &[Vec<u8>], name: &str) -> Result<PathBuf, Error> {
        let out = self.0.join(name);
        let save = |(i, t): (usize, &Vec<u8>)| {
            let p = self.0.join(format!("50% #{i} ü.part"));
            fs::write(&p, t).unwrap();
            p
        };
        let tracks: Vec<_> = tracks.iter().enumerate().map(save).collect();
        let _ = fs::remove_file(&out);
        let result = join(&tracks, &out);
        assert_eq!(out.exists(), result.is_ok(), "{result:?}");
        result.map(|_| out)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// The pictures (time, checksum) from `from` on, as a player would show them.
fn play(path: &Path, from: i64) -> Vec<(i64, u64)> {
    let (r, n) = open_stream(path, PICTURE);
    unsafe {
        let t = MFCreateMediaType().unwrap();
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).unwrap();
        t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12).unwrap();
        r.SetCurrentMediaType(n, None, &t).unwrap();
        r.SetCurrentPosition(&GUID::zeroed(), &PROPVARIANT::from(from)).unwrap();
    }
    let sum = |d: &[u8]| d.iter().fold(0xcbf29ce484222325u64, |h, b| (h ^ *b as u64).wrapping_mul(0x100000001b3));
    samples(&r, n).iter().map(|s| (s.pts, sum(&s.data))).collect()
}

/// What `play` gives for the clip as Windows wrote it.
fn played() -> &'static [(i64, u64)] {
    static PLAYED: OnceLock<Vec<(i64, u64)>> = OnceLock::new();
    PLAYED.get_or_init(|| {
        let dir = Dir::new();
        let p = dir.0.join("clip.mp4");
        fs::write(&p, &clip().file).unwrap();
        play(&p, 0)
    })
}

/// SPS, PPS and markers may be repeated or left out, the rest of a picture may not change.
pub fn slices(s: &Sample) -> Vec<&[u8]> {
    nals(&s.data).into_iter().filter(|n| (1..=5).contains(&(n[0] & 31))).collect()
}

/// The joined file has the samples of the clip, untouched, in step, and from the start.
/// `late`: how much later than in the clip the sound is.
#[track_caller]
pub fn check(out: &Path, streams: &[usize], late: i64) {
    // Every container rounds times to its own ticks.
    let near = |a: i64, b: i64| (a - b).abs() <= SECOND / 1000;
    let r = open(out);
    let mut kinds = vec![];
    unsafe {
        let length = r.GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION).unwrap();
        let seconds = length.Anonymous.Anonymous.Anonymous.uhVal as f64 / SECOND as f64;
        // Windows shows wrong starts only here, it moves the rest to zero.
        assert!((seconds - SECONDS as f64 - late as f64 / SECOND as f64).abs() < 0.1, "length {seconds}");
        while let Ok(t) = r.GetNativeMediaType(kinds.len() as u32, 0) {
            kinds.push(t.GetGUID(&MF_MT_SUBTYPE).unwrap());
            if kinds.last() == Some(&MFVideoFormat_H264) {
                assert_eq!(t.GetUINT64(&MF_MT_FRAME_SIZE).unwrap(), (SIZE.0 as u64) << 32 | SIZE.1 as u64);
            }
        }
    }
    assert_eq!(kinds.len(), streams.len());

    // Sound that starts later begins on a whole frame, for which everything may move a little.
    let moved = if late == 0 { 0 } else { (-late).rem_euclid(1024 * SECOND / 48000) };
    for &stream in streams {
        assert!(kinds.contains(&[MFVideoFormat_H264, MFAudioFormat_AAC][stream]));
        let (r, n) = open_stream(out, stream);
        let (mut is, was) = (samples(&r, n), &clip().samples[stream]);
        if stream == SOUND && late > 0 {
            // Nothing is heard before.
            assert!(is.drain(..is.len() - was.len()).all(|s| s.data.len() < 12));
        }
        assert_eq!(is.len(), was.len());
        for (i, (a, b)) in is.iter().zip(was).enumerate() {
            let same = if stream == SOUND { a.data == b.data } else { slices(a) == slices(b) };
            assert!(same, "sample {i} of stream {stream} was changed");
            assert_eq!(a.key, b.key, "key {i} of stream {stream}");
            // The first picture is there from the start.
            let moved = if (stream, i) == (PICTURE, 0) { 0 } else { moved };
            let t = b.pts + moved + if stream == SOUND { late } else { 0 };
            assert!(near(a.pts, t), "sample {i} of stream {stream} at {} instead of {t}", a.pts);
        }
    }
    if streams.contains(&PICTURE) {
        let shown = play(out, 0);
        assert_eq!(shown.len(), played().len());
        assert!(shown.iter().zip(played()).all(|(a, b)| a.1 == b.1), "a player shows something else");
        assert!(shown.iter().zip(played()).skip(1).all(|(a, b)| near(a.0, b.0 + moved)), "a player shows it at other times");
        let later = play(out, 3 * SECOND + SECOND / 2);
        assert!((45..=60).contains(&later.len()), "seeking gives {} pictures", later.len());
        assert!(shown.ends_with(&later), "other pictures after seeking");
    }
}

pub const BOTH: &[usize] = &[PICTURE, SOUND];

fn ts(streams: &[usize], start: impl Fn(u32) -> i64, cut: bool) -> Vec<u8> {
    (0..SECONDS).flat_map(|n| clip().ts_piece(streams, n, start(n), cut)).collect()
}

fn mp4(streams: &[usize], start: impl Fn(u32) -> [f64; 2]) -> Vec<u8> {
    let pieces = (0..SECONDS).flat_map(|n| clip().mp4_piece(streams, n, start(n)));
    clip().mp4_header(streams).into_iter().chain(pieces).collect()
}

#[test]
fn ts_with_both() {
    let dir = Dir::new();
    let out = dir.join(&[ts_pieces().concat()], "100% #1.mp4").unwrap();
    check(&out, BOTH, 0);
    // SPS stay in the pictures, for clips in the middle that have another one.
    let sps = nals(&clip().samples[PICTURE][0].data).into_iter().find(|n| n[0] & 31 == 7).unwrap();
    let keys = clip().samples[PICTURE].iter().filter(|s| s.key).count();
    assert!(fs::read(&out).unwrap().windows(sps.len()).filter(|w| *w == sps).count() > keys);
    check(&dir.join(&[ts(BOTH, |_| 900_000, true)], "cut").unwrap(), BOTH, 0);
}

#[test]
fn ts_times_that_jump_or_wrap() {
    let dir = Dir::new();
    let wrap = (1i64 << 33) - 180_000;
    for (name, start) in [
        ("wrap", &(|_| wrap) as &dyn Fn(u32) -> i64),
        ("back", &|n| if n < 2 { 9_000_000 } else { -180_000 + 900 }),
        ("ahead", &|n| n as i64 * 90_000_000),
    ] {
        check(&dir.join(&[ts(BOTH, start, false)], name).unwrap(), BOTH, 0);
    }
}

/// All pictures of the file first, then all of its sound, and the other way round.
#[test]
fn far_apart_in_the_file() {
    let dir = Dir::new();
    let mut packets: Vec<_> = ts_pieces().concat().chunks(188).map(<[u8]>::to_vec).collect();
    let number = |p: &Vec<u8>| (p[1] as i32 & 31) << 8 | p[2] as i32;
    packets.sort_by_key(|p| if number(p) == 0x1000 { 1 } else { number(p) });
    check(&dir.join(&[packets.concat()], "a.mp4").unwrap(), BOTH, 0);
    packets.sort_by_key(|p| if number(p) == 0x100 { 0x200 } else { 0 });
    check(&dir.join(&[packets.concat()], "b.mp4").unwrap(), BOTH, 0);
}

/// Long stretches without sound neither move the sound nor take up time or memory.
#[test]
fn sound_with_a_hole() {
    let dir = Dir::new();
    let at = |n: u32, streams| clip().ts_piece(streams, 0, 900_000 + n as i64 * 90_000, false);
    let all: Vec<_> = (0..60).map(|n| at(n, if (2..50).contains(&n) { &[PICTURE][..] } else { BOTH })).collect();
    let started = std::time::Instant::now();
    let out = dir.join(&[all.concat()], "a.mp4").unwrap();
    assert!(started.elapsed().as_secs() < 5);
    let (r, n) = open_stream(&out, SOUND);
    let sound = samples(&r, n);
    let first = clip().samples[SOUND].iter().filter(|s| s.dts < SECOND).count();
    let (silent, heard): (Vec<_>, Vec<_>) = sound.iter().partition(|s| s.data.len() < 12);
    // 47 frames are a little more than a second, so one of them does not fit in the end.
    assert_eq!(heard.len(), 12 * first - 1);
    assert!((heard[2 * first].pts - 50 * SECOND).abs() <= SECOND * 17 / 1000, "{}", heard[2 * first].pts);
    assert_eq!(silent.len(), 48 * 48000 / 1024);
}

#[test]
fn mp4_with_both() {
    let dir = Dir::new();
    check(&dir.join(&[mp4_pieces(BOTH).concat()], "a.mp4").unwrap(), BOTH, 0);
    // One whole file, whose places count from its own start
    let whole = clip().file.clone();
    check(&dir.join(&[whole.clone()], "whole.mp4").unwrap(), BOTH, 0);
    let marked = [Mark::Zero(0).text().into_bytes(), whole].concat();
    check(&dir.join(&[marked], "marked.mp4").unwrap(), BOTH, 0);
    check(&dir.join(&[mp4(BOTH, |n| [if n < 2 { 100.0 } else { -2.0 }; 2])], "jump.mp4").unwrap(), BOTH, 0);
}

#[test]
fn two_mp4_tracks() {
    let dir = Dir::new();
    check(&dir.join(&[mp4_pieces(&[PICTURE]).concat(), mp4_pieces(&[SOUND]).concat()], "a.mp4").unwrap(), BOTH, 0);
    // Sound that starts later stays later.
    let picture = || mp4(&[PICTURE], |_| [10.0, 0.0]);
    check(&dir.join(&[picture(), mp4(&[SOUND], |_| [0.0, 10.25])], "late.mp4").unwrap(), BOTH, SECOND / 4);
    // A separate sound track wins over the sound that is in with the picture; kinds may be mixed.
    check(&dir.join(&[ts_pieces().concat(), mp4_pieces(&[SOUND]).concat()], "mixed.mp4").unwrap(), BOTH, 0);
    // Both jump at the same place.
    let jump = |n| [if n < 2 { 50.0 } else { 0.0 }; 2];
    check(&dir.join(&[mp4(&[PICTURE], jump), mp4(&[SOUND], jump)], "jump.mp4").unwrap(), BOTH, 0);
}

#[test]
fn only_one_stream() {
    let dir = Dir::new();
    check(&dir.join(&[mp4_pieces(&[PICTURE]).concat()], "picture.mp4").unwrap(), &[PICTURE], 0);
    check(&dir.join(&[ts(&[PICTURE], |_| 900_000, false)], "picture2.mp4").unwrap(), &[PICTURE], 0);

    let frames: Vec<u8> = clip().samples[SOUND].iter().flat_map(|s| adts(&s.data)).collect();
    // HLS says with a tag when a piece of plain sound starts.
    let mut tag = b"ID3\x04\0\0\0\0\0\x3FPRIV\0\0\0\x35\0\0com.apple.streaming.transportStreamTimestamp\0".to_vec();
    tag.extend(990_000u64.to_be_bytes());
    let tagged = [&tag, &frames[..]].concat();
    for (i, sound) in [
        mp4_pieces(&[SOUND]).concat(),
        ts(&[SOUND], |_| 900_000, true),
        frames.clone(),
        tagged.clone(),
        // The sound is taken out of a video.
        ts_pieces().concat(),
        mp4_pieces(BOTH).concat(),
    ]
    .into_iter()
    .enumerate()
    {
        check(&dir.join(&[sound], &format!("sound {i}.m4a")).unwrap(), &[SOUND], 0);
    }
    // The picture starts at 10 s, the sound at 11 s.
    let picture = || ts(&[PICTURE], |_| 900_000, false);
    check(&dir.join(&[picture(), tagged], "tagged.mp4").unwrap(), BOTH, SECOND);
    check(&dir.join(&[picture(), frames], "no time.mp4").unwrap(), BOTH, 0);
}

#[test]
fn other_sound_formats() {
    let dir = Dir::new();
    // Rate and channels as ADTS counts them: 44.1 kHz mono, 24 kHz stereo, 48 kHz 5.1, 8 kHz mono.
    for (rate, channels) in [(4u8, 1u8), (6, 2), (3, 6), (11, 1)] {
        let mut data = vec![];
        for s in &clip().samples[SOUND] {
            let mut f = adts(&s.data);
            f[2] = 0x40 | rate << 2 | channels >> 2;
            f[3] = f[3] & 3 | channels << 6;
            data.extend(f);
        }
        let out = dir.join(&[data], "a.m4a").unwrap();
        let (r, n) = open_stream(&out, SOUND);
        assert!(samples(&r, n).iter().map(|s| &s.data).eq(clip().samples[SOUND].iter().map(|s| &s.data)));
    }
}

/// Pixels that are not square, from the SPS or from the header of the pieces.
#[test]
fn wide_pixels() {
    let dir = Dir::new();
    let wide = |file: &Path| {
        let file = fs::read(file).unwrap();
        file.windows(12).any(|w| w == b"pasp\0\0\0\x04\0\0\0\x03")
    };
    let clip = Clip::with(MFVideoFormat_H264, (4, 3)).unwrap();
    let ts: Vec<u8> = (0..SECONDS).flat_map(|n| clip.ts_piece(BOTH, n, 900_000, false)).collect();
    assert!(wide(&dir.join(&[ts], "a.mp4").unwrap()));

    let mut header = crate::clips::clip().mp4_header(BOTH);
    let path = ["moov", "trak", "mdia", "minf", "stbl", "stsd", "avc1"];
    super::damage::put(&mut header, &path, b"\0\0\0\x10pasp\0\0\0\x04\0\0\0\x03");
    let pieces = mp4_pieces(BOTH)[1..].concat();
    assert!(wide(&dir.join(&[[header, pieces].concat()], "b.mp4").unwrap()));
}

/// Some encoders repeat SPS and PPS before every picture; playing can still start only at some of them.
#[test]
fn sps_before_every_picture() {
    let dir = Dir::new();
    let pictures = &clip().samples[PICTURE];
    let kind = |n: &&[u8]| n[0] & 31;
    let sets: Vec<_> = nals(&pictures[0].data).into_iter().filter(|n| matches!(kind(n), 7 | 8)).collect();
    let with = |s: &Sample| {
        let rest = nals(&s.data).into_iter().filter(|n| !matches!(kind(n), 7..=9));
        let data = sets.iter().copied().chain(rest).flat_map(|n| [&[0, 0, 0, 1], n].concat()).collect();
        Sample { data, ..s.clone() }
    };
    let pictures: Vec<_> = pictures.iter().map(with).collect();
    check(&dir.join(&[ts_of([&pictures, &clip().samples[SOUND]], 0, false)], "a.mp4").unwrap(), BOTH, 0);
}

/// The frames for holes: Windows takes them, and nothing is heard.
#[test]
fn silent_frames() {
    let dir = Dir::new();
    for channels in 1..=6u8 {
        let sound = crate::aac::Sound::read(&[0x11, 0x80 | channels << 3]).unwrap();
        assert_eq!((sound.rate, sound.channels, sound.frame), (48000, channels, 1024));
        let mut frame = adts(&sound.silence().unwrap());
        frame[2] = 0x4C | channels >> 2;
        frame[3] = frame[3] & 3 | channels << 6;
        let out = dir.join(&[frame.repeat(50)], "a.m4a").unwrap();
        let (r, n) = open_stream(&out, SOUND);
        unsafe {
            let t = MFCreateMediaType().unwrap();
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio).unwrap();
            t.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM).unwrap();
            r.SetCurrentMediaType(n, None, &t).unwrap();
        }
        let heard: Vec<u8> = samples(&r, n).into_iter().flat_map(|s| s.data).collect();
        assert!(heard.len() >= 40 * 1024 * 2 && heard.iter().all(|b| *b == 0), "{channels} channels: {} bytes", heard.len());
    }
}

/// HE-AAC, which small variants use: the header says so with four bytes instead of two.
#[test]
fn he_aac() {
    let dir = Dir::new();
    let mut clip = clip().clone();
    let stsd = &mut clip.stsd[SOUND];
    let at = stsd.windows(4).position(|w| w == [0x80, 2, 0x11, 0x90]).unwrap();
    stsd.splice(at..at + 4, [0x80, 4, 0x29, 0x90, 0x10, 0]);
    let esds = stsd.windows(4).position(|w| w == b"esds").unwrap();
    // The boxes and descriptors around it grow by two bytes.
    for i in [3, 19, esds - 1, esds + 12, esds + 20] {
        stsd[i] += 2;
    }
    let sound = [clip.mp4_header(&[SOUND])].into_iter().chain((0..SECONDS).map(|n| clip.mp4_piece(&[SOUND], n, [0.0; 2])));
    let out = dir.join(&[sound.collect::<Vec<_>>().concat()], "a.m4a").unwrap();
    assert!(fs::read(&out).unwrap().windows(4).any(|w| w == [0x29, 0x90, 0x10, 0]));
    let (r, n) = open_stream(&out, SOUND);
    assert!(samples(&r, n).iter().map(|s| &s.data).eq(clip.samples[SOUND].iter().map(|s| &s.data)));
}

#[test]
fn h265() {
    let Some(clip) = Clip::new(MFVideoFormat_HEVC) else {
        eprintln!("skipped: this PC has no H.265 encoder");
        return;
    };
    let dir = Dir::new();
    let pieces = (0..SECONDS).flat_map(|n| clip.mp4_piece(BOTH, n, [10.0; 2]));
    let out = dir.join(&[clip.mp4_header(BOTH).into_iter().chain(pieces).collect()], "a.mp4").unwrap();
    let (r, n) = open_stream(&out, PICTURE);
    let is = samples(&r, n);
    assert_eq!(is.len(), clip.samples[PICTURE].len());
    for (a, b) in is.iter().zip(&clip.samples[PICTURE]) {
        let slices = |s: &Sample| nals(&s.data).iter().filter(|n| n[0] >> 1 < 32).map(|n| n.to_vec()).collect::<Vec<_>>();
        assert!(slices(a) == slices(b) && (a.pts - b.pts).abs() <= SECOND / 1000 && a.key == b.key);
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
