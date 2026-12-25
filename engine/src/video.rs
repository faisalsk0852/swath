//! Streamed videos: the lists that name their pieces, the pieces on disk, and joining them.
//! Rules: docs/VIDEO.md. How many pieces at a time is decided in `transfer`, as for parts of a file.
use crate::{
    Core, blocking,
    connection::{SILENCE, pass},
    file,
    http::{self, Facts, Fault, Probe, Who},
    job::{Job, MIB, Part, Rec, same_file, validator},
    lock, names, os,
    transfer::{End, Stop, Transfer, Work, enough_space, forget, later_or_never},
};
use reqwest::{
    Response, Url,
    header::{self, HeaderMap, HeaderValue},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, VecDeque},
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    },
    thread,
    time::Duration,
};
use swath_core::{Choice, State, Why};
use swath_media::{self as media, Error, Quality};
use tokio::time::{sleep, timeout};

/// The same as in `swath-media`.
const MAX_LIST: usize = 32 << 20;
/// A track that is one large file is fetched in ranges of this size.
const CUT: u64 = 4 * MIB;
const UNKNOWN: u64 = u64::MAX;
/// So much of a file tells whether it is text.
const START: usize = 512;
/// How long joining may take to notice a stop. After that nobody waits for it.
const GIVE_UP: Duration = Duration::from_secs(2);
/// Pieces that are read at the same time when they are put together.
const READERS: usize = 16;
/// Often enough for a long video whose links expire every few minutes. A virus scanner that deletes
/// pieces must not keep this going forever.
const ROUNDS: usize = 100;
/// What a track of sound needs, in bytes per second. Lists tell only the sum of picture and sound.
const SOUND: f64 = 16_000.0;

/// What `downloads.json` keeps about a streamed video.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Stream {
    pub choices: Vec<Choice>,
    /// Which of them have no picture.
    sound: Vec<bool>,
    pub choice: usize,
    /// How many pieces each track has.
    counts: Vec<usize>,
    /// For each track what `join` has to know about the clock, and the piece that it stands before.
    #[serde(default)]
    marks: Marks,
    /// See `Plan`. Filled in when saving.
    #[serde(default)]
    pub wholes: Vec<Option<Whole>>,
    /// Stands for the links that the pieces on disk came from. Empty: they are of no use.
    print: String,
    /// The id of the joined file.
    pub joined: Option<String>,
    /// `Request::list`: no server has it.
    #[serde(default)]
    list: Option<String>,
}

type Marks = Vec<Vec<(usize, String)>>;

/// A file on the server that several pieces are ranges of, as the server described it.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Whole {
    size: u64,
    etag: Option<String>,
    modified: Option<String>,
}

impl Whole {
    fn new(size: u64, f: &Facts) -> Whole {
        Whole { size, etag: f.etag.clone(), modified: f.modified.clone() }
    }
    fn validator(&self) -> Option<&str> {
        validator(&self.etag, &self.modified)
    }
    /// Is that still the same file? None: the server does not say.
    fn same(&self, new: &Whole) -> Option<bool> {
        if self.size != new.size {
            return Some(false);
        }
        same_file((&self.etag, &self.modified), (&new.etag, &new.modified))
    }
}

impl Stream {
    fn ending(&self) -> &'static str {
        if self.sound.get(self.choice) == Some(&true) { ".m4a" } else { ".mp4" }
    }

    /// The name with the ending that fits.
    pub fn name(&self, name: &str) -> String {
        let cut = [".mp4", ".m4a"].iter().find_map(|e| {
            let at = name.len().checked_sub(e.len())?;
            name.get(at..).filter(|end| end.eq_ignore_ascii_case(e)).map(|_| &name[..at])
        });
        cut.unwrap_or(name).to_string() + self.ending()
    }

    /// The joined file in the folder of pieces.
    pub fn file(&self) -> String {
        format!("joined{}", self.ending())
    }

    /// The next run starts from zero.
    pub fn reset(&mut self) {
        (self.counts, self.print, self.joined) = (vec![], String::new(), None);
    }
}

/// Is this one of the names that this module gives to files?
pub fn ours(name: &str) -> bool {
    let number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let name = name.strip_suffix(".tmp").unwrap_or(name);
    ["joined.mp4", "joined.m4a", "new.mp4", "new.m4a"].contains(&name)
        || name.strip_prefix("track").is_some_and(number)
        || name.split_once('-').is_some_and(|(a, b)| number(a) && number(b))
}

// The pieces

/// Track and number of a piece.
pub type At = (usize, usize);

fn piece_file(folder: &Path, (track, n): At) -> PathBuf {
    folder.join(format!("{track}-{n}"))
}

struct Piece {
    /// None: known only from the disk, after a restart.
    url: Option<Url>,
    range: Option<(u64, u64)>,
    /// Which of `Plan::wholes` it is a range of.
    whole: Option<usize>,
    size: AtomicU64,
    got: AtomicU64,
    /// Complete on disk.
    kept: AtomicBool,
    /// Whoever fetches it now.
    worker: Mutex<Option<Arc<Part>>>,
}

impl Piece {
    fn new(url: Option<Url>, range: Option<(u64, u64)>) -> Piece {
        let p = Piece {
            url,
            range,
            whole: None,
            size: AtomicU64::new(UNKNOWN),
            got: AtomicU64::new(0),
            kept: AtomicBool::new(false),
            worker: Mutex::new(None),
        };
        p.set(None);
        p
    }

    fn size(&self) -> Option<u64> {
        Some(self.size.load(Relaxed)).filter(|s| *s != UNKNOWN)
    }
    fn got(&self) -> u64 {
        self.got.load(Relaxed)
    }
    fn kept(&self) -> bool {
        self.kept.load(Relaxed)
    }

    /// Complete with this many bytes, or None: not there.
    fn set(&self, len: Option<u64>) {
        self.got.store(len.unwrap_or(0), Relaxed);
        self.size.store(len.or(self.range.map(|(a, b)| b - a)).unwrap_or(UNKNOWN), Relaxed);
        self.kept.store(len.is_some(), Relaxed);
    }
}

#[derive(Default)]
struct Track {
    /// One file that we have cut into ranges. The list does not ask for that.
    cut: bool,
    seconds: f64,
    pieces: Vec<Piece>,
    marks: Vec<(usize, String)>,
}

impl Track {
    /// All pieces are there, but in one file.
    fn set_all(&self, len: u64) {
        self.pieces.iter().enumerate().for_each(|(n, p)| p.set(Some(if n == 0 { len } else { 0 })));
    }
}

