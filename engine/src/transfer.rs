//! One run of one download: opens connections, gives them parts, and decides when to stop.
use crate::{
    Core, blocking,
    connection::{Answer, connection, first_bytes},
    file::{self, PartFile},
    http::{self, Fault, Probe, SHORT},
    inside,
    job::{At, Job, MIB, Part, UNKNOWN, cut, merge, unclaimed},
    lock,
    ramp::{Ramp, Rate, Smooth, TICK},
    video::{self, Plan, worker},
};
use reqwest::Url;
use std::{
    collections::HashMap,
    io,
    path::Path,
    sync::{Arc, atomic::Ordering::Relaxed},
    time::{Duration, Instant},
};
use swath_core::{MAX_CONNECTIONS, State, Why};
use tokio::{
    sync::oneshot,
    task::{JoinError, JoinHandle, JoinSet, spawn_blocking},
    time::{MissedTickBehavior, interval},
};

const SECOND: Duration = Duration::from_secs(1);
/// An attempt that brought this much was worth it, so the next one starts at once.
const ENOUGH: u64 = 64 * 1024;
/// Seconds of work a part must have left before another connection takes half of it.
const WORTH_SPLITTING: u64 = 3;

pub enum End {
    Done,
    Stopped,
    Retry(Duration, Why),
    Failed(Why),
}

pub type Stop = oneshot::Receiver<()>;

pub async fn run(core: Arc<Core>, job: Arc<Job>, first: Option<Probe>, mut stop: Stop) -> End {
    job.set_state(State::Connecting);
    let video = lock(&job.rec).stream.is_some();
    let end = match video {
        true => video::work(&core, &job, &mut stop).await,
        false => work(&core, &job, first, &mut stop).await,
    };
    job.speed.store(0, Relaxed);
    job.set_eta(None);
    if matches!(end, End::Done) {
        job.set_state(State::Checking);
    }
    let j = job.clone();
    match blocking(move || j.close()).await {
        Err(why) if !matches!(end, End::Failed(_)) => End::Failed(why),
        _ => end,
    }
}

async fn work(core: &Arc<Core>, job: &Arc<Job>, mut first: Option<Probe>, stop: &mut Stop) -> End {
    loop {
        let (c, j) = (core.clone(), job.clone());
        let fresh = first.is_some();
        let old = match blocking(move || if fresh { Ok(None) } else { reopen(&c, &j) }).await {
            Ok(f) => f,
            Err(why) => return End::Failed(why),
        };
        let mut keep = None;
        let (file, answer) = match old {
            Some(_) if job.complete() => return End::Done,
            Some(f) => (f, None),
            None => {
                let p = match first.take() {
                    Some(p) => p,
                    None => {
                        let rec = lock(&job.rec).clone();
                        let (url, known) = (rec.url, rec.size);
                        let whole = job.whole.load(Relaxed);
                        let ask = async { core.http.probe(&http::link(&url)?, &job.who, None, whole).await };
                        let p = tokio::select! {
                            _ = &mut *stop => return End::Stopped,
                            p = ask => p,
                        };
                        match p {
                            Ok(p) if p.facts.page && !http::page_name(&url) => return End::Failed(Why::LinkExpired),
                            // Words, where there used to be a real file.
                            Ok(p) if p.facts.text && p.size < Some(SHORT) && p.size.is_some() && known >= Some(SHORT) => {
                                return later_or_never(core, job, Fault::Busy(None));
                            }
                            Ok(p) => p,
                            Err(f) => return later_or_never(core, job, f),
                        }
                    }
                };
                let (c, j) = (core.clone(), job.clone());
                let (facts, size, ranges, took) = (p.facts, p.size, p.ranges, p.took);
                *lock(&job.direct) = Some(p.answer.url().clone());
                match blocking(move || begin(&c, &j, facts, size, ranges)).await {
                    Ok((f, new)) => {
                        // Only what is on the list may stay when the program is killed. The connections do not wait for that.
                        let c = core.clone();
                        keep = Some(spawn_blocking(move || {
                            _ = c.save(false);
                            new.keep()
                        }));
                        (f, Some((Answer(p.answer, vec![]), took)))
                    }
                    Err(why) => return End::Failed(why),
                }
            }
        };
        *lock(&job.file) = Some(file.clone());
        job.unbroken.store(true, Relaxed);
        let end = Transfer::new(core, job, Work::File(file)).go(answer, stop).await;
        if let Some(keep) = keep
            && let Err(e) = keep.await.expect("a disk task panicked")
        {
            return End::Failed(file::why(&e, &lock(&job.rec).dir, 0));
        }
        if let Some(end) = end {
            return end;
        }
        // Ranges turned out not to work: once more from the start, as one stream.
        job.whole.store(true, Relaxed);
        let (c, j) = (core.clone(), job.clone());
        blocking(move || forget(&c, &j)).await;
    }
}

