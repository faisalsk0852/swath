//! Reads H.264 and AAC out of MPEG-TS.
use crate::{
    Error, Result,
    aac::{Adts, Bits},
    choose::BROKEN,
    join::{AUDIO, Data, Unit, VIDEO},
    mark,
    mark::Mark,
    unsupported,
};
use std::{collections::VecDeque, io::Read};

const CHUNK: usize = 1 << 18;
/// Larger than any picture of a real video.
const MAX_UNIT: usize = 32 << 20;
/// The clock of MPEG-TS runs at 90 kHz and has 33 bits.
const WRAP: i64 = 1 << 33;

/// 90 kHz to 100 ns.
pub const fn ticks(t: i64) -> i64 {
    t * 1000 / 9
}

pub struct Ts<R> {
    input: R,
    buf: Vec<u8>,
    at: usize,
    ended: bool,
    /// Bytes since the last packet.
    junk: usize,
    part: u32,

    pmt: Option<u16>,
    section: Vec<u8>,
    /// Packet numbers of the picture and the sound, and what has arrived of their next PES packet.
    pub pids: [Option<u16>; 2],
    pes: [Vec<u8>; 2],
    /// The last packet of each, because every packet may come twice.
    last: [[u8; 188]; 2],
    /// Times and bytes of a picture that may not be complete yet, and how long the last one was.
    open: Option<(i64, i64, Vec<u8>)>,
    frame: i64,

    pub adts: Adts,
    /// What MP4 has to know about the picture, from the first one that brings it.
    pub picture: Option<Picture>,
    /// Something came for these streams.
    pub seen: [bool; 2],
    /// Names of formats that MP4 can't take.
    pub other: [Option<&'static str>; 2],
    /// Packet numbers of streams about which the program map says nothing that helps.
    pub unknown: Vec<u16>,
    out: VecDeque<Unit>,
}

enum Next {
    Packet([u8; 188]),
    Mark(Mark),
    End,
}

impl<R: Read> Ts<R> {
    pub fn new(input: R, part: u32) -> Self {
        Ts {
            input,
            buf: vec![],
            at: 0,
            ended: false,
            junk: 0,
            part,
            pmt: None,
            section: vec![],
            pids: [None; 2],
            pes: [vec![], vec![]],
            last: [[0; 188]; 2],
            open: None,
            frame: 10_000_000 / 30,
            adts: Adts::new(part),
            picture: None,
            seen: [false; 2],
            other: [None; 2],
            unknown: vec![],
            out: VecDeque::new(),
        }
    }

    pub fn next(&mut self) -> Result<Option<Unit>> {
        while self.out.is_empty() {
            match self.packet()? {
                Next::Packet(p) => self.take(&p)?,
                Next::Mark(Mark::Part(n)) => {
                    self.flush()?;
                    self.adts.restart(n);
                    self.part = n;
                }
                Next::Mark(_) => {}
                Next::End => {
                    self.flush()?;
                    return Ok(self.out.pop_front());
                }
            }
        }
        Ok(self.out.pop_front())
    }

    /// Nothing more comes for what has begun.
    fn flush(&mut self) -> Result<()> {
        self.finish(VIDEO)?;
        self.finish(AUDIO)?;
        self.adts.push(None, &[], true, &mut self.out)?;
        self.open.take().map_or(Ok(()), |last| self.complete(last, None))
    }