/// All pieces of one quality and how far they are.
pub struct Plan {
    tracks: Vec<Track>,
    /// Bytes per second of all tracks together, as the list says.
    rate: Option<f64>,
    print: String,
    /// The files that pieces are ranges of, once the server has described them.
    wholes: Mutex<Vec<Option<Whole>>>,
    /// Pieces that nobody works on.
    waiting: Mutex<VecDeque<At>>,
}

impl Plan {
    fn new(mut tracks: Vec<Track>, rate: Option<f64>) -> Plan {
        // FNV-1a: std's hash may differ between versions, and this one goes to disk.
        let mut print = 0xcbf2_9ce4_8422_2325_u64;
        for p in tracks.iter().flat_map(|t| &t.pieces) {
            let link = p.url.as_ref().map_or("", |u| u.as_str());
            for b in format!("{link} {:?}\n", p.range).bytes() {
                print = (print ^ b as u64).wrapping_mul(0x100_0000_01b3);
            }
        }
        // How many ranges of each file there are. A single one is complete in itself.
        let mut files: HashMap<Url, (usize, Option<usize>)> = HashMap::new();
        let ranges = |p: &&mut Piece| p.range.is_some();
        for p in tracks.iter_mut().flat_map(|t| &mut t.pieces).filter(ranges) {
            p.url.iter().for_each(|u| files.entry(u.clone()).or_default().0 += 1);
        }
        let mut count = 0;
        for p in tracks.iter_mut().flat_map(|t| &mut t.pieces).filter(ranges) {
            let Some((2.., n)) = p.url.as_ref().and_then(|u| files.get_mut(u)) else { continue };
            p.whole = Some(*n.get_or_insert_with(|| {
                count += 1;
                count - 1
            }));
        }
        let (wholes, waiting) = (Mutex::new(vec![None; count]), Mutex::default());
        let plan = Plan { tracks, rate, print: format!("{print:x}"), wholes, waiting };
        plan.queue();
        plan
    }

    /// After a restart: as much as the record and the folder tell.
    pub fn from_disk(r: &Rec) -> Option<Plan> {
        let pieces = |n: usize| (0..n).map(|_| Piece::new(None, None)).collect();
        let track = |n: &usize| Track { pieces: pieces(*n), ..Track::default() };
        let s = r.stream.as_ref().filter(|s| !s.counts.is_empty())?;
        let mut plan = Plan::new(s.counts.iter().map(track).collect(), None);
        plan.wholes = Mutex::new(s.wholes.clone());
        plan.scan(r);
        Some(plan)
    }

    fn all(&self) -> impl Iterator<Item = &Piece> {
        self.tracks.iter().flat_map(|t| &t.pieces)
    }
    fn counts(&self) -> Vec<usize> {
        self.tracks.iter().map(|t| t.pieces.len()).collect()
    }
    fn marks(&self) -> Marks {
        self.tracks.iter().map(|t| t.marks.clone()).collect()
    }
    fn piece(&self, (track, n): At) -> Option<&Piece> {
        self.tracks.get(track)?.pieces.get(n)
    }
    /// Can it also be fetched without ranges?
    pub fn cut(&self) -> bool {
        self.tracks.iter().any(|t| t.cut)
    }

    /// For answers that do not fit together.
    fn odd(&self) -> Fault {
        if self.cut() { Fault::NoRange } else { Fault::Fatal(Fault::NoRange.why()) }
    }

    pub fn wholes(&self) -> Vec<Option<Whole>> {
        lock(&self.wholes).clone()
    }

    /// An answer with a range of file `n`. It has to come from the same file as all others.
    fn check(&self, n: usize, new: Whole) -> Result<(), Fault> {
        let mut all = lock(&self.wholes);
        let Some(old) = all.get_mut(n) else { return Err(Fault::Changed) };
        match old.as_ref().map(|o| (o.same(&new), o.validator())) {
            // shortcut: several computers behind one name can each call it by another ETag. A file that we have
            // cut is then fetched in one piece, but ranges from a list never get past this. Compare their bytes
            // when that turns up in practice.
            Some((Some(false), _)) => Err(Fault::Changed),
            // A server that told us how to recognise the file has to do so again.
            Some((None, Some(_))) => Err(self.odd()),
            Some((Some(true), _)) => Ok(()),
            _ => {
                *old = Some(new);
                Ok(())
            }
        }
    }

    /// Takes over what was known before a break about the files that the pieces on disk came from.
    /// `same`: under the same links. False: that does not prove that they are still what they were.
    fn adopt(&self, before: &[Option<Whole>], same: bool) -> Result<bool, Fault> {
        let mut all = lock(&self.wholes);
        let mut sure = true;
        for n in self.all().filter(|p| p.kept()).filter_map(|p| p.whole) {
            let (Some(new), Some(Some(old))) = (all.get_mut(n), before.get(n)) else {
                sure = false;
                continue;
            };
            let fits = match new {
                None => old.validator().map(|_| true),
                Some(new) if same => old.same(new),
                // Another server has other names for the same file.
                Some(new) => Some(old.size == new.size),
            };
            match fits {
                Some(false) => return Err(Fault::Changed),
                f => sure &= f.is_some(),
            }
            new.get_or_insert_with(|| if same { old.clone() } else { Whole { etag: None, modified: None, ..*old } });
        }
        Ok(sure)
    }

    fn kept(&self) -> usize {
        self.all().filter(|p| p.kept()).count()
    }
    pub fn complete(&self) -> bool {
        self.all().all(|p| p.kept())
    }
    pub fn done(&self) -> u64 {
        self.all().map(|p| p.got()).sum()
    }

    fn queue(&self) {
        let of = |t: usize| (0..self.tracks[t].pieces.len()).map(move |n| (t, n));
        let open = |at: &At| self.piece(*at).is_some_and(|p| !p.kept());
        *lock(&self.waiting) = (0..self.tracks.len()).flat_map(of).filter(open).collect();
    }

