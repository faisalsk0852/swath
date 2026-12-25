//! One download: what is saved about it, and its parts while connections fill them.
use crate::{
    file::PartFile,
    http::{Facts, Who},
    limit::Limiter,
    lock,
    video::{Plan, Stream},
};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering::Relaxed},
    },
};
use swath_core::{Download, Id, State, Why};
use swath_media::Quality;

pub const MIB: u64 = 1 << 20;
/// The end of a file whose size the server did not tell.
pub const UNKNOWN: u64 = u64::MAX;
const NO_ETA: u64 = u64::MAX;
/// Bytes a part must have to be halved right at the start, when nobody knows yet how fast it is.
const AT_ONCE: u64 = 16 * MIB;

/// A file or folder and its id, see `file::id`.
pub type At = (PathBuf, String);

/// What the person wants when the work that is still going on has ended.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Then {
    Pause,
    Wait,
    Remove,
    /// As `Remove`, and a file that is complete by then goes to the Recycle Bin.
    Delete,
}

impl Then {
    /// Nothing changes that any more.
    pub fn ends(self) -> bool {
        matches!(self, Then::Remove | Then::Delete)
    }
}

/// One download in `downloads.json`. No cookies here: this goes to disk.
#[derive(Clone, Serialize, Deserialize)]
pub struct Rec {
    pub id: Id,
    pub url: String,
    pub name: String,
    pub dir: PathBuf,
    pub state: State,
    /// Smaller numbers start first.
    pub order: i64,
    pub size: Option<u64>,
    pub etag: Option<String>,
    pub modified: Option<String>,
    pub ranges: Option<bool>,
    pub part_file: Option<PathBuf>,
    /// Which file on disk is ours, see `file::id`: the partial one, later the finished one.
    /// Its path alone proves nothing, another file can have the name by now.
    pub file: Option<String>,
    /// A copy on its way to another drive. After a crash this tells what it is.
    #[serde(default)]
    pub copy: Option<At>,
    /// `Core::save` writes down what comes of it.
    #[serde(skip)]
    pub then: Option<Then>,
    /// (start, end, done), filled in when saving.
    pub parts: Vec<(u64, u64, u64)>,
    pub added: u64,
    pub finished: Option<u64>,
    pub active_ms: u64,
    pub limit_mbps: Option<u32>,
    pub saved: bool,
    /// See `Download::carry_on`.
    #[serde(default = "yes")]
    pub carry_on: bool,
    pub browser: Option<String>,
    pub referrer: Option<String>,
    pub user_agent: Option<String>,
    #[serde(default)]
    pub page: Option<String>,
    /// Asked for with the button on a video.
    #[serde(default)]
    pub video: bool,
    /// A video that comes in pieces. `part_file` is their folder then.
    #[serde(default)]
    pub stream: Option<Stream>,
}

fn yes() -> bool {
    true
}

impl Rec {
    /// What a new download starts with.
    pub fn blank() -> Rec {
        Rec {
            id: 0,
            url: String::new(),
            name: String::new(),
            dir: PathBuf::new(),
            state: State::Waiting,
            order: 0,
            size: None,
            etag: None,
            modified: None,
            ranges: None,
            part_file: None,
            file: None,
            copy: None,
            then: None,
            parts: vec![],
            added: 0,
            finished: None,
            active_ms: 0,
            limit_mbps: None,
            saved: false,
            carry_on: true,
            browser: None,
            referrer: None,
            user_agent: None,
            page: None,
            video: false,
            stream: None,
        }
    }

    /// The finished file has a new place.
    pub fn now_at(&mut self, (path, id): At) {
        (self.file, self.copy) = (Some(id), None);
        if let (Some(dir), Some(name)) = (path.parent(), path.file_name()) {
            (self.dir, self.name) = (dir.into(), name.to_string_lossy().into_owned());
        }
    }

    /// Takes what a download that starts from zero or goes has on disk.
    pub fn leftovers(&mut self) -> Vec<At> {
        let part = self.part_file.take().and_then(|p| Some((p, self.file.take()?)));
        part.into_iter().chain(self.copy.take()).collect()
    }

    pub fn validator(&self) -> Option<&str> {
        validator(&self.etag, &self.modified)
    }

