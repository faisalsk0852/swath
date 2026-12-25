//! AAC: its short description, frames with ADTS headers, and silence.
use crate::{
    Result,
    choose::BROKEN,
    join::{AUDIO, Data, Unit},
    mark,
    mark::Mark,
    unsupported,
};
use std::collections::VecDeque;

const RATES: [u32; 13] = [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350];

/// What an AudioSpecificConfig says about the core of a stream. HE-AAC builds on a core of half the rate.
#[derive(Clone, PartialEq, Debug)]
pub struct Sound {
    pub rate: u32,
    /// As the format counts them: 7 stands for 8 channels, 0 for "written elsewhere".
    pub channels: u8,
    /// Samples in a frame.
    pub frame: u32,
    pub config: Vec<u8>,
}

impl Sound {
    /// None: not a kind of AAC that players know.
    pub fn read(config: &[u8]) -> Option<Sound> {
        let mut b = Bits::new(config);
        let rate = |b: &mut Bits| match b.take(4)? {
            15 => b.take(24),
            n => RATES.get(n as usize).copied(),
        };
        let mut kind = b.take(5)?;
        let core = rate(&mut b).filter(|r| (1000..=200_000).contains(r))?;
        let channels = b.take(4)? as u8;
        if kind == 5 || kind == 29 {
            rate(&mut b)?;
            kind = b.take(5)?;
        }
        if !(1..=4).contains(&kind) || channels > 7 {
            return None;
        }
        let frame = if b.take(1)? == 1 { 960 } else { 1024 };
        Some(Sound { rate: core, channels, frame, config: config.into() })
    }

    /// The length of a frame in 100 ns.
    pub fn length(&self) -> i64 {
        10_000_000 * self.frame as i64 / self.rate as i64
    }

    /// A frame in which nothing is heard.
    pub fn silence(&self) -> Option<Vec<u8>> {
        // One channel, a pair, the deep one: the elements of ISO 14496-3, table 1.19.
        let elements: &[u8] = match self.channels {
            1 => &[0],
            2 => &[1],
            3 => &[0, 1],
            4 => &[0, 1, 0],
            5 => &[0, 1, 1],
            6 => &[0, 1, 1, 3],
            7 => &[0, 1, 1, 1, 3],
            _ => return None,
        };
        let mut bits = String::new();
        let mut counts = [0; 4];
        for &e in elements {
            // Kind and number of the element
            bits += &format!("{e:03b}{:04b}", counts[e as usize]);
            counts[e as usize] += 1;
            // A long window with none of its bands in use, so there is nothing after it either.
            let window = "00000000000";
            let gain = "01100100";
            // No pulses, no noise shaping, no gain control
            let rest = "000";
            bits += &match e {
                1 => format!("1{window}00{gain}{rest}{gain}{rest}"),
                _ => format!("{gain}{window}{rest}"),
            };
        }
        bits += "111";
        let byte = |b: &[u8]| b.iter().enumerate().fold(0, |n, (i, b)| n | (b - b'0') << (7 - i));
        Some(bits.as_bytes().chunks(8).map(byte).collect())
    }
}

/// Reads single bits, the first one first.
pub struct Bits<'a> {
    data: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    pub fn new(data: &[u8]) -> Bits<'_> {
        Bits { data, at: 0 }
    }

    pub fn take(&mut self, count: usize) -> Option<u32> {
        let mut n = 0;
        for _ in 0..count {
            n = n << 1 | (self.data.get(self.at / 8)? >> (7 - self.at % 8) & 1) as u32;
            self.at += 1;
        }
        Some(n)
    }

    pub fn flag(&mut self) -> Option<bool> {
        self.take(1).map(|b| b == 1)
    }

    /// The numbers of H.264 (Exp-Golomb), which take more room the larger they are.
    pub fn number(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while !self.flag()? {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        Some(((1u64 << zeros | self.take(zeros)? as u64) - 1) as u32)
    }

    pub fn signed(&mut self) -> Option<i64> {
        let n = self.number()? as i64;
        Some(if n % 2 == 1 { n / 2 + 1 } else { -(n / 2) })
    }
}