    /// Looks up what is on disk. A file gets its real name only when all of it has reached the
    /// disk, so the name is proof enough.
    fn scan(&self, r: &Rec) {
        self.all().for_each(|p| p.set(None));
        let folder = r.part_file.as_ref().filter(|p| file::is(p, r.file.as_deref()).unwrap_or(false));
        for e in folder.and_then(|f| fs::read_dir(f).ok()).into_iter().flatten().flatten() {
            let (name, len) = (e.file_name(), e.metadata().map_or(0, |m| m.len()));
            let name = name.to_string_lossy();
            let number = |s: &str| s.parse::<usize>().ok();
            let piece = || name.split_once('-').and_then(|(t, n)| self.piece((number(t)?, number(n)?)));
            if let Some(t) = name.strip_prefix("track").and_then(number).and_then(|t| self.tracks.get(t)) {
                t.set_all(len);
            } else if let Some(p) = piece().filter(|p| !p.kept() && p.range.is_none_or(|(a, b)| b - a == len)) {
                p.set(Some(len));
            }
        }
        if let Some((_, len)) = joined(r) {
            self.tracks.iter().enumerate().for_each(|(n, t)| t.set_all(if n == 0 { len } else { 0 }));
        }
        self.queue();
    }

    /// The next piece for this worker.
    pub fn claim(&self, worker: &Arc<Part>) -> Option<At> {
        let at = lock(&self.waiting).pop_front()?;
        *lock(&self.piece(at)?.worker) = Some(worker.clone());
        Some(at)
    }

    /// The worker has fetched the piece or could not get it.
    fn release(&self, at: At, stopped: bool) {
        let Some(p) = self.piece(at) else { return };
        *lock(&p.worker) = None;
        if p.kept() {
            return;
        }
        p.set(None);
        let mut waiting = lock(&self.waiting);
        // One that failed goes to the end: when it is missing on the server, all others come first.
        if stopped { waiting.push_front(at) } else { waiting.push_back(at) }
    }

    /// The size of everything: exact when it is known for all pieces, else a guess.
    pub fn size(&self) -> Option<u64> {
        let mut sum = 0.0;
        for (n, t) in self.tracks.iter().enumerate() {
            let known: Vec<u64> = t.pieces.iter().filter_map(|p| p.size()).collect();
            let (count, bytes) = (known.len() as f64, known.iter().sum::<u64>() as f64);
            sum += bytes;
            if known.len() == t.pieces.len() {
                continue;
            }
            let others = SOUND * (self.tracks.len() - 1) as f64;
            let rate = self.rate.map(|r| if n == 0 { (r - others).max(SOUND) } else { SOUND });
            let listed = rate.map(|r| r * t.seconds / t.pieces.len() as f64);
            // Many lists name the highest rate, so that figure counts no more than 8 real pieces.
            let mean = match listed {
                Some(l) => (8.0 * l + bytes) / (8.0 + count),
                None if count > 0.0 => bytes / count,
                None => return None,
            };
            sum += t.pieces.iter().filter(|p| p.size().is_none()).map(|p| mean.max(p.got() as f64)).sum::<f64>();
        }
        Some(sum as u64)
    }

    /// Eight equal stretches of the pieces, and how many connections work on them.
    pub fn view(&self, size: Option<u64>) -> (Vec<swath_core::Part>, u32) {
        let all: Vec<&Piece> = self.all().collect();
        let known: u64 = all.iter().filter_map(|p| p.size()).sum();
        let open = all.iter().filter(|p| p.size().is_none()).count() as u64;
        let mean = size.unwrap_or(0).saturating_sub(known).checked_div(open).unwrap_or(0);
        let (mut at, mut connections) = (0, 0);
        let mut parts = vec![];
        for k in 0..8 {
            let some = &all[k * all.len() / 8..(k + 1) * all.len() / 8];
            let mut part = swath_core::Part { start: at, end: at, done: 0, speed: 0, live: false };
            for p in some {
                let got = p.got();
                part.done += got;
                part.end += p.size().unwrap_or(mean).max(got);
                if let Some(w) = &*lock(&p.worker) {
                    (part.live, connections) = (true, connections + 1);
                    part.speed += w.speed.load(Relaxed);
                }
            }
            at = part.end;
            if !some.is_empty() {
                parts.push(part);
            }
        }
        (parts, connections)
    }
}

// Lists

/// What the first request for a video found.
pub struct Found {
    pub qualities: Vec<Quality>,
    pub plan: Plan,
    list: Option<String>,
}

impl Found {
    /// The name of the file: the title of the page, else what the link has in front of its ending.
    pub fn name(&self, title: Option<&str>, url: &str, s: &Stream) -> String {
        let link = Url::parse(url).ok();
        let last = link.as_ref().and_then(|u| u.path_segments()?.next_back()).unwrap_or_default();
        let title = title.map(plain).filter(|t| !t.is_empty());
        let name = title.unwrap_or_else(|| last.split('.').next().unwrap_or_default().into());
        names::clean(&s.name(&name)).filter(|n| !n.starts_with('.')).unwrap_or_else(|| s.name("video"))
    }

    pub fn stream(&self) -> Stream {
        let seconds = self.plan.tracks.iter().map(|t| t.seconds).fold(0.0, f64::max);
        let size = |q: &Quality| q.bits_per_second.map(|b| (b as f64 / 8.0 * seconds) as u64);
        let choice = |(n, q): (usize, &Quality)| Choice {
            label: q.label.clone(),
            size: if n == 0 { self.plan.size() } else { size(q) },
        };
        Stream {
            choices: self.qualities.iter().enumerate().map(choice).collect(),
            sound: self.qualities.iter().map(|q| q.sound_only).collect(),
            list: self.list.clone(),
            ..Stream::default()
        }
    }
}

fn refused(e: Error) -> Fault {
    Fault::Fatal(match e {
        Error::Protected => Why::Protected,
        e => Why::Other(e.to_string()),
    })
}

/// Neither its type nor its name say that it is an ordinary file.
pub fn can_be_list(p: &Probe) -> bool {
    let path = p.answer.url().path().to_ascii_lowercase();
    let list = p.facts.kind.contains("mpegurl") || p.facts.kind.contains("dash+xml") || path.ends_with(".m3u8") || path.ends_with(".mpd");
    let media = p.facts.kind.starts_with("video/") || p.facts.kind.starts_with("audio/");
    list || (!media && p.size.is_none_or(|s| s <= MAX_LIST as u64))
}

/// Is this the ending of a video or of music?
pub fn is_media(ending: &str) -> bool {
    " mp4 m4v mov webm mkv avi wmv ts flv ogv mp3 m4a aac ogg opus wav flac ".contains(&format!(" {ending} "))
}