    fn packet(&mut self) -> Result<Next> {
        loop {
            if self.buf.len() - self.at < 4 * 188 && !self.ended {
                self.buf.drain(..self.at);
                self.at = 0;
                self.ended = self.input.by_ref().take(CHUNK as u64).read_to_end(&mut self.buf)? == 0;
                continue;
            }
            let rest = &self.buf[self.at..];
            if let Some(m) = Mark::read(rest) {
                (self.at, self.junk) = (self.at + mark::SIZE, 0);
                return Ok(Next::Mark(m));
            }
            let Some(p) = rest.first_chunk::<188>() else { return Ok(Next::End) };
            // A piece may have been cut in the middle of its last packet.
            if let Some(n) = Some(rest).filter(|_| p[0] == 0x47 && self.junk == 0).and_then(cut) {
                self.at += n;
                continue;
            }
            // After junk a single 0x47 proves nothing, the next packet has to be in place too.
            if p[0] == 0x47 && (self.junk == 0 || rest.get(188).is_none_or(|b| *b == 0x47)) {
                (self.at, self.junk) = (self.at + 188, 0);
                return Ok(Next::Packet(*p));
            }
            (self.at, self.junk) = (self.at + 1, self.junk + 1);
            // More than the rest of a packet is not video.
            if self.junk > 188 {
                return unsupported(BROKEN);
            }
        }
    }

    fn take(&mut self, p: &[u8; 188]) -> Result<()> {
        let pid = (p[1] as u16 & 31) << 8 | p[2] as u16;
        let (broken, starts) = (p[1] & 0x80 != 0, p[1] & 0x40 != 0);
        let from = if p[3] & 0x20 != 0 { 5 + p[4] as usize } else { 4 };
        let Some(data) = p.get(from..).filter(|d| !broken && p[3] & 0x10 != 0 && !d.is_empty()) else { return Ok(()) };
        if pid == 0 && starts {
            // Eight bytes of header, then programs of four bytes each. Number 0 is not a program.
            let table = data.get(1 + data[0] as usize..).unwrap_or_default();
            if let Some(e) = table.get(8..).unwrap_or_default().chunks_exact(4).find(|e| e[0] | e[1] != 0) {
                self.pmt = Some((e[2] as u16 & 31) << 8 | e[3] as u16);
            }
        } else if Some(pid) == self.pmt {
            let data = if starts {
                self.section.clear();
                data.get(1 + data[0] as usize..).unwrap_or_default()
            } else {
                data
            };
            self.section.extend_from_slice(data);
            if let Some(size) = self.section.get(1..3).map(|b| 3 + ((b[0] as usize & 15) << 8 | b[1] as usize))
                && self.section.len() >= size
            {
                let mut section = std::mem::take(&mut self.section);
                section.truncate(size);
                self.streams(&section)?;
            } else if self.section.len() > 4098 {
                self.section.clear();
            }
        } else if let Some(i) = self.pids.iter().position(|x| *x == Some(pid)) {
            if p[3] & 0xC0 != 0 {
                return Err(Error::Protected);
            }
            if std::mem::replace(&mut self.last[i], *p) == *p {
                return Ok(());
            }
            self.seen[i] = true;
            if starts {
                self.finish(i)?;
            }
            if starts || !self.pes[i].is_empty() {
                self.pes[i].extend_from_slice(data);
            }
            if self.pes[i].len() > MAX_UNIT {
                return unsupported(BROKEN);
            }
        } else if let Some(i) = self.unknown.iter().position(|x| *x == pid) {
            if p[3] & 0xC0 != 0 {
                return Err(Error::Protected);
            }
            if starts && data.starts_with(&[0, 0, 1]) {
                self.unknown.remove(i);
                if let Some((stream, name)) = listen(data, self.pids[VIDEO].is_some()) {
                    self.other[stream].get_or_insert(name);
                }
            }
        }
        Ok(())
    }

