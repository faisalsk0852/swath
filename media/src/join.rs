//! Puts tracks into one MP4 file. Compressed samples go in as they are, no encoder is involved.
use crate::{
    Error, Result,
    aac::{Adts, Sound},
    choose::{BROKEN, wrong},
    mark,
    mark::Mark,
    mp4::{Format, Reader, Writer},
    ts::{Ts, ticks},
    unsupported,
};
use std::{
    collections::VecDeque,
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

pub const VIDEO: usize = 0;
pub const AUDIO: usize = 1;
const SECOND: i64 = 10_000_000;
/// A stream that goes on this much later than both of them were has a new clock, less is a hole.
const JUMP: i64 = 10 * SECOND;
/// Tracks that start further apart than this have nothing to do with each other, so both start at zero.
const FAR: i64 = 600 * SECOND;
/// Two days. Longer ones come from broken times, and filling them with silence would fill the disk.
const LONGEST: i64 = 48 * 3600 * SECOND;
/// Samples in two days of the finest sound.
const MOST: usize = 17 << 20;
/// How much is read to find the next sample of one stream.
const LOOK_AHEAD: usize = 64 << 20;
/// How far one track may be written before the other catches up with its part of the video.
const LEAD: i64 = 10 * SECOND;

/// One picture or one frame of sound, with times in 100 ns.
pub struct Unit {
    pub stream: usize,
    /// Counts how often the clock has started anew.
    pub part: u32,
    pub pts: i64,
    pub dts: i64,
    pub duration: i64,
    pub key: bool,
    pub data: Data,
}

pub enum Data {
    Here(Vec<u8>),
    /// Place and size in the file.
    There(u64, u32),
}

enum Input {
    Mp4(Reader),
    Ts(Box<Ts<File>>),
    Adts(File, Adts, VecDeque<Unit>),
}

/// One file with one or two streams in it.
struct Source {
    input: Input,
    used: [bool; 2],
    queue: VecDeque<Unit>,
    ended: bool,
    /// The time that this track calls the start.
    zero: i64,
}

impl Source {
    fn open(path: &Path) -> Result<Source> {
        let mut file = File::open(path)?;
        let (mut origin, mut zero, mut part) = (0, 0, 0);
        let mut head = [0; 256];
        let head = loop {
            file.seek(SeekFrom::Start(origin))?;
            let n = file.by_ref().take(256).read(&mut head)?;
            match Mark::read(&head[..n]) {
                None => break &head[..n],
                Some(Mark::Zero(t)) => zero = t,
                Some(Mark::Part(n)) => part = n,
            }
            origin += mark::SIZE as u64;
        };
        file.seek(SeekFrom::Start(origin))?;
        let box_name = head.get(4..8).unwrap_or_default();
        let input = if head.first() == Some(&0x47) && head.get(188).is_none_or(|b| *b == 0x47 || *b == 0) {
            Input::Ts(Box::new(Ts::new(file, part)))
        } else if head.starts_with(b"ID3") || matches!(head, [0xFF, b, ..] if b & 0xF6 == 0xF0) {
            Input::Adts(file, Adts::new(part), VecDeque::new())
        } else if box_name.len() == 4 && box_name.iter().all(|c| c.is_ascii_lowercase()) && head[0] < 0x20 {
            Input::Mp4(Reader::open(file, origin, part)?)
        } else {
            return Err(Error::NotMedia);
        };
        let mut s = Source { input, used: [true; 2], queue: VecDeque::new(), ended: false, zero };
        // MPEG-TS and ADTS tell on the way what is in them.
        s.look(|s| match &s.input {
            Input::Mp4(_) => false,
            // As long as something is missing that may be there under another name
            Input::Ts(t) => t.pids == [None, None] && t.other == [None, None] || t.pids.contains(&None) && !t.unknown.is_empty(),
            Input::Adts(_, a, _) => a.sound.is_none(),
        })?;
        Ok(s)
    }

    fn has(&self, stream: usize) -> bool {
        match &self.input {
            Input::Mp4(r) => r.format(stream).is_some(),
            Input::Ts(t) => t.pids[stream].is_some(),
            Input::Adts(_, a, _) => stream == AUDIO && a.sound.is_some(),
        }
    }

    /// The format of a stream of this kind that MP4 can't take.
    fn other(&self, stream: usize) -> Option<&'static str> {
        match &self.input {
            Input::Mp4(r) => r.other[stream],
            Input::Ts(t) => t.other[stream],
            Input::Adts(..) => None,
        }
    }

    fn sound(&self) -> Option<&Sound> {
        match &self.input {
            Input::Mp4(r) => r.format(AUDIO)?.sound.as_ref(),
            Input::Ts(t) => t.adts.sound.as_ref(),
            Input::Adts(_, a, _) => a.sound.as_ref(),
        }
    }

    /// Ticks a second for the picture.
    fn scale(&self) -> u32 {
        match &self.input {
            // Finer ones leave no room for long pictures.
            Input::Mp4(r) => r.format(VIDEO).map(|f| f.scale).filter(|s| (1000..=1_000_000).contains(s)).unwrap_or(90_000),
            _ => 90_000,
        }
    }

    /// What the written stream is; complete once everything has been read.
    fn format(&self, stream: usize) -> Option<Format> {
        match &self.input {
            Input::Mp4(r) => {
                let f = r.format(stream)?;
                let scale = if stream == AUDIO { f.sound.as_ref()?.rate } else { self.scale() };
                Some(Format { scale, ..f.clone() })
            }
            Input::Ts(t) if stream == VIDEO => t.picture.as_ref().map(Format::h264),
            _ => self.sound().cloned().map(Format::aac),
        }
    }

    /// Whether the times in this file mean anything outside of it.
    fn timed(&self) -> bool {
        !matches!(&self.input, Input::Adts(_, a, _) if !a.timed)
    }

    /// The clocks of MPEG-TS start from zero again after a day.
    fn wraps(&self) -> bool {
        !matches!(self.input, Input::Mp4(_))
    }

    /// Reads ahead while `wanted`.
    fn look(&mut self, wanted: impl Fn(&Source) -> bool) -> Result<()> {
        let mut bytes = 0;
        while !self.ended && wanted(self) && bytes < LOOK_AHEAD {
            let before = self.queue.len();
            self.read()?;
            let size = |u: &Unit| 256 + if let Data::Here(d) = &u.data { d.len() } else { 0 };
            bytes += self.queue.iter().skip(before).map(size).sum::<usize>();
        }
        Ok(())
    }

    /// Reads one sample into the queue, or finds the end.
    fn read(&mut self) -> Result<()> {
        let unit = match &mut self.input {
            Input::Mp4(r) => r.next()?,
            Input::Ts(t) => t.next()?,
            Input::Adts(file, adts, units) => {
                let mut chunk = vec![];
                let mut ended = false;
                while units.is_empty() && !ended {
                    chunk.clear();
                    ended = file.by_ref().take(1 << 16).read_to_end(&mut chunk)? == 0;
                    adts.push(None, &chunk, ended, units)?;
                }
                units.pop_front()
            }
        };
        self.ended = unit.is_none();
        self.queue.extend(unit.filter(|u| self.used[u.stream]).map(|u| Unit {
            pts: u.pts.saturating_sub(self.zero),
            dts: u.dts.saturating_sub(self.zero),
            ..u
        }));
        Ok(())
    }

    /// When the next sample of a stream is decoded and shown, if it belongs to this part.
    fn starts(&mut self, stream: usize, part: u32) -> Result<Option<(i64, i64)>> {
        if !self.used[stream] {
            return Ok(None);
        }
        self.look(|s| !s.queue.back().is_some_and(|u| u.stream == stream && u.part >= part))?;
        Ok(self.queue.iter().find(|u| u.stream == stream && u.part >= part).filter(|u| u.part == part).map(|u| (u.dts, u.pts)))
    }

    /// Something came for a stream, but nothing of it could be read.
    fn unreadable(&self, stream: usize) -> bool {
        matches!(&self.input, Input::Ts(t) if self.used[stream] && t.seen[stream])
    }
}

