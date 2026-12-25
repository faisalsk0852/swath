//! Reads MP4, whole or in fragments, and writes it whole. Samples are copied byte for byte.
//!
//! Windows can do both, but its reader crashes on some broken files and leaves out pieces that it does not
//! understand, and its writer waits for minutes when the times in a file are sparse.
use crate::{
    Error, Result,
    aac::{Sound, from_esds},
    choose::{BROKEN, SEVERAL_PARTS},
    join::{AUDIO, Data, Unit, VIDEO},
    mark,
    mark::Mark,
    ts::Picture,
    unsupported,
};
use std::{
    collections::VecDeque,
    fs::File,
    io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write},
};

/// More than the tables of a day of video.
const MAX_BOX: u64 = 128 << 20;
/// Samples in one piece: six hours of sound. And in a whole file: a day.
const MAX_RUN: u32 = 1 << 20;
const MAX_SAMPLES: u32 = 4 << 20;
const MAX_SAMPLE: u32 = 32 << 20;

/// What a track is.
#[derive(Clone)]
pub struct Format {
    /// Ticks a second.
    pub scale: u32,
    /// What is in the `stsd` box.
    pub stsd: Vec<u8>,
    /// Matrix, width and height, the end of `tkhd`.
    pub shape: Vec<u8>,
    pub sound: Option<Sound>,
}

fn broken() -> Error {
    Error::Unsupported(BROKEN.into())
}

/// Big-endian numbers, one after the other.
struct Numbers<'a>(&'a [u8]);

impl Numbers<'_> {
    fn next(&mut self) -> Result<u32> {
        let (n, rest) = self.0.split_first_chunk().ok_or_else(broken)?;
        self.0 = rest;
        Ok(u32::from_be_bytes(*n))
    }

    fn long(&mut self) -> Result<u64> {
        Ok((self.next()? as u64) << 32 | self.next()? as u64)
    }

    /// Four or eight bytes, by the version of the box.
    fn time(&mut self, version: u8) -> Result<u64> {
        if version == 0 { Ok(self.next()? as u64) } else { self.long() }
    }

    fn when(&mut self, there: bool, or: u32) -> Result<u32> {
        if there { self.next() } else { Ok(or) }
    }
}

/// The boxes in `0`: name and content.
struct Boxes<'a>(&'a [u8]);

impl<'a> Iterator for Boxes<'a> {
    type Item = Result<(&'a [u8; 4], &'a [u8])>;

    fn next(&mut self) -> Option<Self::Item> {
        let data = std::mem::take(&mut self.0);
        let mut n = Numbers(data.get(..16).unwrap_or(data));
        let (size, name) = (n.next().ok()?, data.get(4..)?.first_chunk()?);
        n.next().ok()?;
        let (from, size) = match size {
            1 => (16, n.long().unwrap_or(0)),
            n => (8, n as u64),
        };
        if size < from as u64 || size > data.len() as u64 {
            return Some(Err(broken()));
        }
        self.0 = &data[size as usize..];
        Some(Ok((name, &data[from..size as usize])))
    }
}

/// What is in the box at the end of `path`.
fn find<'a>(mut data: &'a [u8], path: &[&[u8; 4]]) -> Result<Option<&'a [u8]>> {
    for name in path {
        let mut found = None;
        for b in Boxes(data) {
            let (n, inside) = b?;
            if n == *name {
                found = Some(inside);
                break;
            }
        }
        let Some(f) = found else { return Ok(None) };
        data = f;
    }
    Ok(Some(data))
}

fn need<'a>(data: &'a [u8], path: &[&[u8; 4]]) -> Result<&'a [u8]> {
    find(data, path)?.ok_or_else(broken)
}

/// The three boxes of the time before the standard: keys, key system, and encrypted samples.
fn old_protection(id: &[u8]) -> bool {
    [[0x8974DBCE_u32, 0x7BE74C51], [0xD08A4F18, 0x10F34A82], [0xA2394F52, 0x5A9B4F14]]
        .iter()
        .any(|x| id.starts_with(&[x[0].to_be_bytes(), x[1].to_be_bytes()].concat()))
}

