//! Newer versions of Swath itself. Rules: docs/UPDATES.md. Nothing is installed that the owner has not
//! signed, and nothing without a click on "Update now".
use crate::{shared::Engine, win, words};
use eframe::egui::{Context, ViewportId};
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
    process::Child,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
        mpsc,
    },
    time::{Duration, Instant},
};
use swath_core::{Id, Release, Settings, State, Why};

/// "owner/name" at GitHub. Empty: Swath has no home there yet, so there is nobody to ask.
const HOME: &str = "faisalsk0852/swath";
/// The half of the owner's key that may be public. `tools/release.mjs` prints it.
const KEY: &str = "129b02a397cc0a871124b6d0c86afcb19c607a15c2f3296fe3fc3c37665c8e49a33631bc9b6c09b1575940439d4d322c5ad2ade3f018d5e83628bf47dcd7278c";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

const DAY: u64 = 24 * 3600;
const HOUR: u64 = 3600;
/// A version of Swath has some 12 MB.
const MOST: usize = 200 << 20;
const DAMAGED: &str = "The file arrived damaged.";
/// With this Swath opens unseen, says its version and ends. Later versions have to know it too.
pub const TRIAL: &str = "--try";
/// What a version consists of.
#[cfg(windows)]
const PARTS: [&str; 5] = ["swath.exe", "swath-host.exe", "extension", "START.md", "LICENSES.txt"];
#[cfg(target_os = "macos")]
const PARTS: [&str; 1] = ["Swath.app"];
/// What starts it.
const PROGRAM: &str = if cfg!(windows) { "swath.exe" } else { "Swath.app/Contents/MacOS/swath" };
/// Folders beside the parts while an update runs: the new version, and with a number after it an old one. On the Mac
/// that is in Applications, where nobody should see them.
const WORK: &str = if cfg!(windows) { "swath-update" } else { ".swath-update" };
const OLD: &str = if cfg!(windows) { "old" } else { ".swath-old" };

/// A test run (see `win::is_test`) may have a home and a key of its own.
fn test_value(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|_| std::env::var_os("SWATH_DATA_DIR").is_some())
}

/// Where the newest version is described. None: nowhere.
fn api() -> Option<String> {
    let home = || (!HOME.is_empty()).then(|| format!("https://api.github.com/repos/{HOME}/releases/latest"));
    let demo = || cfg!(feature = "demo").then(String::new);
    test_value("SWATH_UPDATE_API").or_else(home).or_else(demo)
}

/// The form for a problem or an idea, with the versions filled in and nothing else about this PC.
pub fn form(kind: &str) -> Option<String> {
    let home = test_value("SWATH_HOME").or_else(|| Some(HOME.to_owned())).filter(|h| !h.is_empty())?;
    let system = if cfg!(windows) { "" } else { "macOS%20" };
    Some(format!("https://github.com/{home}/issues/new?template={kind}.yml&swath={VERSION}&windows={system}{}", win::version()))
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Step {
    #[default]
    Rest,
    Checking,
    Getting,
    NotChecked(String),
    NotInstalled(String),
}

enum News {
    Newest(Result<Release, Why>),
    /// The new files are in their place, and the old ones in this folder.
    Ready(PathBuf),
    Stopped,
    Failed(String),
}

/// What stays from one start to the next.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Kept {
    /// Unix seconds of the last answer.
    checked: Option<u64>,
    newest: Option<Release>,
    /// The version that has just made way for this one.
    from: Option<String>,
    /// Downloads that ran at that moment.
    resume: Vec<Id>,
    /// The new version did not stay open, so the old one is back.
    came_back: bool,
}

/// The new version and the folder with the old one, for as long as the old one watches.
static NEXT: Mutex<Option<(Child, PathBuf)>> = Mutex::new(None);
/// So long the old version sees whether the new one stays open.
const WATCH: Duration = Duration::from_secs(15);