/// A stretch of the video in which the clock runs on.
struct Span {
    part: u32,
    /// Added to the times of the pieces.
    offset: i64,
    /// Some time in it, to recognise a clock that has started from zero.
    near: i64,
}

/// How far a stream has been written.
#[derive(Clone, Copy, Default)]
struct Progress {
    span: Option<usize>,
    /// The last time as the pieces count, and where the next sample should start in the video.
    raw: i64,
    end: Option<i64>,
}

/// Turns the times of the pieces into times of the video. Both streams use the same spans, which keeps
/// them in step.
#[derive(Default)]
struct Clock {
    spans: Vec<Span>,
    streams: [Progress; 2],
}

/// `t` or the same reading of a 33-bit clock that is closest to `near`.
fn closest(t: i64, near: i64) -> i64 {
    const ROUND: i64 = ticks(1 << 33);
    let rounds = (near.saturating_sub(t).saturating_add(ROUND / 2)).div_euclid(ROUND);
    t.saturating_add(rounds.saturating_mul(ROUND))
}

impl Clock {
    fn end(&self) -> i64 {
        self.streams.iter().filter_map(|s| s.end).max().unwrap_or(0)
    }

    fn enter(&mut self, stream: usize, span: usize) {
        (self.streams[stream].span, self.streams[stream].raw) = (Some(span), self.spans[span].near);
    }

