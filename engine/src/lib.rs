//! The download engine. API and rules: docs/SPEC.md.
//!
//! `manager` owns the list and starts runs, `transfer` is one run of one download,
//! `job` is what both know about it.
mod connection;
mod answer;
mod file;
mod helper;
#[cfg(feature = "hooks")]
pub mod hooks;
mod http;
mod job;
mod limit;
mod manager;
mod names;
// The same functions with the same names in both files, so that nobody else has to ask which system this is.
#[cfg_attr(windows, path = "os/windows.rs")]
#[cfg_attr(target_os = "macos", path = "os/mac.rs")]
mod os;
mod post;
mod ramp;
mod store;
mod transfer;
mod update;
mod video;

use http::{Fault, Http, Who};
use job::{At, Job, Rec, Then};
use limit::Limiter;
use manager::{First, Manager, Msg};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{
            AtomicBool, AtomicU64,
            Ordering::{Relaxed, SeqCst},
        },
        mpsc,
    },
    thread,
    time::Duration,
};
use swath_core::*;
use tokio::{runtime, sync::mpsc::UnboundedSender};

#[derive(Clone)]
pub struct Engine(Arc<Inner>);

struct Inner {
    core: Arc<Core>,
    tx: UnboundedSender<Msg>,
    runtime: runtime::Handle,
    /// Something new to show, see `Engine::start`.
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl Engine {
    /// Loads settings and the list from `data_dir`, starts its own runtime thread.
    /// An error when they are there but cannot be read; nothing is overwritten then.
    /// `wake` is called when the snapshot changed, at most 10 times a second.
    pub fn start(data_dir: PathBuf, wake: impl Fn() + Send + Sync + 'static) -> io::Result<Engine> {
        os::more_files();
        fs::create_dir_all(&data_dir)?;
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(wake);
        let (core, first) = Core::load(data_dir)?;
        let rt = runtime::Builder::new_multi_thread()
            .worker_threads(thread::available_parallelism().map_or(2, |n| n.get().clamp(2, 4)))
            .enable_all()
            .build()?;
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let inner = Inner { core: core.clone(), tx, runtime: rt.handle().clone(), wake: wake.clone() };
        let mut manager = Manager::new(core, first, Box::new(move || wake()));
        manager.publish();
        thread::Builder::new().name("engine".into()).spawn(move || {
            rt.block_on(manager.run(rx));
            rt.shutdown_timeout(Duration::from_secs(1));
        })?;
        Ok(Engine(Arc::new(inner)))
    }

    pub fn snapshot(&self) -> Arc<Snapshot> {
        lock(&self.0.core.snapshot).clone()
    }

    pub fn settings(&self) -> Arc<Settings> {
        self.0.core.settings()
    }

    pub fn send(&self, c: Command) {
        if let Command::SetSettings(s) = &c {
            // At once, so that a window that asks again right away sees its own change.
            *lock(&self.0.core.settings) = Arc::new(usable(*s.clone()));
            self.0.core.settings_changed.store(true, Relaxed);
        }
        _ = self.0.tx.send(Msg::Command(c));
    }

    /// Makes the first request and waits for its headers (blocking, at most `wait`).
    /// Ok: the download is in the list with `saved: false`; it is already running when
    /// `start_before_save` is on. Err: nothing was added, the browser should carry on.
    pub fn offer(&self, r: Request, wait: Duration) -> Result<Id, Why> {
        let url = http::link(&r.url).map_err(|f| f.why())?;
        let who = Who::new(&url, &r);
        who.link(&r.url).map_err(|f| f.why())?;
        let (reply, answer) = mpsc::channel();
        // Whoever takes this first decides: added, or too late and never added.
        let decided = Arc::new(AtomicBool::new(false));
        let (core, tx, theirs) = (self.0.core.clone(), self.0.tx.clone(), decided.clone());
        self.0.runtime.spawn(async move {
            let first = async {
                if let Some(list) = r.list.as_deref().filter(|_| r.video) {
                    return Ok(First::Video(video::given(&core, &who, &url, list).await?));
                }
                // The title of the page is a better name for a video than what is in its link.
                let name = r.file_name.as_deref().filter(|_| !r.video);
                let mut p = core.http.probe(&url, &who, name, false).await?;
                if http::other_file(&r, &p.facts, p.size) {
                    return Err(Fault::Fatal(Why::Other("This link worked only once, for the browser.".into())));
                }
                if p.facts.page && (r.browser.is_some() || !http::page_name(url.path())) {
                    // A link that only leads to YouTube is one of its links too.
                    let why = if http::youtube(p.answer.url()) || http::youtube(&url) { Why::YouTube } else { Why::WebPage };
                    return Err(Fault::Fatal(why));
                }
                if r.video {
                    if video::can_be_list(&p) {
                        if let Some(found) = video::find(&core, &who, p.answer).await? {
                            return Ok(First::Video(found));
                        }
                        // It was a file after all, and its beginning is gone.
                        p = core.http.probe(&url, &who, None, false).await?;
                    }
                    p.name = video::file_name(r.file_name.as_deref(), &p);
                }
                if Path::new(&p.name).extension().is_none() {
                    // Firefox leaves that to whoever saves the file.
                    let theirs = || http::ending(r.mime.as_deref()?);
                    p.name.extend(http::ending(&p.facts.kind).or_else(theirs).map(|e| format!(".{e}")));
                }
                Ok(First::File(p))
            };
            match tokio::time::timeout(wait, first).await {
                Ok(Ok(first)) => _ = tx.send(Msg::Add(Box::new(manager::Add { first, request: r, who, decided: theirs, reply }))),
                Ok(Err(f)) => _ = reply.send(Err(f.why())),
                Err(_) => _ = reply.send(Err(Why::Dropped)),
            }
        });
        match answer.recv_timeout(wait) {
            Ok(r) => r,
            Err(_) if !decided.swap(true, Relaxed) => Err(Why::Dropped),
            Err(_) => answer.recv().unwrap_or(Err(Why::Dropped)),
        }
    }

    /// Why the file of a finished download was not moved or deleted. Each reason comes once.
    /// The download stays as it was.
    pub fn refused(&self) -> Vec<(Id, Why)> {
        std::mem::take(&mut lock(&self.0.core.refused))
    }

    /// Stops connections and saves state. Blocks until done, at most 5 s.
    pub fn stop(&self) {
        let (tx, rx) = mpsc::channel();
        _ = self.0.tx.send(Msg::Stop(tx));
        _ = rx.recv_timeout(Duration::from_secs(5));
        self.0.core.helper.wait();
    }
}

/// What the API, the manager and all runs share.
pub(crate) struct Core {
    dir: PathBuf,
    pub http: Http,
    /// For all connections together.
    pub limit: Limiter,
    settings: Mutex<Arc<Settings>>,
    settings_changed: AtomicBool,
    /// Something is not in `downloads.json` yet.
    pub changed: AtomicBool,
    snapshot: Mutex<Arc<Snapshot>>,
    /// Oldest first. Changed only by the manager.
    pub jobs: Mutex<Vec<Arc<Job>>>,
    pub next_id: AtomicU64,
    /// How many connections a host accepted before it refused more.
    pub hosts: Mutex<HashMap<String, usize>>,
    /// Partial files that no download has any more. What cannot be deleted now goes at the next start.
    trash: Mutex<Vec<At>>,
    /// The program ends, and no file is worth waiting for.
    pub closing: AtomicBool,
    pub refused: Mutex<Vec<(Id, Why)>>,
    pub helper: helper::Helper,
    /// How many times somebody asked for a save.
    asked: AtomicU64,
    /// Up to which of them the last save counts, and what went wrong with it.
    saving: Mutex<(u64, Option<io::ErrorKind>)>,
}

#[derive(Serialize, Deserialize)]
struct Saved<R = Rec, T = At> {
    /// Written by `stop`. Without it the last program ended in the middle of something.
    clean: bool,
    next_id: Id,
    downloads: Vec<R>,
    #[serde(default = "Vec::new")]
    trash: Vec<T>,
}

impl<R, T> Default for Saved<R, T> {
    fn default() -> Self {
        Saved { clean: false, next_id: 0, downloads: vec![], trash: vec![] }
    }
}

impl Saved {
    /// One entry that cannot be read, of another version for example, costs only that entry.
    fn load(path: &Path) -> io::Result<(Saved, bool)> {
        let (all, old): (Saved<Value, Value>, bool) = store::load(path)?.unwrap_or_default();
        let count = all.downloads.len();
        let downloads: Vec<Rec> = all.downloads.into_iter().filter_map(|v| serde_json::from_value(v).ok()).collect();
        if downloads.len() < count {
            // The next save drops it from the list.
            _ = fs::copy(path, path.with_added_extension("bad"));
        }
        let trash = all.trash.into_iter().filter_map(|v| serde_json::from_value(v).ok()).collect();
        Ok((Saved { clean: all.clean, next_id: all.next_id, downloads, trash }, old))
    }
}

impl Core {
    fn load(dir: PathBuf) -> io::Result<(Arc<Core>, Vec<Arc<Job>>)> {
        let settings = store::load(&dir.join("settings.json"))?.map_or_else(Settings::default, |s| usable(readable(s.0)));
        let (mut saved, old) = Saved::load(&dir.join("downloads.json"))?;
        let last = saved.downloads.iter().map(|r| r.id + 1).max().unwrap_or(1);
        for r in &mut saved.downloads {
            saved.trash.extend(settle(r));
        }
        if old {
            // It does not tell what became of these files since, so they stay.
            saved.trash.clear();
            saved.clean = false;
        }
        let used = |p: &PathBuf| saved.downloads.iter().any(|r| r.part_file.as_ref() == Some(p));
        saved.trash.retain(|(p, _)| !used(p));
        let job = |mut r: Rec| {
            let ran = !matches!(r.state, State::Finished | State::Paused | State::Failed(_));
            // An older list does not know what was cancelled or finished since, so nothing starts by itself.
            let (go, ours) = (r.carry_on && !old, !old && is_ours(&r));
            if ran {
                r.state = if go { State::Waiting } else { State::Paused };
            }
            // Without the cookies, which are never saved.
            let (referrer, user_agent) = (r.referrer.clone(), r.user_agent.clone());
            let asked = Request { referrer, user_agent, video: r.video, ..Request::default() };
            let who = http::link(&r.url).map_or_else(|_| Who::default(), |u| Who::new(&u, &asked));
            let job = Job::new(r, who, !saved.clean);
            if ran && ours && job.complete() {
                // Nothing is left to download, it only has to get its name.
                job.set_state(State::Waiting);
            }
            Arc::new(job)
        };
        let jobs: Vec<_> = saved.downloads.into_iter().map(job).collect();
        let core = Core {
            http: Http::new()?,
            limit: Limiter::new(None),
            settings: Mutex::new(Arc::new(settings)),
            settings_changed: AtomicBool::new(false),
            changed: AtomicBool::new(false),
            snapshot: Default::default(),
            jobs: Mutex::new(jobs.clone()),
            next_id: AtomicU64::new(saved.next_id.max(last)),
            hosts: Default::default(),
            trash: Mutex::new(saved.trash),
            closing: AtomicBool::new(false),
            refused: Default::default(),
            helper: helper::Helper::load(&dir),
            asked: AtomicU64::new(0),
            saving: Mutex::default(),
            dir,
        };
        Ok((Arc::new(core), jobs))
    }