/// A name for a video that is one ordinary file: the title of the page and a fitting ending.
pub fn file_name(title: Option<&str>, p: &Probe) -> String {
    let ending = |name: &str| {
        let e = Path::new(name).extension()?.to_str()?.to_ascii_lowercase();
        is_media(&e).then_some(e)
    };
    let by_kind = || http::ending(&p.facts.kind).filter(|e| is_media(e)).unwrap_or("mp4");
    let end = ending(&p.name).unwrap_or_else(|| by_kind().into());
    match title.map(plain).filter(|t| !t.is_empty()) {
        Some(t) if ending(&t).as_ref() == Some(&end) => names::clean(&t),
        Some(t) => names::clean(&format!("{t}.{end}")),
        None if ending(&p.name).is_some() => Some(p.name.clone()),
        None => names::clean(&format!("{}.{end}", p.name)),
    }
    .unwrap_or_else(|| format!("video.{end}"))
}

/// A title is not a path, so its slashes are only signs.
fn plain(title: &str) -> String {
    title.trim().replace(['/', '\\'], "-")
}

/// Reads the answer to a video request. None when it is a normal file and not a list of pieces.
/// Text that is no list is an error message, for example, but never a video.
pub async fn find(core: &Core, who: &Who, answer: Response) -> Result<Option<Found>, Fault> {
    let url = answer.url().clone();
    let body = read(answer).await?;
    if !is_text(&body) {
        return Ok(None);
    }
    found(core, who, &url, &body, None).await.map(Some)
}

/// The same for a list that came with the request.
pub async fn given(core: &Core, who: &Who, url: &Url, list: &str) -> Result<Found, Fault> {
    found(core, who, url, list.as_bytes(), Some(list.into())).await
}

async fn found(core: &Core, who: &Who, url: &Url, body: &[u8], list: Option<String>) -> Result<Found, Fault> {
    let qualities = media::qualities(url.as_str(), body).map_err(refused)?;
    let best = qualities.first().ok_or_else(|| refused(Error::NotMedia))?;
    let plan = plan(core, who, best, false).await?;
    Ok(Found { qualities, plan, list })
}

/// The body of a list, or the beginning of something else.
async fn read(mut r: Response) -> Result<Vec<u8>, Fault> {
    let mut all: Vec<u8> = vec![];
    while let Some(c) = chunk(&mut r).await? {
        all.extend_from_slice(c.as_ref());
        let text = all.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&all);
        let first = text.iter().find(|b| !b.is_ascii_whitespace());
        let list = is_text(&all) && first.is_none_or(|b| b"#<".contains(b));
        if all.len() > MAX_LIST || (all.len() >= START && !list) {
            break;
        }
    }
    Ok(all)
}

fn is_text(b: &[u8]) -> bool {
    let b = &b[..b.len().min(START)];
    let utf16 = matches!(b, [0xFF, 0xFE, _, 0, ..] | [0xFE, 0xFF, 0, _, ..]);
    utf16 || b.iter().all(|b| *b >= b' ' || b.is_ascii_whitespace())
}

async fn chunk(r: &mut Response) -> Result<Option<impl AsRef<[u8]> + use<>>, Fault> {
    match timeout(SILENCE, r.chunk()).await {
        Ok(c) => c.map_err(|e| http::fault(&e, r.url())),
        Err(_) => Err(http::broken(Fault::Dropped, r.url())),
    }
}

async fn list(core: &Core, who: &Who, url: &Url) -> Result<(Url, Vec<u8>), Fault> {
    let (r, facts) = core.http.get(url, who, HeaderMap::new()).await?;
    if facts.page {
        return Err(Fault::Denied(200));
    }
    if facts.packed {
        return Err(Fault::Fatal(http::packed()));
    }
    let url = r.url().clone();
    Ok((url, read(r).await?))
}

/// The links of all pieces of one quality. Nothing is fetched when one of them is not allowed.
/// `whole`: parts of files are known not to work.
async fn plan(core: &Core, who: &Who, q: &Quality, whole: bool) -> Result<Plan, Fault> {
    let (mut tracks, mut known) = (vec![], vec![]);
    for t in &q.tracks {
        let mut found = match t {
            media::Track::Pieces(p) => p.clone(),
            media::Track::Playlist(l) => {
                let (url, body) = list(core, who, &who.link(l)?).await?;
                media::pieces(url.as_str(), &body).map_err(refused)?
            }
        };
        let mut cuts = false;
        if let ([media::Piece { url, range: None }], false) = (&found.list[..], whole) {
            let (list, whole) = cut(core, who, url).await?;
            (found.list, cuts) = (list, true);
            known.extend(whole.map(|w| (tracks.len(), w)));
        }
        let piece = |p: &media::Piece| Ok(Piece::new(Some(who.link(&p.url)?), p.range));
        let pieces = found.list.iter().map(piece).collect::<Result<Vec<_>, Fault>>()?;
        if pieces.is_empty() {
            return Err(refused(Error::NotMedia));
        }
        tracks.push(Track { cut: cuts && pieces.len() > 1, seconds: found.seconds, pieces, marks: found.marks });
    }
    if tracks.is_empty() {
        return Err(refused(Error::NotMedia));
    }
    let plan = Plan::new(tracks, q.bits_per_second.map(|b| b as f64 / 8.0));
    for (t, whole) in known {
        if let Some(n) = plan.piece((t, 0)).and_then(|p| p.whole) {
            plan.check(n, whole)?;
        }
    }
    Ok(plan)
}

/// A track that is one file, as ranges of it. When the server cannot do that it stays one piece.
async fn cut(core: &Core, who: &Who, url: &str) -> Result<(Vec<media::Piece>, Option<Whole>), Fault> {
    let one = HeaderMap::from_iter([(header::RANGE, HeaderValue::from_static("bytes=0-0"))]);
    let whole = match core.http.get(&who.link(url)?, who, one).await {
        Ok((r, f)) if r.status() == 206 => f.range.map(|r| Whole::new(r.2, &f)),
        Ok(_) | Err(Fault::Status(416)) => None,
        Err(f) => return Err(f),
    };
    let piece = |range| media::Piece { url: url.into(), range };
    let pieces = match whole.as_ref().map(|w| w.size) {
        Some(size) if size > CUT => {
            (0..size.div_ceil(CUT)).map(|n| piece(Some((n * CUT, size.min((n + 1) * CUT))))).collect()
        }
        _ => vec![piece(None)],
    };
    Ok((pieces, whole))
}

// One run