#[derive(Default)]
pub struct Updates {
    kept: Kept,
    file: PathBuf,
    pub step: Step,
    /// This is the first start of this version.
    pub fresh: bool,
    /// The pop-up "What's new".
    pub open: bool,
    /// The main window should show the page "About".
    pub page: bool,
    /// The person has asked, so an error is worth saying.
    by_hand: bool,
    /// Not before this time, after an error.
    again: u64,
    got: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    news: Option<mpsc::Receiver<News>>,
}

impl Updates {
    pub fn load(file: PathBuf) -> Self {
        let kept: Kept = fs::read(&file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let step = if kept.came_back { Step::NotInstalled("The new version closed right away.".into()) } else { Step::Rest };
        Self { fresh: kept.from.as_ref().is_some_and(|v| v != VERSION), kept, file, step, ..Self::default() }
    }

    fn save(&self) {
        // Lost, it is asked again.
        _ = serde_json::to_vec(&self.kept).map(|b| fs::write(&self.file, b));
    }

    /// Once after the start: the downloads that go on after an update.
    pub fn arrived(&mut self) -> Vec<Id> {
        let all = std::mem::take(&mut self.kept.resume);
        let back = std::mem::take(&mut self.kept.came_back);
        if self.kept.from.take().is_some() || back {
            self.save();
        }
        if self.fresh || back { all } else { vec![] }
    }

    pub fn has_home(&self) -> bool {
        api().is_some()
    }

    pub fn available(&self) -> Option<&Release> {
        self.kept.newest.as_ref().filter(|r| r.is_newer(VERSION))
    }

    /// What "What's new" is about: the version to come, or else this one.
    pub fn about(&self) -> Option<&Release> {
        self.available().or(self.kept.newest.as_ref().filter(|r| r.version == VERSION))
    }

    pub fn checked(&self) -> Option<u64> {
        self.kept.checked
    }

    /// Bytes that have arrived, and all.
    pub fn progress(&self) -> (u64, u64) {
        let all = self.available().map_or(0, |r| r.size);
        (self.got.load(Relaxed).min(all), all)
    }

    /// In every frame of the main window. A folder when Swath has to end and the new version to start: the
    /// old one is in it.
    pub fn follow(&mut self, s: &Settings, engine: &Engine, ctx: &Context, now: u64) -> Option<PathBuf> {
        match self.news.as_ref().map(|n| n.try_recv()) {
            None | Some(Err(mpsc::TryRecvError::Empty)) => {}
            Some(answer) => {
                self.news = None;
                let news = answer.unwrap_or(News::Failed("Something went wrong.".into()));
                if let Some(old) = self.hear(news, now) {
                    return Some(old);
                }
            }
        }
        let due = self.kept.checked.is_none_or(|t| now >= t + DAY || now < t) && now >= self.again;
        if s.check_updates && due && self.has_home() {
            self.check(engine, ctx, false);
        }
        None
    }

    fn hear(&mut self, news: News, now: u64) -> Option<PathBuf> {
        match news {
            News::Newest(Ok(r)) => {
                (self.kept.checked, self.kept.newest, self.step) = (Some(now), Some(r), Step::Rest);
                self.save();
            }
            // Nothing has been published yet, so nothing is newer.
            News::Newest(Err(Why::NotFound)) => {
                (self.kept.checked, self.step) = (Some(now), Step::Rest);
                self.save();
            }
            News::Newest(Err(why)) => {
                self.again = now + HOUR;
                let why = match why {
                    Why::Offline => "You're offline. Try again when the connection is back.".into(),
                    why => words::plain(&why),
                };
                self.step = if self.by_hand { Step::NotChecked(why) } else { Step::Rest };
            }
            News::Stopped => self.step = Step::Rest,
            News::Failed(why) => self.step = Step::NotInstalled(why),
            News::Ready(old) => return Some(old),
        }
        None
    }

    /// The page is open. It should not show something old.
    pub fn look(&mut self, engine: &Engine, ctx: &Context, now: u64) {
        if self.step == Step::Rest && self.kept.checked.is_none_or(|t| now >= t + HOUR) && now >= self.again {
            self.check(engine, ctx, true);
        }
    }

    pub fn check(&mut self, engine: &Engine, ctx: &Context, by_hand: bool) {
        let Some(api) = api().filter(|_| self.news.is_none()) else { return };
        (self.step, self.by_hand) = (if by_hand { Step::Checking } else { self.step.clone() }, by_hand);
        let engine = engine.clone();
        self.work(ctx, move |_, _| News::Newest(engine.newest(&api)));
    }

    /// Loads, checks and puts the new version in place, on a thread of its own.
    pub fn install(&mut self, engine: &Engine, ctx: &Context) {
        let Some(r) = self.available().cloned().filter(|_| self.news.is_none()) else { return };
        (self.step, self.open) = (Step::Getting, false);
        self.got.store(0, Relaxed);
        self.stop.store(false, Relaxed);
        let engine = engine.clone();
        self.work(ctx, move |got, stop| {
            let get = |url: &str, most: usize, show: bool| {
                engine.get(url, most, |n| {
                    if show {
                        got.store(n, Relaxed);
                    }
                    !stop.load(Relaxed)
                })
            };
            let key = test_value("SWATH_UPDATE_KEY").unwrap_or(KEY.into());
            let all = get(&r.signature, 1024, false).and_then(|s| Ok((s, get(&r.zip, MOST, true)?)));
            match all {
                _ if stop.load(Relaxed) => News::Stopped,
                Err(why) => News::Failed(words::plain(&why)),
                Ok((signature, zip)) if !win::is_signed(&zip, &signature, &key) => News::Failed(DAMAGED.into()),
                Ok((_, zip)) => match exe().map_err(|e| e.to_string()).and_then(|exe| place(&zip, &r.version, &exe)) {
                    Ok(old) => News::Ready(old),
                    Err(why) => News::Failed(why),
                },
            }
        });
    }

    fn work(&mut self, ctx: &Context, f: impl FnOnce(&AtomicU64, &AtomicBool) -> News + Send + 'static) {
        let (tx, rx) = mpsc::channel();
        self.news = Some(rx);
        let (ctx, got, stop) = (ctx.clone(), self.got.clone(), self.stop.clone());
        std::thread::spawn(move || {
            _ = tx.send(f(&got, &stop));
            ctx.request_repaint_of(ViewportId::ROOT);
        });
    }

    pub fn cancel(&mut self) {
        self.stop.store(true, Relaxed);
    }

    /// Swath ends now for the new version, which goes on with what runs.
    pub fn leave(&mut self, list: &[swath_core::Download]) {
        let runs = |s: &State| matches!(s, State::Waiting | State::Connecting | State::Downloading | State::Retrying { .. } | State::Checking);
        self.kept.from = Some(VERSION.into());
        self.kept.resume = list.iter().filter(|d| d.saved && runs(&d.state)).map(|d| d.id).collect();
        self.save();
    }

    #[cfg(any(test, feature = "demo"))]
    pub fn pretend(&mut self, newest: Release, checked: u64, got: u64) {
        (self.kept.newest, self.kept.checked) = (Some(newest), Some(checked));
        self.got.store(got, Relaxed);
    }
}

fn exe() -> io::Result<PathBuf> {
    #[cfg(windows)]
    return std::env::current_exe();
    #[cfg(target_os = "macos")]
    win::lasting_exe()
}

/// The folder that holds the parts of this version. None: this is no whole version, or on the Mac one with another name.
fn home(exe: &Path) -> Option<&Path> {
    if cfg!(windows) { exe.parent() } else { exe.ancestors().nth(4).filter(|_| exe.ends_with(PROGRAM)) }
}

/// Unpacks a signed version next to the program, sees whether it runs, and puts it in its place.
/// Returns the folder where the old one is now.
fn place(zip: &[u8], version: &str, exe: &Path) -> Result<PathBuf, String> {
    let lost = if cfg!(windows) { "Swath does not know where it is." } else { "Swath can only change an app that is called Swath." };
    let home = home(exe).ok_or(lost)?;
    let work = home.join(WORK);
    let done = (|| {
        let closed = |e: io::Error| match e.kind() {
            // Such as the disk image that it came in.
            io::ErrorKind::ReadOnlyFilesystem if cfg!(target_os = "macos") => "Nothing can be changed where Swath is. Move it to another folder first, then start it from there.".into(),
            _ => format!("Swath can't write into its own folder: {e}"),
        };
        _ = fs::remove_dir_all(&work);
        fs::create_dir(&work).map_err(closed)?;
        let file = work.join("swath.zip");
        fs::write(&file, zip).map_err(closed)?;
        win::unpack(&file, &work).map_err(|_| DAMAGED.to_owned())?;
        let new = if cfg!(windows) { work.join("Swath") } else { work.clone() };
        // It has to come as far as its window on this PC. This also tells an old version from the one that
        // was promised: that one is signed too.
        if win::says(&new.join(PROGRAM), TRIAL, &work.join("trial"), Duration::from_secs(30)).as_deref() != Some(version) {
            return Err(format!("The new version does not run on this {}.", if cfg!(windows) { "PC" } else { "Mac" }));
        }
        let old = free(home).ok_or("Swath can't clean up its folder.")?;
        fs::create_dir(&old).map_err(closed)?;
        if swap(home, &new, &old).is_err() {
            _ = fs::remove_dir(&old);
            return Err(match cfg!(windows) {
                true => "Another program is using files of Swath.".into(),
                // It guards apps against each other, and may count an app without a certificate as another one.
                false => "macOS does not let Swath change itself. Allow it in System Settings, Privacy & Security, App Management.".into(),
            });
        }
        Ok(old)
    })();
    _ = fs::remove_dir_all(&work);
    done
}

/// A place for one more old version.
fn free(home: &Path) -> Option<PathBuf> {
    (0..100).map(|n| home.join(format!("{OLD}{n}"))).find(|p| !p.exists())
}

/// Moves the parts of `home` to `old` and those of `new` to `home`. When one of them does not move,
/// everything goes back to where it was.
fn swap(home: &Path, new: &Path, old: &Path) -> io::Result<()> {
    let mut moved: Vec<(PathBuf, PathBuf)> = vec![];
    let mut go = |from: PathBuf, to: PathBuf| {
        // A virus scanner or a browser may have a file open for a moment.
        let mut tries = 0;
        while let Err(e) = fs::rename(&from, &to) {
            tries += 1;
            if tries > 10 {
                return Err(e);
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        moved.push((from, to));
        Ok(())
    };
    let all = PARTS.iter().filter(|p| new.join(p).exists()).try_for_each(|p| {
        if home.join(p).exists() {
            go(home.join(p), old.join(p))?;
        }
        go(new.join(p), home.join(p))
    });
    if all.is_err() {
        for (from, to) in moved.iter().rev() {
            _ = fs::rename(to, from);
        }
    }
    all
}

/// Starts the new version, which waits until this one has closed its windows.
pub fn start_next(old: PathBuf) -> io::Result<()> {
    *NEXT.lock().unwrap() = Some((std::process::Command::new(std::env::current_exe()?).spawn()?, old));
    Ok(())
}

/// The last thing that a version does. When the next one does not stay open, this one comes back.
pub fn watch_next(file: &Path) {
    let Some((mut next, old)) = NEXT.lock().unwrap().take() else { return };
    // The new one has its own icon there, and this one no longer answers.
    #[cfg(target_os = "macos")]
    win::show_in_dock(false);
    let end = Instant::now() + WATCH;
    let died = loop {
        match next.try_wait() {
            Ok(Some(code)) => break !code.success(),
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(50)),
            _ => break false,
        }
    };
    if died && let Ok(exe) = std::env::current_exe() && come_back(&exe, &old).is_ok() {
        let mut u = Updates::load(file.to_owned());
        (u.kept.from, u.kept.came_back) = (None, true);
        u.save();
        _ = std::process::Command::new(exe).spawn();
    }
}

fn come_back(exe: &Path, old: &Path) -> io::Result<()> {
    let home = home(exe).ok_or(io::ErrorKind::NotFound)?;
    let bad = free(home).ok_or(io::ErrorKind::AlreadyExists)?;
    fs::create_dir(&bad)?;
    swap(home, old, &bad)
}

/// Removes what an update has left, when the old version no longer watches.
pub fn clean_up() {
    let Some(home) = exe().ok().and_then(|e| Some(home(&e)?.to_owned())) else { return };
    std::thread::spawn(move || {
        std::thread::sleep(WATCH + Duration::from_secs(5));
        clean(&home);
    });
}

fn clean(home: &Path) {
    let ours = |name: &str| name.strip_prefix(OLD).is_some_and(|n| !n.is_empty() && n.len() < 3 && n.bytes().all(|b| b.is_ascii_digit()));
    for e in fs::read_dir(home).into_iter().flatten().flatten() {
        let dir = e.path();
        // Only a folder that holds nothing but parts of Swath.
        let parts = |d: &Path| fs::read_dir(d).is_ok_and(|mut all| all.all(|f| f.is_ok_and(|f| PARTS.iter().any(|p| f.file_name() == *p))));
        if ours(&e.file_name().to_string_lossy()) && dir.is_dir() && parts(&dir) {
            _ = fs::remove_dir_all(dir);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("swath-update-{name}-{}", std::process::id()));
        _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[cfg(windows)]
    fn version(dir: &Path, text: &str) {
        fs::create_dir_all(dir.join("extension/chromium")).unwrap();
        for f in ["swath.exe", "swath-host.exe", "START.md", "LICENSES.txt", "extension/chromium/background.js"] {
            fs::write(dir.join(f), text).unwrap();
        }
    }

    #[cfg(windows)]
    fn all(dir: &Path) -> Vec<String> {
        ["swath.exe", "swath-host.exe", "START.md", "LICENSES.txt", "extension/chromium/background.js"].map(|f| fs::read_to_string(dir.join(f)).unwrap_or_default()).into()
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_whole_app_changes_and_comes_back() {
        let dir = folder("app");
        let (work, old, exe) = (dir.join(WORK), dir.join(".swath-old0"), dir.join(PROGRAM));
        let version = |at: &Path, text: &str| {
            fs::create_dir_all(at.join("Swath.app/Contents/MacOS")).unwrap();
            fs::write(at.join(PROGRAM), text).unwrap();
        };
        let is = |at: &Path| fs::read_to_string(at.join(PROGRAM)).unwrap_or_default();
        version(&dir, "1");
        version(&work, "2");
        assert_eq!((home(&exe), home(Path::new("/usr/bin/swath"))), (Some(&*dir), None));
        assert_eq!(home(Path::new("/Applications/Other.app/Contents/MacOS/swath")), None);
        assert_eq!(free(&dir), Some(old.clone()));
        fs::create_dir(&old).unwrap();
        swap(&dir, &work, &old).unwrap();
        assert_eq!((is(&dir), is(&old)), ("2".into(), "1".into()));
        come_back(&exe, &old).unwrap();
        assert_eq!((is(&dir), is(&dir.join(".swath-old1"))), ("1".into(), "2".into()));
        // Other apps live here too.
        fs::create_dir_all(dir.join(".swath-old7/Other.app")).unwrap();
        fs::create_dir_all(dir.join("old1/Swath.app")).unwrap();
        clean(&dir);
        assert!(!old.exists() && !dir.join(".swath-old1").exists() && dir.join(".swath-old7/Other.app").exists() && dir.join("old1/Swath.app").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn all_parts_change_or_none() {
        let dir = folder("swap");
        let (new, old) = (dir.join("update/Swath"), dir.join("old0"));
        version(&dir, "1");
        version(&new, "2");
        fs::write(dir.join("mine.txt"), "x").unwrap();
        fs::create_dir(&old).unwrap();
        swap(&dir, &new, &old).unwrap();
        assert_eq!((all(&dir), all(&old)), (vec!["2".to_owned(); PARTS.len()], vec!["1".to_owned(); PARTS.len()]));
        // It does not stay open: the old one comes back.
        come_back(&dir.join("swath.exe"), &old).unwrap();
        assert_eq!((all(&dir), all(&dir.join("old1"))), (vec!["1".to_owned(); PARTS.len()], vec!["2".to_owned(); PARTS.len()]));
        swap(&dir, &dir.join("old1"), &old).unwrap();
        fs::remove_dir_all(dir.join("old1")).unwrap();

        // Somebody holds a file so that it cannot move: the last part, when the others have moved already.
        version(&new, "3");
        let next = dir.join("old1");
        fs::create_dir(&next).unwrap();
        let hold = {
            use std::os::windows::fs::OpenOptionsExt;
            fs::OpenOptions::new().read(true).share_mode(1).open(dir.join("LICENSES.txt")).unwrap()
        };
        assert!(swap(&dir, &new, &next).is_err());
        drop(hold);
        assert_eq!((all(&dir), all(&new)), (vec!["2".to_owned(); PARTS.len()], vec!["3".to_owned(); PARTS.len()]));

        // A folder with something else in it is not ours.
        fs::create_dir_all(dir.join("old7")).unwrap();
        fs::write(dir.join("old7/letters.txt"), "x").unwrap();
        clean(&dir);
        assert!(!old.exists() && !next.exists() && dir.join("old7/letters.txt").exists() && dir.join("mine.txt").exists());
        _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn what_a_check_leads_to() {
        let dir = folder("check");
        let mut u = Updates::load(dir.join("update.json"));
        assert!(!u.fresh && u.available().is_none() && u.arrived().is_empty());
        let r = |v: &str| Release { version: v.into(), notes: vec!["Faster".into()], size: 100, zip: "z".into(), signature: "s".into() };
        u.hear(News::Newest(Ok(r("999.0.0"))), 50);
        assert_eq!((u.available().map(|r| r.version.as_str()), u.checked(), u.step.clone()), (Some("999.0.0"), Some(50), Step::Rest));
        // An error counts only when the person has asked, and forgets nothing.
        u.hear(News::Newest(Err(Why::Offline)), 60);
        assert!(u.step == Step::Rest && u.available().is_some() && u.again == 60 + HOUR);
        u.by_hand = true;
        u.hear(News::Newest(Err(Why::Offline)), 60);
        assert!(matches!(&u.step, Step::NotChecked(w) if w.contains("offline")));
        // No version has been published yet: that is no error, and nothing is newer.
        let mut first = Updates { by_hand: true, file: dir.join("first.json"), step: Step::Checking, ..Updates::default() };
        assert!(first.hear(News::Newest(Err(Why::NotFound)), 60).is_none());
        assert!(first.step == Step::Rest && first.checked() == Some(60) && first.available().is_none() && first.has_home());
        assert!(u.hear(News::Failed(DAMAGED.into()), 60).is_none() && u.step == Step::NotInstalled(DAMAGED.into()));
        assert!(u.hear(News::Ready("x".into()), 60).is_some());
        // The next start: only another version is a fresh one.
        u.leave(&[]);
        u.kept.resume = vec![3];
        u.save();
        let mut same = Updates::load(dir.join("update.json"));
        assert!(!same.fresh && same.arrived().is_empty() && same.available().is_some());
        (u.kept.from, u.kept.resume) = (Some("0.0.1".into()), vec![3]);
        u.save();
        let mut next = Updates::load(dir.join("update.json"));
        assert!(next.fresh && next.arrived() == [3]);
        assert!(!Updates::load(dir.join("update.json")).fresh, "said once");
        // The new version did not stay open: this one says so, once, and goes on with everything.
        (u.kept.from, u.kept.resume, u.kept.came_back) = (None, vec![4], true);
        u.save();
        let mut back = Updates::load(dir.join("update.json"));
        assert!(!back.fresh && matches!(back.step, Step::NotInstalled(_)) && back.arrived() == [4]);
        assert!(Updates::load(dir.join("update.json")).step == Step::Rest);
        (u.kept.resume, u.kept.came_back) = (vec![], false);
        // The version that runs has something to tell too.
        u.hear(News::Newest(Ok(r(VERSION))), 70);
        assert!(u.available().is_none() && u.about().is_some());
        _ = fs::remove_dir_all(dir);
    }
}