    pub fn can_resume(&self) -> Option<bool> {
        if self.stream.is_some() {
            return Some(true);
        }
        self.ranges.map(|r| r && self.size.is_some() && self.validator().is_some())
    }

    /// Is this answer about the file we have parts of? None: the server does not say.
    pub fn same_file(&self, f: &Facts) -> Option<bool> {
        same_file((&self.etag, &self.modified), (&f.etag, &f.modified))
    }
}

/// Something the server repeats for the same file and changes with it. For `If-Range`.
pub fn validator<'a>(etag: &'a Option<String>, modified: &'a Option<String>) -> Option<&'a str> {
    etag.as_deref().filter(|e| e.starts_with('"')).or(modified.as_deref())
}

type Marks<'a> = (&'a Option<String>, &'a Option<String>);

/// Compares `ETag` and `Last-Modified` of two answers. None: they do not tell.
pub fn same_file((etag, modified): Marks, (new_etag, new_modified): Marks) -> Option<bool> {
    let plain = |e: &str| e.trim_start_matches("W/").to_string();
    if let (Some(a), Some(b)) = (etag, new_etag) {
        if plain(a) != plain(b) {
            return Some(false);
        }
        if a.starts_with('"') {
            return Some(true);
        }
    }
    modified.as_ref().zip(new_modified.as_ref()).map(|(a, b)| a == b)
}

/// One stretch of the file. Connections only touch the counters; the lock is taken once per MiB.
pub struct Part {
    pub start: u64,
    /// Exclusive. Changes only while `claimed` is locked.
    end: AtomicU64,
    /// Up to here the connection may write; `split` takes only from behind it.
    claimed: Mutex<u64>,
    /// Bytes received, and bytes written to the file, counted from `start`.
    pub got: AtomicU64,
    pub kept: AtomicU64,
    pub speed: AtomicU64,
    pub live: AtomicBool,
    /// Waiting for the disk right now, so that nothing arrives is not the server's fault.
    pub writing: AtomicBool,
    /// The connection ends with the piece that it is fetching.
    pub last: AtomicBool,
}

impl Part {
    pub fn new(start: u64, end: u64, done: u64) -> Arc<Part> {
        Arc::new(Part {
            start,
            end: AtomicU64::new(end),
            claimed: Mutex::new(start + done),
            got: AtomicU64::new(done),
            kept: AtomicU64::new(done),
            speed: AtomicU64::new(0),
            live: AtomicBool::new(false),
            writing: AtomicBool::new(false),
            last: AtomicBool::new(false),
        })
    }

    /// Work on the disk, on this thread: handing each MiB to another one cost a third of the speed of
    /// a fast connection. Tokio moves its other work away meanwhile, so a slow disk holds up nobody.
    pub fn on_disk<T>(&self, work: impl FnOnce() -> T) -> T {
        self.writing.store(true, Relaxed);
        let done = tokio::task::block_in_place(work);
        self.writing.store(false, Relaxed);
        done
    }

    pub fn end(&self) -> u64 {
        self.end.load(Relaxed)
    }
    pub fn kept(&self) -> u64 {
        self.kept.load(Relaxed)
    }
    pub fn got(&self) -> u64 {
        self.got.load(Relaxed)
    }
    pub fn live(&self) -> bool {
        self.live.load(Relaxed)
    }
    pub fn full(&self) -> bool {
        self.start + self.kept() == self.end()
    }
    /// Bytes still to be received.
    pub fn left(&self) -> u64 {
        (self.end() - self.start).saturating_sub(self.got())
    }

    /// Reserves up to 1 MiB for the connection on this part; 0 at the end.
    pub fn claim(&self) -> u64 {
        let mut at = lock(&self.claimed);
        let n = (self.end() - *at).min(MIB);
        *at += n;
        n
    }

    /// Cuts off the back half. None when a half would be under 1 MiB.
    pub fn split(&self) -> Option<Arc<Part>> {
        let at = lock(&self.claimed);
        let (end, left) = (self.end(), self.end() - *at);
        if end == UNKNOWN || left < 2 * MIB {
            return None;
        }
        let middle = *at + left / 2;
        self.end.store(middle, Relaxed);
        Some(Part::new(middle, end, 0))
    }

