//! One engine with its own data and download folders, and the checks all tests share.
use crate::server::{File, fill};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU32, Ordering::SeqCst},
    thread,
    time::{Duration, Instant},
};
use swath_core::*;
use swath_engine::Engine;

pub const MB: u64 = 1_000_000;

pub struct Rig {
    /// None only while restarting.
    e: Option<Engine>,
    pub root: PathBuf,
}

pub fn new_root() -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    let root = std::env::temp_dir().join(format!("swath-test-{}-{}", std::process::id(), N.fetch_add(1, SeqCst)));
    // A killed run that had the same number may have left something there.
    _ = fs::remove_dir_all(&root);
    fs::create_dir_all(dl(&root)).unwrap();
    root
}
fn data(root: &Path) -> PathBuf {
    root.join("data")
}
/// Two levels down, so that `..\..\x` still lands where `strays` looks.
fn dl(root: &Path) -> PathBuf {
    root.join("a").join("b").join("dl")
}

/// Polls until `f` gives a value; panics after `secs`.
#[track_caller]
pub fn until<T>(secs: f64, what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let end = Instant::now() + Duration::from_secs_f64(secs);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < end, "not within {secs} s: {what}");
        thread::sleep(Duration::from_millis(5));
    }
}

pub fn request(url: &str) -> Request {
    Request { url: url.into(), ..Default::default() }
}

impl Rig {
    pub fn new() -> Rig {
        Rig::with(|_| {})
    }

    /// Settings that keep files in one folder, then `f`.
    pub fn with(f: impl FnOnce(&mut Settings)) -> Rig {
        let rig = Rig::open(new_root());
        rig.set(|s| {
            s.base_dir = rig.dl();
            s.sort_into_folders = false;
            f(s);
        });
        rig
    }

    /// An engine on folders that are there already.
    pub fn open(root: PathBuf) -> Rig {
        Rig { e: Some(Engine::start(data(&root), || {}).unwrap()), root }
    }

    pub fn set(&self, f: impl FnOnce(&mut Settings)) {
        let mut s = (*self.settings()).clone();
        f(&mut s);
        self.send(Command::SetSettings(Box::new(s.clone())));
        until(5.0, "settings applied", || (*self.settings() == s).then_some(()));
    }

    /// Stops the engine, lets `f` touch the folders, starts again.
    pub fn restart(&mut self, f: impl FnOnce(&Rig)) {
        let e = self.e.take().unwrap();
        let t = Instant::now();
        e.stop();
        assert!(t.elapsed() < Duration::from_millis(5500), "stop took {:?}", t.elapsed());
        drop(e);
        f(self);
        self.e = Some(Engine::start(self.data(), || {}).unwrap());
    }

    pub fn data(&self) -> PathBuf {
        data(&self.root)
    }
    pub fn dl(&self) -> PathBuf {
        dl(&self.root)
    }

    /// Offers a link and answers the capture window with the default folder.
    #[track_caller]
    pub fn add(&self, url: &str) -> Id {
        let id = self.offer(request(url), Duration::from_secs(10)).unwrap_or_else(|w| panic!("offer {url}: {w:?}"));
        self.save(id, None);
        id
    }

    #[track_caller]
    pub fn save(&self, id: Id, name: Option<&str>) {
        self.send(Command::Save { id, dir: self.dl(), name: name.map(Into::into) });
        until(5.0, "saved", || self.get(id).is_none_or(|d| d.saved).then_some(()));
    }

    pub fn get(&self, id: Id) -> Option<Download> {
        self.snapshot().downloads.iter().find(|d| d.id == id).cloned()
    }