/// Nothing is left running: try again later, or give up.
pub fn later_or_never(core: &Core, job: &Job, f: Fault) -> End {
    let why = match f {
        // The link worked when it was added.
        Fault::Denied(_) => Why::LinkExpired,
        Fault::NoHost => Why::Dropped,
        _ => f.why(),
    };
    let asked = match f {
        Fault::Stopped => return End::Stopped,
        Fault::Offline => return End::Retry(5 * SECOND, why),
        Fault::Denied(_) | Fault::Changed | Fault::Fatal(_) | Fault::NoRange => return End::Failed(why),
        Fault::Status(c) if c != 408 && (400..500).contains(&c) => return End::Failed(why),
        Fault::Busy(wait) => wait,
        _ => None,
    };
    let fails = job.fails.fetch_add(1, Relaxed) + 1;
    if fails > core.settings().retries {
        return End::Failed(why);
    }
    End::Retry(asked.unwrap_or(backoff(fails)).max(SECOND), why)
}

/// 1, 2, 4 seconds and so on, at most a minute.
fn backoff(fails: u32) -> Duration {
    SECOND * (1 << (fails.max(1) - 1).min(6)).min(60)
}

// Files. These block.

/// The partial file of an earlier run, or None when this run has to start from zero.
fn reopen(core: &Core, job: &Job) -> Result<Option<Arc<PartFile>>, Why> {
    let r = lock(&job.rec).clone();
    let Some(mut path) = r.part_file.clone() else { return Ok(None) };
    let same = r.can_resume() == Some(true) || (r.ranges == Some(true) && job.unbroken.load(Relaxed));
    let started = !lock(&job.parts).is_empty();
    if let (true, Some(size)) = (job.complete() || (started && same), r.size) {
        let left = lock(&job.parts).iter().map(|p| p.left()).sum::<u64>();
        let why = |e: &io::Error| file::why(e, &r.dir, left);
        let ours = match file::is(&path, r.file.as_deref()) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(why(&e)),
            r => r.unwrap_or(false),
        };
        if ours && path.parent() != Some(&r.dir) {
            // The person chose another folder since the last run. After a kill the list tells where to look.
            _ = core.save(false);
            let name = r.name.clone() + ".swathpart";
            let (to, id) = core.place(job, &path, &r.dir, &name, false).map_err(|e| why(&e))?;
            path = to;
            {
                let mut r = lock(&job.rec);
                (r.part_file, r.file, r.copy) = (Some(path.clone()), Some(id), None);
            }
            _ = core.save(false);
        }
        match PartFile::open(&path, size) {
            // Another file has the name now. It stays, and this download makes a new one.
            Ok(_) if !ours => {}
            Ok(f) => {
                enough_space(&r.dir, left)?;
                return Ok(Some(Arc::new(f)));
            }
            // Deleted, or cut by someone.
            Err(e) if matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::InvalidData) => {}
            Err(e) => return Err(why(&e)),
        }
    }
    file::plugged_in(&path)?;
    forget(core, job);
    Ok(None)
}

/// Makes the partial file for a download that starts from zero. It goes with the program until `New::keep`.
fn begin(core: &Core, job: &Job, facts: http::Facts, size: Option<u64>, ranges: bool) -> Result<(Arc<PartFile>, file::New), Why> {
    let (dir, name) = {
        let r = lock(&job.rec);
        (r.dir.clone(), r.name.clone())
    };
    let why = |e: io::Error| file::why(&e, &dir, size.unwrap_or(0));
    std::fs::create_dir_all(&dir).map_err(why)?;
    enough_space(&dir, size.unwrap_or(0))?;
    let (f, path, new) = PartFile::create(&dir, &name, size, &|p| core.free(job.id, p)).map_err(why)?;
    let id = f.id().inspect_err(|_| _ = std::fs::remove_file(&path)).map_err(why)?;
    {
        let mut r = lock(&job.rec);
        (r.size, r.ranges, r.part_file, r.file) = (size, Some(ranges), Some(path), Some(id));
        (r.etag, r.modified) = (facts.etag, facts.modified);
        *lock(&job.parts) = vec![Part::new(0, size.unwrap_or(UNKNOWN), 0)];
        lock(&job.flushed).clear();
    }
    Ok((Arc::new(f), new))
}