pub async fn work(core: &Arc<Core>, job: &Arc<Job>, stop: &mut Stop) -> End {
    // The list was fetched again because its links had expired; all pieces are from this run.
    let (mut again, mut fresh) = (false, false);
    for _ in 0..ROUNDS {
        let (c, j) = (core.clone(), job.clone());
        let folder = match blocking(move || home(&c, &j)).await {
            Ok(f) => f,
            Err(why) => return End::Failed(why),
        };
        if lock(&job.plan).as_ref().is_some_and(|p| p.complete()) {
            return join(core, job, stop).await;
        }
        let old = lock(&job.qualities).is_some();
        let ready = async {
            let plan = links(core, job).await?;
            Ok((settle(core, job, &plan, folder).await?, plan))
        };
        let ready = tokio::select! {
            biased;
            _ = &mut *stop => return End::Stopped,
            r = ready => r,
        };
        let (folder, plan) = match ready {
            Ok((Some(f), plan)) => (f, plan),
            Ok((None, plan)) => {
                let (c, j, p) = (core.clone(), job.clone(), plan.clone());
                fresh = true;
                match blocking(move || begin(&c, &j, &p)).await {
                    Ok(f) => (f, plan),
                    Err(why) => return End::Failed(why),
                }
            }
            // Not asked for just now, so its links may have expired.
            Err(Fault::Denied(_) | Fault::Status(404)) if old => {
                *lock(&job.qualities) = None;
                continue;
            }
            Err(Fault::Changed) if again => return End::Failed(Why::LinkExpired),
            Err(f) => return later_or_never(core, job, f),
        };
        job.unbroken.store(true, Relaxed);
        let before = plan.kept();
        let work = Work::Pieces(plan.clone(), folder.into());
        let mut transfer = Transfer::new(core, job, work);
        transfer.fresh = fresh;
        match transfer.go(None, stop).await {
            // Round again: `home` counts what is really there, then it is joined.
            Some(End::Done) => {}
            Some(End::Failed(Why::LinkExpired | Why::NotFound)) if !again || plan.kept() > before => {
                again = true;
                *lock(&job.qualities) = None;
            }
            Some(end) => return end,
            // Its answers do not fit together: once more from the start, a file in one piece.
            None => {
                job.whole.store(true, Relaxed);
                let (c, j) = (core.clone(), job.clone());
                blocking(move || forget(&c, &j)).await;
                *lock(&job.plan) = None;
            }
        }
    }
    End::Failed(Why::CannotWrite("The pieces of this video keep disappearing from the folder.".into()))
}

/// The folder of an earlier run, in the place where it belongs. Looks up what is in it.
fn home(core: &Core, job: &Job) -> Result<Option<PathBuf>, Why> {
    let r = lock(&job.rec).clone();
    let why = |e: io::Error| file::why(&e, &r.dir, r.size.unwrap_or(0));
    let mut found = r.part_file.clone();
    if let Some(old) = &r.part_file {
        let ours = match file::is(old, r.file.as_deref()) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                file::plugged_in(old)?;
                false
            }
            o => o.map_err(why)?,
        };
        if !ours {
            found = None;
        } else if old.parent() != Some(&r.dir) {
            // The person chose another folder since the last run. After a kill the list tells where to look.
            _ = core.save(false);
            let (new, id) = core.moving(job, |way| file::move_folder(old, &r.dir, &r.name, way)).map_err(why)?;
            let old = {
                let mut now = lock(&job.rec);
                (now.part_file, now.file, now.copy) = (Some(new.clone()), Some(id), None);
                core.throw_away(&mut r.clone())
            };
            if core.save(false).is_ok() {
                core.empty(&old);
            }
            found = Some(new);
        }
    }
    let (r, plan) = (lock(&job.rec).clone(), lock(&job.plan).clone());
    if let Some(p) = plan {
        p.scan(&r);
    }
    Ok(found)
}

/// The pieces of the chosen quality with their links. Asks only for what is not known yet.
async fn links(core: &Core, job: &Job) -> Result<Arc<Plan>, Fault> {
    let (url, s) = {
        let r = lock(&job.rec);
        (r.url.clone(), r.stream.clone().unwrap_or_default())
    };
    let known = lock(&job.qualities).clone();
    let qualities = match known {
        Some(q) => {
            let plan = lock(&job.plan).clone();
            if let Some(p) = plan.filter(|p| p.all().all(|p| p.url.is_some())) {
                return Ok(p);
            }
            q
        }
        None => {
            let url = job.who.link(&url)?;
            let (url, body) = match s.list.clone() {
                Some(given) => (url, given.into_bytes()),
                None => list(core, &job.who, &url).await?,
            };
            let q = Arc::new(media::qualities(url.as_str(), &body).map_err(refused)?);
            *lock(&job.qualities) = Some(q.clone());
            q
        }
    };
    let label = s.choices.get(s.choice).map(|c| &c.label);
    let same = |q: &&Quality| Some(&q.label) == label;
    let chosen = qualities.get(s.choice).filter(same).or_else(|| qualities.iter().find(same));
    let whole = job.whole.load(Relaxed);
    Ok(Arc::new(plan(core, &job.who, chosen.ok_or(Fault::Changed)?, whole).await?))
}

/// Finds out whether the pieces on disk belong to this plan. None: a new start.
async fn settle(core: &Core, job: &Job, plan: &Arc<Plan>, folder: Option<PathBuf>) -> Result<Option<PathBuf>, Fault> {
    let r = lock(&job.rec).clone();
    let s = r.stream.clone().unwrap_or_default();
    let Some(folder) = folder.filter(|_| !s.print.is_empty()) else { return Ok(None) };
    let fits = s.counts == plan.counts();
    let same = fits && s.print == plan.print;
    let before = lock(&job.plan).as_ref().map(|p| p.wholes()).unwrap_or_default();
    let (p, f) = (plan.clone(), folder.clone());
    let any = blocking(move || {
        p.scan(&r);
        let named = |e: fs::DirEntry| e.file_name().to_string_lossy().into_owned();
        fs::read_dir(f).into_iter().flatten().flatten().map(named).any(|n| ours(&n) && !n.ends_with(".tmp"))
    })
    .await;
    if !same && !any {
        return Ok(None);
    }
    if !fits {
        return Err(Fault::Changed);
    }
    let sure = plan.adopt(&before, same)?;
    // Other links can be the same video with a new key in them. And a server that does not tell files
    // apart can have another one by now.
    let ask = !same || !(sure || job.unbroken.load(Relaxed));
    if ask && any && !same_video(core, job, plan, &folder).await? {
        return Err(Fault::Changed);
    }
    if let Some(s) = &mut lock(&job.rec).stream {
        (s.print, s.marks) = (plan.print.clone(), plan.marks());
    }
    *lock(&job.plan) = Some(plan.clone());
    Ok(Some(folder))
}

