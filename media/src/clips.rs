//! Real video for tests, made on this PC: Windows encodes a short clip, and the functions here cut it up
//! the way websites do. Panics when something goes wrong.
use std::{collections::HashMap, fs, path::Path, sync::OnceLock};
use windows::{
    Win32::{Media::MediaFoundation::*, System::Com::*},
    core::{GUID, HSTRING},
};

pub const SECONDS: u32 = 5;
pub const FPS: u32 = 30;
pub const SIZE: (u32, u32) = (320, 240);
/// Of the times in `Sample`.
pub const SECOND: i64 = 10_000_000;

pub const PICTURE: usize = 0;
pub const SOUND: usize = 1;

/// The clip as one HLS track in MPEG-TS, picture and sound together.
pub fn ts_pieces() -> Vec<Vec<u8>> {
    (0..SECONDS).map(|n| clip().ts_piece(&[PICTURE, SOUND], n, 900_000, false)).collect()
}

/// The clip as fragmented MP4, header piece first. `&[PICTURE]` and `&[SOUND]` are the separate tracks.
pub fn mp4_pieces(streams: &[usize]) -> Vec<Vec<u8>> {
    let pieces = (0..SECONDS).map(|n| clip().mp4_piece(streams, n, [10.0; 2]));
    [clip().mp4_header(streams)].into_iter().chain(pieces).collect()
}

/// H.264 with pictures out of order, and AAC. Made once for each test program.
pub fn clip() -> &'static Clip {
    static CLIP: OnceLock<Clip> = OnceLock::new();
    CLIP.get_or_init(|| Clip::new(MFVideoFormat_H264).expect("Windows has no H.264 encoder"))
}

#[derive(Clone, Default)]
pub struct Sample {
    pub pts: i64,
    pub dts: i64,
    pub key: bool,
    /// Pictures with start codes, AAC without a header.
    pub data: Vec<u8>,
}

#[derive(Clone)]
pub struct Clip {
    /// The file that Windows wrote.
    pub file: Vec<u8>,
    pub samples: [Vec<Sample>; 2],
    /// The `stsd` boxes of that file.
    pub stsd: [Vec<u8>; 2],
}

pub fn start() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_LITE).unwrap();
    }
}

fn attributes() -> IMFAttributes {
    let mut a = None;
    unsafe { MFCreateAttributes(&mut a, 2).unwrap() };
    a.unwrap()
}

fn sample(data: &[u8], t: i64) -> IMFSample {
    unsafe {
        let b = MFCreateMemoryBuffer(data.len() as u32).unwrap();
        let mut p = std::ptr::null_mut();
        b.Lock(&mut p, None, None).unwrap();
        std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
        b.Unlock().unwrap();
        b.SetCurrentLength(data.len() as u32).unwrap();
        let s = MFCreateSample().unwrap();
        s.AddBuffer(&b).unwrap();
        s.SetSampleTime(t).unwrap();
        s.SetSampleDuration(SECOND / FPS as i64).unwrap();
        s
    }
}

