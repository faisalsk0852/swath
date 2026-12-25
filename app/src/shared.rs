//! What every window can see and do.
#[cfg(feature = "demo")]
pub use crate::demo::{Engine, Link, firefox_forgets, link};
use eframe::egui::{Context, ViewportId};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};
#[cfg(not(feature = "demo"))]
pub use swath_engine::Engine;
#[cfg(not(feature = "demo"))]
pub use swath_link::state::Link;
use crate::{copied::Copied, feedback::Feedback, update::Updates, win, small_windows::AddLink, words};
use swath_core::{Command, Id, Settings, Snapshot, State, Why};

pub struct Shared {
    pub engine: Engine,
    /// Refreshed at the start of every frame.
    pub snapshot: Arc<Snapshot>,
    pub settings: Arc<Settings>,
    /// The add-link window is open.
    pub adding: bool,
    /// The links in it, or in the box of the empty main window.
    pub add: AddLink,
    /// The main window is wanted for a new link for this download.
    pub new_link: Option<swath_core::Id>,
    /// Download was pressed for this new file and no other. Its small window opens.
    pub started: Option<swath_core::Id>,
    /// The video of a web page, found just now. The window with its qualities opens.
    pub found: Option<swath_core::Id>,
    pub copied: Copied,
    /// The setup window is open for this browser.
    pub setup: Option<Setup>,
    pub refused: Refused,
    pub updates: Updates,
    pub feedback: Feedback,
}

/// A browser that the person is connecting. Comes from `win::browser_setup`.
pub struct Setup {
    pub browser: &'static str,
    /// The extension, to drag into Chrome or Edge.
    pub folder: PathBuf,
    /// What the person pastes first: the address of the page of extensions, or the path of the file for Firefox.
    pub paste: String,
    /// Connect was pressed, and the window has not noticed yet.
    pub fresh: bool,
    /// The extension has reported in since then.
    pub connected: bool,
}

impl Shared {
    pub fn send(&self, c: Command) {
        self.engine.send(c);
    }

    /// Moves a finished file or deletes it. A reason against it comes back through `refused`.
    pub fn change_file(&mut self, c: Command) {
        self.refused.wanted(&c);
        self.send(c);
    }

    /// Pauses everything that can carry on later. The others would lose what has arrived, so they go on.
    pub fn pause_all(&self) {
        let mut all: Vec<_> = self.snapshot.downloads.iter().filter(|d| words::can_pause(d)).collect();
        // The line first, or the next one in it would start as soon as a place is free.
        all.sort_by_key(|d| d.state != State::Waiting);
        all.iter().for_each(|d| self.send(Command::Pause(d.id)));
    }

    /// Changes settings, shows them at once and tells the engine.
    pub fn change(&mut self, f: impl FnOnce(&mut Settings)) {
        let mut s = (*self.settings).clone();
        f(&mut s);
        self.settings = Arc::new(s.clone());
        self.engine.send(Command::SetSettings(Box::new(s)));
    }
}

/// As in `Settings::browsers_off`, and what people call them.
pub const BROWSERS: [(&str, &str); 3] = [("chrome", "Chrome"), ("edge", "Edge"), ("firefox", "Firefox")];

#[cfg(not(feature = "demo"))]
fn link(id: &str) -> Link {
    let b = swath_link::browsers::Browser::ALL.into_iter().find(|b| b.id() == id);
    b.map_or(Link::Never, |b| swath_link::state::state(b, &win::data_dir()))
}

/// Mozilla has not signed the add-on.
#[cfg(not(feature = "demo"))]
fn firefox_forgets() -> bool {
    !swath_link::browsers::signed()
}

/// What is known about each browser, in the order of `BROWSERS`.
#[derive(Clone, Copy)]
struct Known {
    links: [Link; 3],
    installed: [bool; 3],
    firefox_forgets: bool,
}