/// Does the server send the same bytes for a piece of each track that we have?
async fn same_video(core: &Core, job: &Job, plan: &Plan, folder: &Path) -> Result<bool, Fault> {
    // The last one: many videos of a series begin in the same way.
    let last = |t: usize| plan.tracks[t].pieces.iter().rposition(|p| p.kept()).map(|n| (t, n));
    let some: Vec<At> = (0..plan.tracks.len()).filter_map(last).collect();
    for at in &some {
        if !same_piece(core, job, plan, folder, *at).await? {
            return Ok(false);
        }
    }
    Ok(!some.is_empty())
}

async fn same_piece(core: &Core, job: &Job, plan: &Plan, folder: &Path, at: At) -> Result<bool, Fault> {
    let (Some(piece), Ok(mut have)) = (plan.piece(at), File::open(piece_file(folder, at))) else { return Ok(false) };
    let (mut r, _) = ask(core, job, plan, piece).await?;
    let mut buf = vec![];
    while let Some(c) = chunk(&mut r).await? {
        let mut c = c.as_ref();
        while !c.is_empty() {
            let n = pass(core, job, c.len()).await;
            buf.resize(n, 0);
            if have.read_exact(&mut buf).is_err() || buf != c[..n] {
                return Ok(false);
            }
            c = &c[n..];
        }
    }
    Ok(have.read(&mut [0]).is_ok_and(|n| n == 0))
}

fn begin(core: &Core, job: &Job, plan: &Arc<Plan>) -> Result<PathBuf, Why> {
    forget(core, job);
    let (dir, name) = {
        let r = lock(&job.rec);
        (r.dir.clone(), r.name.clone())
    };
    let size = plan.size();
    let why = |e: io::Error| file::why(&e, &dir, size.unwrap_or(0));
    fs::create_dir_all(&dir).map_err(why)?;
    enough_space(&dir, size.unwrap_or(0))?;
    let ((folder, id), new) = file::new_folder(&dir, &name, &|p| core.free(job.id, p)).map_err(why)?;
    let r = {
        let mut r = lock(&job.rec);
        (r.size, r.part_file, r.file) = (size, Some(folder.clone()), Some(id));
        if let Some(s) = &mut r.stream {
            (s.counts, s.print, s.marks) = (plan.counts(), plan.print.clone(), plan.marks());
        }
        r.clone()
    };
    plan.scan(&r);
    *lock(&job.plan) = Some(plan.clone());
    // Only what is on the list may stay when the program is killed.
    _ = core.save(false);
    new.keep().map_err(why)?;
    Ok(folder)
}

/// One connection: fetches one piece after the other until none is left or something breaks.
pub async fn worker(
    core: &Core,
    job: &Job,
    plan: &Plan,
    folder: &Path,
    me: &Arc<Part>,
    first: At,
    mut stop: Stop,
) -> Result<(), Fault> {
    let mut next = Some(first);
    while let Some(at) = next {
        let r = tokio::select! {
            biased;
            _ = &mut stop => Err(Fault::Stopped),
            r = fetch(core, job, plan, folder, me, at) => r,
        };
        plan.release(at, r == Err(Fault::Stopped));
        r?;
        next = if me.last.load(Relaxed) { None } else { plan.claim(me) };
    }
    Ok(())
}

/// Requests a piece and accepts only what can be it. True: it may also be a few words.
async fn ask(core: &Core, job: &Job, plan: &Plan, p: &Piece) -> Result<(Response, bool), Fault> {
    let url = p.url.as_ref().ok_or(Fault::Changed)?;
    let mut h = HeaderMap::new();
    if let Some((a, b)) = p.range {
        let v = HeaderValue::from_str(&format!("bytes={a}-{}", b.saturating_sub(1)));
        h.insert(header::RANGE, v.map_err(|_| Fault::Changed)?);
    }
    let (r, facts) = match core.http.get(url, &job.who, h).await {
        // The range is inside the file that the list is about, so the file must be another one now.
        Err(Fault::Status(416)) => return Err(Fault::Changed),
        r => r?,
    };
    // For the number of connections to this host.
    *lock(&job.direct) = Some(r.url().clone());
    if facts.page {
        return Err(Fault::Denied(200));
    }
    if facts.packed {
        return Err(Fault::Fatal(http::packed()));
    }
    let part = facts.range.filter(|_| r.status() == 206);
    if let (Some(n), Some((_, _, size))) = (p.whole, part) {
        plan.check(n, Whole::new(size, &facts))?;
    }
    let words = facts.text && facts.length.is_none_or(|l| l < http::SHORT);
    let fits = match (p.range, part) {
        (Some((a, b)), Some((s, e, _))) => (a, b) == (s, e),
        // The range is all of the file.
        (Some((a, b)), _) => r.status() != 206 && a == 0 && facts.length == Some(b),
        (None, _) => r.status() != 206,
    };
    match fits {
        true => Ok((r, words)),
        false if words => Err(Fault::Busy(None)),
        false => Err(plan.odd()),
    }
}

/// Fetches one piece into its own file.
async fn fetch(core: &Core, job: &Job, plan: &Plan, folder: &Path, me: &Part, at: At) -> Result<(), Fault> {
    let p = plan.piece(at).ok_or(Fault::Changed)?;
    let (mut r, words) = ask(core, job, plan, p).await?;
    if let Some(l) = r.content_length() {
        p.size.store(l, Relaxed);
    }
    let path = piece_file(folder, at);
    let tmp = path.with_added_extension("tmp");
    let full = |e: io::Error| Fault::Fatal(file::why(&e, folder, plan.size().unwrap_or(0).saturating_sub(plan.done())));
    let (mut file, mut buf) = (None, Vec::new());
    while let Some(c) = chunk(&mut r).await? {
        let mut c = c.as_ref();
        if words && p.got() == 0 && c.iter().all(|b| b.is_ascii_graphic() || b.is_ascii_whitespace()) {
            return Err(Fault::Busy(None));
        }
        while !c.is_empty() {
            let n = pass(core, job, c.len()).await;
            for count in [&p.got, &me.got, &job.traffic] {
                count.fetch_add(n as u64, Relaxed);
            }
            buf.extend_from_slice(&c[..n]);
            c = &c[n..];
        }
        if buf.len() >= MIB as usize {
            me.on_disk(|| write(&mut file, &tmp, &mut buf)).map_err(full)?;
        }
    }
    let got = p.got();
    if p.range.is_some_and(|(a, b)| b - a != got) {
        return Err(Fault::Dropped);
    }
    me.on_disk(|| {
        write(&mut file, &tmp, &mut buf)?;
        if let Some(f) = file.take() {
            // shortcut: one flush for each piece, 600 a second at best. Flush several at once when
            // videos with smaller pieces than that turn up.
            os::flush(&f)?;
        }
        file::replace(&tmp, &path)
    })
    .map_err(full)?;
    p.set(Some(got));
    me.kept.fetch_add(got.max(1), Relaxed);
    Ok(())
}