/// A moving pattern and a tone. None: this PC has no encoder for `format`.
fn encode(out: &Path, format: GUID, pixel: (u32, u32)) -> Option<()> {
    let (w, h) = SIZE;
    let picture = |sub: &GUID| unsafe {
        let t = MFCreateMediaType().unwrap();
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).unwrap();
        t.SetGUID(&MF_MT_SUBTYPE, sub).unwrap();
        t.SetUINT32(&MF_MT_AVG_BITRATE, 400_000).unwrap();
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32).unwrap();
        t.SetUINT64(&MF_MT_FRAME_SIZE, (w as u64) << 32 | h as u64).unwrap();
        t.SetUINT64(&MF_MT_FRAME_RATE, (FPS as u64) << 32 | 1).unwrap();
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (pixel.0 as u64) << 32 | pixel.1 as u64).unwrap();
        t
    };
    let sound = |sub: &GUID, bytes: u32| unsafe {
        let t = MFCreateMediaType().unwrap();
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio).unwrap();
        t.SetGUID(&MF_MT_SUBTYPE, sub).unwrap();
        t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16).unwrap();
        t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, 48000).unwrap();
        t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2).unwrap();
        t.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bytes).unwrap();
        t
    };
    unsafe {
        let a = attributes();
        a.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4).unwrap();
        a.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, (format != MFVideoFormat_H264) as u32).unwrap();
        let writer = MFCreateSinkWriterFromURL(&HSTRING::from(out), None, &a).unwrap();

        let to = picture(&format);
        if format == MFVideoFormat_H264 {
            to.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32).unwrap();
        }
        let v = writer.AddStream(&to).ok()?;
        let a = attributes();
        a.SetUINT32(&CODECAPI_AVEncMPVDefaultBPictureCount, 2).unwrap();
        a.SetUINT32(&CODECAPI_AVEncMPVGOPSize, FPS).unwrap();
        writer.SetInputMediaType(v, &picture(&MFVideoFormat_NV12), &a).ok()?;

        let s = writer.AddStream(&sound(&MFAudioFormat_AAC, 16000)).unwrap();
        let pcm = sound(&MFAudioFormat_PCM, 192_000);
        pcm.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4).unwrap();
        writer.SetInputMediaType(s, &pcm, None).unwrap();

        writer.BeginWriting().ok()?;
        for f in 0..SECONDS * FPS {
            let t = f as i64 * SECOND / FPS as i64;
            let mut y = vec![128u8; (w * h * 3 / 2) as usize];
            for (k, p) in y[..(w * h) as usize].iter_mut().enumerate() {
                *p = ((k as u32 % w + f * 3) ^ (k as u32 / w + f)) as u8;
            }
            writer.WriteSample(v, &sample(&y, t)).ok()?;
            let n = 48000 / FPS;
            let mut tone = vec![];
            for k in 0..n {
                let v = (((f * n + k) as f32 * 440.0 * std::f32::consts::TAU / 48000.0).sin() * 8000.0) as i16;
                tone.extend([v.to_le_bytes(), v.to_le_bytes()].concat());
            }
            writer.WriteSample(s, &sample(&tone, t)).unwrap();
        }
        writer.Finalize().ok()
    }
}

/// All samples of one stream, in the form that the reader is set to.
pub fn samples(r: &IMFSourceReader, stream: u32) -> Vec<Sample> {
    let mut all = vec![];
    loop {
        let (mut flags, mut s) = (0, None);
        unsafe {
            r.ReadSample(stream, 0, None, Some(&mut flags), None, Some(&mut s)).unwrap();
            assert_eq!(flags & MF_SOURCE_READERF_ERROR.0 as u32, 0);
            if let Some(s) = s {
                let b = s.ConvertToContiguousBuffer().unwrap();
                let (mut p, mut n) = (std::ptr::null_mut(), 0);
                b.Lock(&mut p, None, Some(&mut n)).unwrap();
                let data = std::slice::from_raw_parts(p, n as usize).to_vec();
                b.Unlock().unwrap();
                let pts = s.GetSampleTime().unwrap();
                let dts = s.GetUINT64(&MFSampleExtension_DecodeTimestamp).map_or(pts, |t| t as i64);
                all.push(Sample { pts, dts, key: s.GetUINT32(&MFSampleExtension_CleanPoint).is_ok_and(|k| k != 0), data });
            }
        }
        if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
            return all;
        }
    }
}

pub fn open(path: &Path) -> IMFSourceReader {
    start();
    unsafe { MFCreateSourceReaderFromURL(&HSTRING::from(path), None).unwrap() }
}

/// Only the first stream of this kind is read.
pub fn open_stream(path: &Path, stream: usize) -> (IMFSourceReader, u32) {
    let r = open(path);
    let n = if stream == PICTURE { MF_SOURCE_READER_FIRST_VIDEO_STREAM } else { MF_SOURCE_READER_FIRST_AUDIO_STREAM }.0 as u32;
    unsafe {
        r.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false).unwrap();
        r.SetStreamSelection(n, true).unwrap();
    }
    (r, n)
}

/// The parts between start codes.
pub fn nals(data: &[u8]) -> Vec<&[u8]> {
    let starts: Vec<_> = data.windows(3).enumerate().filter(|(_, w)| *w == [0, 0, 1]).map(|(i, _)| i + 3).collect();
    let ends = starts.iter().skip(1).map(|s| s - 3).chain([data.len()]);
    let cut = |(s, e): (&usize, usize)| {
        let mut n = &data[*s..e];
        while let [rest @ .., 0] = n {
            n = rest;
        }
        n
    };
    starts.iter().zip(ends).map(cut).collect()
}

