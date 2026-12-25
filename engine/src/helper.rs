//! The free program yt-dlp, which knows how 1,800 sites hand out their videos. Swath gets it from GitHub when a
//! person asks for it, never runs it unchecked, and asks it only what is on a page: what it finds, Swath loads
//! itself. Rules: docs/SITES.md. What it answers is read in `answer`.
use crate::{Engine, answer, file, http, lock, os, store};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{Command as Program, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    thread,
    time::{Duration, Instant},
};
use swath_core::{Command, HELPER_SIZE, Id, Search, Why, now};

/// Where it comes from, and from nowhere else. This always leads to the newest version. GitHub's list of versions
/// would tell more, but it answers one address only 60 times an hour, and whole offices share one.
const HOME: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest/download";
const FILE: &str = if cfg!(target_os = "macos") { "yt-dlp_macos" } else { "yt-dlp.exe" };
const SUMS: &str = "SHA2-256SUMS";
const RECORD: &str = "yt-dlp.json";
/// It has 24 MB for Windows and 38 MB for the Mac.
const MOST: usize = 200 << 20;
/// Half a megabyte is much for a page.
const ANSWER: usize = 16 << 20;
/// For one page. It needs 3 to 12 s, most of it for its own start.
const LONGEST: Duration = Duration::from_secs(60);
/// For the server that has the video to begin its answer.
const WAIT: Duration = Duration::from_secs(20);
/// Each takes a processor for some seconds, and 100 MB of memory.
const AT_ONCE: usize = 2;
const HOUR: u64 = 3600;
const WEEK: u64 = 7 * 24 * HOUR;

/// The address of the page comes last, and nothing else from outside is ever in here.
const ARGS: [&str; 21] = [
    // Nothing of what the person may have set up for a yt-dlp of their own, nor other programs.
    "--ignore-config",
    "--no-plugin-dirs",
    "--no-js-runtimes",
    "--no-remote-components",
    "--no-cache-dir",
    // Its parts for YouTube, also the one for archived videos. Pages that show one of YouTube's have no video then.
    "--use-extractors",
    "default,-.*youtube.*",
    "--default-search",
    "error",
    "--no-playlist",
    "--playlist-items",
    "1",
    "--socket-timeout",
    "10",
    "--extractor-retries",
    "1",
    "--color",
    "never",
    "--no-warnings",
    "--dump-single-json",
    "--",
];

pub struct Helper {
    dir: PathBuf,
    now: Mutex<Now>,
}

#[derive(Default)]
struct Now {
    /// The program that is here.
    kept: Option<Kept>,
    /// While it is loaded for the first time: the bytes that are here, and all.
    getting: Option<(u64, u64)>,
    /// Why it did not arrive the last time.
    failed: Option<Why>,
    /// Looking for a newer one.
    renewing: bool,
    /// Unix seconds of the last time, also when nothing came of it. One that arrives damaged must not be loaded
    /// again for every page.
    tried: u64,
    looks: Vec<Entry>,
    /// How many of them have a thread.
    runs: usize,
    /// Programs that run, and how many there have been.
    programs: (usize, u64),
}

/// What stays from one start to the next. The sum stands for the version, and it is in the name of the file, so a
/// new one never gets in the way of an old one that still runs.
#[derive(Clone, Serialize, Deserialize)]
struct Kept {
    sum: String,
    size: u64,
    /// Unix seconds of the last time that this was the newest.
    checked: u64,
}

impl Kept {
    fn path(&self, dir: &Path) -> PathBuf {
        dir.join(format!("yt-dlp-{}{}", &self.sum[..16], if cfg!(windows) { ".exe" } else { "" }))
    }
}

struct Entry {
    id: Id,
    page: String,
    at: At,
    stop: Arc<AtomicBool>,
}

enum At {
    /// For the program, or for a free place.
    Waits,
    Runs,
    Ended(Result<Id, Why>),
}