/// Looks for signs of protection at every level of a header.
fn check(data: &[u8], depth: u32) -> Result<()> {
    if depth > 16 {
        return Err(broken());
    }
    for b in Boxes(data) {
        let (name, inside) = b?;
        let protected = match name {
            b"pssh" | b"senc" | b"sinf" | b"tenc" | b"saiz" | b"saio" => true,
            b"sgpd" | b"sbgp" => inside.get(4..8) == Some(b"seig"),
            b"uuid" => old_protection(inside),
            b"stsd" => locked(inside)?,
            // Notes and facts have all kinds of forms; `meta` may begin with a version. Two readings for each
            // box double the work with every level, so a level of these counts as four.
            b"udta" | b"meta" => {
                let some = [Some(inside), inside.get(4..)].into_iter().flatten();
                some.map(|d| check(d, depth + 4)).any(|r| matches!(r, Err(Error::Protected)))
            }
            b"moov" | b"trak" | b"mdia" | b"minf" | b"stbl" | b"mvex" | b"moof" | b"traf" => {
                check(inside, depth + 1)?;
                false
            }
            _ => false,
        };
        if protected {
            return Err(Error::Protected);
        }
    }
    Ok(())
}

/// Whether a `stsd` has an entry for something encrypted, by its name or by a box in it.
fn locked(stsd: &[u8]) -> Result<bool> {
    for b in Boxes(stsd.get(8..).unwrap_or_default()) {
        let (name, _) = b?;
        if name.starts_with(b"enc") || matches!(name, b"drms" | b"drmi") {
            return Ok(true);
        }
    }
    // Entries begin with fields that depend on their kind, the name of the encoder among them. So letters
    // alone don't count, there has to be a box around them that fits, with another one in it.
    let fits = |at: usize| {
        let size = |at: usize| Some(u32::from_be_bytes(*stsd.get(at..)?.first_chunk()?) as usize);
        let whole = at.checked_sub(4).and_then(size).filter(|s| (16..=stsd.len() - at + 4).contains(s));
        whole.zip(size(at + 4)).is_some_and(|(whole, inner)| (8..=whole - 8).contains(&inner))
    };
    Ok(stsd.windows(4).enumerate().any(|(at, w)| w == b"sinf" && fits(at)))
}

struct Track {
    id: u32,
    format: Format,
    /// Added to all times, from the edit list.
    shift: i64,
    /// Length, size and flags of samples that do not say it themselves.
    defaults: [u32; 3],
    /// Which entry of `stsd` they use, counted from 1.
    entry: u32,
    /// Where the next sample starts.
    next: i64,
}

pub struct Reader {
    file: BufReader<File>,
    /// Where `file` is, where it ends, and where the next box starts.
    pos: u64,
    end: u64,
    at: u64,
    /// Places in the file count from here.
    origin: u64,
    tracks: [Option<Track>; 2],
    header: bool,
    /// The header has the samples of the whole file. If not, whether a piece still waits for its `mdat`.
    whole: bool,
    waiting: bool,
    /// Names of formats in it that MP4 can't take, or that players don't know.
    pub other: [Option<&'static str>; 2],
    part: u32,
    queue: VecDeque<Place>,
    /// Bytes of all samples so far.
    claimed: u64,
    /// From where to where the samples of the last piece lie, until its `mdat` has been seen.
    open: Option<(u64, u64)>,
}

/// A sample in the file. Small, because a piece may have a million of them.
struct Place {
    at: u64,
    /// In ticks of the track.
    dts: i64,
    size: u32,
    length: u32,
    late: i32,
    stream: u8,
    key: bool,
}

impl Reader {
    /// `origin`: where the first piece starts in `file`.
    pub fn open(file: File, origin: u64, part: u32) -> Result<Reader> {
        let end = file.metadata()?.len();
        let mut r = Reader {
            file: BufReader::with_capacity(1 << 18, file),
            pos: 0,
            end,
            at: origin,
            origin,
            tracks: [None, None],
            header: false,
            whole: false,
            waiting: false,
            other: [None; 2],
            part,
            queue: VecDeque::new(),
            claimed: 0,
            open: None,
        };
        r.pos = r.file.seek(SeekFrom::Start(0))?;
        while !r.header {
            if !r.step()? {
                return unsupported("The start of this video is missing, so its pieces can't be joined.");
            }
        }
        Ok(r)
    }

    pub fn format(&self, stream: usize) -> Option<&Format> {
        self.tracks[stream].as_ref().map(|t| &t.format)
    }

    /// Samples in the order of the file, for both streams.
    pub fn next(&mut self) -> Result<Option<Unit>> {
        while self.queue.is_empty() || self.open.is_some() {
            if !self.step()? {
                return if self.open.is_some() { Err(broken()) } else { Ok(None) };
            }
        }
        Ok(self.queue.pop_front().map(|p| {
            let stream = p.stream as usize;
            let scale = self.format(stream).map_or(1, |f| f.scale) as i128;
            let time = |ticks: i64| (ticks as i128 * 10_000_000 / scale).clamp(-(1 << 60), 1 << 60) as i64;
            Unit {
                stream,
                part: self.part,
                pts: time(p.dts.saturating_add(p.late as i64)),
                dts: time(p.dts),
                duration: time(p.length as i64),
                key: p.key,
                data: Data::There(p.at, p.size),
            }
        }))
    }

