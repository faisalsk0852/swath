//! HLS lists (.m3u8), RFC 8216.
use crate::{Error, Pieces, Quality, Result, Track, choose::*, mark::Mark, unsupported};
use std::collections::HashMap;

pub fn is(text: &str) -> bool {
    text.trim_start().starts_with("#EXTM3U")
}

fn lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines().map(str::trim).filter(|l| !l.is_empty())
}

/// One value of `NAME=value,NAME="value, with a comma"`.
fn value<'a>(mut list: &'a str, name: &str) -> Option<&'a str> {
    loop {
        let (key, rest) = list.split_once('=')?;
        let (value, rest) = match rest.strip_prefix('"') {
            Some(rest) => rest.split_once('"')?,
            None => rest.split_at(rest.find(',').unwrap_or(rest.len())),
        };
        if key.trim() == name {
            return Some(value.trim());
        }
        list = rest.trim_start().strip_prefix(',')?;
    }
}

/// What keeps a list of any level from being used.
fn check(text: &str) -> Result<()> {
    // Whatever looks like a key counts, also when it is written in a way that no player would accept.
    for l in text.split(['\n', '\r']).map(str::to_ascii_uppercase) {
        let key = l.split_once("EXT-X-KEY").or(l.split_once("EXT-X-SESSION-KEY"));
        let none = |l: &str| value(l.trim_start_matches(':'), "METHOD") == Some("NONE") && l.matches("METHOD=").count() == 1;
        if key.is_some_and(|k| !none(k.1)) || l.contains("EXT-X-FAXS-CM") || l.contains("EXT-X-MS-PLAYREADY") {
            return Err(Error::Protected);
        }
    }
    // shortcut: no variables in lists, no site seen that needs them. Replace `{$name}` when one does.
    if lines(text).any(|l| l.starts_with("#EXT-X-DEFINE:")) {
        return unsupported("The list of this video is written in a way that Swath can't read yet.");
    }
    Ok(())
}

pub fn qualities(url: &str, text: &str) -> Result<Vec<Quality>> {
    check(text)?;
    if !lines(text).any(|l| l.starts_with("#EXT-X-STREAM-INF:")) {
        let pieces = pieces(url, text)?;
        // Without a header piece, plain sound can only be told by its name.
        let name = |p: &crate::Piece| p.url.split(['?', '#']).next().unwrap_or("").to_ascii_lowercase();
        let sound_only = pieces.list.iter().all(|p| [".aac", ".m4a"].iter().any(|e| name(p).ends_with(e)));
        let label = if sound_only { "Sound only" } else { "Original" }.into();
        return Ok(vec![Quality { label, bits_per_second: None, sound_only, tracks: vec![Track::Pieces(pieces)] }]);
    }

    let base = base(url)?;
    // The sound track that a player would pick from each group.
    let mut groups: HashMap<&str, (u8, Option<&str>)> = HashMap::new();
    for l in lines(text).filter_map(|l| l.strip_prefix("#EXT-X-MEDIA:")) {
        if value(l, "TYPE") == Some("AUDIO") {
            let yes = |name| value(l, name) == Some("YES");
            // Not the one that describes the picture for the blind, as long as there is another.
            let described = value(l, "CHARACTERISTICS").is_some_and(|c| c.contains("describes-video"));
            let rank = match yes("DEFAULT") {
                true => 4,
                false if described => 1,
                false => if yes("AUTOSELECT") { 3 } else { 2 },
            };
            let best = groups.entry(value(l, "GROUP-ID").unwrap_or("")).or_default();
            if rank > best.0 {
                *best = (rank, value(l, "URI"));
            }
        }
    }

    /// The address of the variant, that of its sound track, whether there is sound in either, and the usual bit rate.
    #[derive(Clone, Copy)]
    struct Variant<'a> {
        url: &'a str,
        sound: Option<&'a str>,
        has_sound: bool,
        usual: Option<u64>,
    }
    let (mut videos, mut sounds) = (vec![], vec![]);
    let mut info = None;
    for l in lines(text) {
        if let Some(l) = l.strip_prefix("#EXT-X-STREAM-INF:") {
            info = Some(l);
        }
        let Some(i) = info.filter(|_| !l.starts_with('#')) else { continue };
        info = None;
        let named = value(i, "CODECS");
        let codecs = codecs(named.unwrap_or(""));
        if codecs.other {
            continue;
        }
        let sound = value(i, "AUDIO").and_then(|g| groups.get(g)?.1).filter(|s| *s != l);
        let size = value(i, "RESOLUTION").and_then(|r| r.split_once(['x', 'X']));
        let height = size.map_or(0, |(w, h)| w.parse().unwrap_or(0).min(h.parse().unwrap_or(0)));
        let bits = value(i, "BANDWIDTH").and_then(|b| b.parse().ok());
        let usual = value(i, "AVERAGE-BANDWIDTH").and_then(|b| b.parse().ok()).or(bits);
        let choice = Choice {
            height,
            rate: value(i, "FRAME-RATE").map_or(0, rate),
            // Every variant has this one, so they can be compared.
            bits,
            h264: codecs.h264,
            hdr: value(i, "VIDEO-RANGE").is_some_and(|r| r != "SDR"),
            of: Variant { url: l, has_sound: codecs.sound || sound.is_some() || named.is_none(), sound, usual },
        };
        if codecs.sound && !codecs.picture && height == 0 { &mut sounds } else { &mut videos }.push(choice);
    }

    let smallest = videos.iter().filter(|v| v.of.has_sound).min_by_key(|v| v.bits).map(|v| (v.of.url, v.of.usual));
    let largest = sounds.into_iter().max_by_key(|s| s.bits).map(|s| (s.of.url, s.of.usual));
    let videos = best(videos);
    let separate = videos.first().and_then(|(_, v)| v.of.sound).map(|url| (url, None));
    // Whole addresses only for what is chosen: thousands of long ones would fill the memory.
    let list = |url: &str| Ok(Track::Playlist(address(&base, url)?));
    let mut all = vec![];
    for (label, v) in videos {
        let tracks = [v.of.url].into_iter().chain(v.of.sound).map(list).collect::<Result<_>>()?;
        all.push(Quality { label, bits_per_second: v.of.usual, sound_only: false, tracks });
    }
    // Without a track of its own, the sound is taken out of the smallest variant.
    if let Some((url, bits_per_second)) = separate.or(largest).or(smallest) {
        all.push(Quality { label: "Sound only".into(), bits_per_second, sound_only: true, tracks: vec![list(url)?] });
    }
    if all.is_empty() { unsupported(WRONG_FORMAT) } else { Ok(all) }
}