    /// After a connection: what was received but not written has to come again.
    pub fn rewind(&self) {
        let mut at = lock(&self.claimed);
        *at = self.start + self.kept();
        self.got.store(self.kept(), Relaxed);
        self.speed.store(0, Relaxed);
        self.live.store(false, Relaxed);
    }

    /// The server ended a file of unknown size here.
    pub fn end_here(&self) {
        let _at = lock(&self.claimed);
        self.end.store(self.start + self.got(), Relaxed);
    }
}

/// (start, end, done)
fn spans(parts: &[Arc<Part>]) -> Vec<(u64, u64, u64)> {
    parts.iter().map(|p| (p.start, p.end(), p.kept())).collect()
}

/// Joins finished neighbours, so that the list stays about as long as there are connections.
pub fn merge(parts: &mut Vec<Arc<Part>>) {
    let done = |p: &Part| p.full() && !p.live();
    let mut out: Vec<Arc<Part>> = Vec::with_capacity(parts.len());
    for p in parts.drain(..) {
        match out.last_mut() {
            Some(l) if done(l) && done(&p) => *l = Part::new(l.start, p.end(), p.end() - l.start),
            _ => out.push(p),
        }
    }
    *parts = out;
}

/// Halves the longest part again and again, for up to `most` connections that start together.
pub fn cut(parts: &mut Vec<Arc<Part>>, most: usize) {
    while parts.len() < most {
        let longest = parts.iter().enumerate().max_by_key(|(_, p)| p.left()).filter(|(_, p)| p.left() >= AT_ONCE);
        let Some((i, half)) = longest.and_then(|(i, p)| Some((i, p.split()?))) else { return };
        parts.insert(i + 1, half);
    }
}

/// The first part that nobody works on. When `cut` made more of them than the server takes connections, it gets
/// its neighbours too, up to a fair share: each new request is one that a strict server may refuse.
pub fn unclaimed(parts: &mut Vec<Arc<Part>>, most: usize) -> Option<Arc<Part>> {
    let n = parts.iter().position(|p| !p.live() && !p.full())?;
    let fair = parts.iter().map(|p| p.left()).sum::<u64>() / most as u64;
    let new = |p: &Part| !p.live() && p.kept() == 0;
    while n + 1 < parts.len() && new(&parts[n]) && new(&parts[n + 1]) && parts[n + 1].end() - parts[n].start <= fair / 8 * 9 {
        let next = parts.remove(n + 1);
        parts[n] = Part::new(parts[n].start, next.end(), 0);
    }
    Some(parts[n].clone())
}

/// Parts from disk, or None when they cannot be right. After a crash each one steps back a bit,
/// but not when there was nothing left to write: complete is saved only after the last flush.
fn restore(saved: &[(u64, u64, u64)], size: Option<u64>, crashed: bool) -> Option<Vec<Arc<Part>>> {
    let mut at = 0;
    for &(start, end, done) in saved {
        if start != at || end < start || done > end - start {
            return None;
        }
        at = end;
    }
    let complete = saved.iter().all(|&(s, e, d)| d == e - s);
    let back = if crashed && !complete { MIB } else { 0 };
    (size == Some(at)).then(|| saved.iter().map(|&(s, e, d)| Part::new(s, e, d.saturating_sub(back))).collect())
}

/// Lock order: `rec`, `plan`, `parts`, `file`, `flushed`.
pub struct Job {
    pub id: Id,
    pub rec: Mutex<Rec>,
    pub parts: Mutex<Vec<Arc<Part>>>,
    pub who: Who,
    pub limit: Limiter,
    /// Open while connections write to it.
    pub file: Mutex<Option<Arc<PartFile>>>,
    /// The parts as they were when their data last reached the disk for sure.
    pub flushed: Mutex<Vec<(u64, u64, u64)>>,
    /// Of a video in pieces: what there is to choose from, and the pieces of the chosen quality.
    pub qualities: Mutex<Option<Arc<Vec<Quality>>>>,
    pub plan: Mutex<Option<Arc<Plan>>>,
    /// Held while the pieces are joined.
    pub joining: Mutex<()>,
    /// Where redirects led the last time. The next request goes there first.
    pub direct: Mutex<Option<Url>>,
    /// All bytes received since the start, for measuring speed.
    pub traffic: AtomicU64,
    pub speed: AtomicU64,
    pub eta: AtomicU64,
    /// Attempts in a row that brought nothing.
    pub fails: AtomicU32,
    /// All parts were fetched since the last pause, so an equal size is enough to go on.
    pub unbroken: AtomicBool,
    /// The server's answers to range requests were useless; ask for the whole file.
    pub whole: AtomicBool,
    /// Not 0: give up a long copy. A Windows BOOL.
    pub quit: AtomicI32,
}

