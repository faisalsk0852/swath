//! What HLS and DASH have in common: formats, picking one variant for each picture size, addresses, limits.
use crate::{Error, Piece, Result, unsupported};
use std::collections::BTreeMap;
use url::Url;

pub const WRONG_FORMAT: &str = "This video is in a format that Swath can't save as MP4 yet.";
pub const WRONG_SOUND: &str = "The sound of this video is in a format that Swath can't save as MP4 yet.";

/// The same for one stream of a file. `name` may be empty.
pub fn wrong(what: &str, name: &str) -> Error {
    Error::Unsupported(match name {
        "" => format!("The {what} of this video is in a format that Swath can't save as MP4 yet."),
        _ => format!("The {what} of this video is in {name} format. Swath can't save that as MP4 yet."),
    })
}

pub const SEVERAL_PARTS: &str = "This video is put together from parts in different formats. Swath can't join those yet.";
pub const BROKEN: &str = "A piece of this video is damaged or missing, so it can't be joined.";
pub const TOO_LONG: &str = "This video has too many pieces for Swath.";

pub const MAX_PIECES: usize = 200_000;
pub const MAX_ADDRESS: usize = 16 << 10;
/// More than anyone would scroll through.
const MAX_CHOICES: usize = 40;
/// Memory for all pieces of one list together.
pub const MAX_BYTES: usize = 256 << 20;

/// What a `CODECS` text promises.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Codecs {
    pub picture: bool,
    pub sound: bool,
    pub h264: bool,
    /// There is something in it that does not go into MP4 or that `join` does not know.
    pub other: bool,
}

pub fn codecs(text: &str) -> Codecs {
    let mut c = Codecs::default();
    for name in text.split(',').map(|n| n.trim().to_ascii_lowercase()) {
        match name.split('.').next().unwrap_or("") {
            "avc1" | "avc3" => (c.picture, c.h264) = (true, true),
            "hvc1" | "hev1" => c.picture = true,
            // MP3 and xHE-AAC go by the same first name as AAC.
            "mp4a" if !matches!(name.as_str(), "mp4a.40.34" | "mp4a.69" | "mp4a.6b" | "mp4a.40.42") => c.sound = true,
            "" | "wvtt" | "stpp" | "tx3g" => {}
            _ => c.other = true,
        }
    }
    c
}

/// "30", "29.970" or "30000/1001".
pub fn rate(text: &str) -> u32 {
    let mut parts = text.split('/').map(|n| n.trim().parse::<f64>().unwrap_or(0.0));
    let (n, d) = (parts.next().unwrap_or(0.0), parts.next().unwrap_or(1.0));
    let rate = (n / d).round();
    if (1.0..1000.0).contains(&rate) { rate as u32 } else { 0 }
}

pub struct Choice<T> {
    /// The shorter side of the picture, 0 when it is not known.
    pub height: u32,
    pub rate: u32,
    pub bits: Option<u64>,
    pub h264: bool,
    /// Bright pictures look washed out in players that can't show them.
    pub hdr: bool,
    pub of: T,
}

/// The best one of each picture height and frame rate, with its label, best first.
pub fn best<T>(all: Vec<Choice<T>>) -> Vec<(String, Choice<T>)> {
    let mut chosen = BTreeMap::new();
    for c in all {
        // Without a height the bit rate has to tell them apart.
        let place = (c.height, c.rate, if c.height == 0 { c.bits } else { None });
        let good = |c: &Choice<T>| (!c.hdr, c.bits, c.h264);
        if chosen.get(&place).is_none_or(|old| good(&c) > good(old)) {
            chosen.insert(place, c);
        }
    }
    let mut heights = BTreeMap::new();
    for (height, ..) in chosen.keys() {
        *heights.entry(*height).or_insert(0) += 1;
    }
    let label = |c: &Choice<T>| match (c.height, c.rate, c.bits) {
        (0, _, Some(bits)) => format!("{:.1} Mbps", bits as f64 / 1e6),
        (0, _, None) => "Original".into(),
        (height, 1.., _) if heights[&height] > 1 => format!("{height}p{}", c.rate),
        (height, ..) => format!("{height}p"),
    };
    chosen.into_values().rev().take(MAX_CHOICES).map(|c| (label(&c), c)).collect()
}

pub fn base(url: &str) -> Result<Url> {
    Url::parse(url).map_err(|_| Error::NotMedia)
}

pub fn address(base: &Url, relative: &str) -> Result<String> {
    if relative.len() > MAX_ADDRESS || base.as_str().len() > MAX_ADDRESS {
        return Err(Error::NotMedia);
    }
    base.join(relative).map(String::from).map_err(|_| Error::NotMedia)
}

pub fn weight(list: &[Piece]) -> usize {
    list.iter().map(|p| p.url.len() + size_of::<Piece>()).sum()
}

/// Adds a piece, within the limits. `left`: bytes that may still be used.
pub fn add(list: &mut Vec<Piece>, left: &mut usize, url: String, range: Option<(u64, u64)>) -> Result<()> {
    let piece = Piece { url, range };
    let weight = weight(std::slice::from_ref(&piece));
    if list.len() >= MAX_PIECES || weight > *left {
        return unsupported(TOO_LONG);
    }
    *left -= weight;
    list.push(piece);
    Ok(())
}