// Fragmented MP4. --------------------------------------------------------------------------------

fn atom(kind: &str, parts: &[&[u8]]) -> Vec<u8> {
    let body = parts.concat();
    [&(body.len() as u32 + 8).to_be_bytes(), kind.as_bytes(), &body].concat()
}

fn words(w: &[u32]) -> Vec<u8> {
    w.iter().flat_map(|w| w.to_be_bytes()).collect()
}

/// Ticks a second.
const SCALE: [i64; 2] = [30000, 48000];

fn units(t: i64, stream: usize) -> i64 {
    (t as f64 * SCALE[stream] as f64 / SECOND as f64).round() as i64
}

// MPEG-TS. ---------------------------------------------------------------------------------------

/// An AAC frame with its header, as in MPEG-TS and in plain `.aac` files.
pub fn adts(data: &[u8]) -> Vec<u8> {
    let n = data.len() + 7;
    let head = [0xFF, 0xF1, 0x4C, 0x80 | (n >> 11) as u8, (n >> 3) as u8, (n << 5) as u8 | 0x1F, 0xFC];
    [&head, data].concat()
}

#[derive(Default)]
struct Mux {
    out: Vec<u8>,
    counters: HashMap<u16, u8>,
}

impl Mux {
    fn packet(&mut self, pid: u16, starts: bool, clock: Option<i64>, data: &[u8]) {
        let c = self.counters.entry(pid).or_insert(15);
        *c = (*c + 1) & 15;
        let room = 184 - data.len();
        let mut fill = vec![0xFF; room];
        if room > 0 {
            fill[0] = room as u8 - 1;
        }
        if room > 1 {
            fill[1] = 0;
        }
        if let Some(t) = clock {
            let t = t & 0x1_FFFF_FFFF;
            fill[1] = 0x10;
            fill[2..6].copy_from_slice(&((t >> 1) as u32).to_be_bytes());
            fill[6..8].copy_from_slice(&[(t as u8) << 7 | 0x7E, 0]);
        }
        let head = [0x47, (starts as u8) << 6 | (pid >> 8) as u8, pid as u8, if room > 0 { 0x30 } else { 0x10 } | *c];
        self.out.extend([&head, &fill[..], data].concat());
    }

    fn table(&mut self, pid: u16, body: &[u8]) {
        // The checksum stays empty: Swath does not look at it.
        let mut b = vec![0, body[0], 0xB0, body.len() as u8 + 3];
        b.extend_from_slice(&body[1..]);
        b.resize(b.len() + 4, 0);
        b.resize(184, 0xFF);
        self.packet(pid, true, None, &b);
    }

    fn pes(&mut self, pid: u16, id: u8, pts: i64, dts: Option<i64>, data: &[u8]) {
        let stamp = |mark: u8, t: i64| {
            [mark << 4 | ((t >> 29) as u8 & 14) | 1, (t >> 22) as u8, (t >> 14) as u8 | 1, (t >> 7) as u8, (t << 1) as u8 | 1]
        };
        let mut b = vec![0, 0, 1, id, 0, 0, 0x84, 0x80, 5];
        b.extend(stamp(if dts.is_some() { 3 } else { 2 }, pts));
        if let Some(dts) = dts {
            (b[7], b[8]) = (0xC0, 10);
            b.extend(stamp(1, dts));
        }
        b.extend_from_slice(data);
        if id == 0xC0 {
            let n = (b.len() - 6) as u16;
            b[4..6].copy_from_slice(&n.to_be_bytes());
        }
        let mut clock = Some(dts.unwrap_or(pts) - 9000);
        let mut rest = &b[..];
        while !rest.is_empty() {
            let (now, later) = rest.split_at(rest.len().min(if clock.is_some() { 176 } else { 184 }));
            self.packet(pid, clock.is_some(), clock, now);
            (rest, clock) = (later, None);
        }
    }
}

impl Clip {
    pub fn new(format: GUID) -> Option<Clip> {
        Clip::with(format, (1, 1))
    }