    pub fn read(&mut self, at: u64, size: u32, to: &mut Vec<u8>) -> Result<()> {
        to.resize(size as usize, 0);
        self.fetch(at, to)
    }

    fn fetch(&mut self, at: u64, to: &mut [u8]) -> Result<()> {
        self.file.seek_relative(at as i64 - self.pos as i64)?;
        self.pos = at;
        self.file.read_exact(to)?;
        self.pos += to.len() as u64;
        Ok(())
    }

    /// Reads the next box of the file. False: there is none.
    fn step(&mut self) -> Result<bool> {
        let left = self.end.saturating_sub(self.at);
        if left < 8 {
            return Ok(false);
        }
        let mut b = [0; mark::SIZE];
        let known = b.len().min(left as usize);
        self.fetch(self.at, &mut b[..known])?;
        if let Some(m) = Mark::read(&b) {
            if self.open.is_some() {
                return Err(broken());
            }
            if let Mark::Part(n) = m {
                self.part = n;
            }
            self.at += mark::SIZE as u64;
            return Ok(true);
        }
        let mut n = Numbers(&b);
        let (size, name) = (n.next()?, n.next()?.to_be_bytes());
        let (from, size) = match size {
            // Up to the end of its file, which may have been the end of a piece. Anything else would
            // swallow the pieces that follow.
            0 if &name == b"mdat" => (8, self.open.map_or(left, |o| o.1.saturating_sub(self.at))),
            0 => return Err(broken()),
            1 => (16, n.long()?),
            n => (8, n as u64),
        };
        if size < from || size > left {
            return Err(broken());
        }
        match &name {
            b"moov" | b"moof" => {
                if size > MAX_BOX || self.open.is_some() {
                    return Err(broken());
                }
                let mut inside = vec![0; (size - from) as usize];
                self.fetch(self.at + from, &mut inside)?;
                check(&inside, 0)?;
                if &name == b"moov" { self.movie(&inside)? } else { self.fragment(&inside)? }
            }
            b"pssh" => return Err(Error::Protected),
            b"uuid" if old_protection(&b[from as usize..]) => return Err(Error::Protected),
            b"mdat" => {
                // Data that nobody has asked for belongs to a piece whose start is damaged.
                let asked = self.whole || !self.header || std::mem::take(&mut self.waiting);
                let (start, end) = (self.at + from, self.at + size);
                let outside = self.open.take().is_some_and(|(first, last)| first < start || last > end);
                if outside || !asked && size > from {
                    return Err(broken());
                }
            }
            b"ftyp" | b"styp" | b"sidx" | b"ssix" | b"emsg" | b"prft" | b"free" | b"skip" | b"wide" | b"uuid" | b"mfra"
            | b"meta" | b"udta" | b"pdin" => {}
            // Others exist. In a web page the letters make sizes that are larger than this.
            _ if name.iter().all(|c| (0x20..0x7F).contains(c)) && size < 1 << 27 => {}
            _ => return Err(broken()),
        }
        self.at += size;
        Ok(true)
    }