    fn begin(&mut self, stream: usize, span: Span) {
        self.spans.push(span);
        self.enter(stream, self.spans.len() - 1);
    }

    /// When a sample that is decoded at `t` in its piece is decoded in the video.
    /// The stream has entered the part of the sample.
    fn place(&mut self, stream: usize, t: i64, wraps: bool) -> i64 {
        let me = self.streams[stream];
        let t = if wraps { closest(t, me.raw) } else { t };
        self.streams[stream].raw = t;
        let now = me.span.unwrap_or(0);
        let at = |i: usize| t.saturating_add(self.spans[i].offset);
        let part = self.spans[now].part;
        let Some(end) = me.end else {
            let t0 = at(now);
            if (-SECOND..self.end() + FAR).contains(&t0) {
                return t0;
            }
            self.begin(stream, Span { part, offset: 0i64.saturating_sub(t), near: t });
            return 0;
        };

        // From here on: a clock that has jumped although no list said so.
        let other = self.streams[1 - stream];
        let apart = |i: usize, from: i64| at(i).saturating_sub(from).saturating_abs();
        let later = |i: &usize| *i > now && self.spans[*i].part == part;
        // The other stream may have noticed first. Sound follows the picture even when it can't tell yet.
        let follow = other.span.zip(other.end).filter(|(i, _)| stream == AUDIO && later(i));
        let follow = follow.filter(|(i, end)| apart(*i, *end) < SECOND / 2).map(|f| f.0);
        let closest = || {
            let some = (now + 1..self.spans.len()).take(64).filter(|i| later(i) && apart(*i, end) < SECOND);
            some.min_by_key(|i| apart(*i, end)).filter(|i| apart(*i, end) < apart(now, end))
        };
        let best = follow.or_else(closest).unwrap_or(now);
        // Sound of two pieces may overlap. A picture never comes before the last one.
        let back = if stream == AUDIO { SECOND } else { SECOND / 20 };
        let ahead = self.end().max(end).saturating_add(JUMP);
        if best != now {
            self.streams[stream].span = Some(best);
        } else if !(end - back..ahead).contains(&at(now)) {
            self.begin(stream, Span { part, offset: end.saturating_sub(t), near: t });
        }
        t.saturating_add(self.spans[self.streams[stream].span.unwrap_or(0)].offset)
    }
}

