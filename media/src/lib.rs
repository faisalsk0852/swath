//! Reads video playlists and joins their pieces. API and rules: docs/VIDEO.md.
use std::{
    fmt,
    path::{Path, PathBuf},
};

mod aac;
#[cfg(any(test, feature = "clips"))]
pub mod clips;
mod choose;
mod dash;
mod hls;
mod join;
mod mark;
mod mp4;
#[cfg(test)]
mod tests;
mod ts;

#[derive(Debug)]
pub enum Error {
    /// Not a playlist, or not something `join` can read.
    NotMedia,
    Protected,
    Live,
    /// The reason, in words for the person.
    Unsupported(String),
    Io(std::io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Error::NotMedia => f.write_str("There is no video here that can be downloaded."),
            Error::Protected => f.write_str("This video is copy-protected, so it can't be downloaded."),
            Error::Live => f.write_str("This is a live video. It can be downloaded once it has ended."),
            Error::Unsupported(why) => f.write_str(why),
            Error::Io(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

pub(crate) fn unsupported<T>(why: &str) -> Result<T> {
    Err(Error::Unsupported(why.into()))
}

#[derive(Clone, Debug, PartialEq)]
pub struct Quality {
    /// "1080p", "720p50" when only the frame rate tells two apart, "Sound only".
    pub label: String,
    pub bits_per_second: Option<u64>,
    /// Join into a file that ends in `.m4a`: `join` then leaves the picture out.
    pub sound_only: bool,
    pub tracks: Vec<Track>,
}

/// A track that still needs its own playlist, or the pieces themselves.
#[derive(Clone, Debug, PartialEq)]
pub enum Track {
    Playlist(String),
    Pieces(Pieces),
}

/// In playing order; the header piece, if there is one, comes first.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pieces {
    pub seconds: f64,
    pub list: Vec<Piece>,
    /// What `join` has to know about the pieces: when they go into one file, the text belongs right
    /// before the piece with this number.
    pub marks: Vec<(usize, String)>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Piece {
    pub url: String,
    /// Start and end (exclusive) in the file behind `url`.
    pub range: Option<(u64, u64)>,
}

/// Best first, "Sound only" last. An HLS list without variants gives one quality.
pub fn qualities(url: &str, body: &[u8]) -> Result<Vec<Quality>> {
    let text = text(body)?;
    if hls::is(&text) { hls::qualities(url, &text) } else { dash::qualities(url, &text) }
}

/// The pieces of one HLS track.
pub fn pieces(url: &str, body: &[u8]) -> Result<Pieces> {
    let text = text(body)?;
    if hls::is(&text) { hls::pieces(url, &text) } else { Err(Error::NotMedia) }
}

/// Each input is one track: its pieces, one after the other. Writes MP4 or M4A without re-encoding.
///
/// When `out` ends in `.m4a`, only the sound is written. An error never leaves a half written `out`.
/// Blocks, so call it on a thread that may wait.
pub fn join(tracks: &[PathBuf], out: &Path) -> Result<()> {
    join_unless(&|| false, tracks, out)
}

/// `join`, given up as soon as `stop` says true: the error is then `Io` with `Interrupted`.
pub fn join_unless(stop: &dyn Fn() -> bool, tracks: &[PathBuf], out: &Path) -> Result<()> {
    join::join(stop, tracks, out)
}

/// Lists larger than this are not video lists.
const MAX_LIST: usize = 32 << 20;

fn text(body: &[u8]) -> Result<std::borrow::Cow<'_, str>> {
    if body.len() > MAX_LIST {
        return unsupported("This video's list of pieces is too large.");
    }
    Ok(String::from_utf8_lossy(body.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(body)))
}