    fn movie(&mut self, moov: &[u8]) -> Result<()> {
        let mvhd = need(moov, &[b"mvhd"])?;
        // Version, then two dates, then the ticks a second
        let version = *mvhd.first().ok_or_else(broken)?;
        let field = |b: &[u8], skip: usize| Numbers(b.get(skip..).unwrap_or_default()).next();
        let after_dates = |v: u8| if v == 0 { 12 } else { 20 };
        let movie_scale = field(mvhd, after_dates(version))?.max(1);
        let mut tracks = [None, None];
        for b in Boxes(moov) {
            let (b"trak", trak) = b? else { continue };
            let handler = need(trak, &[b"mdia", b"hdlr"])?;
            let stream = match handler.get(8..12) {
                Some(b"vide") => VIDEO,
                Some(b"soun") => AUDIO,
                _ => continue,
            };
            let table = need(trak, &[b"mdia", b"minf", b"stbl"])?;
            let stsd = need(table, &[b"stsd"])?;
            let entry = stsd.get(12..16).unwrap_or_default();
            let esds = || stsd.windows(4).position(|w| w == b"esds").and_then(|i| from_esds(&stsd[i + 4..]));
            let sound = if entry == b"mp4a" { esds().and_then(Sound::read) } else { None };
            let known = matches!(entry, b"avc1" | b"avc3" | b"hvc1" | b"hev1" | b"vp09" | b"av01");
            let fits = if stream == AUDIO { sound.is_some() } else { known };
            if !fits || tracks[stream].is_some() {
                if !fits {
                    self.other[stream].get_or_insert(named(entry));
                }
                continue;
            }
            let (tkhd, mdhd) = (need(trak, &[b"tkhd"])?, need(trak, &[b"mdia", b"mdhd"])?);
            let id = field(tkhd, after_dates(tkhd.first().copied().unwrap_or(0)))?;
            let scale = field(mdhd, after_dates(mdhd.first().copied().unwrap_or(0)))?.max(1);
            let shape = tkhd.len().checked_sub(44).map(|n| tkhd[n..].to_vec()).ok_or_else(broken)?;
            let mut t = Track {
                id,
                format: Format { scale, stsd: stsd.into(), shape, sound },
                shift: 0,
                defaults: [0; 3],
                entry: 1,
                next: 0,
            };
            if let Some(list) = find(trak, &[b"edts", b"elst"])? {
                t.shift = edit(list, scale, movie_scale)?;
            }
            for b in find(moov, &[b"mvex"])?.map(Boxes).into_iter().flatten() {
                if let (b"trex", trex) = b?
                    && field(trex, 4)? == id
                {
                    let mut n = Numbers(&trex[8..]);
                    (t.entry, t.defaults) = (n.next()?, [n.next()?, n.next()?, n.next()?]);
                }
            }
            let whole = find(table, &[b"stsz"])?.is_some_and(|s| field(s, 8).is_ok_and(|n| n > 0));
            if whole && self.header {
                return unsupported(SEVERAL_PARTS);
            }
            if whole {
                self.table(table, stream, &mut t)?;
                self.whole = true;
            }
            tracks[stream] = Some(t);
        }
        // Every piece may bring the header along, but it has to be the same one.
        for (old, new) in self.tracks.iter_mut().zip(tracks) {
            match (old, new) {
                (old @ None, new) if !self.header => *old = new,
                (Some(o), Some(n)) if o.format.stsd == n.format.stsd && o.format.scale == n.format.scale => {
                    *o = Track { next: o.next, ..n };
                }
                (None, None) => {}
                _ => return unsupported(SEVERAL_PARTS),
            }
        }
        self.header = true;
        self.queue.make_contiguous().sort_by_key(|p| p.at);
        Ok(())
    }

