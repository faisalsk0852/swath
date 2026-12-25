//! Windows encodes the clip, and reads files for the tests.
use super::{Clip, FPS, PICTURE, SECOND, SECONDS, SIZE, SOUND, Sample};
use std::{fs, path::Path};
use windows::{
    Win32::{Media::MediaFoundation::*, System::Com::*},
    core::{GUID, HSTRING},
};

/// H.264 with pictures out of order, and AAC.
pub fn encoded() -> Clip {
    Clip::new(MFVideoFormat_H264).expect("Windows has no H.264 encoder")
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
}
