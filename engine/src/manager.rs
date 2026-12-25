//! The list of downloads: commands, the waiting line, saving, and what the windows see.
use crate::{
    Core, file,
    http::{self, Probe, Who},
    inside,
    job::{At, Job, Rec, Then, per_second},
    lock, names,
    transfer::{self, End},
    video::Found,
};
use std::{
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use swath_core::*;
use tokio::{
    sync::{mpsc::UnboundedReceiver, oneshot},
    task::{JoinHandle, JoinSet, spawn_blocking},
};
use windows_sys::Win32::{Foundation::SYSTEMTIME, System::SystemInformation::GetLocalTime};

const TICK: Duration = Duration::from_millis(100);
const SAVE_EVERY: Duration = Duration::from_secs(2);
/// How long a first answer is kept for a download that may not start yet.
const KEEP_ANSWER: Duration = Duration::from_secs(60);

pub enum Msg {
    Command(Command),
    Add(Box<Add>),
    Stop(mpsc::Sender<()>),
}

/// What the first request found.
pub enum First {
    File(Probe),
    Video(Found),
}

pub struct Add {
    pub first: First,
    pub request: Request,
    pub who: Who,
    pub decided: Arc<AtomicBool>,
    pub reply: mpsc::Sender<Result<Id, Why>>,
}

struct Item {
    job: Arc<Job>,
    busy: Busy,
    /// Dropping it ends the run.
    stop: Option<oneshot::Sender<()>>,
    /// The answer to the very first request, not read yet.
    first: Option<(Probe, Instant)>,
    /// When to try again.
    due: Option<Instant>,
    /// Chosen while the file was on its way to another folder.
    move_to: Option<PathBuf>,
    /// Another quality was chosen while this one ran.
    again: bool,
    /// Who asked for it still waits for the answer.
    asked: Option<Asked>,
}

struct Asked {
    reply: mpsc::Sender<Result<Id, Why>>,
    /// Unix milliseconds. After that the browser goes on with its own copy.
    until: Option<u64>,
    browser: bool,
}

impl Asked {
    fn late(&self) -> bool {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
        self.until.is_some_and(|t| now >= t)
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Busy {
    No,
    Transfer,
    /// Moving or deleting the file.
    Files,
}

enum Out {
    Ran(End),
    /// Where the file is now, and its id.
    Placed(Result<At, Why>),
    /// Of a finished download. After an error it stays as it was.
    Moved(Result<At, Why>),
    Recycled(Result<(), Why>),
    /// Something that was thrown away.
    Gone,
    /// Is a new download in `downloads.json`?
    Listed(bool),
}

pub struct Manager {
    core: Arc<Core>,
    /// Oldest first.
    items: Vec<Item>,
    work: JoinSet<(Id, Out)>,
    wake: Box<dyn Fn() + Send + Sync>,
    woken: Instant,
    wake_due: bool,
    saving: Option<JoinHandle<()>>,
    /// When the last save started and ended.
    started: Instant,
    saved: Instant,
    closing: bool,
}

impl Manager {
    pub fn new(core: Arc<Core>, jobs: Vec<Arc<Job>>, wake: Box<dyn Fn() + Send + Sync>) -> Manager {
        Manager {
            core,
            items: jobs.into_iter().map(Item::new).collect(),
            work: JoinSet::new(),
            wake,
            woken: Instant::now(),
            wake_due: false,
            saving: None,
            started: Instant::now(),
            saved: Instant::now(),
            closing: false,
        }
    }

    pub async fn run(mut self, mut rx: UnboundedReceiver<Msg>) {
        let trash = lock(&self.core.trash).clone();
        trash.into_iter().for_each(|t| self.discard(vec![t]));
        let stopped = 'run: loop {
            let nap = self.tick();
            tokio::select! {
                m = rx.recv() => {
                    let mut m = m;
                    loop {
                        match m {
                            Some(Msg::Command(c)) => self.command(c),
                            Some(Msg::Add(a)) => self.add(*a),
                            Some(Msg::Stop(reply)) => break 'run Some(reply),
                            None => break 'run None,
                        }
                        match rx.try_recv() {
                            Ok(next) => m = Some(next),
                            Err(_) => break,
                        }
                    }
                }
                Some(r) = self.work.join_next() => if let Ok((id, out)) = r { self.ended(id, out) },
                _ = tokio::time::sleep(nap) => {}
            }
        };
        self.shut_down().await;
        // Dropping it is an answer too.
        drop(stopped);
    }

    async fn shut_down(&mut self) {
        self.closing = true;
        self.core.closing.store(true, Relaxed);
        self.items.iter_mut().for_each(|i| i.interrupt());
        // First what is known already, and what the person wants: on a busy disk the rest can take
        // longer than anyone waits.
        self.save_now(false).await;
        let saving = self.saving.take();
        let all = async {
            // Its last word would be "not a clean stop".
            if let Some(s) = saving {
                _ = s.await;
            }
            while self.items.iter().any(|i| i.busy != Busy::No || i.asked.is_some())
                && let Some(r) = self.work.join_next().await
            {
                if let Ok((id, out)) = r {
                    self.ended(id, out);
                }
            }
        };
        _ = tokio::time::timeout(Duration::from_secs(3), all).await;
        // Without a yes the browser keeps its copy.
        for n in (0..self.items.len()).rev().filter(|n| self.items[*n].asked.is_some()).collect::<Vec<_>>() {
            self.remove(n);
        }
        self.save_now(self.items.iter().all(|i| i.busy == Busy::No)).await;
        // What was thrown away. A file that somebody holds stays on the list, and the next start deletes it.
        let rest = async { while self.work.join_next().await.is_some() {} };
        if tokio::time::timeout(Duration::from_secs(1), rest).await.is_ok() && self.core.changed.load(Relaxed) {
            self.save_now(self.items.iter().all(|i| i.busy == Busy::No)).await;
        }
    }

    async fn save_now(&self, clean: bool) {
        let core = self.core.clone();
        _ = spawn_blocking(move || core.save(clean).or_else(|_| core.save(clean))).await;
    }

    /// Everything that time brings. Returns how long nothing can happen by itself.
    fn tick(&mut self) -> Duration {
        let settings = self.core.settings();
        #[cfg(not(feature = "hooks"))]
        let minute = local_minute();
        #[cfg(feature = "hooks")]
        let minute = crate::hooks::minute(&self.core.dir).unwrap_or_else(local_minute);
        self.core.limit.set(settings.limit_now(now(), minute));
        let mut nap = Duration::from_secs(1);
        for i in &mut self.items {
            i.first.take_if(|(_, at)| at.elapsed() > KEEP_ANSWER);
            if let Some(due) = i.due {
                match due.saturating_duration_since(Instant::now()) {
                    Duration::ZERO => i.wait(),
                    left => nap = nap.min(left),
                }
            }
        }
        // Long enough for the windows to show it.
        let keep = match settings.remove_finished {
            RemoveFinished::Never => None,
            RemoveFinished::AfterOneDay => Some(24 * 3600),
            RemoveFinished::AtOnce => Some(3),
        };
        if let Some(keep) = keep {
            self.remove_where(|i| lock(&i.job.rec).finished.is_some_and(|at| at + keep <= now()));
        }
        self.start_waiting(&settings);
        self.publish();
        self.save();
        if self.wake_due || self.items.iter().any(|i| i.busy != Busy::No) { nap.min(TICK) } else { nap }
    }

    pub fn publish(&mut self) {
        let downloads: Vec<Download> = self.items.iter().rev().map(|i| i.job.view()).collect();
        let new = Snapshot { speed: downloads.iter().map(|d| d.speed).sum(), limit: self.core.limit.rate(), downloads };
        let mut old = lock(&self.core.snapshot);
        if (new.speed, new.limit) != (old.speed, old.limit) || new.downloads != old.downloads {
            *old = Arc::new(new);
            self.wake_due = true;
            self.core.changed.store(true, Relaxed);
        }
        drop(old);
        if self.wake_due && self.woken.elapsed() >= TICK {
            (self.wake_due, self.woken) = (false, Instant::now());
            (self.wake)();
        }
    }

    fn save(&mut self) {
        if self.saving.as_ref().is_some_and(|s| !s.is_finished()) {
            self.saved = Instant::now();
            return;
        }
        // Flushing a file holds up writes to it, so it gets a tenth of the time at most.
        let pause = (10 * (self.saved - self.started)).clamp(SAVE_EVERY, 5 * SAVE_EVERY);
        if self.saved.elapsed() >= pause && self.core.changed.swap(false, Relaxed) {
            (self.started, self.saved) = (Instant::now(), Instant::now());
            let core = self.core.clone();
            self.saving = Some(spawn_blocking(move || {
                lock(&core.jobs).clone().iter().for_each(|j| j.flush());
                if core.save(false).is_err() {
                    core.changed.store(true, Relaxed);
                }
            }));
        }
    }

    // The line

    fn active(&self) -> usize {
        let moves_only = |i: &Item| i.busy == Busy::Files && i.job.state() != State::Checking;
        self.items.iter().filter(|i| i.busy != Busy::No && !moves_only(i)).count()
    }

    fn start_waiting(&mut self, s: &Settings) {
        let free = (s.max_active.max(1) as usize).saturating_sub(self.active());
        let mut line: Vec<(i64, usize)> = vec![];
        for (n, i) in self.items.iter().enumerate() {
            let r = lock(&i.job.rec);
            if i.busy == Busy::No && r.state == State::Waiting && (r.saved || s.start_before_save) {
                line.push((r.order, n));
            }
        }
        line.sort();
        for (place, (_, n)) in line.into_iter().enumerate() {
            if place < free {
                self.start(n);
            } else {
                // Its open answer would take a place at the server from the ones that run.
                self.items[n].first = None;
            }
        }
    }

    fn start(&mut self, n: usize) {
        let (core, i) = (self.core.clone(), &mut self.items[n]);
        let (stop, stopped) = oneshot::channel();
        (i.busy, i.stop, i.due) = (Busy::Transfer, Some(stop), None);
        i.job.quit.store(0, Relaxed);
        i.job.set_state(State::Connecting);
        let (job, first) = (i.job.clone(), i.first.take().map(|f| f.0));
        self.work.spawn(async move {
            let id = job.id;
            // A task of its own, so that a panic ends only this download.
            let r = tokio::spawn(transfer::run(core, job, first, stopped)).await;
            (id, Out::Ran(r.unwrap_or_else(|_| End::Failed(inside()))))
        });
    }

    /// To the front of the line and off. When all places are taken, the last one steps back.
    fn start_now(&mut self, n: usize) {
        let first = self.items.iter().map(|i| lock(&i.job.rec).order).min().unwrap_or(0) - 1;
        lock(&self.items[n].job.rec).order = first;
        self.items[n].wait();
        if self.active() < self.core.settings().max_active.max(1) as usize {
            return self.start(n);
        }
        let last = self.items.iter_mut().filter(|i| i.busy == Busy::Transfer && i.then().is_none());
        let last = last.filter(|i| lock(&i.job.rec).can_resume() == Some(true)).max_by_key(|i| lock(&i.job.rec).order);
        match last {
            Some(i) => i.end_run(Then::Wait),
            // Stepping back would cost them everything they have.
            None => self.start(n),
        }
    }

    // Commands

    fn add(&mut self, a: Add) {
        if a.decided.swap(true, Relaxed) {
            return;
        }
        let (r, s) = (a.request, self.core.settings());
        let asked = Asked { reply: a.reply, until: r.until, browser: r.browser.is_some() };
        if asked.late() {
            _ = asked.reply.send(Err(Why::Dropped));
            return;
        }
        let id = self.core.next_id.fetch_add(1, Relaxed);
        let mut rec = Rec { id, state: State::Waiting, order: id as i64, video: r.video, added: now(), ..Rec::blank() };
        match &a.first {
            First::File(p) => {
                (rec.name, rec.size, rec.ranges) = (p.name.clone(), p.size, Some(p.ranges));
                (rec.etag, rec.modified) = (p.facts.etag.clone(), p.facts.modified.clone());
            }
            First::Video(v) => {
                let stream = v.stream();
                (rec.name, rec.size) = (v.name(r.file_name.as_deref(), &r.url, &stream), v.plan.size());
                rec.stream = Some(stream);
            }
        }
        rec.dir = s.dir_of(s.folder_for(&rec.name));
        rec.url = r.url.trim().into();
        (rec.browser, rec.referrer, rec.user_agent) = (r.browser, r.referrer, r.user_agent);
        let job = Arc::new(Job::new(rec, a.who, false));
        let mut item = Item::new(job.clone());
        match a.first {
            First::File(p) => item.first = Some((p, Instant::now())),
            First::Video(v) => {
                *lock(&job.qualities) = Some(Arc::new(v.qualities));
                *lock(&job.plan) = Some(Arc::new(v.plan));
            }
        }
        lock(&self.core.jobs).push(job);
        self.items.push(item);
        self.start_waiting(&s);
        self.publish();
        // The browser deletes its own copy after a yes, so first the list goes to disk.
        let (n, core) = (self.items.len() - 1, self.core.clone());
        self.items[n].asked = Some(asked);
        self.files(id, move || Out::Listed(core.save(false).is_ok()));
    }

    /// The answer to `offer`, now that the download is in the list on disk, or could not get there.
    fn listed(&mut self, n: usize, on_disk: bool) {
        let i = &mut self.items[n];
        let Some(a) = i.asked.take() else { return };
        let (id, late) = (i.job.id, a.late());
        if (on_disk || !a.browser) && !late && a.reply.send(Ok(id)).is_ok() {
            return;
        }
        self.remove(n);
        _ = a.reply.send(Err(Why::Dropped));
    }

    fn command(&mut self, c: Command) {
        self.core.changed.store(true, Relaxed);
        let find = |id: Id| self.items.iter().position(|i| i.job.id == id);
        let n = match &c {
            Command::Save { id, .. }
            | Command::Later { id, .. }
            | Command::Choose { id, .. }
            | Command::Cancel(id)
            | Command::Pause(id)
            | Command::Resume(id)
            | Command::First(id)
            | Command::SetLimit { id, .. }
            | Command::CarryOn { id, .. }
            | Command::Move { id, .. }
            | Command::NewLink { id, .. }
            | Command::Remove(id)
            | Command::Delete(id) => match find(*id) {
                Some(n) => n,
                None => return,
            },
            _ => 0,
        };
        match c {
            Command::Save { dir, name, .. } => {
                self.save_to(n, dir, name);
                let first = !std::mem::replace(&mut lock(&self.items[n].job.rec).saved, true);
                if first && self.items[n].job.state() == State::Paused {
                    // It did not go on by itself after a restart. This answer starts it.
                    self.items[n].resume();
                }
                if self.items[n].busy == Busy::No && self.items[n].job.state() == State::Checking {
                    self.place(n);
                }
            }
            Command::Later { dir, .. } => {
                self.save_to(n, dir, None);
                lock(&self.items[n].job.rec).saved = true;
                self.items[n].pause();
            }
            Command::Choose { choice, .. } => self.choose(n, choice),
            // A question about a partial file can be answered when the file is complete.
            Command::Cancel(_) | Command::Delete(_) => self.delete(n),
            Command::Remove(_) => self.remove(n),
            Command::Pause(_) => self.items[n].pause(),
            Command::PauseAll => self.items.iter_mut().for_each(|i| i.pause()),
            Command::Resume(_) => match self.items[n].job.state() {
                State::Waiting | State::Retrying { .. } if self.items[n].busy == Busy::No => self.start_now(n),
                _ => self.items[n].resume(),
            },
            Command::ResumeAll => {
                for i in &mut self.items {
                    // The others need a new link or a decision.
                    let hopeless = [Why::BadLink, Why::LinkExpired, Why::NotFound, Why::FileChanged];
                    if !matches!(i.job.state(), State::Failed(w) if hopeless.contains(&w)) {
                        i.resume();
                    }
                }
            }
            Command::First(_) => {
                self.items[n].resume();
                if self.items[n].busy == Busy::No && self.items[n].job.state() == State::Waiting {
                    self.start_now(n);
                }
            }
            Command::SetLimit { mbps, .. } => {
                let job = &self.items[n].job;
                lock(&job.rec).limit_mbps = mbps;
                job.limit.set(mbps.map(per_second));
            }
            Command::CarryOn { on, .. } => lock(&self.items[n].job.rec).carry_on = on,
            Command::Move { dir, .. } => self.save_to(n, dir, None),
            Command::NewLink { url, .. } => self.items[n].new_link(url),
            Command::ClearFinished => self.remove_where(|i| i.job.state() == State::Finished),
            // Done in `Engine::send`; the next tick uses it.
            Command::SetSettings(_) => {}
        }
    }

    /// Another quality of a video. The windows see it at once, the old pieces go when nobody writes them.
    fn choose(&mut self, n: usize, choice: usize) {
        let settings = self.core.settings();
        let i = &mut self.items[n];
        if i.busy == Busy::Files || i.then().is_some_and(Then::ends) {
            // It has its name already, or it is on its way out.
            return;
        }
        {
            let mut r = lock(&i.job.rec);
            let r = &mut *r;
            let Some(s) = r.stream.as_mut().filter(|s| r.state != State::Finished && s.choice != choice) else { return };
            let Some(size) = s.choices.get(choice).map(|c| c.size) else { return };
            s.choice = choice;
            // Also for a crash before the old pieces are gone: they do not fit any more.
            s.reset();
            let name = s.name(&r.name);
            let place = |name: &str| settings.dir_of(settings.folder_for(name));
            if r.dir == place(&r.name) {
                r.dir = place(&name);
            }
            (r.name, r.size) = (name, size);
        }
        if i.busy == Busy::Transfer {
            i.again = true;
            return i.end_run(i.then().unwrap_or(Then::Wait));
        }
        self.start_over(n);
    }

    /// Throws away the pieces of the quality before.
    fn start_over(&mut self, n: usize) {
        let i = &mut self.items[n];
        i.again = false;
        *lock(&i.job.plan) = None;
        i.job.fails.store(0, Relaxed);
        if i.job.state() != State::Paused {
            i.wait();
        }
        let old = {
            let mut r = lock(&i.job.rec);
            let r = &mut *r;
            if let Some(s) = &mut r.stream {
                s.reset();
                r.size = s.choices.get(s.choice).and_then(|c| c.size);
            }
            self.core.throw_away(r)
        };
        self.discard(old);
        self.core.changed.store(true, Relaxed);
    }

    fn discard(&mut self, old: Vec<At>) {
        if !old.is_empty() {
            let core = self.core.clone();
            // Part of the work, so that a stop waits for it.
            self.files(0, move || {
                core.empty(&old);
                Out::Gone
            });
        }
    }

    /// Sets the folder and the name for a download that is not finished, moves a finished one.
    fn save_to(&mut self, n: usize, dir: PathBuf, name: Option<String>) {
        let i = &mut self.items[n];
        if i.busy == Busy::Files {
            i.move_to = Some(dir);
            return;
        }
        let mut r = lock(&i.job.rec);
        if r.state != State::Finished {
            // A full or missing drive is no longer in the way.
            if r.dir != dir && matches!(r.state, State::Failed(Why::DiskFull { .. } | Why::CannotWrite(_))) {
                r.state = State::Waiting;
            }
            r.dir = dir;
            if let Some(new) = name.as_deref().and_then(names::clean) {
                r.name = r.stream.as_ref().map_or(new.clone(), |s| s.name(&new));
            }
            return;
        }
        if r.dir == dir || self.closing {
            return;
        }
        let (from, name, id) = (r.dir.join(&r.name), r.name.clone(), r.file.clone());
        drop(r);
        let (core, job) = (self.core.clone(), i.job.clone());
        job.quit.store(0, Relaxed);
        i.busy = Busy::Files;
        let go = move || {
            untouched(&from, id.as_deref())?;
            let at = core.place(&job, &from, &dir, &name, false).map_err(|e| file::why(&e, &dir, 0))?;
            // At once, so that a crash does not leave the entry with the old place.
            lock(&job.rec).now_at(at.clone());
            _ = core.save(false);
            Ok(at)
        };
        self.files(self.items[n].job.id, move || Out::Moved(go()));
    }

    fn files(&mut self, id: Id, f: impl FnOnce() -> Out + Send + 'static) {
        self.work.spawn(async move {
            (id, spawn_blocking(f).await.unwrap_or_else(|_| Out::Placed(Err(inside()))))
        });
    }

    /// Everything is downloaded and the person has chosen a folder.
    fn place(&mut self, n: usize) {
        let (core, job) = (self.core.clone(), self.items[n].job.clone());
        job.quit.store(0, Relaxed);
        job.set_state(State::Checking);
        self.items[n].busy = Busy::Files;
        self.files(job.id, move || Out::Placed(transfer::finish(&core, &job)));
    }

    fn delete(&mut self, n: usize) {
        let i = &mut self.items[n];
        if i.busy != Busy::No {
            return i.end_run(Then::Delete);
        }
        if i.job.state() != State::Finished {
            return self.remove(n);
        }
        i.busy = Busy::Files;
        let (path, id, core) = (i.job.view().path(), lock(&i.job.rec).file.clone(), self.core.clone());
        let go = move || {
            let tries = || if core.closing.load(Relaxed) { 5 } else { 50 };
            for n in 0.. {
                if matches!(path.symlink_metadata(), Err(e) if e.kind() == io::ErrorKind::NotFound) {
                    // Deleted already, or on a drive that is not plugged in.
                    return file::plugged_in(&path);
                }
                // Each time: whoever held the file may have put another one in its place.
                untouched(&path, id.as_deref())?;
                match file::recycle(&path) {
                    Ok(()) => break,
                    // A virus scanner may hold it for a moment.
                    Err(e) if e.kind() != io::ErrorKind::Interrupted && n < tries() => thread::sleep(TICK),
                    Err(e) => return Err(Why::CannotWrite(e.to_string())),
                }
            }
            Ok(())
        };
        self.files(self.items[n].job.id, move || Out::Recycled(go()));
    }

    /// Off the list. A partial file goes with it, a finished one stays.
    fn remove(&mut self, n: usize) {
        let i = &mut self.items[n];
        if i.busy != Busy::No {
            // The file goes when somebody asked for that before.
            return i.end_run(i.then().filter(|t| t.ends()).unwrap_or(Then::Remove));
        }
        let job = self.items.remove(n).job;
        let old = {
            let mut r = lock(&job.rec);
            // For a save at this very moment.
            r.then = Some(Then::Remove);
            self.core.throw_away(&mut r)
        };
        lock(&self.core.jobs).retain(|j| j.id != job.id);
        self.core.changed.store(true, Relaxed);
        self.discard(old);
    }

    fn remove_where(&mut self, f: impl Fn(&Item) -> bool) {
        for n in (0..self.items.len()).rev() {
            if self.items[n].busy == Busy::No && f(&self.items[n]) {
                self.remove(n);
            }
        }
    }

    fn ended(&mut self, id: Id, out: Out) {
        if matches!(out, Out::Gone) {
            return;
        }
        let Some(n) = self.items.iter().position(|i| i.job.id == id) else { return };
        if let Out::Listed(on_disk) = out {
            return self.listed(n, on_disk);
        }
        let i = &mut self.items[n];
        (i.busy, i.stop) = (Busy::No, None);
        let then = lock(&i.job.rec).then.take();
        if then.is_some() {
            i.job.unbroken.store(false, Relaxed);
        }
        if i.again && !then.is_some_and(Then::ends) && !self.closing {
            if then == Some(Then::Pause) {
                i.set_paused();
            }
            return self.start_over(n);
        }
        match out {
            Out::Gone | Out::Listed(_) => {}
            Out::Recycled(Ok(())) => return self.remove(n),
            Out::Moved(Ok(at)) => lock(&i.job.rec).now_at(at),
            Out::Moved(Err(why)) | Out::Recycled(Err(why)) => {
                if then.is_none() && !self.closing {
                    lock(&self.core.refused).push((id, why));
                    self.wake_due = true;
                }
            }
            Out::Placed(Ok(at)) => {
                let mut r = lock(&i.job.rec);
                r.now_at(at);
                lock(&i.job.parts).clear();
                (r.state, r.finished, r.part_file) = (State::Finished, Some(now()), None);
            }
            _ if then.is_some_and(Then::ends) => {}
            Out::Ran(End::Done) if !self.closing => {
                // Unsaved it stays like this until the person has chosen a folder.
                if lock(&i.job.rec).saved {
                    return self.place(n);
                }
            }
            _ if then == Some(Then::Pause) => i.set_paused(),
            // Stopped half-way, not failed. The next start carries on.
            Out::Placed(Err(_)) | Out::Ran(End::Failed(_) | End::Done) if self.closing => {}
            Out::Placed(Err(why)) | Out::Ran(End::Failed(why)) if then.is_none() => i.job.set_state(State::Failed(why)),
            Out::Ran(End::Retry(wait, why)) if then.is_none() => {
                i.due = Some(Instant::now() + wait);
                let at = now() + wait.as_secs_f64().ceil() as u64;
                i.job.set_state(State::Retrying { at, why });
            }
            _ => i.wait(),
        }
        match then {
            Some(Then::Remove) => return self.remove(n),
            Some(Then::Delete) => return self.delete(n),
            _ => {}
        }
        if let Some(dir) = self.items[n].move_to.take() {
            self.save_to(n, dir, None);
        }
    }
}

impl Item {
    fn new(job: Arc<Job>) -> Item {
        Item { job, busy: Busy::No, stop: None, first: None, due: None, move_to: None, again: false, asked: None }
    }

    fn interrupt(&mut self) {
        self.stop = None;
        self.job.quit.store(1, Relaxed);
    }

    fn then(&self) -> Option<Then> {
        lock(&self.job.rec).then
    }

    fn end_run(&mut self, then: Then) {
        lock(&self.job.rec).then = Some(then);
        self.interrupt();
    }

    fn set_paused(&mut self) {
        self.due = None;
        self.job.unbroken.store(false, Relaxed);
        self.job.set_state(State::Paused);
    }

    fn wait(&mut self) {
        self.due = None;
        self.job.set_state(State::Waiting);
    }

    fn pause(&mut self) {
        match (self.busy, self.job.state()) {
            // The second one is a long copy to another drive. When it is done all the same, that is fine too.
            (Busy::Transfer, _) | (Busy::Files, State::Checking) if !self.then().is_some_and(Then::ends) => {
                self.end_run(Then::Pause)
            }
            (Busy::No, State::Waiting | State::Retrying { .. }) => self.set_paused(),
            // Complete, but `Later` was the answer.
            (Busy::No, State::Checking) if lock(&self.job.rec).saved => self.set_paused(),
            _ => {}
        }
    }

    /// Back in line.
    fn resume(&mut self) {
        if self.busy != Busy::No {
            if self.then() == Some(Then::Pause) {
                self.end_run(Then::Wait);
            }
            return;
        }
        match self.job.state() {
            State::Failed(why) => {
                // A video asks for its list again.
                *lock(&self.job.qualities) = None;
                if why == Why::FileChanged {
                    // Without these the next run starts from zero.
                    let mut r = lock(&self.job.rec);
                    (r.etag, r.modified) = (None, None);
                    r.stream.iter_mut().for_each(|s| s.reset());
                    self.job.unbroken.store(false, Relaxed);
                }
            }
            State::Paused | State::Retrying { .. } => {}
            _ => return,
        }
        self.job.fails.store(0, Relaxed);
        self.wait();
    }

    fn new_link(&mut self, url: String) {
        let gone = self.then().is_some_and(Then::ends);
        if gone || self.busy == Busy::Files || matches!(self.job.state(), State::Finished | State::Checking) {
            return;
        }
        if http::link(&url).is_err() {
            if self.busy == Busy::No {
                self.due = None;
                self.job.set_state(State::Failed(Why::BadLink));
            }
            return;
        }
        lock(&self.job.rec).url = url.trim().into();
        *lock(&self.job.direct) = None;
        *lock(&self.job.qualities) = None;
        self.job.fails.store(0, Relaxed);
        self.job.whole.store(false, Relaxed);
        self.job.unbroken.store(false, Relaxed);
        self.first = None;
        match self.busy {
            Busy::No => self.wait(),
            _ => self.end_run(Then::Wait),
        }
    }
}

/// Is a finished file still what was downloaded? Otherwise it is the person's work.
fn untouched(path: &Path, id: Option<&str>) -> Result<(), Why> {
    let other = "The file has changed since the download.";
    match file::is(path, id) {
        Ok(true) => Ok(()),
        Ok(false) => Err(Why::Other(other.into())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            file::plugged_in(path)?;
            Err(Why::Other("The file is no longer in this folder.".into()))
        }
        Err(e) => Err(Why::CannotWrite(e.to_string())),
    }
}

fn local_minute() -> u16 {
    let mut t = SYSTEMTIME::default();
    // SAFETY: `t` is a valid place for the answer.
    unsafe { GetLocalTime(&mut t) };
    t.wHour * 60 + t.wMinute
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The disk is so slow that the run does not end while anyone waits for it.
    #[test]
    fn what_the_person_wants_outlives_a_slow_disk() {
        let end = |c: Command, busy: Busy, state: State| {
            let t = file::tests::Temp::new();
            let part = t.0.join("a.swathpart");
            std::fs::write(&part, "12345").unwrap();
            let file = file::id(&part).ok();
            let rec = Rec { id: 1, state, saved: true, part_file: Some(part.clone()), file, ..Rec::blank() };
            let (core, _) = Core::load(t.0.clone()).unwrap();
            let job = Arc::new(Job::new(rec, Who::default(), false));
            lock(&core.jobs).push(job.clone());
            let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
            rt.block_on(async {
                let mut m = Manager::new(core, vec![job], Box::new(|| {}));
                m.items[0].busy = busy;
                m.work.spawn(std::future::pending());
                m.command(c);
                m.shut_down().await;
            });
            let (core, jobs) = Core::load(t.0.clone()).unwrap();
            let trash = lock(&core.trash).iter().any(|t| t.0 == part);
            (jobs.first().map(|j| j.state()), trash)
        };
        std::thread::scope(|s| {
            for (c, busy, state, after) in [
                (Command::Pause(1), Busy::Transfer, State::Downloading, Some(State::Paused)),
                (Command::PauseAll, Busy::Files, State::Checking, Some(State::Paused)),
                (Command::Cancel(1), Busy::Transfer, State::Downloading, None),
                (Command::Delete(1), Busy::Files, State::Checking, None),
                (Command::ClearFinished, Busy::Transfer, State::Downloading, Some(State::Waiting)),
            ] {
                s.spawn(move || {
                    let what = format!("{c:?}");
                    assert_eq!(end(c, busy, state), (after.clone(), after.is_none()), "{what}");
                });
            }
        });
    }

    #[test]
    fn finished_is_for_good() {
        let t = file::tests::Temp::new();
        let (core, _) = Core::load(t.0.clone()).unwrap();
        let job = Arc::new(Job::new(Rec { id: 1, state: State::Finished, ..Rec::blank() }, Who::default(), false));
        let mut m = Manager::new(core.clone(), vec![job.clone()], Box::new(|| {}));
        let bad = || Err::<At, _>(Why::Offline);
        for then in [None, Some(Then::Pause), Some(Then::Wait)] {
            let ran = [End::Stopped, End::Failed(Why::Offline)].map(Out::Ran);
            let files = [Out::Moved(bad()), Out::Recycled(Err(Why::Offline)), Out::Placed(bad())];
            for out in ran.into_iter().chain(files) {
                m.items[0].busy = Busy::Files;
                lock(&job.rec).then = then;
                m.ended(1, out);
                m.command(Command::ResumeAll);
                assert_eq!(job.state(), State::Finished);
            }
        }
        // Said once for each command that did not work.
        assert_eq!(*lock(&core.refused), [(1, Why::Offline), (1, Why::Offline)]);
    }

    #[test]
    fn stopping_is_no_failure() {
        let t = file::tests::Temp::new();
        let (core, _) = Core::load(t.0.clone()).unwrap();
        let job = Arc::new(Job::new(Rec { id: 1, saved: true, ..Rec::blank() }, Who::default(), false));
        let mut m = Manager::new(core, vec![job.clone()], Box::new(|| {}));
        let cut = || Why::CannotWrite("The request was aborted.".into());
        for out in [Out::Ran(End::Failed(cut())), Out::Placed(Err(cut()))] {
            (m.closing, m.items[0].busy) = (true, Busy::Files);
            m.ended(1, out);
            assert_eq!(job.state(), State::Waiting);
        }
        m.closing = false;
        m.ended(1, Out::Ran(End::Failed(cut())));
        assert_eq!(job.state(), State::Failed(cut()));
    }
}