    /// The samples of a file that is not cut into fragments.
    fn table(&mut self, stbl: &[u8], stream: usize, t: &mut Track) -> Result<()> {
        // Version, count, rows
        let rows = |name: &[u8; 4], width: usize| -> Result<Option<&[u8]>> {
            let Some(b) = find(stbl, &[name])? else { return Ok(None) };
            let count = Numbers(b.get(4..).unwrap_or_default()).next()? as usize;
            count.checked_mul(width).and_then(|n| b.get(8..)?.get(..n)).map(Some).ok_or_else(broken)
        };
        /// Rows of "how many, and what".
        struct Runs<'a>(Numbers<'a>, u32, u32);
        impl Runs<'_> {
            fn next(&mut self) -> Result<u32> {
                while self.1 == 0 {
                    (self.1, self.2) = (self.0.next()?, self.0.next()?);
                }
                self.1 -= 1;
                Ok(self.2)
            }
        }
        let mut sizes = Numbers(need(stbl, &[b"stsz"])?.get(4..).unwrap_or_default());
        let (same, mut count) = (sizes.next()?, sizes.next()?);
        let bytes = if same > 0 { count as u64 * same as u64 } else { 0 };
        if count > MAX_SAMPLES || bytes > self.end || same == 0 && sizes.0.len() / 4 < count as usize {
            return Err(broken());
        }
        self.queue.reserve_exact(count as usize);
        let mut lengths = Runs(Numbers(rows(b"stts", 8)?.ok_or_else(broken)?), 0, 0);
        let mut offsets = rows(b"ctts", 8)?.map(|r| Runs(Numbers(r), 0, 0));
        let mut keys = rows(b"stss", 4)?.map(Numbers);
        let mut next_key = keys.as_mut().map(|k| k.next().unwrap_or(0));
        let chunks = match rows(b"co64", 8)? {
            Some(b) => (b, 1),
            None => (rows(b"stco", 4)?.ok_or_else(broken)?, 0),
        };
        let (mut chunks, long) = (Numbers(chunks.0), chunks.1);
        let mut groups = Numbers(rows(b"stsc", 12)?.ok_or_else(broken)?);
        let (mut group, mut number, mut sample) = ([0, 0, 1], 0, 0);
        let mut next_group = [groups.next()?, groups.next()?, groups.next()?];
        while count > 0 {
            number += 1;
            if number == next_group[0] {
                group = next_group;
                next_group = if groups.0.is_empty() { [0; 3] } else { [groups.next()?, groups.next()?, groups.next()?] };
            }
            if group[2] != 1 {
                return unsupported(SEVERAL_PARTS);
            }
            let mut at = self.origin.saturating_add(chunks.time(long)?);
            for _ in 0..group[1].min(count) {
                (count, sample) = (count - 1, sample + 1);
                let size = if same > 0 { same } else { sizes.next()? };
                let key = next_key.is_none_or(|k| k == sample);
                if key && let Some(k) = &mut keys {
                    next_key = Some(k.next().unwrap_or(0));
                }
                let length = lengths.next()?;
                let late = offsets.as_mut().map_or(Ok(0), |o| o.next())? as i32;
                self.sample(stream, t, (at, size), length, late, key, 0)?;
                at = at.saturating_add(size as u64);
            }
        }
        Ok(())
    }

    fn fragment(&mut self, moof: &[u8]) -> Result<()> {
        if !self.header {
            return unsupported("The start of this video is missing, so its pieces can't be joined.");
        }
        let start = self.at;
        let mut tracks = std::mem::take(&mut self.tracks);
        // Where samples lie that do not say it: behind the ones before.
        let mut behind = start;
        let mut room = MAX_RUN;
        for b in Boxes(moof) {
            let (b"traf", traf) = b? else { continue };
            self.waiting = true;
            let mut n = Numbers(need(traf, &[b"tfhd"])?);
            let (flags, id) = (n.next()?, n.next()?);
            let has = |flag: u32| flags & flag != 0;
            let base = if has(1) { self.origin.saturating_add(n.long()?) } else if has(0x20000) { start } else { behind };
            let Some((stream, t)) = tracks.iter_mut().enumerate().find_map(|(i, t)| Some((i, t.as_mut().filter(|t| t.id == id)?)))
            else {
                continue;
            };
            let entry = n.when(has(2), t.entry)?;
            let [length, size, kind] = t.defaults;
            let (length, size, kind) = (n.when(has(8), length)?, n.when(has(0x10), size)?, n.when(has(0x20), kind)?);
            if entry > 1 {
                return unsupported(SEVERAL_PARTS);
            }
            if let Some(tfdt) = find(traf, &[b"tfdt"])? {
                let version = tfdt.first().copied().unwrap_or(0);
                t.next = Numbers(tfdt.get(4..).unwrap_or_default()).time(version)?.min(1 << 62) as i64;
            }
            behind = base;
            for b in Boxes(traf) {
                let (b"trun", trun) = b? else { continue };
                let mut n = Numbers(trun);
                let (flags, count) = (n.next()?, n.next()?);
                let has = |flag: u32| flags & flag != 0;
                if has(1) {
                    behind = base.saturating_add_signed(n.next()? as i32 as i64);
                }
                let first = n.when(has(4), kind)?;
                if !has(0x200) && size == 0 {
                    t.next = t.next.saturating_add(count as i64 * length as i64);
                    continue;
                }
                room = room.checked_sub(count).ok_or_else(broken)?;
                for i in 0..count {
                    let (length, size) = (n.when(has(0x100), length)?, n.when(has(0x200), size)?);
                    let kind = n.when(has(0x400), if i == 0 { first } else { kind })?;
                    let late = n.when(has(0x800), 0)? as i32;
                    self.sample(stream, t, (behind, size), length, late, kind & 0x10000 == 0, start)?;
                    behind = behind.saturating_add(size as u64);
                }
            }
        }
        self.tracks = tracks;
        let first = self.queue.iter().map(|p| p.at).min();
        self.open = first.zip(self.queue.iter().map(|p| p.at + p.size as u64).max());
        Ok(())
    }

    #[expect(clippy::too_many_arguments)]
    fn sample(
        &mut self,
        stream: usize,
        t: &mut Track,
        (at, size): (u64, u32),
        length: u32,
        late: i32,
        key: bool,
        from: u64,
    ) -> Result<()> {
        let dts = t.next;
        t.next = dts.saturating_add(length as i64);
        if size == 0 {
            return Ok(());
        }
        self.claimed += size as u64;
        // Nobody needs the same bytes twice, so more than the file has is a trick.
        if at < from || at.saturating_add(size as u64) > self.end || size > MAX_SAMPLE || self.claimed > self.end {
            return Err(broken());
        }
        let dts = dts.saturating_add(t.shift);
        self.queue.push_back(Place { at, dts, size, length, late, stream: stream as u8, key });
        Ok(())
    }
}

