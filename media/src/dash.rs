//! DASH lists (.mpd), ISO/IEC 23009-1.
use crate::{Error, Pieces, Quality, Result, Track, choose::*, mark::Mark, unsupported};
use roxmltree::{Document, Node, ParsingOptions};
use std::iter::successors;
use url::Url;

type Element<'a> = Node<'a, 'a>;

fn children<'a>(n: Element<'a>, name: &'static str) -> impl Iterator<Item = Element<'a>> {
    n.children().filter(move |c| c.tag_name().name() == name)
}

fn number(n: Element, name: &str) -> Option<u64> {
    n.attribute(name)?.trim().parse().ok()
}

/// "PT1H2M3.5S", also with days. None when it is missing, wrong or has years or months in it.
fn duration(text: Option<&str>) -> Option<f64> {
    let (mut total, mut time) = (0.0, false);
    let mut rest = text?.trim().strip_prefix('P')?;
    while !rest.is_empty() {
        if let Some(r) = rest.strip_prefix('T') {
            (rest, time) = (r, true);
            continue;
        }
        let at = rest.find(|c: char| !c.is_ascii_digit() && c != '.')?;
        let n: f64 = rest[..at].parse().ok()?;
        total += n * match (rest.as_bytes()[at], time) {
            (b'D', false) => 86400.0,
            (b'H', true) => 3600.0,
            (b'M', true) => 60.0,
            (b'S', true) => 1.0,
            _ if n == 0.0 => 0.0,
            _ => return None,
        };
        rest = &rest[at + 1..];
    }
    (total < 1e7).then_some(total)
}

/// A Representation with what it inherits from the elements around it.
#[derive(Clone, Copy)]
struct Stream<'a> {
    of: Element<'a>,
    /// The address of the list.
    list: &'a Url,
    seconds: f64,
}