    /// Reads the program map: which packets carry what.
    fn streams(&mut self, section: &[u8]) -> Result<()> {
        if section.first() != Some(&2) || section.len() < 16 {
            return Ok(());
        }
        let from = 12 + ((section[10] as usize & 15) << 8 | section[11] as usize);
        let mut rest = section.get(from..section.len() - 4).unwrap_or_default();
        let mut found = [None; 2];
        while let Some(e) = rest.first_chunk::<5>() {
            let pid = (e[1] as u16 & 31) << 8 | e[2] as u16;
            let size = 5 + ((e[3] as usize & 15) << 8 | e[4] as usize);
            let about = rest.get(5..size).unwrap_or_default();
            // SAMPLE-AES of HLS leaves the packets unmarked. It has its own numbers for H.264, AAC, AC-3 and
            // E-AC-3, and its own names.
            let names: [&[u8]; 6] = [b"zavc", b"zaac", b"zac3", b"zec3", b"aacd", b"apad"];
            let locked = notes(about).any(|(kind, n)| matches!(kind, 5 | 15) && names.iter().any(|x| n.starts_with(x)));
            if locked || matches!(e[0], 0xDB | 0xCF | 0xC1 | 0xC2) {
                return Err(Error::Protected);
            }
            match e[0] {
                0x1B => found[VIDEO] = found[VIDEO].or(Some(pid)),
                0x0F => found[AUDIO] = found[AUDIO].or(Some(pid)),
                // shortcut: no H.265 in MPEG-TS, HLS allows it in MP4 only. Add it when a site needs it.
                kind => match named(kind, about) {
                    Some((stream, name)) => _ = self.other[stream].get_or_insert(name),
                    None if self.unknown.len() < 64 && !self.unknown.contains(&pid) => self.unknown.push(pid),
                    None => {}
                },
            }
            rest = rest.get(size..).unwrap_or_default();
        }
        for (i, pid) in found.into_iter().enumerate() {
            // An inserted clip may number its packets differently.
            if pid.is_some() && pid != self.pids[i] {
                self.finish(i)?;
                self.pids[i] = pid;
            }
        }
        Ok(())
    }

    /// The PES packet in `pes[i]` is complete.
    fn finish(&mut self, i: usize) -> Result<()> {
        let mut pes = std::mem::take(&mut self.pes[i]);
        if pes.len() < 9 || pes[..3] != [0, 0, 1] || pes[6] & 0xC0 != 0x80 {
            return Ok(());
        }
        if pes[6] & 0x30 != 0 {
            return Err(Error::Protected);
        }
        let size = (pes[4] as usize) << 8 | pes[5] as usize;
        if size > 0 {
            pes.truncate(6 + size.max(3));
        }
        let time = |at: usize| {
            let b = pes.get(at..at + 5)?.iter().map(|b| *b as i64).collect::<Vec<_>>();
            Some((b[0] >> 1 & 7) << 30 | b[1] << 22 | (b[2] >> 1) << 15 | b[3] << 7 | b[4] >> 1)
        };
        let pts = if pes[7] & 0x80 != 0 { time(9) } else { None };
        let dts = if pes[7] & 0x40 != 0 { time(14) } else { None };
        let data = pes.get(9 + pes[8] as usize..).unwrap_or_default();
        if i == AUDIO {
            if pts.is_none() && !self.adts.timed {
                return Ok(()); // Nobody knows where this belongs.
            }
            return self.adts.push(pts.map(ticks), data, false, &mut self.out);
        }
        let Some(pts) = pts else {
            // The rest of a picture that was cut into several packets.
            if let Some((_, _, d)) = &mut self.open {
                d.extend_from_slice(data);
                if d.len() > MAX_UNIT {
                    return unsupported(BROKEN);
                }
            }
            return Ok(());
        };
        let raw = dts.unwrap_or(pts);
        let late = (pts - raw + WRAP / 2).rem_euclid(WRAP) - WRAP / 2;
        let dts = ticks(raw);
        if let Some(last) = self.open.replace((dts + ticks(late), dts, data.to_vec())) {
            self.complete(last, Some(dts))?;
        }
        Ok(())
    }