/// The format behind the name of an entry in `stsd`.
fn named(entry: &[u8]) -> &'static str {
    match entry {
        b"av01" => "AV1",
        b"vp08" => "VP8",
        b"vp09" => "VP9",
        b"vvc1" | b"vvi1" => "H.266",
        b"dvh1" | b"dvhe" | b"dva1" | b"dvav" => "Dolby Vision",
        b"mp4v" => "MPEG-4 Visual",
        b"ac-3" => "AC-3",
        b"ec-3" => "E-AC-3",
        b"ac-4" => "AC-4",
        b"dtsc" | b"dtse" | b"dtsh" | b"dtsl" | b"dtsx" => "DTS",
        b"Opus" => "Opus",
        b"fLaC" => "FLAC",
        b".mp3" => "MP3",
        _ => "",
    }
}

/// How far an edit list moves a track: empty time in front, less what is cut from the start.
fn edit(elst: &[u8], scale: u32, movie_scale: u32) -> Result<i64> {
    let mut n = Numbers(elst);
    let version = (n.next()? >> 24) as u8;
    let mut empty = 0i64;
    for _ in 0..n.next()?.min(100) {
        let length = n.time(version)?;
        let start = if version == 0 { n.next()? as i32 as i64 } else { n.long()? as i64 };
        n.next()?;
        if start >= 0 {
            return Ok(empty.saturating_sub(start));
        }
        let ticks = length as i128 * scale as i128 / movie_scale as i128;
        empty = empty.saturating_add(ticks.min(1 << 60) as i64);
    }
    Ok(empty)
}

fn words(all: &[u32]) -> Vec<u8> {
    all.iter().flat_map(|w| w.to_be_bytes()).collect()
}

fn atom(name: &[u8; 4], parts: &[&[u8]]) -> Vec<u8> {
    let size = 8 + parts.iter().map(|p| p.len()).sum::<usize>();
    let mut b = Vec::with_capacity(size);
    b.extend((size as u32).to_be_bytes());
    b.extend(name);
    parts.iter().for_each(|p| b.extend_from_slice(p));
    b
}

/// Neither turned nor moved.
const MATRIX: [u32; 9] = [0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x4000_0000];

impl Format {
    pub fn h264(p: &Picture) -> Format {
        let list = |all: &[Vec<u8>]| -> Vec<u8> {
            all.iter().flat_map(|n| [&(n.len() as u16).to_be_bytes(), &n[..]].concat()).collect()
        };
        let mut about = vec![1, p.sps[0][1], p.sps[0][2], p.sps[0][3], 0xFF, 0xE0 | p.sps.len() as u8];
        about.extend(list(&p.sps));
        about.push(p.pps.len() as u8);
        about.extend(list(&p.pps));
        if let Some([colour, luma, chroma]) = p.depth {
            about.extend([0xFC | colour, 0xF8 | luma, 0xF8 | chroma, 0]);
        }
        let ((w, h), (across, down)) = (p.size, p.pixel);
        let mut inside = atom(b"avcC", &[&about]);
        if across != down {
            inside.extend(atom(b"pasp", &[&words(&[across, down])]));
        }
        let head = words(&[0, 1, 0, 0, 0, 0, w << 16 | h, 0x48_0000, 0x48_0000, 0, 1 << 16]);
        let entry = atom(b"avc1", &[&head, &[0; 30], &[0, 0x18, 0xFF, 0xFF], &inside]);
        let shown = (w as u64 * across as u64 / down as u64).min(0xFFFF) as u32;
        let shape = words(&[&MATRIX[..], &[shown << 16, h << 16]].concat());
        Format { scale: 90_000, stsd: [words(&[0, 1]), entry].concat(), shape, sound: None }
    }