    pub fn settings(&self) -> Arc<Settings> {
        lock(&self.settings).clone()
    }

    /// Bytes per second of all downloads.
    pub fn speed(&self) -> u64 {
        lock(&self.jobs).iter().map(|j| j.speed.load(Relaxed)).sum()
    }

    /// How many downloads share the limit right now.
    pub fn sharing(&self) -> u64 {
        lock(&self.jobs).iter().filter(|j| j.speed.load(Relaxed) > 0).count().max(1) as u64
    }

    /// Does no other download keep its partial file at this path? Not even one that is gone right now.
    pub fn free(&self, id: Id, path: &Path) -> bool {
        let here = |p: &PathBuf| p.as_os_str().eq_ignore_ascii_case(path);
        let jobs = lock(&self.jobs).clone();
        !jobs.iter().any(|j| j.id != id && lock(&j.rec).part_file.as_ref().is_some_and(here))
    }

    /// Takes what a download has on disk. `empty` deletes it, now or at the next start.
    pub fn throw_away(&self, r: &mut Rec) -> Vec<At> {
        let old = r.leftovers();
        lock(&self.trash).extend(old.iter().cloned());
        old
    }

    /// Deletes what was thrown away. Can take seconds.
    pub fn empty(&self, old: &[At]) {
        for t in old.iter().filter(|(path, id)| file::discard(path, Some(id), &self.closing)) {
            lock(&self.trash).retain(|x| x != t);
            self.changed.store(true, Relaxed);
        }
    }