    /// `pixel`: width and height of a pixel.
    pub fn with(format: GUID, pixel: (u32, u32)) -> Option<Clip> {
        start();
        let name = format!("swath-clip-{}-{:x}-{}.mp4", std::process::id(), format.data1, pixel.0);
        let path = std::env::temp_dir().join(name);
        let made = encode(&path, format, pixel).map(|_| {
            let file = fs::read(&path).unwrap();
            let mut stsd = [vec![], vec![]];
            for (at, _) in file.windows(4).enumerate().filter(|(_, w)| w == b"stsd") {
                let at = at - 4;
                let size = u32::from_be_bytes(file[at..at + 4].try_into().unwrap()) as usize;
                stsd[(&file[at + 20..at + 24] == b"mp4a") as usize] = file[at..at + size].to_vec();
            }
            let samples = [PICTURE, SOUND].map(|s| {
                let (r, n) = open_stream(&path, s);
                samples(&r, n)
            });
            Clip { file, samples, stsd }
        });
        let _ = fs::remove_file(&path);
        made
    }

    /// The samples of second `n`.
    fn second(&self, stream: usize, n: u32) -> impl Iterator<Item = (usize, &Sample)> {
        self.samples[stream].iter().enumerate().filter(move |(_, s)| ((s.dts / SECOND) as u32).min(SECONDS - 1) == n)
    }

    /// `ftyp` and `moov`, without samples and without a length.
    pub fn mp4_header(&self, streams: &[usize]) -> Vec<u8> {
        let matrix = words(&[0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x4000_0000]);
        let times = words(&[0, 0, 0, 1000, 0, 0x10000, 0x0100_0000, 0, 0]);
        let mut parts = atom("mvhd", &[&times, &matrix, &words(&[0, 0, 0, 0, 0, 0, 3])]);
        for &s in streams {
            let (volume, size) = if s == PICTURE { (0, [SIZE.0 << 16, SIZE.1 << 16]) } else { (0x0100_0000, [0, 0]) };
            let tkhd = atom("tkhd", &[&words(&[7, 0, 0, s as u32 + 1, 0, 0, 0, 0, 0, volume]), &matrix, &words(&size)]);
            let (kind, head) = if s == PICTURE {
                (b"vide", atom("vmhd", &[&words(&[1, 0, 0])]))
            } else {
                (b"soun", atom("smhd", &[&words(&[0, 0])]))
            };
            let empty = |k| atom(k, &[&words(&[0, 0])]);
            let sizes = atom("stsz", &[&words(&[0, 0, 0])]);
            let stbl = atom("stbl", &[&self.stsd[s], &empty("stts"), &empty("stsc"), &sizes, &empty("stco")]);
            let dinf = atom("dinf", &[&atom("dref", &[&words(&[0, 1]), &atom("url ", &[&words(&[1])])])]);
            let mdhd = atom("mdhd", &[&words(&[0, 0, 0, SCALE[s] as u32, 0, 0x55C4_0000])]);
            let hdlr = atom("hdlr", &[&words(&[0, 0]), kind, &words(&[0, 0, 0]), b"\0"]);
            let mdia = atom("mdia", &[&mdhd, &hdlr, &atom("minf", &[&head, &dinf, &stbl])]);
            parts.extend(atom("trak", &[&tkhd, &mdia]));
        }
        let trex: Vec<_> = streams.iter().map(|s| atom("trex", &[&words(&[0, *s as u32 + 1, 1, 0, 0, 0])])).collect();
        parts.extend(atom("mvex", &[&trex.concat()]));
        [atom("ftyp", &[b"iso6\0\0\0\0iso6mp41dash"]), atom("moov", &[&parts])].concat()
    }