impl<'a> Stream<'a> {
    /// Children with this name, the closest first.
    fn all(&self, name: &'static str) -> impl Iterator<Item = Element<'a>> {
        successors(Some(self.of), |n| n.parent_element()).flat_map(move |n| children(n, name))
    }

    fn text(&self, element: &'static str, name: &str) -> Option<&'a str> {
        self.all(element).find_map(|n| n.attribute(name))
    }

    /// What the addresses of the pieces are relative to: one BaseURL after the other, from the outside in.
    fn base(&self) -> Result<Url> {
        let around: Vec<_> = successors(Some(self.of), |n| n.parent_element()).collect();
        let mut base = self.list.clone();
        for n in around.into_iter().rev() {
            if let Some(t) = children(n, "BaseURL").next().and_then(|b| b.text()) {
                base = self::base(&address(&base, t.trim())?)?;
            }
        }
        Ok(base)
    }

    fn pieces(&self, left: &mut usize) -> Result<Pieces> {
        let base = &self.base()?;
        let kinds = ["SegmentTemplate", "SegmentList", "SegmentBase"];
        let kind = successors(Some(self.of), |n| n.parent_element())
            .find_map(|n| kinds.into_iter().find(|k| children(n, k).next().is_some()))
            .unwrap_or("SegmentBase");
        let mut all = Pieces { seconds: self.seconds, ..Pieces::default() };
        let scale = self.text(kind, "timescale").and_then(|t| t.parse::<u64>().ok()).filter(|t| *t > 0).unwrap_or(1);
        if let Some(t) = self.text(kind, "presentationTimeOffset").and_then(|t| t.parse::<u64>().ok()).filter(|t| *t > 0) {
            let zero = (t as i128 * 10_000_000 / scale as i128).min(1 << 60) as i64;
            all.marks.push((0, Mark::Zero(zero).text()));
        }
        if kind == "SegmentBase" {
            // One whole file, with its header and an index inside.
            add(&mut all.list, left, base.to_string(), None)?;
            return Ok(all);
        }

        let header = self.all(kind).find_map(|n| children(n, "Initialization").next());
        if let Some(url) = self.text(kind, "initialization") {
            add(&mut all.list, left, address(base, &self.fill(url, 0, 0)?)?, None)?;
        } else if let Some(h) = header {
            let url = address(base, h.attribute("sourceURL").unwrap_or(""))?;
            add(&mut all.list, left, url, range(h.attribute("range"))?)?;
        }
        let times = self.times(kind, scale)?;
        if let Some((times, length)) = &times
            && !times.is_empty()
        {
            all.seconds = *length;
        }

        if kind == "SegmentList" {
            let urls = self.all(kind).find(|n| children(*n, "SegmentURL").next().is_some()).ok_or(Error::NotMedia)?;
            for s in children(urls, "SegmentURL") {
                let url = address(base, s.attribute("media").unwrap_or(""))?;
                add(&mut all.list, left, url, range(s.attribute("mediaRange"))?)?;
            }
            return Ok(all);
        }

        let media = self.text(kind, "media").ok_or(Error::NotMedia)?;
        let first = self.text(kind, "startNumber").and_then(|n| n.parse::<u64>().ok()).unwrap_or(1);
        let mut one = |n: u64, time: u64| {
            let name = self.fill(media, first.saturating_add(n), time)?;
            add(&mut all.list, left, address(base, &name)?, None)
        };
        if let Some((times, _)) = times {
            for (n, time) in times.into_iter().enumerate() {
                one(n as u64, time)?;
            }
            return Ok(all);
        }
        let Some(length) = self.text(kind, "duration").and_then(|d| d.parse::<u64>().ok()).filter(|d| *d > 0) else {
            one(0, 0)?;
            return Ok(all);
        };
        let count = match self.text(kind, "endNumber").and_then(|n| n.parse::<u64>().ok()) {
            Some(last) => last.saturating_add(1).saturating_sub(first),
            None if self.seconds <= 0.0 => return unsupported("The list of this video doesn't say how long it is."),
            // A last piece of under a thousandth is only rounding, and is not on the server.
            None => ((self.seconds * scale as f64 / length as f64) - 0.001).ceil().max(1.0) as u64,
        };
        // `add` stops this when it is too much.
        for n in 0..count {
            one(n, n.saturating_mul(length))?;
        }
        Ok(all)
    }

    /// Start times from a SegmentTimeline, and how many seconds it covers.
    fn times(&self, kind: &'static str, scale: u64) -> Result<Option<(Vec<u64>, f64)>> {
        let Some(line) = self.all(kind).find_map(|n| children(n, "SegmentTimeline").next()) else { return Ok(None) };
        let offset = self.text(kind, "presentationTimeOffset").and_then(|t| t.parse::<u64>().ok()).unwrap_or(0);
        let end = offset.saturating_add((self.seconds * scale as f64) as u64);
        let (mut times, mut time, mut covered) = (vec![], 0u64, 0u64);
        let mut runs = children(line, "S").peekable();
        while let Some(s) = runs.next() {
            time = number(s, "t").unwrap_or(time);
            let length = number(s, "d").filter(|d| *d > 0).ok_or(Error::NotMedia)?;
            let more = match s.attribute("r").map_or(Ok(0), |r| r.trim().parse::<i64>()).map_err(|_| Error::NotMedia)? {
                // Up to the next run, or to the end.
                ..0 => {
                    let until = runs.peek().and_then(|n| number(*n, "t")).unwrap_or(end);
                    until.saturating_sub(time).div_ceil(length).max(1) - 1
                }
                r => r as u64,
            };
            for _ in 0..=more {
                if times.len() > MAX_PIECES {
                    return unsupported(TOO_LONG);
                }
                times.push(time);
                time = time.saturating_add(length);
                covered = covered.saturating_add(length);
            }
        }
        Ok(Some((times, covered as f64 / scale as f64)))
    }

    /// Puts the values into `$Number%05d$` and its like.
    fn fill(&self, template: &str, number: u64, time: u64) -> Result<String> {
        // An address may be put together from a name of any length, again and again.
        let long = || Err(Error::NotMedia);
        if template.len() > MAX_ADDRESS {
            return long();
        }
        let mut out = String::new();
        let mut parts = template.split('$');
        out.push_str(parts.next().unwrap_or(""));
        while let Some(name) = parts.next() {
            let (name, width) = name.split_once("%0").unwrap_or((name, "0d"));
            let width = width.strip_suffix('d').and_then(|w| w.parse::<usize>().ok());
            let width = width.filter(|w| *w <= 32).ok_or(Error::NotMedia)?;
            match name {
                "" => out.push('$'),
                "RepresentationID" => match self.of.attribute("id").unwrap_or("") {
                    id if id.len() > MAX_ADDRESS => return long(),
                    id => out.push_str(id),
                },
                "Number" => out.push_str(&format!("{number:0width$}")),
                "Time" => out.push_str(&format!("{time:0width$}")),
                "Bandwidth" => out.push_str(&format!("{:0width$}", self::number(self.of, "bandwidth").unwrap_or(0))),
                _ => return unsupported("The list of this video is written in a way that Swath can't read yet."),
            }
            out.push_str(parts.next().unwrap_or(""));
            if out.len() > MAX_ADDRESS {
                return long();
            }
        }
        Ok(out)
    }
}

/// "first-last", where last is part of it.
fn range(text: Option<&str>) -> Result<Option<(u64, u64)>> {
    let Some(text) = text else { return Ok(None) };
    let parse = || {
        let (a, b) = text.split_once('-')?;
        let (a, b) = (a.trim().parse::<u64>().ok()?, b.trim().parse::<u64>().ok()?.checked_add(1)?);
        (a < b).then_some((a, b))
    };
    parse().map(Some).ok_or(Error::NotMedia)
}

/// The parser compares every attribute of an element with all others, and every element carries the
/// namespaces of those around it. So there may not be many.
fn sane(text: &str) -> bool {
    if text.matches("xmlns").nth(2000).is_some() {
        return false;
    }
    let mut rest = text;
    while let Some(at) = rest.find('<') {
        rest = &rest[at..];
        let skip = [("<!--", "-->"), ("<![CDATA[", "]]>"), ("<?", "?>")].into_iter().find(|s| rest.starts_with(s.0));
        if let Some((_, end)) = skip {
            let Some(at) = rest.find(end) else { return true };
            rest = &rest[at + end.len()..];
            continue;
        }
        let (mut quote, mut signs) = (None, 0);
        let end = rest.bytes().position(|c| {
            match (quote, c) {
                (Some(q), c) if c == q => quote = None,
                (None, b'"' | b'\'') => quote = Some(c),
                (None, b'=') => signs += 1,
                _ => {}
            }
            quote.is_none() && c == b'>' || signs > 256
        });
        let Some(end) = end.filter(|_| signs <= 256) else { return false };
        rest = &rest[end + 1..];
    }
    true
}

pub fn qualities(url: &str, text: &str) -> Result<Vec<Quality>> {
    if !sane(text) {
        return Err(Error::NotMedia);
    }
    let options = ParsingOptions { nodes_limit: 2_000_000, ..Default::default() };
    let doc = Document::parse_with_options(text, options).map_err(|_| Error::NotMedia)?;
    let mpd = doc.root_element();
    if mpd.tag_name().name() != "MPD" {
        return Err(Error::NotMedia);
    }
    if mpd.descendants().any(|n| n.tag_name().name() == "ContentProtection") {
        return Err(Error::Protected);
    }
    if mpd.attribute("type").is_some_and(|t| t.trim() == "dynamic") {
        return Err(Error::Live);
    }
    let mut periods = children(mpd, "Period");
    let period = periods.next().ok_or(Error::NotMedia)?;
    if periods.next().is_some() {
        // shortcut: one period. Several need a file each, joined one after the other; add it when a site needs it.
        return unsupported(SEVERAL_PARTS);
    }
    let start = duration(period.attribute("start")).unwrap_or(0.0);
    let whole = duration(mpd.attribute("mediaPresentationDuration")).map(|d| (d - start).max(0.0));
    let seconds = duration(period.attribute("duration")).or(whole).unwrap_or(0.0);

    let list = &base(url)?;

    // The pictures with the best role so far
    let (mut videos, mut top) = (vec![], 0);
    // The sound: how well its role fits, bits per second, and whether it can be used.
    let mut sound: Option<((u8, u64), Stream)> = None;
    let mut other_sound = false;
    for set in children(period, "AdaptationSet") {
        let is = |n: Element, scheme: &str| n.attribute("schemeIdUri").is_some_and(|s| s.contains(scheme));
        // Who does not know an essential property has to leave the set alone: pictures for fast forward,
        // or tiles of a larger one. Those about colour only matter for the choice.
        if children(set, "EssentialProperty").any(|p| !is(p, "cicp")) {
            continue;
        }
        let hdr = set.children().filter(|n| n.tag_name().name().ends_with("Property")).any(|p| {
            is(p, "TransferCharacteristics") && matches!(p.attribute("value"), Some("16" | "18"))
        });
        // Sign language, another angle, a commentary or a description for the blind are not what was asked for.
        let described = children(set, "Accessibility").any(|a| is(a, "AudioPurpose"));
        let mut roles = children(set, "Role").filter_map(|r| r.attribute("value")).peekable();
        let role = match roles.peek() {
            _ if described => 0,
            None => 1,
            Some(_) => if roles.any(|r| r == "main") { 2 } else { 0 },
        };
        let mut best_here: Option<(u64, Stream)> = None;
        for of in children(set, "Representation") {
            let get = |name| of.attribute(name).or(set.attribute(name));
            let mime = get("mimeType").unwrap_or("").to_ascii_lowercase();
            let kind = mime.split('/').next().filter(|k| !k.is_empty()).or(get("contentType")).unwrap_or("");
            let mut codecs = codecs(get("codecs").unwrap_or(""));
            if get("codecs").is_none() {
                (codecs.picture, codecs.sound) = (kind == "video", kind == "audio");
            }
            codecs.other |= !matches!(mime.split('/').nth(1).unwrap_or("mp4"), "mp4" | "mp2t");
            if kind == "audio" && codecs.other {
                other_sound = true;
            }
            if codecs.other || !(codecs.picture || codecs.sound) {
                continue;
            }
            let bits = number(of, "bandwidth");
            let stream = Stream { of, list, seconds };
            if !codecs.picture {
                if best_here.as_ref().is_none_or(|b| bits.unwrap_or(0) > b.0) {
                    best_here = Some((bits.unwrap_or(0), stream));
                }
                continue;
            }
            let side = |name| get(name).and_then(|n| n.parse::<u32>().ok()).unwrap_or(0);
            let (w, h) = (side("width"), side("height"));
            let choice = Choice {
                height: if w == 0 { h } else { w.min(h) },
                rate: get("frameRate").map_or(0, rate),
                bits,
                h264: codecs.h264,
                hdr,
                of: (stream, codecs.sound),
            };
            if role > top {
                videos.clear();
                top = role;
            }
            if role == top {
                videos.push(choice);
            }
        }
        if let Some((bits, stream)) = best_here
            && sound.as_ref().is_none_or(|s| role > s.0.0)
        {
            sound = Some(((role, bits), stream));
        }
    }
    if videos.is_empty() && sound.is_none() {
        return unsupported(WRONG_FORMAT);
    }
    if sound.is_none() && other_sound && !videos.iter().any(|v| v.of.1) {
        return unsupported(WRONG_SOUND);
    }

    let mut left = MAX_BYTES;
    let bits_of_sound = sound.as_ref().map(|s| s.0.1).filter(|b| *b > 0);
    let sound = sound.map(|s| s.1.pieces(&mut left)).transpose()?;
    let smallest = videos.iter().filter(|v| v.of.1).min_by_key(|v| v.bits);
    // Without a track of its own, the sound is taken out of the smallest variant.
    let only_sound = match (&sound, smallest) {
        (Some(s), _) => Some((s.clone(), bits_of_sound)),
        (None, Some(v)) => Some((v.of.0.pieces(&mut left)?, v.bits)),
        _ => None,
    };
    let mut all: Vec<Quality> = vec![];
    for (label, v) in best(videos) {
        let (stream, with_sound) = v.of;
        let made = stream.pieces(&mut left);
        // What does not fit in memory any more is a lower quality.
        let picture = match made {
            Err(_) if !all.is_empty() => break,
            p => p?,
        };
        let mut tracks = vec![Track::Pieces(picture)];
        let mut bits_per_second = v.bits;
        if let Some(s) = sound.as_ref().filter(|_| !with_sound) {
            let weight = weight(&s.list);
            if weight > left && !all.is_empty() {
                break;
            }
            left = left.saturating_sub(weight);
            tracks.push(Track::Pieces(s.clone()));
            bits_per_second = v.bits.map(|b| b.saturating_add(bits_of_sound.unwrap_or(0)));
        }
        all.push(Quality { label, bits_per_second, sound_only: false, tracks });
    }
    if let Some((pieces, bits_per_second)) = only_sound {
        let tracks = vec![Track::Pieces(pieces)];
        all.push(Quality { label: "Sound only".into(), bits_per_second, sound_only: true, tracks });
    }
    Ok(all)
}