impl Job {
    pub fn new(mut rec: Rec, who: Who, crashed: bool) -> Job {
        let parts = restore(&std::mem::take(&mut rec.parts), rec.size, crashed).unwrap_or_default();
        Job {
            id: rec.id,
            qualities: Mutex::new(None),
            plan: Mutex::new(Plan::from_disk(&rec).map(Arc::new)),
            joining: Mutex::new(()),
            limit: Limiter::new(rec.limit_mbps.map(per_second)),
            rec: Mutex::new(rec),
            who,
            file: Mutex::new(None),
            flushed: Mutex::new(spans(&parts)),
            direct: Mutex::new(None),
            traffic: AtomicU64::new(0),
            speed: AtomicU64::new(0),
            eta: AtomicU64::new(NO_ETA),
            fails: AtomicU32::new(0),
            unbroken: AtomicBool::new(false),
            whole: AtomicBool::new(false),
            quit: AtomicI32::new(0),
            parts: Mutex::new(parts),
        }
    }

    pub fn state(&self) -> State {
        lock(&self.rec).state.clone()
    }
    /// Finished is for good: the file is the person's now, and fetching it again could overwrite their work.
    pub fn set_state(&self, s: State) {
        let mut r = lock(&self.rec);
        if r.state != State::Finished {
            r.state = s;
        }
    }
    pub fn set_eta(&self, secs: Option<u64>) {
        self.eta.store(secs.unwrap_or(NO_ETA), Relaxed);
    }

    /// Every byte is in the partial file, or every piece in the folder.
    pub fn complete(&self) -> bool {
        if let Some(p) = &*lock(&self.plan) {
            return p.complete();
        }
        let parts = lock(&self.parts);
        !parts.is_empty() && parts.iter().all(|p| p.full())
    }

    /// Brings the data to the disk, so that the next record may count it. Can take seconds.
    pub fn flush(&self) {
        let Some(f) = lock(&self.file).clone() else { return };
        let now = spans(&lock(&self.parts));
        let done = f.flush();
        let file = lock(&self.file);
        // Meanwhile the download may have started again from zero, in another file.
        if done.is_ok() && file.as_ref().is_some_and(|n| Arc::ptr_eq(n, &f)) {
            *lock(&self.flushed) = now;
        }
    }

    /// The record for `downloads.json`, counting only data that is on the disk for sure.
    pub fn record(&self) -> Rec {
        let r = lock(&self.rec);
        let mut parts = spans(&lock(&self.parts));
        if lock(&self.file).is_some() {
            parts = lock(&self.flushed).clone();
        }
        let mut r = Rec { parts, ..r.clone() };
        if let (Some(s), Some(p)) = (&mut r.stream, &*lock(&self.plan)) {
            s.wholes = p.wholes();
        }
        r
    }

    /// Ends a run. When the data cannot reach the disk, the progress goes back to where it did.
    pub fn close(&self) -> Result<(), Why> {
        let Some(f) = lock(&self.file).clone() else { return Ok(()) };
        let done = f.flush();
        let r = lock(&self.rec);
        let mut parts = lock(&self.parts);
        // Not before the flush: without a file, a record counts everything.
        *lock(&self.file) = None;
        let mut flushed = lock(&self.flushed);
        match done {
            Ok(()) => *flushed = spans(&parts),
            Err(e) => {
                *parts = restore(&flushed, r.size, false).unwrap_or_default();
                return Err(crate::file::why(&e, &r.dir, 0));
            }
        }
        Ok(())
    }