impl Helper {
    pub fn load(data_dir: &Path) -> Helper {
        let dir = data_dir.join("helper");
        let kept = store::load::<Kept>(&dir.join(RECORD)).ok().flatten().map(|k| k.0);
        let there = |k: &Kept| is_sum(&k.sum) && fs::metadata(k.path(&dir)).is_ok_and(|m| m.len() == k.size);
        let kept = kept.filter(there);
        let ours = kept.as_ref().map(|k| k.path(&dir));
        // What an older version or a kill has left.
        for e in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let (path, name) = (e.path(), e.file_name().to_string_lossy().into_owned());
            if name.starts_with("run-") {
                _ = fs::remove_dir_all(path);
            } else if name.starts_with("yt-dlp-") && Some(&path) != ours.as_ref() {
                _ = fs::remove_file(path);
            }
        }
        Helper { dir, now: Mutex::new(Now { kept, ..Now::default() }) }
    }

    /// At the end of Swath: until no program of ours runs any more, but not long.
    pub fn wait(&self) {
        let end = Instant::now() + Duration::from_secs(1);
        while lock(&self.now).programs.0 > 0 && Instant::now() < end {
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// The program, if it is still the one that was checked. If not, it is as if there were none.
    fn checked(&self) -> Option<PathBuf> {
        let kept = lock(&self.now).kept.clone()?;
        let path = kept.path(&self.dir);
        let same = fs::read(&path).is_ok_and(|data| sum(&data).as_ref() == Some(&kept.sum));
        if !same {
            lock(&self.now).kept = None;
        }
        same.then_some(path)
    }

    /// Asks the program what is on a page.
    fn ask(&self, exe: &Path, page: &str, go: &dyn Fn() -> bool) -> Result<Vec<u8>, Why> {
        let mut page = http::link(page).map_err(|f| f.why())?;
        // It gets no sign-in.
        _ = (page.set_username(""), page.set_password(None));
        let tmp = {
            let mut now = lock(&self.now);
            now.programs = (now.programs.0 + 1, now.programs.1 + 1);
            self.dir.join(format!("run-{}", now.programs.1))
        };
        #[cfg(feature = "hooks")]
        let longest = crate::hooks::helper(&self.dir).map_or(LONGEST, |h| h.1);
        #[cfg(not(feature = "hooks"))]
        let longest = LONGEST;
        let said = fs::create_dir_all(&tmp).and_then(|_| run(command(exe, &page, &tmp), longest, go));
        // It unpacks 30 MB there at each start, and cannot tidy up when it is stopped.
        for _ in 0..20 {
            if !tmp.exists() || fs::remove_dir_all(&tmp).is_ok() {
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        lock(&self.now).programs.0 -= 1;
        match said {
            Ok(Said::Answer(json)) => Ok(json),
            Ok(Said::Error(text)) => Err(reason(&text)),
            Ok(Said::Late) => Err(Why::Other("This page takes too long. Try again later.".into())),
            Ok(Said::Stopped) => Err(Why::Dropped),
            Err(_) => Err(Why::Other("yt-dlp does not start. A virus scanner may hold it back.".into())),
        }
    }
}

impl Engine {
    /// Looks for the video of a web page. Returns at once; `looking` tells how far it is, and `wake` says when to
    /// ask. It stays known until `forget`.
    pub fn look(&self, page: &str) -> Id {
        let core = &self.0.core;
        let id = core.next_id.fetch_add(1, Relaxed);
        let at = match http::link(page) {
            Ok(u) if answer::leads_to_youtube(u.as_str()) => At::Ended(Err(Why::YouTube)),
            Ok(_) => At::Waits,
            Err(f) => At::Ended(Err(f.why())),
        };
        {
            let mut now = lock(&core.helper.now);
            if !now.waited_for() {
                now.failed = None;
            }
            now.looks.push(Entry { id, page: page.into(), at, stop: Arc::default() });
        }
        self.go_on();
        id
    }

    pub fn looking(&self, id: Id) -> Option<Search> {
        let now = lock(&self.0.core.helper.now);
        let entry = now.looks.iter().find(|l| l.id == id)?;
        Some(match (&entry.at, now.getting) {
            (At::Ended(Ok(id)), _) => Search::Found(*id),
            (At::Ended(Err(why)), _) => Search::Nothing(why.clone()),
            (At::Waits, Some((done, all))) if now.kept.is_none() => Search::Getting(done, all),
            (At::Waits, None) if now.kept.is_none() => Search::NeedsHelper(now.failed.clone()),
            _ => Search::Looking,
        })
    }

    /// Which page a look is about. None: there is no such look.
    pub fn page(&self, id: Id) -> Option<String> {
        lock(&self.0.core.helper.now).looks.iter().find(|l| l.id == id).map(|l| l.page.clone())
    }

    /// Nobody waits for it any more. A video that was found stays in the list.
    pub fn forget(&self, id: Id) {
        for l in lock(&self.0.core.helper.now).looks.extract_if(.., |l| l.id == id) {
            l.stop.store(true, Relaxed);
        }
    }

    /// The bytes that the program takes on the disk. None: it is not here.
    pub fn helper(&self) -> Option<u64> {
        lock(&self.0.core.helper.now).kept.as_ref().map(|k| k.size)
    }

    /// Loads the program, for as long as a page waits for it, and then goes on with those pages. Only after a
    /// person has said yes.
    pub fn get_helper(&self) {
        {
            let mut now = lock(&self.0.core.helper.now);
            if now.getting.is_some() || now.kept.is_some() {
                return;
            }
            (now.getting, now.failed) = (Some((0, HELPER_SIZE)), None);
        }
        let e = self.clone();
        thread::spawn(move || {
            let core = &e.0.core;
            let mut shown = Instant::now();
            let new = e.fetch(None, &mut |done, all| {
                let mut now = lock(&core.helper.now);
                now.getting = Some((done, all.unwrap_or(HELPER_SIZE)));
                let go = now.waited_for() && !core.closing.load(Relaxed);
                drop(now);
                if shown.elapsed() > Duration::from_millis(100) {
                    shown = Instant::now();
                    (e.0.wake)();
                }
                go
            });
            {
                let mut now = lock(&core.helper.now);
                now.getting = None;
                match new {
                    Ok(kept) => now.kept = Some(kept),
                    Err(why) => now.failed = Some(why).filter(|_| now.waited_for()),
                }
            }
            (e.0.wake)();
            e.go_on();
        });
    }

    /// Deletes the program. The next page that needs it asks again.
    pub fn remove_helper(&self) {
        let h = &self.0.core.helper;
        lock(&h.now).kept = None;
        // The record first: without it a file that is still in use counts for nothing, and the next start deletes it.
        for ending in ["", "bak", "tmp"] {
            _ = fs::remove_file(h.dir.join(RECORD).with_added_extension(ending));
        }
        _ = fs::remove_dir_all(&h.dir);
    }

    /// Gives waiting pages a thread, as long as there are free places.
    fn go_on(&self) {
        let mut now = lock(&self.0.core.helper.now);
        while now.kept.is_some() && now.runs < AT_ONCE {
            let Some(l) = now.looks.iter_mut().find(|l| matches!(l.at, At::Waits)) else { return };
            l.at = At::Runs;
            let (e, id, page, stop) = (self.clone(), l.id, l.page.clone(), l.stop.clone());
            now.runs += 1;
            thread::spawn(move || e.run_look(id, &page, &stop));
        }
    }

    fn run_look(&self, id: Id, page: &str, stop: &AtomicBool) {
        let core = &self.0.core;
        let found = self.find(page, &|| !stop.load(Relaxed) && !core.closing.load(Relaxed));
        {
            let mut now = lock(&core.helper.now);
            now.runs -= 1;
            match (now.looks.iter_mut().find(|l| l.id == id), found) {
                (Some(l), Some(end)) => l.at = At::Ended(end),
                (Some(l), None) => l.at = At::Waits,
                (None, Some(Ok(download))) => self.send(Command::Cancel(download)),
                (None, _) => {}
            }
        }
        (self.0.wake)();
        self.go_on();
        // Now, so that nobody waits for it.
        self.renew(WEEK, &|| !core.closing.load(Relaxed));
    }

    /// None: the program is not here any more.
    fn find(&self, page: &str, go: &dyn Fn() -> bool) -> Option<Result<Id, Why>> {
        let once = || {
            let exe = self.0.core.helper.checked()?;
            Some(self.0.core.helper.ask(&exe, page, go).and_then(|json| self.take(page, &json, go)))
        };
        let first = once()?;
        // Sites change, and what an old version cannot read a new one may.
        let final_word = |w: &Why| matches!(w, Why::YouTube | Why::Protected | Why::Offline | Why::Dropped);
        if first.as_ref().err().is_some_and(|w| !final_word(w)) && self.renew(HOUR, go) { once() } else { Some(first) }
    }

    /// Puts the first of the videos in the answer that works into the list.
    fn take(&self, page: &str, json: &[u8], go: &dyn Fn() -> bool) -> Result<Id, Why> {
        let mut why = None;
        for r in answer::videos(page, json)? {
            if !go() {
                return Err(Why::Dropped);
            }
            match self.offer(r, WAIT) {
                Ok(id) => return Ok(id),
                Err(w) => _ = why.get_or_insert(w),
            }
        }
        Err(match why.unwrap_or(Why::NoVideo) {
            Why::WebPage | Why::BadLink | Why::NotFound => Why::NoVideo,
            Why::ServerError(_) => Why::Other("The site keeps this video to itself. It can't be downloaded.".into()),
            why => why,
        })
    }

    /// Looks for a newer version when the last look is at least so many seconds ago. True: there is one, and it
    /// is in its place.
    fn renew(&self, after: u64, go: &dyn Fn() -> bool) -> bool {
        let h = &self.0.core.helper;
        let old = {
            let mut now = lock(&h.now);
            // A clock that was set back must not keep an old version for years.
            let time = swath_core::now();
            let due = |k: &Kept| time.abs_diff(k.checked) >= after && time.abs_diff(now.tried) >= HOUR;
            let Some(old) = now.kept.clone().filter(|k| due(k) && !now.renewing) else { return false };
            (now.renewing, now.tried) = (true, time);
            old
        };
        let new = self.fetch(Some(&old), &mut |_, _| go());
        let mut now = lock(&h.now);
        now.renewing = false;
        let Ok(new) = new else { return false };
        let is_newer = new.sum != old.sum;
        if now.kept.is_none() {
            // Removed meanwhile.
            drop(now);
            self.remove_helper();
            return false;
        }
        if is_newer {
            // One that still runs goes at the next start.
            _ = fs::remove_file(old.path(&h.dir));
        }
        now.kept = Some(new);
        is_newer
    }

    /// The newest version, checked and in its place. Nothing is loaded when it is `old`.
    fn fetch(&self, old: Option<&Kept>, step: &mut dyn FnMut(u64, Option<u64>) -> bool) -> Result<Kept, Why> {
        let dir = &self.0.core.helper.dir;
        #[cfg(feature = "hooks")]
        let home = crate::hooks::helper(dir).map_or(HOME.to_owned(), |h| h.0);
        #[cfg(not(feature = "hooks"))]
        let home = HOME;
        let sums = self.get_of(&format!("{home}/{SUMS}"), 1 << 16, |_, _| step(0, None))?;
        let right = sum_of(&sums).ok_or_else(damaged)?;
        let kept = match old.filter(|o| o.sum == right) {
            Some(old) => Kept { checked: now(), ..old.clone() },
            None => {
                let data = self.get_of(&format!("{home}/{FILE}"), MOST, step)?;
                if sum(&data).as_ref() != Some(&right) {
                    return Err(damaged());
                }
                let kept = Kept { sum: right, size: data.len() as u64, checked: now() };
                put(&data, &kept.path(dir)).map_err(|e| file::why(&e, dir, kept.size))?;
                kept
            }
        };
        store::save(&dir.join(RECORD), &kept).map_err(|e| file::why(&e, dir, kept.size))?;
        Ok(kept)
    }
}

impl Now {
    /// Is there a page that needs the program?
    fn waited_for(&self) -> bool {
        self.looks.iter().any(|l| matches!(l.at, At::Waits))
    }
}

fn damaged() -> Why {
    Why::Other("The file arrived damaged.".into())
}

fn put(data: &[u8], path: &Path) -> io::Result<()> {
    path.parent().map_or(Ok(()), fs::create_dir_all)?;
    let tmp = path.with_added_extension("tmp");
    let mut f = fs::File::create(&tmp)?;
    f.write_all(data)?;
    os::flush(&f)?;
    drop(f);
    os::may_run(&tmp)?;
    file::replace(&tmp, path)
}

fn is_sum(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn sum(data: &[u8]) -> Option<String> {
    Some(os::sha256(data)?.iter().map(|b| format!("{b:02x}")).collect())
}

/// The sum of our file from the list of all files: "4ecf26...  yt-dlp.exe".
fn sum_of(list: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(list).ok()?;
    let ours = |l: &str| {
        let (sum, name) = l.split_once(' ')?;
        (name.trim().trim_start_matches('*') == FILE).then(|| sum.to_ascii_lowercase())
    };
    text.lines().find_map(ours).filter(|s| is_sum(s))
}

fn command(exe: &Path, page: &Url, tmp: &Path) -> Program {
    let mut c = Program::new(exe);
    c.args(ARGS).arg(page.as_str()).current_dir(tmp);
    ["TMP", "TEMP", "TMPDIR"].iter().for_each(|name| _ = c.env(name, tmp));
    c.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    c
}

enum Said {
    Answer(Vec<u8>),
    /// What it wrote about its errors.
    Error(String),
    Late,
    Stopped,
}

fn run(c: Program, longest: Duration, go: &dyn Fn() -> bool) -> io::Result<Said> {
    let start = Instant::now();
    let mut tree = os::Tree::start(c)?;
    fn read(from: Option<impl Read + Send + 'static>, most: usize) -> thread::JoinHandle<Vec<u8>> {
        thread::spawn(move || {
            let mut all = vec![];
            // One byte more than allowed tells that it was too much.
            _ = from.map(|f| f.take(most as u64 + 1).read_to_end(&mut all));
            all
        })
    }
    let (out, err) = (read(tree.child.stdout.take(), ANSWER), read(tree.child.stderr.take(), 1 << 16));
    let code = loop {
        match tree.child.try_wait()? {
            Some(code) => break code,
            None if !go() => return Ok(Said::Stopped),
            None if start.elapsed() > longest => return Ok(Said::Late),
            None => thread::sleep(Duration::from_millis(20)),
        }
    };
    // Whatever it has started and left behind would keep both pipes open.
    drop(tree);
    let (out, err) = (out.join().unwrap_or_default(), err.join().unwrap_or_default());
    match code.success() && !out.is_empty() && out.len() <= ANSWER {
        true => Ok(Said::Answer(out)),
        false => Ok(Said::Error(String::from_utf8_lossy(&err).into_owned())),
    }
}

/// In our words what it says about a page that it cannot read.
fn reason(text: &str) -> Why {
    let line = text.lines().find(|l| l.starts_with("ERROR:")).unwrap_or_default();
    if line.split([' ', '\'', '"', ')']).any(answer::leads_to_youtube) || line.contains("extractor (Youtube") {
        return Why::YouTube;
    }
    let line = line.to_ascii_lowercase();
    let has = |some: &[&str]| some.iter().any(|s| line.contains(s));
    let say = |s: &str| Why::Other(s.into());
    match () {
        _ if has(&["drm"]) => Why::Protected,
        _ if has(&["--cookies", "--username", "logged-in", "log in", "login", "sign in", "authentication"]) => {
            say("This page wants you to sign in. Swath can't do that for you.")
        }
        _ if has(&["geo restriction", "geo-restrict", "your country", "your location", "your region"]) => {
            say("Not shown in your country. The site keeps this video to other places.")
        }
        _ if has(&["unsupported url", "no video", "no media", "no formats", "http error 404", "http error 410"]) => Why::NoVideo,
        _ if !os::online() => Why::Offline,
        _ if has(&["http error 401", "http error 403", "http error 429"]) => say("The site keeps Swath out. Try again later."),
        _ if has(&["unable to download", "timed out", "http error", "connection"]) => {
            say("The site does not answer. Try again later.")
        }
        _ => answer::nonsense(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    #[test]
    fn sums() {
        for data in [&b""[..], b"abc", &[7; 100_000]] {
            let right: String = Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect();
            assert_eq!(sum(data), Some(right));
        }
        let (a, b) = ("a".repeat(64), "b".repeat(64));
        let list = |ours: &str| format!("{a}  yt-dlp\n{b}  {ours}\r\n{a}  {FILE}.zip\n");
        for good in [FILE.to_owned(), format!("*{FILE}")] {
            assert_eq!(sum_of(list(&good).as_bytes()), Some(b.clone()), "{good}");
        }
        for bad in [list("other"), format!("{a}{FILE}"), format!("abc  {FILE}"), format!("{}  {FILE}", "../".repeat(21) + "a"), String::new()] {
            assert_eq!(sum_of(bad.as_bytes()), None, "{bad}");
        }
        assert_eq!(sum_of(&[0xFF, 0xFE]), None);
    }

    #[test]
    fn nothing_from_outside_among_the_words_for_the_program() {
        let page = http::link("https://a.org/ --exec=calc?a=\"b\"&c='d' e\n--exec").unwrap();
        let c = command(Path::new("yt-dlp"), &page, Path::new("tmp"));
        let args: Vec<_> = c.get_args().map(|a| a.to_str().unwrap()).collect();
        assert_eq!(args[..ARGS.len()], ARGS);
        assert_eq!(args[ARGS.len() - 1..].len(), 2);
        assert!(args[ARGS.len()].starts_with("https://a.org/%20--exec=calc?") && !args[ARGS.len()].contains([' ', '"', '\n']));
    }

    #[test]
    fn errors_in_our_words() {
        for (text, why) in [
            ("ERROR: [KnownDRM] x: The requested site is known to use DRM protection.", Why::Protected),
            ("ERROR: [x] 1: This video is DRM protected", Why::Protected),
            ("WARNING: hm\nERROR: Unsupported URL: http://a.org/", Why::NoVideo),
            ("ERROR: [twitter] 1: No video could be found in this tweet", Why::NoVideo),
            ("ERROR: No suitable extractor (Youtube) found for URL https://www.youtube.com/v/a", Why::YouTube),
            ("ERROR: Unsupported URL: https://www.youtube.com/embed/a", Why::YouTube),
        ] {
            assert_eq!(reason(text), why, "{text}");
        }
        for (text, word) in [
            ("ERROR: [vimeo] 1: The web client only works when logged-in. Use --cookies", "sign in"),
            ("ERROR: [Reddit] 6: Account authentication is required. Use --cookies-from-browser", "sign in"),
            ("ERROR: [Npr] 1: Unable to download JSON metadata: HTTP Error 403: Forbidden", "keeps Swath out"),
            ("ERROR: [a] 1: The uploader has not made this video available in your country", "country"),
            ("ERROR: [a] 1: Unable to download webpage: timed out", "does not answer"),
            ("Traceback (most recent call last)", "can't read this page"),
            ("", "can't read this page"),
        ] {
            assert!(matches!(&reason(text), Why::Other(w) if w.contains(word)) || reason(text) == Why::Offline, "{text}: {:?}", reason(text));
        }
    }
}