pub fn enough_space(dir: &Path, bytes: u64) -> Result<(), Why> {
    // shortcut: other running downloads are not counted, so several that fit only one by one can all fail.
    // Add up what they still need when that turns up in practice.
    match file::free_space(dir) {
        Some(free) if free < bytes => Err(Why::DiskFull { need: bytes - free }),
        _ => Ok(()),
    }
}

/// Throws away the partial file or the pieces; the next run starts from zero.
pub fn forget(core: &Core, job: &Job) {
    let old = {
        let mut r = lock(&job.rec);
        let mut parts = lock(&job.parts);
        parts.clear();
        (r.etag, r.modified) = (None, None);
        r.stream.iter_mut().for_each(|s| s.reset());
        core.throw_away(&mut r)
    };
    *lock(&job.file) = None;
    lock(&job.flushed).clear();
    if !old.is_empty() {
        // First the record: after a crash the old progress must not meet a new file of this name.
        _ = core.save(false);
        core.empty(&old);
    }
}

/// Gives the finished file its real name. Returns where it is and its id.
pub fn finish(core: &Core, job: &Job) -> Result<At, Why> {
    let r = lock(&job.rec).clone();
    let size = r.size.unwrap_or(0);
    let go = || {
        let part = r.part_file.as_deref().ok_or(io::ErrorKind::NotFound)?;
        // Of a video the joined file in the folder of pieces.
        let video = r.stream.as_ref().map(|s| (part.join(s.file()), s.joined.as_deref()));
        let (path, id) = video.as_ref().map_or((part, r.file.as_deref()), |(p, id)| (p, *id));
        if !file::is(path, id)? {
            return Err(io::Error::other("another program replaced the partial file"));
        }
        std::thread::scope(|s| {
            // After a crash between the rename and the next save, `Checking` tells where the file went.
            s.spawn(|| core.save(false));
            PartFile::open(path, size)?.finish(size)
        })?;
        file::mark_from_web(path, &r.url);
        let replace = core.settings().if_exists == swath_core::IfExists::Replace;
        let placed = core.place(job, path, &r.dir, &r.name, replace)?;
        if video.is_some() {
            // Only the leftovers in the folder of pieces.
            core.empty(&core.throw_away(&mut r.clone()));
        }
        Ok(placed)
    };
    go().map_err(|e: io::Error| file::why(&e, &r.dir, size))
}

// Connections

struct Conn {
    part: Arc<Part>,
    /// Where the part ended and how much it had when this connection started.
    end: u64,
    had: u64,
    began: Instant,
    /// When it last brought something.
    seen: Instant,
    /// Began with an answer that was there already.
    given: bool,
    /// The only one when it started.
    lone: bool,
    /// Asked the address behind the redirects, not the link itself.
    direct: bool,
    /// Dropping it ends the connection.
    stop: Option<oneshot::Sender<()>>,
    rate: Rate,
    slow: Option<Instant>,
}

impl Conn {
    /// Has it brought anything yet? Before that it may wait in a line at the server.
    fn flows(&self) -> bool {
        self.part.got() > self.had
    }

    /// A piece of a video starts again from zero, so not when much of it is there.
    fn cheap(&self) -> bool {
        self.part.got().saturating_sub(self.part.kept()) <= 4 * MIB
    }
}

/// What the connections fill.
pub enum Work {
    File(Arc<PartFile>),
    /// Of a video, and their folder.
    Pieces(Arc<Plan>, Arc<Path>),
}

enum Next {
    Go,
    FromZero,
    End(End),
}