pub fn is_connected(l: Link) -> bool {
    !matches!(l, Link::Never | Link::Gone { .. })
}

/// Whether each browser still has the extension. Asked when somebody looks, never in the background.
pub struct Browsers {
    /// None: nobody has looked yet.
    known: Option<Known>,
    pub ask: fn(&str) -> Link,
    pub has: fn(&str) -> bool,
    asked: f64,
    /// A few milliseconds would be a dropped frame, so another thread asks.
    answer: Option<mpsc::Receiver<Known>>,
    front: bool,
}

impl Default for Browsers {
    fn default() -> Self {
        Self { known: None, ask: link, has: win::has_browser, asked: f64::NEG_INFINITY, answer: None, front: false }
    }
}

impl Browsers {
    /// Once in every frame of the main window. `page`: the page Browsers is open.
    pub fn look(&mut self, ctx: &Context, page: bool) {
        if let Some(answer) = &self.answer {
            match answer.try_recv() {
                Ok(new) => (self.known, self.answer) = (Some(new), None),
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => self.answer = None,
            }
        }
        let waits = self.known.is_some_and(|k| k.links.contains(&Link::Waiting));
        let (now, front) = ctx.input(|i| (i.time, i.viewport().focused == Some(true)));
        let came = front && !self.front;
        self.front = front;
        // The page asks when it is drawn, and by itself every 2 s. Elsewhere only a browser that has just
        // started is asked again, when it has had time to load its extensions.
        let again = match page {
            true => Some((0.25, 2.0)),
            false if front && waits => Some((16.0, 16.0)),
            false => None,
        };
        if self.answer.is_none() && (came || again.is_some_and(|a| now - self.asked >= a.0)) {
            let (tx, rx) = mpsc::channel();
            let (ask, has, ctx) = (self.ask, self.has, ctx.clone());
            std::thread::spawn(move || {
                let links = BROWSERS.map(|b| ask(b.0));
                _ = tx.send(Known { links, installed: BROWSERS.map(|b| has(b.0)), firefox_forgets: firefox_forgets() });
                ctx.request_repaint_of(ViewportId::ROOT);
            });
            (self.answer, self.asked) = (Some(rx), now);
        }
        if let Some((_, latest)) = again {
            ctx.request_repaint_after_secs((self.asked + latest - now).max(0.0) as f32);
        }
    }

    /// An answer is on its way.
    #[cfg(test)]
    pub fn is_asking(&self) -> bool {
        self.answer.is_some()
    }

    pub fn is_known(&self) -> bool {
        self.known.is_some()
    }

    /// The browsers on this PC: id, name and state.
    pub fn all(&self) -> impl Iterator<Item = (&'static str, &'static str, Link)> {
        let all = self.known.map(|k| BROWSERS.into_iter().zip(k.links).zip(k.installed));
        // One that is catching is there, wherever it is installed.
        let there = all.into_iter().flatten().filter(|((_, l), installed)| *installed || *l == Link::Catching);
        there.map(|(((id, name), l), _)| (id, name, l))
    }

    /// The browsers to choose from while none is connected, else nothing.
    pub fn to_connect(&self) -> Vec<&'static str> {
        if self.all().any(|b| is_connected(b.2)) { vec![] } else { self.all().map(|b| b.0).collect() }
    }

    pub fn forgets(&self, id: &str) -> bool {
        id == "firefox" && self.known.is_some_and(|k| k.firefox_forgets)
    }

    /// The first browser that is open and has lost Swath, unless the person knows or wants it so.
    pub fn lost(&self, s: &Settings) -> Option<(&'static str, &'static str)> {
        let quiet = |id: &str| s.browsers_hidden.iter().chain(&s.browsers_off).any(|b| b == id);
        self.all().find(|b| b.2 == Link::Gone { open: true } && !quiet(b.0)).map(|b| (b.0, b.1))
    }

    /// It has Swath, so losing it would be news again.
    pub fn catches(&self, id: &str) -> bool {
        self.all().any(|b| b.0 == id && b.2 == Link::Catching)
    }
}