    pub fn aac(sound: Sound) -> Format {
        let config = &sound.config;
        let n = config.len() as u8;
        // The descriptors of ISO 14496-1: stream, decoder (AAC, sound, no sizes), config, and "as MP4 does it".
        let head = [&[0, 0, 0, 0, 3, 23 + n, 0, 0, 0, 4, 15 + n, 0x40, 0x15][..], &[0; 11], &[5, n]].concat();
        let esds = atom(b"esds", &[&head, config, &[6, 1, 2]]);
        let channels = if sound.channels == 7 { 8 } else { sound.channels as u32 };
        let rate = if sound.rate < 1 << 16 { sound.rate << 16 } else { 0 };
        let entry = atom(b"mp4a", &[&words(&[0, 1, 0, 0, channels << 16 | 16, 0, rate]), &esds]);
        let shape = words(&[&MATRIX[..], &[0, 0]].concat());
        Format { scale: sound.rate, stsd: [words(&[0, 1]), entry].concat(), shape, sound: Some(sound) }
    }
}

/// What has been written of one track.
#[derive(Default)]
struct Written {
    sizes: Vec<u32>,
    /// How many samples in a row have which length, and are shown how much later than they are decoded.
    lengths: Vec<(u32, u32)>,
    late: Vec<(u32, i32)>,
    /// Numbers of the samples at which playing can start. None: at all of them.
    keys: Option<Vec<u32>>,
    /// Where samples lie next to each other, and how many.
    chunks: Vec<(u64, u32)>,
    dts: i64,
    last_length: u32,
    end: i64,
}

fn again<T: PartialEq>(runs: &mut Vec<(u32, T)>, value: T) {
    match runs.last_mut() {
        Some(r) if r.1 == value => r.0 += 1,
        _ => runs.push((1, value)),
    }
}

pub struct Writer {
    file: BufWriter<File>,
    at: u64,
    tracks: [Written; 2],
    last: Option<usize>,
}

/// Up to the samples: `ftyp`, and `mdat` with room for a long size.
const HEAD: u64 = 28 + 16;

impl Writer {
    pub fn new(file: File) -> io::Result<Writer> {
        let mut file = BufWriter::with_capacity(1 << 20, file);
        file.write_all(&[0; HEAD as usize])?;
        Ok(Writer { file, at: HEAD, tracks: Default::default(), last: None })
    }

    pub fn count(&self, stream: usize) -> usize {
        self.tracks[stream].sizes.len()
    }

    /// Times in ticks of the track. The first sample always starts at 0, so when a picture comes later than
    /// the sound, it stands still until then. The other ways are wrong somewhere: Windows does not know
    /// empty edits, and Chrome adds a late start to the length of the video.
    pub fn add(&mut self, stream: usize, (dts, pts): (i64, i64), length: i64, key: bool, data: &[u8]) -> io::Result<()> {
        self.file.write_all(data)?;
        let t = &mut self.tracks[stream];
        let (dts, pts) = if t.sizes.is_empty() { (0, pts.saturating_sub(dts).max(0)) } else { (dts, pts) };
        if !t.sizes.is_empty() {
            let gap = dts.saturating_sub(t.dts).clamp(1, u32::MAX as i64);
            again(&mut t.lengths, gap as u32);
            t.dts += gap;
        }
        again(&mut t.late, pts.saturating_sub(t.dts).clamp(i32::MIN as i64, i32::MAX as i64) as i32);
        t.last_length = length.clamp(1, u32::MAX as i64) as u32;
        t.end = t.end.max(pts.max(t.dts).saturating_add(t.last_length as i64));
        t.sizes.push(data.len() as u32);
        let number = t.sizes.len() as u32;
        if !key {
            t.keys.get_or_insert_with(|| (1..number).collect());
        } else if let Some(k) = &mut t.keys {
            k.push(number);
        }
        match t.chunks.last_mut().filter(|_| self.last == Some(stream)) {
            Some(c) => c.1 += 1,
            None => t.chunks.push((self.at, 1)),
        }
        self.last = Some(stream);
        self.at += data.len() as u64;
        Ok(())
    }

    pub fn finish(mut self, formats: [Option<Format>; 2]) -> io::Result<()> {
        // Thousandths of a second
        let time = |ticks: i64, scale: u32| (ticks as i128 * 1000 / scale as i128).min(u32::MAX as i128) as u32;
        let (mut traks, mut longest) = (vec![], 0);
        for (stream, (t, f)) in self.tracks.iter_mut().zip(&formats).enumerate() {
            let Some(f) = f.as_ref().filter(|_| !t.sizes.is_empty()) else { continue };
            let end = time(t.end, f.scale);
            longest = longest.max(end);
            again(&mut t.lengths, t.last_length);
            traks.extend(t.trak(stream, f, end));
        }
        let mvhd = [words(&[0, 0, 0, 1000, longest, 0x10000, 0x0100_0000, 0, 0]), words(&MATRIX), words(&[0, 0, 0, 0, 0, 0, 3])];
        self.file.write_all(&atom(b"moov", &[&atom(b"mvhd", &[&mvhd.concat()]), &traks]))?;

        let brand = if self.tracks[VIDEO].sizes.is_empty() { b"M4A " } else { b"isom" };
        let ftyp = atom(b"ftyp", &[brand, &[0, 0, 2, 0], brand, b"isommp42"]);
        let size = self.at - HEAD + 16;
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(&[&ftyp, &words(&[1])[..], b"mdat", &size.to_be_bytes()].concat())?;
        self.file.flush()
    }
}