fn write(file: &mut Option<File>, path: &Path, buf: &mut Vec<u8>) -> io::Result<()> {
    if file.is_none() {
        *file = Some(File::create(path)?);
    }
    if let Some(f) = file {
        f.write_all(buf)?;
    }
    buf.clear();
    Ok(())
}

// Joining

/// The joined file and its size, when an earlier run got that far.
pub fn joined(r: &Rec) -> Option<(PathBuf, u64)> {
    let s = r.stream.as_ref()?;
    let path = r.part_file.as_ref()?.join(s.file());
    let there = s.joined.is_some() && file::is(&path, s.joined.as_deref()).unwrap_or(false);
    there.then(|| fs::metadata(&path).ok()).flatten().map(|m| (path, m.len()))
}

async fn join(core: &Arc<Core>, job: &Arc<Job>, stop: &mut Stop) -> End {
    job.speed.store(0, Relaxed);
    job.set_eta(None);
    job.set_state(State::Checking);
    let left = Arc::new(AtomicBool::new(false));
    let (c, j, l) = (core.clone(), job.clone(), left.clone());
    let folder = {
        let r = lock(&job.rec);
        r.part_file.clone().zip(r.file.clone())
    };
    let done = blocking(move || {
        let r = join_now(&c, &j, &l);
        if l.load(Relaxed) {
            // Thrown away since? It could not go while this thread was in it.
            let old = lock(&c.trash).iter().find(|t| Some(*t) == folder.as_ref()).cloned();
            c.empty(old.as_slice());
        }
        r
    });
    // A disk that does not answer must not hold up Pause and Cancel.
    let too_long = async {
        _ = stop.await;
        sleep(GIVE_UP).await;
    };
    tokio::select! {
        biased;
        r = done => match r {
            Ok(()) => End::Done,
            Err(_) if job.quit.load(Relaxed) != 0 => End::Stopped,
            Err(why) => End::Failed(why),
        },
        _ = too_long => {
            // Under the lock, so that it changes nothing in the record from now on.
            let _r = lock(&job.rec);
            left.store(true, Relaxed);
            End::Stopped
        }
    }
}

/// Pieces to one file for each track, tracks to one video. Everything is still there when it is
/// stopped or fails at any point. `left`: nobody waits for this any more.
fn join_now(core: &Core, job: &Job, left: &AtomicBool) -> Result<(), Why> {
    let quit = || left.load(Relaxed) || job.quit.load(Relaxed) != 0;
    // One that nobody waits for may still be writing to the same files.
    let _one = lock(&job.joining);
    if quit() {
        return Err(Why::Dropped);
    }
    let r = lock(&job.rec).clone();
    let (Some(folder), Some(s)) = (&r.part_file, &r.stream) else { return Err(crate::inside()) };
    if joined(&r).is_some() {
        return Ok(());
    }
    let total = lock(&job.plan).as_ref().map_or(0, |p| p.done());
    // So all of these names stay in our folder, also when nobody waits for this thread any more and the same
    // video is fetched again.
    let _held = file::hold(folder, r.file.as_deref()).map_err(|e| file::why(&e, folder, total))?;
    // The tracks, and then the video, exist next to what they are made from.
    enough_space(folder, total)?;
    let why = |e: io::Error| file::why(&e, folder, total);
    let track = |t: usize| folder.join(format!("track{t}"));
    for (t, &count) in s.counts.iter().enumerate() {
        let pieces = || (0..count).map(|n| piece_file(folder, (t, n)));
        if !track(t).exists() {
            let tmp = track(t).with_added_extension("tmp");
            let all: Vec<_> = pieces().collect();
            put_together(&all, s.marks.get(t).map_or(&[], |m| m), &tmp, &quit).map_err(why)?;
            file::replace(&tmp, &track(t)).map_err(why)?;
        }
        pieces().for_each(|p| _ = fs::remove_file(p));
    }
    let tracks: Vec<PathBuf> = (0..s.counts.len()).map(track).collect();
    let new = folder.join(s.file().replace("joined", "new"));
    #[cfg(feature = "hooks")]
    crate::hooks::hang(folder);
    media::join_unless(&quit, &tracks, &new).map_err(|e| match e {
        Error::Io(e) => why(e),
        e => refused(e).why(),
    })?;
    let done = || {
        let f = File::options().write(true).open(&new)?;
        os::flush(&f)?;
        let (path, id) = (folder.join(s.file()), file::id(&new)?);
        file::replace(&new, &path)?;
        Ok((id, f.metadata()?.len()))
    };
    let (id, size) = done().map_err(why)?;
    {
        let mut r = lock(&job.rec);
        if left.load(Relaxed) {
            return Err(Why::Dropped);
        }
        r.size = Some(size);
        if let Some(s) = &mut r.stream {
            s.joined = Some(id);
        }
    }
    let (r, plan) = (lock(&job.rec).clone(), lock(&job.plan).clone());
    if let Some(p) = plan {
        p.scan(&r);
    }
    // First the record: without it nobody knows that the joined file is complete.
    if core.save(false).is_ok() {
        tracks.iter().for_each(|t| _ = fs::remove_file(t));
    }
    Ok(())
}

fn put_together(
    pieces: &[PathBuf],
    marks: &[(usize, String)],
    to: &Path,
    quit: &dyn Fn() -> bool,
) -> io::Result<()> {
    let (mut out, mut n) = (File::create(to)?, 0);
    // Virus scanners look at every new file when it is opened, which takes far longer than reading
    // it. They can look at several at once.
    for some in pieces.chunks(READERS) {
        let read = |p: &PathBuf| {
            let (mut f, mut start) = (File::open(p)?, vec![]);
            Read::by_ref(&mut f).take(CUT).read_to_end(&mut start)?;
            io::Result::Ok((f, start))
        };
        let ready: Vec<_> = thread::scope(|s| {
            let all: Vec<_> = some.iter().map(|p| s.spawn(move || read(p))).collect();
            all.into_iter().map(|t| t.join()).collect()
        });
        for r in ready {
            let (rest, start) = r.map_err(|_| io::ErrorKind::Other)??;
            for (_, mark) in marks.iter().filter(|m| m.0 == n) {
                out.write_all(mark.as_bytes())?;
            }
            n += 1;
            out.write_all(&start)?;
            append(&mut out, rest, quit)?;
        }
    }
    os::flush(&out)
}