pub struct Transfer<'a> {
    core: &'a Arc<Core>,
    job: &'a Arc<Job>,
    work: Work,
    ranges: bool,
    /// This run started from zero, so starting over costs only what it brought.
    pub fresh: bool,
    tasks: JoinSet<(u32, Result<(), Fault>)>,
    conns: HashMap<u32, Conn>,
    next: u32,
    ramp: Ramp,
    total: Rate,
    smooth: Smooth,
    /// No new connections before this moment.
    hold: Option<(Instant, Why)>,
    /// Failures in a row while other connections went on.
    strikes: u32,
    /// Fewer connections for a while, after trouble that was not the server's wish.
    fewer: Option<(Instant, usize)>,
    halved: Instant,
    /// How many were open then, less those that have been refused since.
    accepted: usize,
    /// The server answers ranges with other things than parts.
    no_more: bool,
    /// When the newest connection began that brought something, and when anything came at all.
    served: Instant,
    alive: Instant,
    /// How long the last answers of this server took to begin.
    waits: Vec<Duration>,
    /// Twice as long after each attempt to replace a quiet connection that did not help.
    patience: u32,
    /// Asks for what a quiet connection does not bring: its number, from where in the file, and since when.
    spare: JoinSet<Result<Answer, Fault>>,
    quiet: Option<(u32, u64, Instant)>,
    /// The spare's answer, until the quiet connection has ended.
    heir: Option<(u32, u64, Answer)>,
    /// What one connection brings when no limit is in its way, and since when none is.
    each: u64,
    free: Option<Instant>,
    /// When a connection last broke in the middle.
    broke: Option<Instant>,
    /// What the server said about pieces that it no longer has under these links.
    expired: Option<Fault>,
    /// The newest flush of the last moments.
    flush: Option<JoinHandle<()>>,
}

impl<'a> Transfer<'a> {
    pub fn new(core: &'a Arc<Core>, job: &'a Arc<Job>, work: Work) -> Self {
        let now = Instant::now();
        Transfer {
            core,
            job,
            ranges: matches!(work, Work::Pieces(..)) || lock(&job.rec).ranges == Some(true),
            work,
            fresh: false,
            tasks: JoinSet::new(),
            conns: HashMap::new(),
            next: 0,
            ramp: Ramp::default(),
            total: Rate::new(now, job.traffic.load(Relaxed)),
            smooth: Smooth::default(),
            hold: None,
            strikes: 0,
            fewer: None,
            halved: now,
            accepted: 0,
            no_more: false,
            served: now,
            alive: now,
            waits: vec![],
            patience: 1,
            spare: JoinSet::new(),
            quiet: None,
            heir: None,
            each: 0,
            free: None,
            broke: None,
            expired: None,
            flush: None,
        }
    }