    /// Moves the file of a download, also to another drive, so that nothing is lost and nothing
    /// is left behind when the program is killed at any moment.
    pub fn place(&self, job: &Job, from: &Path, dir: &Path, name: &str, replace: bool) -> io::Result<At> {
        self.moving(job, |way| file::place(from, dir, name, replace, way))
    }

    pub fn moving(&self, job: &Job, go: impl FnOnce(&file::Way) -> io::Result<At>) -> io::Result<At> {
        let copy = |path: &Path, id: &str| {
            lock(&job.rec).copy = Some((path.into(), id.into()));
            _ = self.save(false);
        };
        let done = go(&file::Way { quit: &job.quit, free: &|p| self.free(job.id, p), copy: &copy });
        if done.is_err() {
            let half = lock(&job.rec).copy.take();
            lock(&self.trash).extend(half.clone());
            self.empty(half.as_slice());
        }
        done
    }

    /// Writes both files. One save is enough for all that ask while the one before is still busy.
    pub fn save(&self, clean: bool) -> io::Result<()> {
        let mine = self.asked.fetch_add(1, SeqCst) + 1;
        let mut last = lock(&self.saving);
        if last.0 >= mine && !clean {
            return last.1.map_or(Ok(()), |e| Err(e.into()));
        }
        // Whoever has asked by now had changed the list before.
        let all = self.asked.load(SeqCst);
        let r = self.write(clean);
        *last = (all, r.as_ref().err().map(|e| e.kind()));
        r
    }