/// The next sample belongs to a part of the video that this stream has not been in.
fn enter(clock: &mut Clock, sources: &mut [Source], stream: usize, part: u32, t: i64) -> Result<()> {
    let from = clock.streams[stream].span.map_or(0, |s| s + 1);
    if let Some(i) = clock.spans.iter().skip(from).position(|s| s.part == part) {
        clock.enter(stream, from + i);
        return Ok(());
    }
    let mut first = |stream: usize| -> Result<Option<(i64, i64)>> {
        for s in sources.iter_mut().filter(|s| s.timed()) {
            if let Some((dts, pts)) = s.starts(stream, part)? {
                let near = if s.wraps() { closest(dts, t) } else { dts };
                return Ok(Some((near, near.saturating_add(pts.saturating_sub(dts)))));
            }
        }
        Ok(None)
    };
    let picture = first(VIDEO)?;
    let offset = if clock.spans.is_empty() {
        let near = |s: &i64| picture.is_none_or(|p| s.saturating_sub(p.0).saturating_abs() < FAR);
        let sound = first(AUDIO)?.map(|s| s.0).filter(near);
        // Some lists let pictures be shown before they are decoded, on paper.
        let start = picture.map(|p| p.0.min(p.1)).into_iter().chain(sound).min().unwrap_or(t);
        // Sound is written in whole frames from zero on. Moving everything by less than one makes it fit.
        let frame = sources.iter().filter(|s| s.used[AUDIO]).find_map(|s| s.sound()).map_or(1, |s| s.length());
        let late = sound.map_or(0, |s| s.saturating_sub(start));
        (-late).rem_euclid(frame).saturating_sub(start)
    } else {
        // The picture goes on without a gap, the sound has to fit in.
        match (picture, clock.streams[VIDEO].end) {
            (Some((p, _)), Some(end)) => end.saturating_sub(p),
            (p, _) => clock.end().saturating_sub(p.map_or(t, |p| p.0)),
        }
    };
    clock.begin(stream, Span { part, offset, near: picture.map_or(t, |p| p.0) });
    Ok(())
}

pub fn join(stop: &dyn Fn() -> bool, tracks: &[PathBuf], out: &Path) -> Result<()> {
    let sound_only = out.extension().is_some_and(|e| e.eq_ignore_ascii_case("m4a"));
    let mut sources = tracks.iter().map(|t| Source::open(t)).collect::<Result<Vec<_>>>()?;

    // A separate sound track comes after the picture, and wins over sound that is in with the picture.
    let video = sources.iter().position(|s| s.has(VIDEO)).filter(|_| !sound_only);
    let audio = sources.iter().rposition(|s| s.has(AUDIO));
    let missing = [video.is_none() && !sound_only, audio.is_none()];
    complete(&sources, missing)?;
    if sound_only && audio.is_none() {
        return unsupported("This video has no sound.");
    }
    if video.is_none() && audio.is_none() {
        return Err(Error::NotMedia);
    }
    let alone = sources.len() == 1;
    for (i, s) in sources.iter_mut().enumerate() {
        // What a single file does not have yet may still come.
        s.used = [(video == Some(i) || alone) && !sound_only, audio == Some(i) || alone];
        s.queue.retain(|u| s.used[u.stream]);
    }

    // `File::create` leaves an existing file alone when it may not write there.
    let file = File::create(out)?;
    let result = write(stop, &mut sources, file, sound_only);
    if result.is_err() {
        let _ = std::fs::remove_file(out);
    }
    result
}

/// Refuses to leave out a picture or a sound that is there in another format.
fn complete(sources: &[Source], missing: [bool; 2]) -> Result<()> {
    for (stream, what) in [(VIDEO, "picture"), (AUDIO, "sound")] {
        if missing[stream] && let Some(name) = sources.iter().find_map(|s| s.other(stream)) {
            return Err(wrong(what, name));
        }
    }
    Ok(())
}