    /// None: start again from zero, without ranges.
    pub async fn go(mut self, first: Option<(Answer, Duration)>, stop: &mut Stop) -> Option<End> {
        self.fresh |= first.is_some();
        let (mut answer, took) = first.unzip();
        self.waits.extend(took);
        if answer.is_some() && self.core.limit.rate().or(self.job.limit.rate()).is_none() {
            // Step by step costs over a second when each connection is slow.
            // shortcut: that fewer would do as well is never found out. Try with fewer when servers mind so many.
            let most = self.most();
            let mut parts = lock(&self.job.parts);
            cut(&mut parts, most);
            self.ramp = Ramp::from(parts.len());
        }
        let mut tick = interval(TICK);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            self.open(answer.take());
            if self.conns.is_empty() {
                match &self.work {
                    Work::File(_) if self.job.complete() => {
                        let total = lock(&self.job.parts).last().map(|p| p.end());
                        lock(&self.job.rec).size = total;
                        return Some(End::Done);
                    }
                    Work::Pieces(p, _) if p.complete() => return Some(End::Done),
                    _ => {}
                }
                if let Some(f) = self.expired {
                    return Some(later_or_never(self.core, self.job, f));
                }
                let wait = self.hold.as_ref().map_or(Duration::ZERO, |h| h.0.saturating_duration_since(Instant::now()));
                if wait > SECOND / 2 {
                    return self.hold.map(|(_, why)| End::Retry(wait, why));
                }
            }
            let next = tokio::select! {
                biased;
                _ = &mut *stop => Next::End(End::Stopped),
                Some(r) = self.tasks.join_next() => self.ended(r),
                Some(r) = self.spare.join_next() => {
                    self.take_over(r);
                    Next::Go
                }
                _ = tick.tick() => {
                    self.measure();
                    Next::Go
                }
            };
            if !matches!(next, Next::Go) {
                // Every connection writes out what it has before it ends.
                self.conns.clear();
                while self.tasks.join_next().await.is_some() {}
                return if let Next::End(end) = next { Some(end) } else { None };
            }
        }
    }

    /// As many connections as may run now.
    fn most(&self) -> usize {
        if !self.ranges {
            return 1;
        }
        let max = self.core.settings().max_connections.clamp(1, MAX_CONNECTIONS) as usize;
        let host = self.host_cap().unwrap_or(max);
        let fewer = self.fewer.filter(|(until, _)| Instant::now() < *until).map_or(max, |f| f.1);
        max.min(host).min(fewer)
    }

    fn host(&self) -> String {
        let url = lock(&self.job.direct).clone().or_else(|| Url::parse(&lock(&self.job.rec).url).ok());
        url.map(|u| format!("{}:{}", u.host_str().unwrap_or_default(), u.port_or_known_default().unwrap_or(0)))
            .unwrap_or_default()
    }

    fn host_cap(&self) -> Option<usize> {
        let host = self.host();
        lock(&self.core.hosts).get(&host).copied()
    }

    fn open(&mut self, mut answer: Option<Answer>) {
        if self.hold.as_ref().is_some_and(|(until, _)| Instant::now() < *until) {
            return;
        }
        self.hold = None;
        let most = self.ramp.target.min(self.most()).saturating_sub(self.spare.len());
        while self.conns.len() < most && !(self.no_more && !self.conns.is_empty()) {
            let next = match &self.work {
                Work::File(_) => self.next_part().map(|p| (p, None)),
                Work::Pieces(plan, _) => {
                    // Counts what this connection brings, over all its pieces.
                    let part = Part::new(0, UNKNOWN, 0);
                    plan.claim(&part).map(|at| (part, Some(at)))
                }
            };
            let Some((part, at)) = next else { return self.unstick() };
            self.connect(part, at, answer.take());
        }
    }

    /// All work is given out, and a connection that is stuck would hold up the end: another one asks for
    /// its bytes as well. One that only waits in a line at the server comes before those that began later.
    fn unstick(&mut self) {
        if !self.spare.is_empty() || self.heir.is_some() {
            return;
        }
        let now = Instant::now();
        let limited = self.core.limit.rate().or(self.job.limit.rate()).is_some();
        self.waits.sort();
        // Some servers need that long for each answer.
        let usual = self.waits.get(self.waits.len() / 2).copied().unwrap_or_default();
        let patience = (2 * usual).max(2 * SECOND) * self.patience * if limited { 3 } else { 1 };
        let (served, silent) = (self.served, now - self.alive >= SECOND);
        let stuck = |(_, c): &(&u32, &mut Conn)| {
            let passed_over = c.flows() || served >= c.began + SECOND || silent;
            c.stop.is_some() && now - c.seen >= patience && passed_over && c.cheap()
        };
        let Some((n, c)) = self.conns.iter_mut().filter(stuck).min_by_key(|(_, c)| c.seen) else { return };
        if matches!(self.work, Work::Pieces(..)) {
            // A piece is small, so it starts again. Perhaps the server needs that long.
            c.stop = None;
            self.patience *= 2;
            return;
        }
        let (core, job, part) = (self.core.clone(), self.job.clone(), c.part.clone());
        let (at, direct) = (part.start + part.got(), lock(&job.direct).clone());
        self.quiet = Some((*n, at, now));
        self.spare.spawn(async move { first_bytes(&core, &job, &part, at, direct).await });
    }

    /// The spare has an answer. The quiet connection ends only now, and only if it is still quiet.
    fn take_over(&mut self, r: Result<Result<Answer, Fault>, JoinError>) {
        let Some((n, at, _)) = self.quiet.take() else { return };
        match (r, self.conns.get_mut(&n)) {
            (Ok(Ok(answer)), Some(c)) if c.part.start + c.part.got() == at => {
                c.stop = None;
                self.heir = Some((n, at, answer));
                self.patience = 1;
            }
            _ => self.patience *= 2,
        }
    }

    /// A part nobody works on, else the back half of the one with the longest time left.
    fn next_part(&self) -> Option<Arc<Part>> {
        let most = self.most();
        let mut parts = lock(&self.job.parts);
        if let Some(p) = unclaimed(&mut parts, most) {
            return Some(p);
        }
        let speeds: Vec<u64> = parts.iter().filter(|p| p.live()).map(|p| p.speed.load(Relaxed)).collect();
        let known = speeds.iter().filter(|s| **s > 0).count() as u64;
        let mean = speeds.iter().sum::<u64>().checked_div(known)?;
        let speed = |p: &Part| match p.got() {
            0 => mean, // only just started
            _ => p.speed.load(Relaxed).max(mean / 4),
        };
        let time = |p: &Part| p.left() / speed(p).max(1);
        let (i, longest) = parts.iter().enumerate().filter(|(_, p)| p.live()).max_by_key(|(_, p)| time(p))?;
        if time(longest) < WORTH_SPLITTING {
            return None;
        }
        // Under the lock, so that nobody sees one half without the other.
        let half = longest.split()?;
        parts.insert(i + 1, half.clone());
        Some(half)
    }

    fn connect(&mut self, part: Arc<Part>, at: Option<video::At>, answer: Option<Answer>) {
        part.live.store(true, Relaxed);
        let (tx, rx) = oneshot::channel();
        let direct = lock(&self.job.direct).clone().filter(|_| at.is_none());
        let now = Instant::now();
        let conn = Conn {
            part: part.clone(),
            end: part.end(),
            had: part.kept(),
            began: now,
            seen: now,
            given: answer.is_some(),
            lone: self.conns.is_empty(),
            direct: direct.is_some(),
            stop: Some(tx),
            rate: Rate::new(now, part.got()),
            slow: None,
        };
        let n = self.next;
        self.next += 1;
        self.conns.insert(n, conn);
        let (core, job) = (self.core.clone(), self.job.clone());
        match (&self.work, at) {
            (Work::Pieces(plan, folder), Some(at)) => {
                let (plan, folder) = (plan.clone(), folder.clone());
                self.tasks.spawn(async move { (n, worker(&core, &job, &plan, &folder, &part, at, rx).await) });
            }
            (Work::File(file), _) => {
                let file = file.clone();
                self.tasks.spawn(async move {
                    let r = connection(&core, &job, &part, file, direct, answer, rx).await;
                    part.rewind();
                    (n, r)
                });
            }
            (Work::Pieces(..), None) => unreachable!("open() claims a piece first"),
        }
    }

    fn ended(&mut self, r: Result<(u32, Result<(), Fault>), JoinError>) -> Next {
        let Some((number, conn, result)) = r.ok().and_then(|(n, r)| Some((n, self.conns.remove(&n)?, r))) else {
            return Next::End(End::Failed(inside()));
        };
        merge(&mut lock(&self.job.parts));
        let moved = conn.part.kept() - conn.had;
        if matches!(result, Err(Fault::Dropped)) && moved > 0 {
            self.broke = Some(Instant::now());
        }
        let pieces = matches!(self.work, Work::Pieces(..));
        // Without ranges the next attempt starts from zero, so nothing was gained.
        let gained = self.ranges && moved >= if pieces { 1 } else { ENOUGH };
        if gained || (self.ranges && result.is_ok()) {
            self.job.fails.store(0, Relaxed);
            self.strikes = 0;
        }
        let alone = self.conns.is_empty();
        // Would one stream do instead of parts?
        let whole = match &self.work {
            Work::File(_) => true,
            Work::Pieces(p, _) => p.cut(),
        };
        // Some servers forbid what is one connection too many, also when one of them has only just ended.
        // The link is bad when the first one of a run gets that.
        let crowded = (!conn.lone || self.total.moved) && matches!(result, Err(Fault::Denied(_)));
        let expired = conn.direct && matches!(result, Err(Fault::Denied(_) | Fault::Status(404)));
        if expired {
            // The address behind the link has expired; the link itself may lead to a new one.
            *lock(&self.job.direct) = None;
        }
        if pieces && let Err(f @ (Fault::Denied(_) | Fault::Status(404))) = &result {
            // When nobody gets any further, the list may have new links.
            self.expired = Some(f.clone());
        }
        if let Some((_, at, answer)) = self.heir.take_if(|h| h.0 == number)
            && matches!(result, Err(Fault::Stopped))
            && conn.part.start + conn.part.kept() == at
        {
            self.connect(conn.part, None, Some(answer));
            return Next::Go;
        }
        match result {
            Ok(()) | Err(Fault::Stopped) => {
                // The server notices late that we hung up; a strict one would refuse the next request.
                // An answer that was there already may go on beyond the part.
                if (conn.given || conn.end != conn.part.end()) && (self.host_cap().is_some() || self.fewer.is_some()) {
                    self.wait(Duration::from_millis(250), Why::ServerBusy);
                }
            }
            // Several computers can answer for one name, each with its own idea of the file.
            // One answer for all of it fits together, and when the file is new it is the right one too.
            Err(Fault::Changed) if self.fresh && whole => return Next::FromZero,
            Err(f @ (Fault::Fatal(_) | Fault::Changed)) => return Next::End(later_or_never(self.core, self.job, f)),
            Err(_) if expired && !crowded => {}
            Err(Fault::Dropped) if gained => {}
            Err(Fault::NoRange) if alone && whole => return Next::FromZero,
            Err(f) if alone && !crowded => return Next::End(later_or_never(self.core, self.job, f)),
            // The others go on, so this is no reason to stop, only to ask for less.
            Err(Fault::NoRange) => self.no_more = true,
            Err(f) => {
                if let Fault::Busy(Some(asked)) = f {
                    self.wait(asked.max(SECOND), f.why());
                }
                // Connections that were opened together fail together. That counts once.
                if conn.began >= self.halved {
                    self.strikes += 1;
                    self.wait(backoff(self.strikes), if crowded { Why::ServerBusy } else { f.why() });
                    (self.halved, self.accepted) = (Instant::now(), self.conns.len());
                    self.cap(&f, self.accepted.div_ceil(2));
                } else if moved == 0 && !self.gone() && matches!(f, Fault::Busy(_) | Fault::Refused | Fault::Denied(_)) {
                    // But when the server took fewer than half of them, it allows only those.
                    self.accepted = self.accepted.saturating_sub(1);
                    self.cap(&f, self.accepted);
                }
            }
        }
        Next::Go
    }

    fn wait(&mut self, d: Duration, why: Why) {
        let until = Instant::now() + d;
        if self.hold.as_ref().is_none_or(|h| h.0 < until) {
            self.hold = Some((until, why));
        }
    }

    /// Running connections broke as well: the server or the line was gone, and nobody counted connections.
    fn gone(&self) -> bool {
        self.broke.is_some_and(|b| b.elapsed() < 10 * SECOND)
    }

    /// At most `n` connections; for this host from now on when it was the server that refused.
    fn cap(&mut self, f: &Fault, n: usize) {
        let n = n.max(1);
        match f {
            Fault::Busy(_) | Fault::Refused if !self.gone() => {
                let host = self.host();
                let mut hosts = lock(&self.core.hosts);
                let cap = hosts.entry(host).or_insert(n);
                *cap = n.min(*cap);
            }
            // Not for the whole host: an expired link looks the same as long as others still run.
            Fault::Denied(_) => self.fewer = Some((self.halved + 300 * SECOND, n)),
            _ => self.fewer = Some((self.halved + 30 * SECOND, n)),
        }
    }

    /// Ten times a second: speeds, time left, how many connections, which ones are too slow.
    fn measure(&mut self) {
        let now = Instant::now();
        let (all, own) = (self.core.limit.rate(), self.job.limit.rate());
        let limited = all.is_some() || own.is_some();
        let traffic = self.job.traffic.load(Relaxed);
        let before = self.total.last();
        self.total.push(now, traffic);
        let speed = self.total.over(SECOND);
        self.job.speed.store(speed, Relaxed);
        for c in self.conns.values_mut() {
            if c.part.got() > c.rate.last().1 {
                if !c.given && !limited && c.rate.last().1 == c.had {
                    self.waits.push(now - c.began);
                }
                (c.seen, self.alive, self.served) = (now, now, self.served.max(c.began));
            } else if c.part.writing.load(Relaxed) {
                (c.seen, self.alive) = (now, now);
            }
            c.rate.push(now, c.part.got());
            c.part.speed.store(c.rate.over(SECOND), Relaxed);
        }
        {
            let mut r = lock(&self.job.rec);
            // More than that between two ticks means that the computer slept.
            let step = (now - before.0).min(SECOND);
            r.active_ms += step.as_millis() as u64;
            if self.total.moved {
                r.state = State::Downloading;
                self.smooth.push(step.as_secs_f64(), traffic - before.1);
            }
            let left = match &self.work {
                Work::File(_) => r.size.map(|_| lock(&self.job.parts).iter().map(|p| p.left()).sum()),
                Work::Pieces(p, _) => {
                    r.size = p.size();
                    r.size.map(|s| s.saturating_sub(p.done()))
                }
            };
            self.job.set_eta(left.and_then(|l| self.smooth.eta(l)));
            // The end waits for the disk, so most of it goes there in the last moments before.
            let soon = matches!(self.work, Work::File(_)) && left.is_some_and(|l| l < speed / 2);
            if soon && self.flush.as_ref().is_none_or(|f| f.is_finished()) {
                let job = self.job.clone();
                self.flush = Some(spawn_blocking(move || job.flush()));
            }
        }

        // The spare has done its work, or nobody needs it any more.
        if self.quiet.is_some_and(|(n, _, since)| self.conns.get(&n).is_none_or(|c| c.seen > since)) {
            self.quiet = None;
            self.spare = JoinSet::new();
        }

        // More connections cannot bring more under a limit that is reached, and each one fills its buffers
        // beyond the limit: 32 of them took four times as much from the line as they were allowed.
        let reached = |limit: Option<u64>, speed: u64| limit.is_some_and(|l| speed * 10 >= l * 9);
        let reached = reached(own, speed) || reached(all, self.core.speed());
        let flowing = self.conns.values().filter(|c| c.flows()).count();
        let limit = own.into_iter().chain(all).min();
        // A short dip under a limit says nothing about the connections.
        self.free = self.free.or(Some(now)).filter(|_| !reached && limit.is_none_or(|l| speed * 10 < l * 7));
        let sure = if limited { 3 * SECOND } else { SECOND };
        if flowing > 0 && flowing == self.conns.len() && self.free.is_some_and(|f| now - f >= sure) {
            self.each = speed / flowing as u64;
        }
        if let Some(l) = limit.filter(|_| self.each > 0) {
            // A quarter more than what they need at best.
            let fill = |speed: u64| (speed * 5 / 4).div_ceil(self.each).max(1) as usize;
            // Enough for a fair share, also when the others are quicker at the moment.
            let mine = speed.clamp(all.map_or(l, |a| l.min(a / self.core.sharing())), l);
            if !reached {
                self.ramp.again(fill(l), speed);
            } else if self.conns.len() > fill(mine) {
                self.ramp.fewer(fill(mine), mine, now);
            }
        }
        let most = if reached { self.conns.len() } else { self.most() };
        self.ramp.step(flowing, &self.total, most, limited);

        // Fewer allowed since the settings changed, or the last ones brought nothing: the newest go.
        let max = self.ramp.enough().min(self.core.settings().max_connections.max(1) as usize);
        if self.conns.len() > max {
            let mut all: Vec<u32> = self.conns.keys().copied().collect();
            all.sort();
            for n in &all[max..] {
                let c = self.conns.get_mut(n).unwrap();
                match &self.work {
                    Work::File(_) => c.stop = None,
                    // Half a piece is of no use to anybody.
                    Work::Pieces(..) => c.part.last.store(true, Relaxed),
                }
            }
        }

        // Under a limit all of them are slow, and on purpose.
        if limited || flowing < 2 {
            self.conns.values_mut().for_each(|c| c.slow = None);
            return;
        }
        let mean = self.conns.values().map(|c| c.rate.over(SECOND)).sum::<u64>() / flowing as u64;
        for c in self.conns.values_mut() {
            // One that has not brought anything yet waits its turn. Asking again would only put it at the end.
            let slow = c.flows() && c.rate.over(SECOND) * 10 < mean * 3;
            c.slow = c.slow.or(Some(now)).filter(|_| slow);
            if c.slow.is_some_and(|s| now - s >= 5 * SECOND) && c.cheap() {
                c.stop = None;
            }
        }
    }
}