/// Takes frames out of ADTS, from MPEG-TS or from pieces of nothing but sound.
#[derive(Default)]
pub struct Adts {
    buf: Vec<u8>,
    /// Times, each for the first frame that starts at or after a place in `buf`.
    times: VecDeque<(usize, i64)>,
    time: i64,
    /// False while no piece has said when it starts.
    pub timed: bool,
    pub sound: Option<Sound>,
    pub part: u32,
    /// The last frame ended right where `buf` starts.
    in_step: bool,
    /// Bytes since the last frame, and the longest frame so far.
    junk: usize,
    longest: usize,
}

impl Adts {
    pub fn new(part: u32) -> Adts {
        Adts { part, ..Adts::default() }
    }

    /// `pts` in 100 ns. `end`: nothing comes after `data`.
    pub fn push(&mut self, pts: Option<i64>, data: &[u8], end: bool, out: &mut VecDeque<Unit>) -> Result<()> {
        if let Some(pts) = pts {
            self.times.push_back((self.buf.len(), pts));
            self.timed = true;
        }
        self.buf.extend_from_slice(data);
        let mut at = 0;
        while let Some(b) = self.buf.get(at..).filter(|b| b.len() >= 10) {
            if b.starts_with(b"ID3") {
                let size = b[6..10].iter().fold(0, |n, x| n << 7 | (x & 127) as usize);
                if size > 1 << 20 {
                    return unsupported(BROKEN);
                }
                let Some(tag) = b.get(10..10 + size) else { break };
                // How HLS says when a piece of plain sound starts.
                const OWNER: &[u8] = b"com.apple.streaming.transportStreamTimestamp\0";
                if let Some(i) = tag.windows(OWNER.len()).position(|w| w == OWNER)
                    && let Some(t) = tag.get(i + OWNER.len()..).and_then(|t| t.first_chunk::<8>())
                {
                    self.times.push_front((at, crate::ts::ticks(i64::from_be_bytes(*t) & 0x1_FFFF_FFFF)));
                    self.timed = true;
                }
                at += 10 + size;
                (self.in_step, self.junk) = (true, 0);
                continue;
            }
            if b[0] == 0 && b.len() < mark::SIZE && !end {
                break;
            }
            if let Some(m) = Mark::read(b) {
                if let Mark::Part(n) = m {
                    self.part = n;
                }
                at += mark::SIZE;
                (self.in_step, self.junk) = (false, 0);
                continue;
            }
            // Two bytes are not much of a sign. After junk, the next frame has to be in place as well.
            let found = match header(b) {
                Some((sound, start, len)) if !self.in_step => match b.get(len..) {
                    Some(n) if n.starts_with(b"ID3") || n.starts_with(&[0, 0, 0]) => Some((sound, start, len)),
                    Some(n) if n.len() >= 7 => header(n).filter(|n| n.0 == sound).map(|_| (sound, start, len)),
                    _ if end => Some((sound, start, len)),
                    _ => break,
                },
                h => h,
            };
            let Some((sound, start, len)) = found else {
                (at, self.junk, self.in_step) = (at + 1, self.junk + 1, false);
                // What is left of a frame that was cut is shorter than a frame.
                if self.junk > if self.longest == 0 { 8191 } else { self.longest.max(512) } {
                    return unsupported(BROKEN);
                }
                continue;
            };
            if self.sound.as_ref().is_some_and(|s| *s != sound) {
                return unsupported("The sound of this video changes its format halfway. Swath can't join that yet.");
            }
            if b[6] & 3 != 0 || sound.channels == 0 {
                return unsupported("The sound of this video is stored in a rare way that Swath can't join yet.");
            }
            // A piece that was cut short ends in the middle of a frame, and the next one or a mark follows.
            if b.len() < len + mark::SIZE && !end {
                break;
            }
            let Some(frame) = b.get(start..len) else { break };
            let next = &b[len..];
            let fine = next.is_empty() || matches!(next, [0xFF, n, ..] if n & 0xF6 == 0xF0) || next.starts_with(b"ID3");
            if !fine && let Some(i) = mark::find(&b[..b.len().min(len + mark::SIZE)]).filter(|i| *i < len) {
                (at, self.in_step, self.junk) = (at + i, false, 0);
                continue;
            }
            while let Some((_, t)) = self.times.pop_front_if(|m| m.0 <= at) {
                self.time = t;
            }
            let (time, duration) = (self.time, sound.length());
            let data = Data::Here(frame.to_vec());
            out.push_back(Unit { stream: AUDIO, part: self.part, pts: time, dts: time, duration, key: true, data });
            self.sound = Some(sound);
            self.time += duration;
            self.longest = self.longest.max(len);
            at += len;
            (self.in_step, self.junk) = (true, 0);
        }
        let at = at.min(self.buf.len());
        self.buf.drain(..at);
        for m in &mut self.times {
            m.0 = m.0.saturating_sub(at);
        }
        while self.times.get(1).is_some_and(|m| m.0 == 0) {
            self.times.pop_front();
        }
        Ok(())
    }