    fn write(&self, clean: bool) -> io::Result<()> {
        #[cfg(feature = "hooks")]
        crate::hooks::slow_save(&self.dir);
        if self.settings_changed.swap(false, Relaxed) {
            let r = store::save(&self.dir.join("settings.json"), &*self.settings());
            r.inspect_err(|_| self.settings_changed.store(true, Relaxed))?;
        }
        let mut downloads: Vec<Rec> = lock(&self.jobs).clone().iter().map(|j| j.record()).collect();
        // What the person wants counts now, although a slow disk may still be busy with what was before.
        let mut trash = vec![];
        for r in &mut downloads {
            match r.then {
                Some(Then::Remove | Then::Delete) => trash.extend(r.leftovers()),
                Some(Then::Pause) if r.state != State::Finished => r.state = State::Paused,
                _ => {}
            }
        }
        // A complete file that is still to be deleted stays on the list until it is.
        downloads.retain(|r| match r.then {
            Some(Then::Delete) => r.state == State::Finished,
            then => then != Some(Then::Remove),
        });
        trash.extend(lock(&self.trash).iter().cloned());
        let saved = Saved { clean, next_id: self.next_id.load(Relaxed), downloads, trash };
        store::save(&self.dir.join("downloads.json"), &saved)
    }
}

/// Is the partial file, or the folder of pieces, where it was?
fn is_ours(r: &Rec) -> bool {
    r.part_file.as_ref().is_some_and(|p| file::is(p, r.file.as_deref()).unwrap_or(false))
}

/// Finds out how far a file had come on its way when the program ended. Returns what is left over.
fn settle(r: &mut Rec) -> Vec<At> {
    let here = |path: PathBuf, id: &str| file::is(&path, Some(id)).unwrap_or(false).then(|| (path, id.to_string()));
    let find = |dir: &Path, name: &str, id: &str| {
        (0..100).find_map(|n| here(dir.join(names::numbered(name, n)), id))
    };
    let mut rest: Vec<At> = r.copy.take().into_iter().collect();
    // On another drive: the copy, when it is complete, for only then it gets its name.
    let copied = |name: &str| rest.first().and_then(|(copy, id)| find(copy.parent()?, name, id));
    let part = r.part_file.clone().zip(r.file.clone());
    if r.state == State::Finished {
        // The one that it was copied from stays, for by now it could be something else.
        copied(&r.name).into_iter().for_each(|at| r.now_at(at));
        return rest;
    }
    let (from, id) = match &r.stream {
        Some(s) => (r.part_file.as_ref().map(|p| p.join(s.file())), s.joined.as_ref()),
        None => (r.part_file.clone(), r.file.as_ref()),
    };
    let gone = from.is_some_and(|p| !p.exists());
    // On the same drive: the same file under another name. Only a complete file gets it, so the state
    // does not matter: a list that was written just before says something else.
    let renamed = id.filter(|_| gone).and_then(|id| find(&r.dir, &r.name, id));
    if let Some(at) = renamed.or_else(|| copied(&r.name)) {
        rest.extend(part);
        r.now_at(at);
        (r.state, r.finished, r.part_file) = (State::Finished, Some(now()), None);
        return rest;
    }
    // A copied folder of pieces has its name from the start, so that says nothing.
    if r.state != State::Checking
        && r.stream.is_none()
        && let Some((path, id)) = copied(&(r.name.clone() + ".swathpart"))
    {
        rest.extend(part);
        (r.part_file, r.file) = (Some(path), Some(id));
        return rest;
    }
    // A partial file or a folder of pieces that has gone to another folder on the same drive.
    if let Some((_, id)) = part.filter(|(p, _)| !p.exists()) {
        let ending = ".swathpart";
        let names = |n| [names::numbered(&r.name, n) + ending, names::numbered(&(r.name.clone() + ending), n)];
        let moved = (0..100).flat_map(names).find_map(|name| here(r.dir.join(name), &id));
        r.part_file = moved.map(|m| m.0).or(r.part_file.take());
    }
    rest
}

/// One value that cannot be read costs only that setting.
fn readable(saved: serde_json::Map<String, Value>) -> Settings {
    let mut all = serde_json::to_value(Settings::default()).unwrap_or_default();
    for (key, new) in saved {
        let old = std::mem::replace(&mut all[&key], new);
        if serde_json::from_value::<Settings>(all.clone()).is_err() {
            all[&key] = old;
        }
    }
    serde_json::from_value(all).unwrap_or_default()
}

/// `Settings::folder_for` needs at least one folder.
fn usable(mut s: Settings) -> Settings {
    if s.folders.is_empty() {
        s.folders = Settings::default().folders;
    }
    s
}

/// A thread that panicked must not take the others with it.
pub(crate) fn lock<T: ?Sized>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    tokio::task::spawn_blocking(f).await.expect("a disk task panicked")
}