    pub fn view(&self) -> Download {
        let r = lock(&self.rec);
        let parts = lock(&self.parts);
        let finished = r.state == State::Finished;
        let plan = lock(&self.plan).clone().filter(|_| r.stream.is_some());
        let got = || plan.as_ref().map_or_else(|| parts.iter().map(|p| p.got()).sum(), |p| p.done());
        let done = if finished { r.size.unwrap_or(0) } else { got() };
        let view = |p: &Arc<Part>| {
            let done = p.got();
            let end = if p.end() == UNKNOWN { p.start + done.max(1) } else { p.end() };
            swath_core::Part { start: p.start, end, done, speed: p.speed.load(Relaxed), live: p.live() }
        };
        let of_file = || (parts.iter().map(view).collect(), parts.iter().filter(|p| p.live()).count() as u32);
        let (parts, connections) = plan.as_ref().map_or_else(of_file, |p| p.view(r.size));
        Download {
            id: r.id,
            name: r.name.clone(),
            url: r.url.clone(),
            host: Url::parse(r.page.as_ref().unwrap_or(&r.url)).ok().and_then(|u| u.host_str().map(Into::into)).unwrap_or_default(),
            dir: r.dir.clone(),
            size: r.size,
            done,
            state: r.state.clone(),
            speed: self.speed.load(Relaxed),
            eta_secs: Some(self.eta.load(Relaxed)).filter(|e| *e != NO_ETA),
            parts: if done == 0 || finished { vec![] } else { parts },
            connections,
            can_resume: r.can_resume(),
            added: r.added,
            finished: r.finished,
            active_secs: r.active_ms / 1000,
            limit_mbps: r.limit_mbps,
            saved: r.saved,
            carry_on: r.carry_on,
            browser: r.browser.clone(),
            choices: r.stream.as_ref().map_or(vec![], |s| s.choices.clone()),
            choice: r.stream.as_ref().map_or(0, |s| s.choice),
        }
    }
}