    /// The clock starts anew, and what is left of a frame has no end.
    pub fn restart(&mut self, part: u32) {
        self.buf.clear();
        self.times.clear();
        (self.part, self.in_step, self.junk) = (part, false, 0);
    }
}

/// The format, the length of the header and the length of the frame. `b` has at least 7 bytes.
fn header(b: &[u8]) -> Option<(Sound, usize, usize)> {
    if b[0] != 0xFF || b[1] & 0xF6 != 0xF0 {
        return None;
    }
    let (kind, rate, channels) = ((b[2] >> 6) + 1, b[2] >> 2 & 15, (b[2] & 1) << 2 | b[3] >> 6);
    let header = if b[1] & 1 == 1 { 7 } else { 9 };
    let len = (b[3] as usize & 3) << 11 | (b[4] as usize) << 3 | b[5] as usize >> 5;
    let sound = Sound {
        rate: *RATES.get(rate as usize)?,
        channels,
        frame: 1024,
        config: ((kind as u16) << 11 | (rate as u16) << 7 | (channels as u16) << 3).to_be_bytes().into(),
    };
    (len > header).then_some((sound, header, len))
}

/// The AudioSpecificConfig inside an `esds` box (without its size and name). None: not AAC.
pub fn from_esds(esds: &[u8]) -> Option<&[u8]> {
    /// Splits off the next descriptor: its number, what is in it, and what follows.
    fn next(data: &[u8]) -> Option<(u8, &[u8])> {
        let (tag, mut rest) = data.split_first()?;
        let mut len = 0;
        for _ in 0..4 {
            let (b, r) = rest.split_first()?;
            (len, rest) = (len << 7 | (b & 127) as usize, r);
            if b & 128 == 0 {
                break;
            }
        }
        Some((*tag, rest.get(..len.min(rest.len()))?))
    }
    let (3, es) = next(esds.get(4..)?)? else { return None };
    let flags = *es.get(2)?;
    let mut at = 3 + if flags & 0x80 != 0 { 2 } else { 0 };
    if flags & 0x40 != 0 {
        at += 1 + *es.get(at)? as usize;
    }
    at += if flags & 0x20 != 0 { 2 } else { 0 };
    let (4, decoder) = next(es.get(at..)?)? else { return None };
    if !matches!(decoder.first()?, 0x40 | 0x66..=0x68) {
        return None;
    }
    match next(decoder.get(13..)?)? {
        (5, config) => Some(config),
        _ => None,
    }
}