    #[track_caller]
    pub fn wait(&self, id: Id, secs: f64, what: &str, f: impl Fn(&Download) -> bool) -> Download {
        let end = Instant::now() + Duration::from_secs_f64(secs);
        loop {
            let d = self.get(id).unwrap_or_else(|| panic!("{what}: download {id} is not in the list"));
            if f(&d) {
                return d;
            }
            assert!(Instant::now() < end, "not within {secs} s: {what}\n{d:#?}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Waits for the end and checks the file on disk.
    #[track_caller]
    pub fn finish(&self, id: Id, secs: f64, file: &File) -> Download {
        let d = self.wait(id, secs, "finished", |d| {
            assert!(!matches!(d.state, State::Failed(_)), "failed: {d:#?}");
            d.state == State::Finished
        });
        check(&d.path(), file);
        self.tidy();
        d
    }

    /// Waits until the download ends or `secs` pass. Finished must mean that the file is one of
    /// `files`; anything else must leave no file that looks finished.
    #[track_caller]
    pub fn never_wrong(&self, id: Id, secs: f64, files: &[&File]) -> State {
        let end = Instant::now() + Duration::from_secs_f64(secs);
        let d = loop {
            let d = self.get(id).expect("still in the list");
            if matches!(d.state, State::Finished | State::Failed(_)) || Instant::now() > end {
                break d;
            }
            thread::sleep(Duration::from_millis(10));
        };
        if d.state == State::Finished {
            assert!(files.iter().any(|f| wrong(&d.path(), f).is_none()), "a wrong file is marked finished: {d:#?}\n{}",
                files.iter().filter_map(|f| wrong(&d.path(), f)).collect::<Vec<_>>().join("\n"));
        } else {
            let left: Vec<_> = self.files().into_iter().filter(|p| p.extension().is_none_or(|e| e != "swathpart")).collect();
            assert!(left.is_empty(), "{:?}, but there is {left:?}", d.state);
        }
        self.tidy();
        d.state
    }

    /// Nothing outside the target folder.
    #[track_caller]
    pub fn tidy(&self) {
        let strays: Vec<_> =
            files(&self.root).into_iter().filter(|p| !p.starts_with(self.data()) && !p.starts_with(self.dl())).collect();
        assert!(strays.is_empty(), "outside the target folder: {strays:?}");
    }

    /// Files in the target folder.
    pub fn files(&self) -> Vec<PathBuf> {
        files(&self.dl())
    }

    pub fn parts(&self) -> Vec<PathBuf> {
        self.files().into_iter().filter(|p| p.extension().is_some_and(|e| e == "swathpart")).collect()
    }
}

impl std::ops::Deref for Rig {
    type Target = Engine;
    fn deref(&self) -> &Engine {
        self.e.as_ref().unwrap()
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        if let Some(e) = self.e.take() {
            e.stop();
        }
        for _ in 0..20 {
            if fs::remove_dir_all(&self.root).is_ok() || !self.root.exists() {
                return;
            }
            thread::sleep(Duration::from_millis(100));
        }
        eprintln!("left behind: {:?}", self.root);
    }
}

pub fn files(dir: &Path) -> Vec<PathBuf> {
    let mut all = vec![];
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        match e.path() {
            p if p.is_dir() => all.extend(files(&p)),
            p => all.push(p),
        }
    }
    all
}

#[track_caller]
pub fn check(path: &Path, file: &File) {
    if let Some(e) = wrong(path, file) {
        panic!("{e}");
    }
}

/// Compares size and SHA-256; says where the first difference is.
pub fn wrong(path: &Path, file: &File) -> Option<String> {
    let mut f = match fs::File::open(path) {
        Ok(f) => f,
        Err(e) => return Some(format!("{path:?}: {e}")),
    };
    let len = f.metadata().unwrap().len();
    if len != file.size {
        return Some(format!("{path:?} has {len} bytes, not {}", file.size));
    }
    let (mut got, mut want) = (Sha256::new(), Sha256::new());
    let (mut a, mut b) = (vec![0; 1 << 20], vec![0; 1 << 20]);
    let (mut at, mut first) = (0, None);
    while at < len {
        let n = (len - at).min(1 << 20) as usize;
        f.read_exact(&mut a[..n]).unwrap();
        fill(file.seed, at, &mut b[..n]);
        if first.is_none() && a[..n] != b[..n] {
            first = Some(at + (0..n).find(|&i| a[i] != b[i]).unwrap() as u64);
        }
        got.update(&a[..n]);
        want.update(&b[..n]);
        at += n as u64;
    }
    (got.finalize() != want.finalize()).then(|| format!("{path:?}: SHA-256 differs, first wrong byte {first:?} of {len}"))
}