pub fn pieces(url: &str, text: &str) -> Result<Pieces> {
    check(text)?;
    if lines(text).any(|l| l.starts_with("#EXT-X-STREAM-INF:")) {
        return Err(Error::NotMedia);
    }
    if !lines(text).any(|l| l == "#EXT-X-ENDLIST") {
        return Err(Error::Live);
    }
    let base = base(url)?;
    let mut left = MAX_BYTES;
    let mut all = Pieces::default();
    let mut header = None;
    // A piece has been put into the list, and one has been named, missing or not.
    let (mut started, mut named) = (false, false);
    // Length and start of the next piece, and where the last one ended in which file.
    let (mut range, mut last) = (None, (String::new(), 0u64));
    let (mut seconds, mut missing) = (0.0, false);
    // How often the clock has started anew since the first piece
    let (mut part, mut marked) = (0, 0);
    for l in lines(text) {
        if let Some(l) = l.strip_prefix("#EXTINF:") {
            let length = l.split(',').next().and_then(|s| s.trim().parse::<f64>().ok());
            seconds = length.filter(|s| (0.0..=86400.0).contains(s)).unwrap_or(0.0);
        } else if let Some(l) = l.strip_prefix("#EXT-X-BYTERANGE:") {
            range = Some(bytes(l).ok_or(Error::NotMedia)?);
        } else if l == "#EXT-X-DISCONTINUITY" {
            part += named as u32;
        } else if l == "#EXT-X-GAP" {
            missing = true;
        } else if let Some(l) = l.strip_prefix("#EXT-X-MAP:") {
            let url = address(&base, value(l, "URI").ok_or(Error::NotMedia)?)?;
            let range = match value(l, "BYTERANGE") {
                Some(r) => {
                    let (len, start) = bytes(r).ok_or(Error::NotMedia)?;
                    let start = start.unwrap_or(0);
                    Some((start, start.checked_add(len).ok_or(Error::NotMedia)?))
                }
                None => None,
            };
            let new = Some((url, range));
            if new != header {
                // shortcut: one header for the whole video, as MP4 wants it. Join the parts one by one when a site needs it.
                if started {
                    return unsupported(SEVERAL_PARTS);
                }
                header = new;
            }
        } else if !l.starts_with('#') {
            named = true;
            let url = address(&base, l)?;
            let range = match range.take() {
                Some((len, start)) => {
                    let start = start.unwrap_or(if last.0 == url { last.1 } else { 0 });
                    let end = start.checked_add(len).ok_or(Error::NotMedia)?;
                    last = (url.clone(), end);
                    Some((start, end))
                }
                None => None,
            };
            if !std::mem::take(&mut missing) {
                if !std::mem::replace(&mut started, true)
                    && let Some((url, range)) = header.clone()
                {
                    add(&mut all.list, &mut left, url, range)?;
                }
                if part != marked {
                    marked = part;
                    all.marks.push((all.list.len(), Mark::Part(part).text()));
                }
                add(&mut all.list, &mut left, url, range)?;
                all.seconds += seconds;
            }
            seconds = 0.0;
        }
    }
    if started { Ok(all) } else { Err(Error::NotMedia) }
}

/// "length" or "length@start".
fn bytes(text: &str) -> Option<(u64, Option<u64>)> {
    let (len, start) = text.split_once('@').map_or((text, None), |(l, s)| (l, Some(s)));
    let len = len.trim().parse().ok().filter(|l| *l > 0)?;
    Some((len, start.map(|s| s.trim().parse()).transpose().ok()?))
}