/// Finished files that were not moved or deleted. The reason stands in their row for a while.
#[derive(Default)]
pub struct Refused {
    /// Whether the file was to be deleted; the engine only says why something did not work.
    deleting: HashMap<Id, bool>,
    shown: HashMap<Id, (Instant, String)>,
}

impl Refused {
    const TIME: Duration = Duration::from_secs(8);

    /// Tell it every command before it goes to the engine.
    pub fn wanted(&mut self, c: &Command) {
        let (id, delete) = match c {
            Command::Move { id, .. } => (*id, false),
            Command::Delete(id) => (*id, true),
            _ => return,
        };
        self.deleting.insert(id, delete);
        self.hide(id);
    }

    /// What `Engine::refused` returns.
    pub fn add(&mut self, new: Vec<(Id, Why)>, now: Instant) {
        self.shown.retain(|_, s| now < s.0);
        for (id, why) in new {
            let delete = self.deleting.remove(&id) == Some(true);
            self.shown.insert(id, (now + Self::TIME, words::refused(delete, &why)));
        }
    }

    /// The reason, and how much longer it shows.
    pub fn reason(&self, id: Id, now: Instant) -> Option<(&str, Duration)> {
        let (end, text) = self.shown.get(&id)?;
        (now < *end).then(|| (text.as_str(), *end - now))
    }

    /// The person has read it.
    pub fn hide(&mut self, id: Id) {
        self.shown.remove(&id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `browsers_seen` was a setting until the browsers could be asked.
    #[cfg(not(feature = "demo"))]
    #[test]
    fn settings_with_an_old_field_still_load() {
        let dir = std::env::temp_dir().join(format!("swath-old-settings-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("settings.json");
        std::fs::write(&file, r#"{ "browsers_off": ["edge"], "browsers_seen": ["chrome", "edge"], "line_mbps": 77 }"#).unwrap();
        let e = Engine::start(dir.clone(), || {}).unwrap();
        let s = (*e.settings()).clone();
        assert!(s.browsers_off == ["edge"] && s.line_mbps == 77 && s.browsers_hidden.is_empty());
        // The next save leaves the old field out and keeps the rest.
        e.send(Command::SetSettings(Box::new(Settings { line_mbps: 78, ..s })));
        e.stop();
        let new = std::fs::read_to_string(&file).unwrap();
        assert!(new.contains("78") && new.contains("edge") && !new.contains("browsers_seen"), "{new}");
        _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_reason_shows_for_eight_seconds_or_until_a_click() {
        let mut r = Refused::default();
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        let changed = || Why::Other("The file has changed.".into());
        r.wanted(&Command::Delete(1));
        r.wanted(&Command::Move { id: 2, dir: "D:/x".into() });
        r.wanted(&Command::Pause(3));
        assert!(r.reason(1, start).is_none(), "nothing went wrong yet");

        r.add(vec![(1, changed()), (2, changed())], start);
        assert_eq!(r.reason(1, at(0)), Some(("Not deleted. The file has changed.", Duration::from_secs(8))));
        assert_eq!(r.reason(2, at(7)), Some(("Not moved. The file has changed.", Duration::from_secs(1))));
        assert!(r.reason(1, at(8)).is_none() && r.reason(3, start).is_none());

        r.hide(1);
        assert!(r.reason(1, at(1)).is_none() && r.reason(2, at(1)).is_some());
        // Asked again: the old reason goes at once, the new one gets its own time.
        r.wanted(&Command::Delete(2));
        assert!(r.reason(2, at(2)).is_none());
        r.add(vec![(2, changed())], at(5));
        assert_eq!(r.reason(2, at(12)).map(|t| t.0), Some("Not deleted. The file has changed."));
        assert!(r.reason(2, at(13)).is_none());
    }
}