    /// The samples of second `n`. `start`: where the clock of picture and sound begins, in seconds.
    pub fn mp4_piece(&self, streams: &[usize], n: u32, start: [f64; 2]) -> Vec<u8> {
        let data = |s: usize| -> Vec<Vec<u8>> {
            let with_length = |n: &&[u8]| [&words(&[n.len() as u32]), *n].concat();
            let with_lengths = |x: &Sample| nals(&x.data).iter().flat_map(with_length).collect();
            self.second(s, n).map(|(_, x)| if s == SOUND { x.data.clone() } else { with_lengths(x) }).collect()
        };
        let datas: Vec<_> = streams.iter().map(|s| data(*s)).collect();
        let moof = |mut offset: usize| {
            let mut trafs = vec![];
            for (&s, data) in streams.iter().zip(&datas) {
                let mut run = words(&[0x0100_0F01, data.len() as u32, offset as u32]);
                let mut first = None;
                for ((i, x), d) in self.second(s, n).zip(data) {
                    let dts = units(x.dts, s);
                    first = first.or(Some(dts));
                    let len = self.samples[s].get(i + 1).map_or(1000, |x| units(x.dts, s) - dts);
                    let flags = if x.key { 0x0200_0000 } else { 0x0101_0000 };
                    run.extend(words(&[len as u32, d.len() as u32, flags, (units(x.pts, s) - dts) as u32]));
                    offset += d.len();
                }
                let first = first.unwrap() + (start[s] * SCALE[s] as f64) as i64;
                trafs.extend(atom(
                    "traf",
                    &[
                        &atom("tfhd", &[&words(&[0x02_0000, s as u32 + 1])]),
                        &atom("tfdt", &[&words(&[0x0100_0000]), &first.to_be_bytes()]),
                        &atom("trun", &[&run]),
                    ],
                ));
            }
            atom("moof", &[&atom("mfhd", &[&words(&[0, n + 1])]), &trafs])
        };
        let offset = moof(0).len() + 8;
        // Real pieces have boxes like these in front.
        let styp = atom("styp", &[b"msdh\0\0\0\0msdhmsix"]);
        let emsg = atom("emsg", &[&words(&[0, 0, 1, 2, 3, 4])]);
        [styp, emsg, moof(offset), atom("mdat", &[&datas.concat().concat()])].concat()
    }

    /// The samples of second `n`, on a 90 kHz clock that begins at `start`. `cut`: the packets of the sound
    /// do not care where frames begin, which is how Apple's tools write them.
    pub fn ts_piece(&self, streams: &[usize], n: u32, start: i64, cut: bool) -> Vec<u8> {
        let of = |s: usize| if streams.contains(&s) { self.second(s, n).map(|x| x.1.clone()).collect() } else { vec![] };
        ts_of([&of(PICTURE), &of(SOUND)], start, cut)
    }
}

/// The program tables that announce these streams, and one packet for each sample.
pub fn ts_of(samples: [&[Sample]; 2], start: i64, cut: bool) -> Vec<u8> {
    let mut m = Mux::default();
    m.table(0, &[0, 0, 1, 0xC1, 0, 0, 0, 1, 0xF0, 0]);
    let kinds = [[0x1B, 0xE1, 0, 0xF0, 0], [0x0F, 0xE1, 1, 0xF0, 0]];
    let streams = || [PICTURE, SOUND].into_iter().filter(|s| !samples[*s].is_empty());
    let kinds: Vec<u8> = streams().flat_map(|s| kinds[s]).collect();
    m.table(0x1000, &[&[2, 0, 1, 0xC1, 0, 0, 0xE1, 0, 0xF0, 0], &kinds[..]].concat());
    let time = |t: i64| (start + (t * 9 + 500) / 1000) & 0x1_FFFF_FFFF;
    let mut all: Vec<_> = streams().flat_map(|s| samples[s].iter().map(move |x| (x.dts, s, x))).collect();
    all.sort_by_key(|x| x.0);
    let mut to_come = all.iter().filter(|x| x.1 == SOUND).count();
    let mut left = vec![];
    for (_, s, x) in all {
        if s == PICTURE {
            m.pes(0x100, 0xE0, time(x.pts), Some(time(x.dts)), &x.data);
            continue;
        }
        to_come -= 1;
        let frame = adts(&x.data);
        // The end of this frame comes with the next packet, whose time belongs to the frame after it.
        let (now, later) = frame.split_at(frame.len() - if cut && to_come > 0 { 100 } else { 0 });
        left.extend_from_slice(now);
        m.pes(0x101, 0xC0, time(x.pts), None, &left);
        left = later.to_vec();
    }
    m.out
}