fn write(stop: &dyn Fn() -> bool, sources: &mut [Source], file: File, sound_only: bool) -> Result<()> {
    let mut out = Writer::new(file)?;
    let mut clock = Clock::default();
    let mut frames = 0i64;
    let mut data = vec![];
    loop {
        for s in sources.iter_mut() {
            while s.queue.is_empty() && !s.ended {
                if stop() {
                    return Err(Error::Io(std::io::ErrorKind::Interrupted.into()));
                }
                s.read()?;
            }
        }
        // Whichever track is behind goes next, but the parts of the video come one after the other.
        let ends = clock.streams.map(|s| s.end.unwrap_or(0));
        let lead = (ends[0] - ends[1]).abs() > LEAD;
        let next = (0..sources.len()).filter_map(|i| {
            let u = sources[i].queue.front()?;
            Some((if lead { 0 } else { u.part }, ends[u.stream], i))
        });
        let Some((.., i)) = next.min() else { break };
        let Some(u) = sources[i].queue.pop_front() else { break };
        let (timed, wraps) = (sources[i].timed(), sources[i].wraps());

        let dts = if timed {
            if clock.streams[u.stream].span.is_none_or(|s| clock.spans[s].part != u.part) {
                sources[i].queue.push_front(u);
                let u = &sources[i].queue[0];
                let (stream, part, t) = (u.stream, u.part, u.dts);
                enter(&mut clock, sources, stream, part, t)?;
                continue;
            }
            clock.place(u.stream, u.dts, wraps)
        } else {
            u.dts
        };
        if dts > LONGEST || out.count(u.stream) > MOST {
            return unsupported(BROKEN);
        }
        let bytes = match (&u.data, &mut sources[i].input) {
            (Data::Here(d), _) => d,
            (Data::There(at, size), Input::Mp4(r)) => {
                r.read(*at, *size, &mut data)?;
                &data
            }
            _ => return Err(Error::NotMedia),
        };
        if u.stream == VIDEO {
            let scale = sources[i].scale() as i128;
            let ticks = |t: i64| ((t as i128 * scale + SECOND as i128 / 2).div_euclid(SECOND as i128)) as i64;
            let pts = dts.saturating_add(u.pts.saturating_sub(u.dts));
            out.add(VIDEO, (ticks(dts), ticks(pts)), ticks(u.duration), u.key, bytes)?;
            clock.streams[VIDEO].end = Some(dts.saturating_add(u.duration.clamp(0, JUMP)));
            continue;
        }

        // Players count frames, they do not look at the times. So overlapping frames are left out,
        // and holes are filled.
        let Some(sound) = sources[i].sound() else { continue };
        let frame = sound.frame as i64;
        let late = (dts as i128 * sound.rate as i128 / SECOND as i128) as i64 - frames;
        if late * 4 < -3 * frame {
            continue;
        }
        if late * 4 > 3 * frame {
            let missing = (late + frame / 2) / frame;
            let silence = sound.silence();
            for _ in 0..if silence.is_some() { missing } else { 0 } {
                out.add(AUDIO, (frames, frames), frame, true, silence.as_deref().unwrap_or_default())?;
                frames += frame;
            }
            if silence.is_none() {
                frames += missing * frame;
            }
        }
        out.add(AUDIO, (frames, frames), frame, true, bytes)?;
        frames += frame;
        clock.streams[AUDIO].end = Some((frames as i128 * SECOND as i128 / sound.rate as i128) as i64);
    }

    for stream in [VIDEO, AUDIO] {
        if out.count(stream) == 0 && sources.iter().any(|s| s.unreadable(stream)) {
            return unsupported(BROKEN);
        }
    }
    complete(sources, [out.count(VIDEO) == 0 && !sound_only, out.count(AUDIO) == 0])?;
    if out.count(VIDEO) + out.count(AUDIO) == 0 {
        return Err(Error::NotMedia);
    }
    let formats = [VIDEO, AUDIO].map(|k| sources.iter().filter(|s| s.used[k]).find_map(|s| s.format(k)));
    Ok(out.finish(formats)?)
}