fn append(out: &mut File, mut from: File, quit: &dyn Fn() -> bool) -> io::Result<()> {
    let mut buf = vec![0; 1 << 16];
    loop {
        if quit() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        match from.read(&mut buf)? {
            0 => return Ok(()),
            n => out.write_all(&buf[..n])?,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::file::tests::Temp;

    fn plan(counts: &[usize], seconds: f64, rate: Option<f64>) -> Plan {
        let piece = |n| Piece::new(Some(http::link(&format!("http://a/{n}")).unwrap()), None);
        let track = |n: &usize| Track { seconds, pieces: (0..*n).map(piece).collect(), ..Track::default() };
        Plan::new(counts.iter().map(track).collect(), rate)
    }

    #[test]
    fn names_follow_the_quality() {
        let mut s = Stream { sound: vec![false, true], ..Stream::default() };
        for (name, want) in [("a", "a.mp4"), ("a.MP4", "a.mp4"), ("a.m4a", "a.mp4"), ("Mr. X", "Mr. X.mp4"), ("é", "é.mp4")] {
            assert_eq!(s.name(name), want);
        }
        s.choice = 1;
        assert_eq!((s.name("a.mp4").as_str(), s.file().as_str()), ("a.m4a", "joined.m4a"));
        for name in ["0-0", "12-345.tmp", "track1", "track0.tmp", "joined.mp4", "new.m4a", "new.mp4.tmp"] {
            assert!(ours(name), "{name}");
        }
        for name in ["2024-10-01", "1-", "-1", "track", "track1.mp4", "joined", "notes.txt", "a-1", "Thumbs.db", ".tmp"] {
            assert!(!ours(name), "{name}");
        }
    }

    #[test]
    fn pieces_are_given_out_once() {
        let p = plan(&[2, 1], 10.0, None);
        let me = Part::new(0, UNKNOWN, 0);
        assert_eq!([p.claim(&me), p.claim(&me)], [Some((0, 0)), Some((0, 1))]);
        // Stopped: next again. Failed: after all others.
        p.release((0, 0), true);
        p.release((0, 1), false);
        assert_eq!([p.claim(&me), p.claim(&me), p.claim(&me), p.claim(&me)], [Some((0, 0)), Some((1, 0)), Some((0, 1)), None]);
        p.piece((0, 0)).unwrap().set(Some(5));
        p.release((0, 0), false);
        assert_eq!((p.claim(&me), p.kept(), p.complete()), (None, 1, false));
    }

    #[test]
    fn size_is_a_guess_until_it_is_known() {
        // 10 s at 100 KB/s, of which sound is 16 KB/s
        let p = plan(&[10, 5], 10.0, Some(100_000.0));
        assert_eq!(p.size(), Some(1_000_000));
        // The pieces turn out half as large as the list says.
        for n in 0..9 {
            p.piece((0, n)).unwrap().set(Some(42_000));
        }
        assert!((590_000..620_000).contains(&p.size().unwrap()), "{:?}", p.size());
        p.all().for_each(|x| x.set(Some(7)));
        assert_eq!((p.size(), p.done(), p.complete()), (Some(105), 105, true));
        assert_eq!(plan(&[3], 0.0, None).size(), None);
        let (parts, live) = p.view(p.size());
        assert_eq!((parts.len(), parts[7].end, live), (8, 105, 0));
        assert!(parts.windows(2).all(|w| w[0].end == w[1].start));
        // Fewer pieces than stretches
        assert_eq!(plan(&[3], 10.0, Some(1000.0)).view(Some(10_000)).0.len(), 3);
    }

    #[test]
    fn marks_stand_before_their_pieces() {
        let t = Temp::new();
        let pieces: Vec<_> = (0..20).map(|n| piece_file(&t.0, (0, n))).collect();
        pieces.iter().enumerate().for_each(|(n, p)| fs::write(p, format!("{n},")).unwrap());
        let mark = |n: usize| (n, format!("\0\0<{n}>"));
        // As they come back from `downloads.json`; a list from before has none.
        let s = Stream { counts: vec![20], marks: vec![vec![mark(0), mark(17)]], ..Stream::default() };
        let mut saved = serde_json::to_value(&s).unwrap();
        let s: Stream = serde_json::from_value(saved.clone()).unwrap();
        let to = t.0.join("track0");
        put_together(&pieces, &s.marks[0], &to, &|| false).unwrap();
        let got = fs::read_to_string(&to).unwrap();
        assert!(got.starts_with("\0\0<0>0,1,2,") && got.ends_with(",16,\0\0<17>17,18,19,"), "{got:?}");
        saved.as_object_mut().unwrap().remove("marks");
        assert!(serde_json::from_value::<Stream>(saved).unwrap().marks.is_empty());
    }

    #[test]
    fn the_folder_tells_what_is_there() {
        let t = Temp::new();
        let ((folder, id), new) = file::new_folder(&t.0, "a.mp4", &|_| true).unwrap();
        new.keep().unwrap();
        for (name, len) in [("0-0", 10), ("0-2", 30), ("0-1.tmp", 5), ("track1", 40), ("0-9", 1), ("notes.txt", 9)] {
            fs::write(folder.join(name), vec![0; len]).unwrap();
        }
        let stream = Stream { counts: vec![3, 2], ..Stream::default() };
        let mut r = Rec { part_file: Some(folder.clone()), file: Some(id.clone()), stream: Some(stream), ..Rec::blank() };
        let p = Plan::from_disk(&r).unwrap();
        assert_eq!((p.kept(), p.done(), p.complete()), (4, 80, false));
        assert_eq!(p.claim(&Part::new(0, UNKNOWN, 0)), Some((0, 1)));
        // Another folder of that name is not ours.
        r.file = Some("1:2".into());
        assert_eq!(Plan::from_disk(&r).unwrap().kept(), 0);
        file::discard(&folder, r.file.as_deref(), &false.into());
        assert!(folder.join("0-0").exists());
        // What is not ours stays.
        file::discard(&folder, Some(&id), &false.into());
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
        fs::remove_file(folder.join("notes.txt")).unwrap();
        file::discard(&folder, Some(&id), &false.into());
        assert!(!folder.exists());
    }
}