    /// Hands out a picture. `next`: when the one after it is decoded.
    fn complete(&mut self, (pts, dts, data): (i64, i64, Vec<u8>), next: Option<i64>) -> Result<()> {
        if let Some(t) = next.map(|n| n - dts).filter(|t| (1..10_000_000).contains(t)) {
            self.frame = t;
        }
        let (key, several, picture, data) = look(&data);
        self.picture = self.picture.take().or(picture);
        // shortcut: one picture for each time, as HLS packagers write it. Guess the times of the others if a site doesn't.
        if several && self.picture.as_ref().is_some_and(|p| p.whole) {
            return unsupported("The pictures of this video are stored in a rare way that Swath can't join yet.");
        }
        // Nothing can be shown before the first picture that brings its description.
        if self.picture.is_some() && !data.is_empty() {
            let (part, duration, data) = (self.part, self.frame, Data::Here(data));
            self.out.push_back(Unit { stream: VIDEO, part, pts, dts, duration, key, data });
        }
        Ok(())
    }
}

/// How much is left of a packet that was cut, when the next piece starts before its end.
fn cut(rest: &[u8]) -> Option<usize> {
    let packet = |at: usize| rest.get(at) == Some(&0x47);
    let mark = |at: usize| rest.get(at..).and_then(Mark::read).is_some();
    if rest.len() <= 188 || packet(188) || mark(188) {
        return None;
    }
    (1..188).find(|n| mark(*n) || packet(*n) && packet(n + 188) && (packet(n + 376) || rest.len() <= n + 376))
}

/// The descriptors of a stream: number and content.
fn notes(mut about: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
    std::iter::from_fn(move || {
        let [kind, len, rest @ ..] = about else { return None };
        let (note, rest) = rest.split_at_checked(*len as usize)?;
        about = rest;
        Some((*kind, note))
    })
}

/// Whether a stream is picture or sound, and the name of its format, by its number and its descriptors.
fn named(kind: u8, about: &[u8]) -> Option<(usize, &'static str)> {
    let name = match kind {
        0x01 | 0x02 => (VIDEO, "MPEG-2"),
        0x10 => (VIDEO, "MPEG-4 Visual"),
        0x21 => (VIDEO, "JPEG 2000"),
        0x24 | 0x25 => (VIDEO, "H.265"),
        0x33 => (VIDEO, "H.266"),
        0x42 | 0xD2 | 0xD4 => (VIDEO, "AVS"),
        0xD1 => (VIDEO, "Dirac"),
        0xEA => (VIDEO, "VC-1"),
        0x03 | 0x04 => (AUDIO, "MP3"),
        0x11 | 0x1C => (AUDIO, "AAC LATM"),
        0x2D | 0x2E => (AUDIO, "MPEG-H"),
        0x81 => (AUDIO, "AC-3"),
        0x83 => (AUDIO, "TrueHD"),
        0x84 | 0x87 | 0xA1 => (AUDIO, "E-AC-3"),
        0x88 | 0x8A | 0xA2 => (AUDIO, "DTS"),
        _ => return notes(about).find_map(|n| match n {
            // Registered names
            (5, [b'A', b'V', b'0', b'1', ..]) => Some((VIDEO, "AV1")),
            (5, [b'H', b'E', b'V', b'C', ..]) => Some((VIDEO, "H.265")),
            (5, [b'V', b'V', b'C', ..]) => Some((VIDEO, "H.266")),
            (5, [b'V', b'C', b'-', b'1', ..]) => Some((VIDEO, "VC-1")),
            (5, [b'A', b'C', b'-', b'3', ..]) => Some((AUDIO, "AC-3")),
            (5, [b'E', b'A', b'C', b'3', ..]) => Some((AUDIO, "E-AC-3")),
            (5, [b'A', b'C', b'-', b'4', ..]) => Some((AUDIO, "AC-4")),
            (5, [b'D', b'T', b'S', ..]) => Some((AUDIO, "DTS")),
            (5, [b'O', b'p', b'u', b's', ..]) => Some((AUDIO, "Opus")),
            (5, [b'B', b'S', b'S', b'D', ..]) => Some((AUDIO, "PCM")),
            // Television
            (0x6A, _) => Some((AUDIO, "AC-3")),
            (0x7A, _) => Some((AUDIO, "E-AC-3")),
            (0x7B, _) | (0x7F, [0x0E | 0x0F | 0x21, ..]) => Some((AUDIO, "DTS")),
            (0x7C, _) => Some((AUDIO, "AAC LATM")),
            (0x7F, [0x15, ..]) => Some((AUDIO, "AC-4")),
            (0x7F, [0x80, ..]) => Some((AUDIO, "Opus")),
            _ => None,
        }),
    };
    Some(name)
}

/// The same by the start of a PES packet. None: subtitles, messages and the like.
fn listen(pes: &[u8], picture: bool) -> Option<(usize, &'static str)> {
    let from = 9 + *pes.get(8)? as usize;
    match (pes[3], pes.get(from..).unwrap_or_default()) {
        (_, [0x0B, 0x77, ..]) => Some((AUDIO, "AC-3")),
        (_, [0x7F, 0xFE, 0x80, 0x01, ..] | [0x64, 0x58, 0x20, 0x25, ..]) => Some((AUDIO, "DTS")),
        (0xBD, [0x7F, b, ..]) if *b >= 0xE0 => Some((AUDIO, "Opus")),
        (0xE0..=0xEF, _) | (0xBD, [0, 0, 1, ..]) => Some((VIDEO, "")),
        (0xC0..=0xDF, _) => Some((AUDIO, "")),
        // For newer formats of either kind
        (0xFD, _) => Some((if picture { AUDIO } else { VIDEO }, "")),
        _ => None,
    }
}

/// SPS and PPS, and what the SPS says about the picture.
pub struct Picture {
    pub sps: Vec<Vec<u8>>,
    pub pps: Vec<Vec<u8>>,
    pub size: (u32, u32),
    /// Width and height of a pixel.
    pub pixel: (u32, u32),
    /// Kind of colour, and bits for brightness and colour. Only some profiles have them.
    pub depth: Option<[u8; 3]>,
    /// Pictures never come as two halves, one for the even and one for the odd lines.
    whole: bool,
}

/// Whether playing can start at this picture, whether there is more than one (or two halves), what it
/// says about the video, and the picture with lengths instead of start codes, as MP4 wants it.
fn look(data: &[u8]) -> (bool, bool, Option<Picture>, Vec<u8>) {
    let mut out = Vec::with_capacity(data.len() + 64);
    let (mut sps, mut pps, mut shape) = (vec![], vec![], None);
    let (mut key, mut slice, mut several) = (false, false, false);
    let mut next = code(data, 0);
    while let Some(start) = next {
        next = code(data, start);
        let mut nal = &data[start..next.map_or(data.len(), |n| n - 3)];
        while let [rest @ .., 0] = nal {
            nal = rest;
        }
        let Some(kind) = nal.first().map(|b| b & 31) else { continue };
        match kind {
            // The first slice tells whether the picture stands for itself. Without SPS, nothing starts at it.
            1..=5 if !slice => {
                let whole = || {
                    let head = plain(&nal[1..nal.len().min(16)]);
                    let mut b = Bits::new(&head);
                    b.number()?;
                    Some(b.number()? % 5 == 2)
                };
                (slice, key) = (true, kind == 5 || !sps.is_empty() && whole() == Some(true));
            }
            // This one begins at the top again.
            1 | 5 => several |= nal.get(1).is_some_and(|b| b & 0x80 != 0),
            7 => {
                // As many as the header of an MP4 file can count.
                if let Some(about) = shape_of(&nal[1..]).filter(|_| nal.len() < 1 << 16 && sps.len() < 31) {
                    shape.get_or_insert(about);
                    sps.push(nal.to_vec());
                }
            }
            8 if nal.len() < 1 << 16 && pps.len() < 255 => pps.push(nal.to_vec()),
            _ => {}
        }
        out.extend_from_slice(&(nal.len() as u32).to_be_bytes());
        out.extend_from_slice(nal);
    }
    let picture = shape.filter(|_| !pps.is_empty());
    let picture = picture.map(|(size, pixel, depth, whole)| Picture { sps, pps, size, pixel, depth, whole });
    (key, several, picture, out)
}

/// The place after the next start code.
fn code(data: &[u8], mut at: usize) -> Option<usize> {
    while let Some(&[a, b, c]) = data.get(at..)?.first_chunk::<3>() {
        match (a, b, c) {
            (0, 0, 1) => return Some(at + 3),
            // The third byte alone rules out most places.
            (_, _, 2..) => at += 3,
            _ => at += 1,
        }
    }
    None
}

/// Without the 3 that after two zeros keeps start codes from appearing.
fn plain(nal: &[u8]) -> Vec<u8> {
    let mut zeros = 0;
    let keep = |b: &u8| {
        let extra = zeros >= 2 && *b == 3;
        zeros = if *b == 0 { zeros + 1 } else { 0 };
        !extra
    };
    nal.iter().copied().filter(keep).collect()
}

type Shape = ((u32, u32), (u32, u32), Option<[u8; 3]>, bool);

/// Size, shape of a pixel, depth, and whether pictures are whole, from an SPS without its first byte.
fn shape_of(sps: &[u8]) -> Option<Shape> {
    let raw = plain(&sps[..sps.len().min(1024)]);
    let b = &mut Bits::new(&raw);
    let profile = b.take(8)?;
    b.take(16)?;
    b.number()?;
    let (mut chroma, mut depth) = (1, None);
    if matches!(profile, 100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135) {
        chroma = b.number()?;
        if chroma == 3 {
            b.flag()?;
        }
        depth = Some([chroma as u8 & 3, b.number()? as u8 & 7, b.number()? as u8 & 7]);
        b.flag()?;
        if b.flag()? {
            for list in 0..if chroma == 3 { 12 } else { 8 } {
                if !b.flag()? {
                    continue;
                }
                let (mut last, mut next) = (8i64, 8i64);
                for _ in 0..if list < 6 { 16 } else { 64 } {
                    if next != 0 {
                        next = (last + b.signed()?).rem_euclid(256);
                    }
                    last = if next == 0 { last } else { next };
                }
            }
        }
    }
    b.number()?;
    match b.number()? {
        0 => drop(b.number()?),
        1 => {
            b.flag()?;
            b.number()?;
            b.number()?;
            for _ in 0..b.number()?.min(255) {
                b.number()?;
            }
        }
        _ => {}
    }
    b.number()?;
    b.flag()?;
    let (wide, high) = (b.number()?, b.number()?);
    let fields = if b.flag()? { 1 } else { 2 };
    if fields == 2 {
        b.flag()?;
    }
    b.flag()?;
    let mut size = [16 * (wide as u64 + 1), 16 * (high as u64 + 1) * fields];
    if b.flag()? {
        let unit = [if chroma == 1 || chroma == 2 { 2 } else { 1 }, if chroma == 1 { 2 } else { 1 } * fields];
        for i in 0..2 {
            let cut = b.number()? as u64 + b.number()? as u64;
            size[i] = size[i].checked_sub(cut * unit[i])?;
        }
    }
    // From here on nothing is needed to play, so it may be missing.
    let mut pixel = || {
        const SHAPES: &[(u32, u32)] = &[
            (1, 1), (12, 11), (10, 11), (16, 11), (40, 33), (24, 11), (20, 11), (32, 11), (80, 33), (18, 11), (15, 11), (64, 33),
            (160, 99), (4, 3), (3, 2), (2, 1),
        ];
        if !b.flag()? || !b.flag()? {
            return None;
        }
        match b.take(8)? {
            255 => Some((b.take(16)?, b.take(16)?)).filter(|p| p.0 > 0 && p.1 > 0),
            n => SHAPES.get((n as usize).checked_sub(1)?).copied(),
        }
    };
    let pixel = pixel().unwrap_or((1, 1));
    size.iter().all(|n| (1..=16384).contains(n)).then_some(((size[0] as u32, size[1] as u32), pixel, depth, fields == 1))
}