pub fn per_second(mbps: u32) -> u64 {
    mbps.max(1) as u64 * 125_000
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_never_touches_claimed_bytes() {
        let p = Part::new(0, 10 * MIB, 0);
        assert_eq!(p.claim(), MIB);
        let q = p.split().unwrap();
        assert_eq!((p.end(), q.start, q.end()), (MIB + 9 * MIB / 2, MIB + 9 * MIB / 2, 10 * MIB));
        let mut sum = MIB;
        loop {
            match p.claim() {
                0 => break,
                n => sum += n,
            }
        }
        assert_eq!(sum, p.end());
        // Halves of at least 1 MiB
        assert!(Part::new(0, 2 * MIB - 1, 0).split().is_none());
        assert!(Part::new(0, 2 * MIB, 0).split().is_some());
        assert!(Part::new(0, UNKNOWN, 0).split().is_none());
    }

    #[test]
    fn cut_as_the_size_is_worth() {
        let cut = |size, most| {
            let mut parts = vec![Part::new(0, size, 0)];
            super::cut(&mut parts, most);
            assert!(parts.windows(2).all(|w| w[0].end() == w[1].start) && parts.last().unwrap().end() == size);
            (parts.len(), parts.iter().map(|p| p.left()).min().unwrap())
        };
        assert_eq!(cut(300_000_000, 32), (32, 300_000_000 / 32));
        assert_eq!(cut(300_000_000, 4), (4, 75_000_000));
        assert_eq!(cut(2000 * MIB, 20).0, 20);
        // A small file is not worth many.
        assert_eq!([0, 1, 16 * MIB - 1, 16 * MIB, 40 * MIB].map(|size| cut(size, 32).0), [1, 1, 1, 2, 4]);
        assert_eq!(cut(UNKNOWN, 32).0, 1);
    }

    #[test]
    fn a_broken_connection_keeps_only_written_bytes() {
        let p = Part::new(100, 100 + 4 * MIB, 0);
        p.claim();
        p.got.store(5000, Relaxed);
        p.kept.store(3000, Relaxed);
        p.rewind();
        assert_eq!((p.got(), p.left()), (3000, 4 * MIB - 3000));
        assert_eq!(p.claim(), MIB);
        assert_eq!(*lock(&p.claimed), 100 + 3000 + MIB);
    }

    #[test]
    fn finished_neighbours_become_one() {
        let p = |s, e, d| Part::new(s, e, d);
        let mut v = vec![p(0, 10, 10), p(10, 20, 10), p(20, 30, 5), p(30, 40, 10), p(40, 50, 10)];
        merge(&mut v);
        assert_eq!(spans(&v), [(0, 20, 20), (20, 30, 5), (30, 50, 20)]);
    }

    #[test]
    fn a_server_with_few_connections_gets_long_parts() {
        let mut v = vec![Part::new(0, 300_000_000, 0)];
        cut(&mut v, 32);
        // The first ones go on, the others were refused.
        v[..4].iter().for_each(|p| p.live.store(true, Relaxed));
        assert_eq!(unclaimed(&mut v.clone(), 32).unwrap().left(), 300_000_000 / 32);
        v[..4].iter().for_each(|p| p.got.store(p.left(), Relaxed));
        for _ in 0..4 {
            let p = unclaimed(&mut v, 4).unwrap();
            assert_eq!(p.left(), 300_000_000 / 32 * 7);
            p.live.store(true, Relaxed);
        }
        assert!(unclaimed(&mut v, 4).is_none() && v.windows(2).all(|w| w[0].end() == w[1].start));
        // What has begun stays as it is.
        let mut v = [(0, 10, 0), (10, 20, 1), (20, 30, 0)].map(|(s, e, d)| Part::new(s, e, d)).to_vec();
        assert_eq!((unclaimed(&mut v, 1).unwrap().end(), v.len()), (10, 3));
    }

    #[test]
    fn crash_steps_back_and_nonsense_is_dropped() {
        let saved = [(0, 3 * MIB, 2 * MIB), (3 * MIB, 5 * MIB, 10)];
        let size = Some(5 * MIB);
        assert_eq!(spans(&restore(&saved, size, false).unwrap()), saved);
        assert_eq!(spans(&restore(&saved, size, true).unwrap()), [(0, 3 * MIB, MIB), (3 * MIB, 5 * MIB, 0)]);
        let complete = [(0, 3 * MIB, 3 * MIB), (3 * MIB, 5 * MIB, 2 * MIB)];
        assert_eq!(spans(&restore(&complete, size, true).unwrap()), complete);
        assert!(restore(&saved, None, false).is_none());
        assert!(restore(&saved, Some(6 * MIB), false).is_none());
        assert!(restore(&[(0, 5, 6)], Some(5), false).is_none());
        assert!(restore(&[(0, 5, 5), (6, 9, 0)], Some(9), false).is_none());
    }

    #[test]
    fn a_record_counts_only_flushed_data() {
        let t = crate::file::tests::Temp::new();
        let job = Job::new(Rec { size: Some(10), ..Rec::blank() }, Who::default(), false);
        let open = |name| Arc::new(crate::file::tests::made(&t.0, name, Some(10), &|_| true).unwrap().0);
        let counted = || job.record().parts.iter().map(|p| p.2).sum::<u64>();
        *lock(&job.parts) = vec![Part::new(0, 10, 0)];
        *lock(&job.file) = Some(open("a.bin"));
        lock(&job.parts)[0].kept.store(4, Relaxed);
        assert_eq!(counted(), 0);
        job.flush();
        assert_eq!(counted(), 4);
        lock(&job.parts)[0].kept.store(10, Relaxed);
        assert_eq!(counted(), 4);
        job.close().unwrap();
        assert_eq!(counted(), 10);
    }

    #[test]
    fn same_file_needs_proof() {
        let facts = |e: Option<&str>, m: Option<&str>| Facts {
            etag: e.map(Into::into),
            modified: m.map(Into::into),
            ..Default::default()
        };
        let same = |e, m, e2, m2| {
            let mut r = Rec::blank();
            (r.etag, r.modified) = (facts(e, m).etag, facts(e, m).modified);
            r.same_file(&facts(e2, m2))
        };
        let (a, b, day, next) = (Some("\"a\""), Some("\"b\""), Some("Mon"), Some("Tue"));
        assert_eq!(same(a, None, a, None), Some(true));
        assert_eq!(same(a, day, b, day), Some(false));
        assert_eq!(same(a, day, None, day), Some(true));
        assert_eq!(same(a, day, None, next), Some(false));
        assert_eq!(same(a, None, None, None), None);
        // A weak ETag can show a difference, never sameness.
        assert_eq!(same(Some("W/\"a\""), None, Some("W/\"a\""), None), None);
        assert_eq!(same(Some("W/\"a\""), None, Some("W/\"b\""), None), Some(false));
        assert_eq!(same(Some("W/\"a\""), day, Some("W/\"a\""), next), Some(false));
    }
}