impl Written {
    fn trak(&self, stream: usize, f: &Format, end: u32) -> Vec<u8> {
        let count = |n: usize| (n as u32).to_be_bytes();
        let runs = |name, version: u32, rows: &mut dyn Iterator<Item = [u32; 2]>| {
            let rows: Vec<u8> = rows.flat_map(|r| words(&r)).collect();
            atom(name, &[&words(&[version << 24]), &count(rows.len() / 8), &rows])
        };
        let mut table = atom(b"stsd", &[&f.stsd]);
        table.extend(runs(b"stts", 0, &mut self.lengths.iter().map(|r| [r.0, r.1])));
        if self.late.iter().any(|r| r.1 != 0) {
            let signed = self.late.iter().any(|r| r.1 < 0) as u32;
            table.extend(runs(b"ctts", signed, &mut self.late.iter().map(|r| [r.0, r.1 as u32])));
        }
        if let Some(k) = &self.keys {
            table.extend(atom(b"stss", &[&[0; 4], &count(k.len()), &words(k)]));
        }
        let mut groups: Vec<u32> = vec![];
        for (n, c) in self.chunks.iter().enumerate() {
            if groups.len() < 3 || groups[groups.len() - 2] != c.1 {
                groups.extend([n as u32 + 1, c.1, 1]);
            }
        }
        table.extend(atom(b"stsc", &[&[0; 4], &count(groups.len() / 3), &words(&groups)]));
        table.extend(atom(b"stsz", &[&[0; 8], &count(self.sizes.len()), &words(&self.sizes)]));
        let long = self.chunks.last().is_some_and(|c| c.0 > u32::MAX as u64);
        let short = if long { 0 } else { 4 };
        let places: Vec<u8> = self.chunks.iter().flat_map(|c| c.0.to_be_bytes().into_iter().skip(short)).collect();
        table.extend(atom(if long { b"co64" } else { b"stco" }, &[&[0; 4], &count(self.chunks.len()), &places]));

        let (kind, head, volume) = match stream {
            VIDEO => (b"vide", atom(b"vmhd", &[&words(&[1, 0, 0])]), 0),
            _ => (b"soun", atom(b"smhd", &[&words(&[0, 0])]), 0x0100_0000),
        };
        let here = atom(b"dinf", &[&atom(b"dref", &[&words(&[0, 1]), &atom(b"url ", &[&words(&[1])])])]);
        let length = (self.dts + self.last_length as i64) as u64;
        // No language; this one with room for long times
        let mdhd = [words(&[1 << 24, 0, 0, 0, 0, f.scale]), length.to_be_bytes().into(), words(&[0x55C4_0000])].concat();
        let mdia = atom(
            b"mdia",
            &[
                &atom(b"mdhd", &[&mdhd]),
                &atom(b"hdlr", &[&[0; 8], kind, &[0; 13]]),
                &atom(b"minf", &[&head, &here, &atom(b"stbl", &[&table])]),
            ],
        );
        let tkhd = words(&[3, 0, 0, stream as u32 + 1, 0, end, 0, 0, 0, volume]);
        atom(b"trak", &[&atom(b"tkhd", &[&tkhd, &f.shape]), &mdia])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_notes_cost_no_time_and_hide_nothing() {
        // With these bytes in front, both readings of a level arrive at the next one.
        let both = [[0, 0, 0, 12], [0, 0, 0, 8], *b"abcd"].concat();
        let nest = |levels, core: Vec<u8>| (0..levels).fold(core, |d, _| atom(b"udta", &[&both, &d]));
        let begun = std::time::Instant::now();
        let filler: Vec<u8> = atom(b"abcd", &[]).repeat(32_000);
        assert!(check(&atom(b"moov", &[&nest(15, filler)]), 0).is_ok());
        assert!(begun.elapsed().as_secs_f32() < 1.0, "{:?}", begun.elapsed());
        let key = atom(b"moov", &[&atom(b"trak", &[&nest(2, atom(b"pssh", &[]))])]);
        assert!(matches!(check(&key, 0), Err(Error::Protected)));
    }
}
