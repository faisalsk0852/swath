//! Does the extension still catch downloads? A browser can lose it without a word: Firefox forgets
//! an add-on that is not signed, Chrome and Edge switch it off together with Developer mode.
//! The extension says hello whenever it starts, and `swath-host` notes the time of that, and
//! of every download it has handed over.
use crate::browsers::{open_process, signed};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant, SystemTime},
};
use swath_core::Browser;

/// So long after its window shows up, a browser has loaded its extensions.
const PATIENCE: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Link {
    /// The extension has not said hello yet, on this computer.
    Never,
    /// The browser is open and the extension is there.
    Catching,
    /// The browser is open, no word from the extension so far. Ask again after 15 s.
    Waiting,
    /// The browser is not open; the extension was there the last time.
    Closed,
    /// The browser has lost the extension, so downloads stay with the browser.
    Gone { open: bool },
}

/// Takes about 1 ms, sometimes 5: it reads two small files and goes through the windows.
/// shortcut: an extension that is removed counts until the browser ends; only an open connection
/// would tell at once, at the price of one more process per browser.
pub fn state(browser: &'static Browser, data_dir: &Path) -> Link {
    static SEEN: Mutex<BTreeMap<&str, (u32, Instant)>> = Mutex::new(BTreeMap::new());
    let open = open_process(browser);
    let open = {
        let mut all = SEEN.lock().unwrap();
        let before = all.remove(browser.id);
        open.map(|(id, started)| {
            let seen = before.filter(|s| s.0 == id).unwrap_or((id, Instant::now()));
            all.insert(browser.id, seen);
            Open { started, seen_for: seen.1.elapsed() }
        })
    };
    let hello = fs::metadata(hello_file(browser, data_dir)).and_then(|m| m.modified()).ok();
    // Names the hello it is about, so a new hello ends it even if both are written at once.
    let gone_file = data_dir.join(format!("gone-{}", browser.id));
    let (now, noted) = (format!("{hello:?}"), fs::read_to_string(&gone_file).unwrap_or_default());
    let forgets = browser.firefox && !signed();
    let link = decide(hello, noted == now, open, forgets);
    if matches!(link, Link::Gone { .. }) && noted != now {
        let _ = fs::write(gone_file, now); // only for the time when the browser is closed again
    }
    link
}

struct Open {
    started: SystemTime,
    /// How long we know of its window. Not its age: Edge and Chrome keep running without a window
    /// and load the extensions only when one opens.
    seen_for: Duration,
}

fn decide(hello: Option<SystemTime>, known_gone: bool, open: Option<Open>, forgets: bool) -> Link {
    match (hello, open) {
        (None, _) => Link::Never,
        (Some(hello), Some(open)) if hello >= open.started => Link::Catching,
        (_, Some(open)) if !known_gone && open.seen_for < PATIENCE => Link::Waiting,
        (_, Some(_)) => Link::Gone { open: true },
        (_, None) if known_gone || forgets => Link::Gone { open: false },
        (_, None) => Link::Closed,
    }
}

/// The extension in this browser has just started or caught a download. Works without the app.
pub fn note_hello(browser: &Browser, data_dir: &Path) -> io::Result<()> {
    fs::create_dir_all(data_dir)?;
    fs::write(hello_file(browser, data_dir), "The time of this file says when Swath last heard from the extension.")
}

fn hello_file(browser: &Browser, data_dir: &Path) -> PathBuf {
    data_dir.join(format!("hello-{}", browser.id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decides() {
        let at = |s| SystemTime::UNIX_EPOCH + Duration::from_secs(s);
        let open = |started, seen_for| Some(Open { started: at(started), seen_for: Duration::from_secs(seen_for) });
        let hello = Some(at(100));

        assert_eq!(decide(None, false, open(90, 60), false), Link::Never);
        assert_eq!(decide(None, false, None, true), Link::Never);
        // Said hello after the browser started, even within the first second after Connect.
        assert_eq!(decide(hello, false, open(90, 0), false), Link::Catching);
        assert_eq!(decide(hello, false, open(90, 60), true), Link::Catching);
        // A new start: first there is time to say hello, then it is lost.
        assert_eq!(decide(hello, false, open(200, 14), false), Link::Waiting);
        assert_eq!(decide(hello, false, open(200, 15), false), Link::Gone { open: true });
        // Known from before: no need to wait again.
        assert_eq!(decide(hello, true, open(300, 0), false), Link::Gone { open: true });
        assert_eq!(decide(hello, true, None, false), Link::Gone { open: false });
        // Closed: Firefox forgets an add-on that is not signed.
        assert_eq!(decide(hello, false, None, false), Link::Closed);
        assert_eq!(decide(hello, false, None, true), Link::Gone { open: false });
    }

    #[test]
    fn notes_the_hello_per_browser() {
        let dir = std::env::temp_dir().join(format!("swath-hello-{}", std::process::id()));
        let [chrome, edge, brave] = ["chrome", "edge", "brave"].map(|id| swath_core::browser(id).unwrap());
        assert_eq!(state(edge, &dir), Link::Never);
        note_hello(edge, &dir).unwrap();
        assert_ne!(state(edge, &dir), Link::Never);
        assert_eq!(state(chrome, &dir), Link::Never);
        note_hello(brave, &dir).unwrap();
        assert_eq!(state(chrome, &dir), Link::Never, "Brave is not Chrome");
        assert!(dir.join("hello-edge").is_file(), "the name that version 0.1.3 gave it");
        fs::remove_dir_all(&dir).unwrap();
    }
}