/// For what should never happen.
pub(crate) fn inside() -> Why {
    Why::Other("Something went wrong inside Swath.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_crash_right_after_the_rename_is_no_loss() {
        let t = file::tests::Temp::new();
        // The name was taken, so ours got a number. Same size, but not the same file.
        fs::write(t.0.join("done.bin"), "other").unwrap();
        fs::write(t.0.join("done (1).bin"), "12345").unwrap();
        fs::write(t.0.join("lost.bin"), "other").unwrap();
        let rec = |id, name: &str, file| Rec {
            id,
            name: name.into(),
            dir: t.0.clone(),
            state: State::Checking,
            size: Some(5),
            part_file: Some(t.0.join("gone.swathpart")),
            file: Some(file),
            parts: vec![(0, 5, 5)],
            ..Rec::blank()
        };
        let ours = file::id(&t.0.join("done (1).bin")).unwrap();
        let downloads = vec![rec(7, "done.bin", ours), rec(8, "lost.bin", "1:2".into())];
        store::save(&t.0.join("downloads.json"), &Saved { next_id: 0, downloads, ..<Saved>::default() }).unwrap();
        let (core, jobs) = Core::load(t.0.clone()).unwrap();
        assert_eq!((jobs[0].state(), jobs[1].state()), (State::Finished, State::Waiting));
        assert_eq!(jobs[0].view().name, "done (1).bin");
        assert_eq!(core.next_id.load(Relaxed), 9);
        // The second one still counts on its partial file.
        assert!(core.free(8, &t.0.join("gone.swathpart")) && !core.free(9, &t.0.join("GONE.swathpart")));
    }

    /// A complete partial file in `one`, on its way to `drive2`.
    fn moving(t: &file::tests::Temp, state: State) -> Rec {
        let (one, two) = (t.0.join("one"), t.0.join("drive2"));
        _ = (fs::create_dir(&one), fs::create_dir(&two));
        let part = one.join("a.bin.swathpart");
        fs::write(&part, "12345").unwrap();
        let file = file::id(&part).ok();
        let (name, size, parts) = ("a.bin".into(), Some(5), vec![(0, 5, 5)]);
        Rec { name, dir: two, state, size, part_file: Some(part), file, parts, ..Rec::blank() }
    }

    /// Starts again with this list.
    fn killed(t: &file::tests::Temp, r: Rec) -> (Arc<Core>, Rec) {
        store::save(&t.0.join("downloads.json"), &Saved { downloads: vec![r], ..<Saved>::default() }).unwrap();
        let (core, jobs) = Core::load(t.0.clone()).unwrap();
        let trash = lock(&core.trash).clone();
        core.empty(&trash);
        let r = lock(&jobs[0].rec).clone();
        (core, r)
    }

    /// The person chose another folder; the list knows that, but not yet that the file is there.
    #[test]
    fn killed_right_after_the_move_of_a_partial_file() {
        for name in ["a.bin.swathpart", "a (1).bin.swathpart", "a.bin (1).swathpart"] {
            let t = file::tests::Temp::new();
            let r = Rec { parts: vec![(0, 5, 3)], ..moving(&t, State::Downloading) };
            let to = r.dir.join(name);
            fs::rename(r.part_file.as_ref().unwrap(), &to).unwrap();
            let (_, now) = killed(&t, r.clone());
            assert_eq!((now.part_file, now.file), (Some(to.clone()), r.file), "{name}");
            assert!(to.exists());
        }
    }

    #[test]
    fn killed_right_after_the_move_to_another_drive() {
        let t = file::tests::Temp::new();
        let (core, _) = killed(&t, moving(&t, State::Checking));
        let job = lock(&core.jobs)[0].clone();
        job.set_state(State::Checking);
        transfer::finish(&core, &job).unwrap();
        // Nothing that came after it was written down.
        let saved: Saved = store::load(&t.0.join("downloads.json")).unwrap().unwrap().0;
        let (_, r) = killed(&t, saved.downloads[0].clone());
        assert_eq!((r.state, r.name.as_str(), r.part_file), (State::Finished, "a.bin", None));
        assert!(file::is(&r.dir.join(&r.name), r.file.as_deref()).unwrap());
        assert_eq!(fs::read_dir(t.0.join("one")).unwrap().count(), 0);
    }

    #[test]
    fn killed_during_the_move_to_another_drive() {
        let files = |dir: &str, t: &file::tests::Temp| {
            let all = fs::read_dir(t.0.join(dir)).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap());
            all.collect::<Vec<_>>().join(", ")
        };
        // (state, name of the copy at that moment, state after the start, what is left in both folders)
        for (state, copy, after, one, two) in [
            (State::Checking, "a.bin.swathpart", State::Waiting, "a.bin.swathpart", ""),
            (State::Checking, "a (1).bin", State::Finished, "", "a (1).bin"),
            (State::Connecting, "a.bin.swathpart.swathpart", State::Waiting, "a.bin.swathpart", ""),
            (State::Connecting, "a.bin.swathpart", State::Waiting, "", "a.bin.swathpart"),
            // The person's file is never deleted.
            (State::Finished, "a.bin", State::Finished, "a.bin", "a.bin"),
        ] {
            let t = file::tests::Temp::new();
            let mut r = moving(&t, state.clone());
            let ending = if state == State::Connecting { ".swathpart.swathpart" } else { ".swathpart" };
            let now = r.dir.join(copy);
            fs::write(&now, "12345").unwrap();
            r.copy = Some((r.dir.join(r.name.clone() + ending), file::id(&now).unwrap()));
            if state == State::Finished {
                fs::rename(r.part_file.take().unwrap(), t.0.join("one/a.bin")).unwrap();
                r.dir = t.0.join("one");
            }
            let (_, r) = killed(&t, r);
            let left = (files("one", &t), files("drive2", &t));
            assert_eq!((&r.state, left.0.as_str(), left.1.as_str()), (&after, one, two), "{state:?} {copy}");
            let path = r.part_file.clone().unwrap_or(r.dir.join(&r.name));
            assert!(file::is(&path, r.file.as_deref()).unwrap(), "{state:?} {copy}");
            assert!(r.state != State::Finished || path.starts_with(t.0.join("drive2")));
        }
    }

    #[test]
    fn off_holds_back_only_what_is_missing() {
        let none = State::Failed(Why::Offline);
        for (state, done, on, after) in [
            (State::Downloading, 3, true, State::Waiting),
            (State::Downloading, 3, false, State::Paused),
            (State::Waiting, 0, false, State::Paused),
            // All bytes are there, only the name is missing.
            (State::Checking, 5, false, State::Waiting),
            (State::Downloading, 5, false, State::Waiting),
            (State::Paused, 5, false, State::Paused),
            (State::Paused, 3, true, State::Paused),
            (none.clone(), 3, true, none),
        ] {
            let t = file::tests::Temp::new();
            let r = Rec { carry_on: on, parts: vec![(0, 5, done)], ..moving(&t, state.clone()) };
            let (_, r) = killed(&t, r);
            assert_eq!(r.state, after, "{state:?} {done} {on}");
            assert!(t.0.join("one/a.bin.swathpart").exists());
        }
        // Somebody deleted it.
        let t = file::tests::Temp::new();
        let r = Rec { carry_on: false, ..moving(&t, State::Checking) };
        fs::remove_file(r.part_file.as_ref().unwrap()).unwrap();
        assert_eq!(killed(&t, r).1.state, State::Paused);
    }

    /// The list is some seconds old. What happened to the files since then counts.
    #[test]
    fn an_older_list_starts_and_deletes_nothing_that_changed() {
        let start = |t: &file::tests::Temp, r: Rec, trash: Vec<At>| {
            let saved = Saved { clean: true, downloads: vec![r], trash, ..<Saved>::default() };
            store::save(&t.0.join("downloads.json.bak"), &saved).unwrap();
            fs::write(t.0.join("downloads.json"), "\0\0\0").unwrap();
            let (core, jobs) = Core::load(t.0.clone()).unwrap();
            assert!(lock(&core.trash).is_empty());
            lock(&jobs[0].rec).clone()
        };
        let half = |t: &file::tests::Temp| Rec { parts: vec![(0, 5, 3)], ..moving(t, State::Downloading) };
        let part = |r: &Rec| r.part_file.clone().unwrap();
        let t = file::tests::Temp::new();
        let r = half(&t);
        assert_eq!(start(&t, r, vec![]).state, State::Paused);

        // It got its name.
        let r = half(&t);
        fs::rename(part(&r), r.dir.join("a (1).bin")).unwrap();
        let now = start(&t, r, vec![]);
        assert_eq!((now.state, now.name.as_str(), now.part_file), (State::Finished, "a (1).bin", None));

        // Cancelled, or started again from zero.
        let r = half(&t);
        fs::remove_file(part(&r)).unwrap();
        assert_eq!(start(&t, r.clone(), vec![]).state, State::Paused);
        fs::write(part(&r), "other").unwrap();
        assert_eq!(start(&t, r.clone(), vec![]).state, State::Paused);
        assert_eq!(fs::read(part(&r)).unwrap(), b"other");

        // Not begun yet. Begun, finished or cancelled since?
        let new = Rec { part_file: None, file: None, parts: vec![], state: State::Waiting, ..r };
        assert_eq!(start(&t, new.clone(), vec![]).state, State::Paused);

        // Thrown away, but by now perhaps in use.
        let path = t.0.join("x");
        fs::write(&path, "x").unwrap();
        start(&t, new, vec![(path.clone(), file::id(&path).unwrap())]);
        assert!(path.exists());
    }

    /// `Cancel` and `Pause` set `quit`, and the flush before the rename can take seconds.
    #[test]
    fn stopped_during_the_last_flush() {
        for replace in [false, true] {
            let t = file::tests::Temp::new();
            let r = Rec { dir: t.0.join("one"), ..moving(&t, State::Checking) };
            let (core, _) = killed(&t, r);
            if replace {
                let s = Settings { if_exists: IfExists::Replace, ..Settings::default() };
                *lock(&core.settings) = Arc::new(s);
                fs::write(t.0.join("one/a.bin"), "mine").unwrap();
            }
            let job = lock(&core.jobs)[0].clone();
            job.quit.store(1, Relaxed);
            assert!(transfer::finish(&core, &job).is_err());
            assert!(t.0.join("one/a.bin.swathpart").exists());
            assert_eq!(fs::read(t.0.join("one/a.bin")).ok(), replace.then(|| b"mine".to_vec()));
        }
    }

    /// The list was written before the rename, with whatever state the person wanted.
    #[test]
    fn killed_right_after_the_rename() {
        for state in [State::Checking, State::Paused, State::Downloading, State::Waiting] {
            let t = file::tests::Temp::new();
            let r = Rec { dir: t.0.join("one"), ..moving(&t, state.clone()) };
            fs::rename(r.part_file.as_ref().unwrap(), t.0.join("one/a.bin")).unwrap();
            let (_, r) = killed(&t, r);
            assert_eq!((r.state, r.name.as_str(), r.part_file), (State::Finished, "a.bin", None), "{state:?}");
            assert!(t.0.join("one/a.bin").exists());
        }
    }

    #[test]
    fn a_move_that_does_not_work_leaves_no_copy() {
        let t = file::tests::Temp::new();
        let (core, _) = killed(&t, moving(&t, State::Checking));
        let job = lock(&core.jobs)[0].clone();
        job.quit.store(1, Relaxed);
        assert!(transfer::finish(&core, &job).is_err());
        assert_eq!(fs::read_dir(t.0.join("drive2")).unwrap().count(), 0);
        assert!(lock(&job.rec).copy.is_none() && lock(&core.trash).is_empty());
        assert!(t.0.join("one/a.bin.swathpart").exists());
    }
}
