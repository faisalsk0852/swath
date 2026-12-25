//! Holds the app together: windows, tray icon, browser requests and what happens when downloads end.
use crate::{
    copied::Copied,
    kit,
    main_window::MainWindow,
    mark,
    reader::{self, Reader},
    settings_pages::Page,
    shared::{Engine, Shared},
    small_windows::{self as small, AddLink, Cards},
    update::{self, Updates},
    win, words,
};
use eframe::egui::{
    Color32, Context, Event as Input, IconData, Modifiers, PointerButton, Pos2, RawInput, ThemePreference, Ui, ViewportBuilder,
    ViewportCommand, ViewportId, WindowLevel,
};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use swath_core::*;
use swath_link::{FromApp, ToApp};
use tray_icon::{
    MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
    menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem},
};

const MAIN: &str = "Swath";
const CARDS: &str = "Swath download";
const ADD: &str = "Swath add a link";
const SETUP: &str = "Swath setup";
const NEWS: &str = "Swath what's new";
const FEEDBACK: &str = "Swath feedback";
const SMALL: [&str; 5] = [CARDS, ADD, SETUP, NEWS, FEEDBACK];

/// What the pipe and the tray icon ask of the window thread.
enum Event {
    /// Somebody has started Swath once more, and waits to hear that the window comes.
    Show(mpsc::Sender<()>),
    Open,
    /// A click on the tray icon.
    Tray,
    AddLink,
    PauseOrResume,
    Quit,
    Seen(String),
    Caught(Id),
    /// What is in the clipboard, asked for at this moment.
    Clipboard(Instant, u32, String),
}

/// The way from other threads to the window thread.
struct Link {
    engine: Engine,
    events: mpsc::Sender<Event>,
    ctx: Context,
    /// Swath is about to end. Whoever asks for its window has to start it again.
    quits: Arc<AtomicBool>,
}

impl Link {
    fn tell(&self, e: Event) {
        _ = self.events.send(e);
        self.ctx.request_repaint_of(ViewportId::ROOT);
    }

    /// Runs on a pipe thread and may take as long as the server of the file does.
    fn answer(&self, m: ToApp) -> FromApp {
        if self.quits.load(Relaxed) && !matches!(m, ToApp::Hello { .. }) {
            return FromApp::Refused;
        }
        let s = self.engine.settings();
        let seen = |b: &String| self.tell(Event::Seen(b.clone()));
        match m {
            ToApp::Show => {
                let (took, taken) = mpsc::channel();
                self.tell(Event::Show(took));
                match taken.recv_timeout(Duration::from_secs(2)) {
                    Ok(()) => FromApp::Ok,
                    // A dialog may keep the window thread busy; the window comes after that.
                    Err(mpsc::RecvTimeoutError::Timeout) if !self.quits.load(Relaxed) => FromApp::Ok,
                    Err(_) => FromApp::Refused,
                }
            }
            ToApp::Hello { browser } => {
                seen(&browser);
                FromApp::Rules {
                    catch: !s.browsers_off.contains(&browser),
                    min_bytes: s.min_catch_bytes,
                    skip_sites: s.skip_sites.iter().filter_map(|x| small::sent_host(x.trim())).collect(),
                    video_button: s.video_button,
                    version: update::VERSION.into(),
                }
            }
            ToApp::Offer(r) => {
                r.browser.iter().for_each(seen);
                if leave_to_browser(&s, &r) || no_video_from(&r) {
                    return FromApp::Refused;
                }
                let by_hand = r.video || r.browser.is_none();
                // The host gives up after 9 s; a later "Accepted" would leave the person with two copies.
                let Ok(id) = self.engine.offer(r, Duration::from_secs(7)) else { return FromApp::Refused };
                let size = self.engine.snapshot().downloads.iter().find(|d| d.id == id).and_then(|d| d.size);
                // Nobody would ask about it any more when Quit was pressed meanwhile.
                if !by_hand && size.is_some_and(|b| b < s.min_catch_bytes) || self.quits.load(Relaxed) {
                    self.engine.send(Command::Cancel(id));
                    return FromApp::Refused;
                }
                FromApp::Accepted { id }
            }
        }
    }

    /// The browser has our answer, or it gave up waiting and downloads the file itself.
    fn sent(&self, reply: FromApp, written: bool) {
        match reply {
            FromApp::Accepted { id } if written => self.tell(Event::Caught(id)),
            FromApp::Accepted { id } => self.engine.send(Command::Cancel(id)),
            _ => {}
        }
    }
}

/// `host` is this site or a part of it, such as www.
fn is_site(host: &str, site: &str) -> bool {
    host.strip_suffix(site).is_some_and(|h| h.is_empty() || h.ends_with('.'))
}

/// The rules for downloads that a browser hands over by itself. "Download with Swath" names no browser,
/// and a video button is pressed by hand as well.
fn leave_to_browser(s: &Settings, r: &Request) -> bool {
    let Some(browser) = r.browser.as_ref().filter(|_| !r.video) else { return false };
    let skipped = |url: &str| {
        let host = small::host(url).unwrap_or_default();
        s.skip_sites.iter().filter_map(|x| small::sent_host(x.trim())).any(|x| is_site(&host, &x))
    };
    s.browsers_off.contains(browser) || skipped(&r.url) || r.referrer.as_deref().is_some_and(skipped)
}

/// YouTube's terms do not allow downloads. The extension shows no button there; this is the second lock.
fn no_video_from(r: &Request) -> bool {
    let theirs = |url: &str| {
        let host = small::host(url).unwrap_or_default();
        // A dot at the end is the same host.
        let host = host.trim_end_matches('.');
        ["youtube.com", "youtube-nocookie.com", "youtu.be", "googlevideo.com"].iter().any(|site| is_site(host, site))
    };
    r.video && (theirs(&r.url) || r.referrer.as_deref().is_some_and(theirs))
}

/// Everything the windows share. Whichever window draws holds the lock.
struct Windows {
    s: Shared,
    main: MainWindow,
    cards: Cards,
    setup: small::Setup,
    news: small::News,
    feedback: small::Feedback,
    /// Bring the pop-up or the add-link window to the front once it is on the screen.
    front_cards: bool,
    front_add: bool,
    /// For each window of `SMALL`: the handle, and how many frames were drawn unseen.
    seen: [(isize, u32); 5],
    /// Clicks go through the pop-up to the window below.
    through: bool,
    /// When Windows or a browser last had a reason to bring the main window up without the person.
    by_itself: Option<Instant>,
}

struct Shell {
    w: Arc<Mutex<Windows>>,
    events: mpsc::Receiver<Event>,
    tell: mpsc::Sender<Event>,
    hwnd: win::HWND,
    /// The main window is on the screen (or minimised), as far as the person is concerned.
    visible: bool,
    front_main: bool,
    /// The person has just come to the main window, perhaps with a link in the clipboard.
    came: bool,
    focused: bool,
    clipboard: Option<(Instant, u32, String)>,
    /// Started in the tray: the first frame has to be drawn, but not seen.
    hide_first: bool,
    /// Only started to see whether it runs: the frames so far.
    trial: Option<u32>,
    maximise: bool,
    /// See `Link::quits`.
    quits: Arc<AtomicBool>,
    edge: Option<Color32>,
    /// The text on the taskbar button of the pop-up.
    title: String,
    before: Arc<Snapshot>,
    settings: Option<Arc<Settings>>,
    /// Questions that were still open when the app closed wait for the person to come.
    old_questions: Vec<Id>,
    /// When `logic` last ran.
    looked: Instant,
    /// Windows starts Swath at the next sign-in, to go on with a download. None: not looked yet.
    starts_once: Option<bool>,
    tray: Option<Tray>,
    _server: swath_link::Server,
}

struct Tray {
    icon: TrayIcon,
    tooltip: String,
    pause: MenuItem,
    /// What the menu says now: something can be paused, something can be resumed.
    now: (bool, bool),
}

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    let has = |a: &str| std::env::args().any(|x| x == a);
    let trial = has(update::TRIAL);
    let background = trial || has("--background");
    let link: Arc<OnceLock<Link>> = Arc::default();
    let start = Instant::now();
    // The pipe comes first: whoever owns it is the one Swath that runs.
    let server = loop {
        let (asked, sent) = (link.clone(), link.clone());
        if let Some(s) = swath_link::serve(move |m| asked.wait().answer(m), move |r, ok| sent.wait().sent(r, ok))? {
            break s;
        }
        if background {
            return Ok(());
        }
        match swath_link::call(&ToApp::Show, Duration::from_secs(5)) {
            // The other one is about to end, and what has arrived goes to the disk first.
            Ok(FromApp::Refused) | Err(_) if start.elapsed() < Duration::from_secs(30) => std::thread::sleep(Duration::from_millis(50)),
            r => return r.map(|_| ()).map_err(Into::into),
        }
    };

    let window = ViewportBuilder::default()
        .with_title(MAIN)
        .with_decorations(false)
        .with_inner_size([960.0, 620.0])
        .with_min_inner_size([720.0, 440.0])
        .with_active(!background)
        .with_icon(IconData { rgba: mark::icon(128), width: 128, height: 128 });
    let options = eframe::NativeOptions { viewport: window, persist_window: false, centered: true, ..Default::default() };
    eframe::run_native(
        MAIN,
        options,
        Box::new(move |cc| {
            let ctx = cc.egui_ctx.clone();
            kit::install(&ctx);
            ctx.add_plugin(Reader::default());
            std::fs::create_dir_all(win::data_dir())?;
            let wake = ctx.clone();
            // Not at once: that would be two frames of the main window each time, and a small window stands still for both.
            let soon = || Duration::from_millis(if small::is_turning() { 250 } else { 1 });
            let engine = Engine::start(win::data_dir(), move || wake.request_repaint_after_for(soon(), ViewportId::ROOT))?;
            let (tell, events) = mpsc::channel();
            let quits = Arc::<AtomicBool>::default();
            _ = link.set(Link { engine: engine.clone(), events: tell.clone(), ctx: ctx.clone(), quits: quits.clone() });
            Ok(Box::new(Shell::new(cc, engine, tell, events, server, quits, background, trial.then_some(0))?))
        }),
    )?;
    update::watch_next(&win::data_dir().join("update.json"));
    Ok(())
}

fn window_file() -> PathBuf {
    win::data_dir().join("window.txt")
}

fn is_active(d: &Download) -> bool {
    matches!(d.state, State::Waiting | State::Connecting | State::Downloading | State::Retrying { .. } | State::Checking)
}

/// Something is left to go on with after a power cut, and Windows would not start Swath anyway.
fn needs_a_start(list: &[Download], s: &Settings) -> bool {
    !s.start_with_windows && list.iter().any(|d| d.saved && d.carry_on && is_active(d))
}

/// Questions that were open when Swath closed, the oldest first.
fn unanswered(list: &[Download]) -> Vec<Id> {
    list.iter().rev().filter(|d| !d.saved).map(|d| d.id).collect()
}

/// Before the PC sleeps or shuts down.
const COUNTDOWN: Duration = Duration::from_secs(60);

/// When it ends. It is looked at every second; when nobody has for longer, the PC was asleep or hung,
/// and the person gets the whole time again.
fn countdown(end: Instant, last: Instant, now: Instant) -> Instant {
    if now - last > Duration::from_secs(5) { now + COUNTDOWN } else { end }
}

impl Shell {
    fn new(
        cc: &eframe::CreationContext,
        engine: Engine,
        tell: mpsc::Sender<Event>,
        events: mpsc::Receiver<Event>,
        server: swath_link::Server,
        quits: Arc<AtomicBool>,
        background: bool,
        trial: Option<u32>,
    ) -> Result<Self, String> {
        let hwnd = win::window(MAIN).ok_or("no window")?;
        let maximise = std::fs::read_to_string(window_file()).is_ok_and(|p| win::place(hwnd, &p));
        // eframe shows the window after its first frame, whatever we ask.
        win::cloak(hwnd, background);
        let (before, settings) = (engine.snapshot(), engine.settings());
        if settings.start_with_windows {
            win::start_with_windows(true);
        }
        _ = win::register_browsers();
        let tray = if trial.is_some() { None } else { Tray::new(tell.clone(), cc.egui_ctx.clone(), quits.clone()) };
        let mut cards = Cards::default();
        cards.has_tray = tray.is_some();
        let copied = Copied::load(win::data_dir().join("copied.txt"));
        let mut updates = Updates::load(win::data_dir().join("update.json"));
        updates.arrived().into_iter().for_each(|id| engine.send(Command::Resume(id)));
        update::clean_up();
        let s = Shared { engine, snapshot: before.clone(), settings, adding: false, add: Default::default(), new_link: None, copied, setup: None, started: None, refused: Default::default(), updates, feedback: Default::default() };
        let mut main = MainWindow::default();
        if s.updates.fresh || s.updates.step != update::Step::Rest {
            main.settings = Some(Page::About);
        }
        let setup = small::Setup::default();
        let (news, feedback) = (small::News::default(), small::Feedback::default());
        let w = Windows { s, main, cards, setup, news, feedback, front_cards: false, front_add: false, seen: [(0, 0); 5], through: false, by_itself: None };
        Ok(Self {
            w: Arc::new(Mutex::new(w)),
            events,
            tell,
            hwnd,
            visible: !background,
            front_main: false,
            came: !background,
            focused: false,
            clipboard: None,
            // Without a tray icon there would be no way back to a hidden window.
            hide_first: background && (tray.is_some() || trial.is_some()),
            trial,
            maximise,
            quits,
            edge: None,
            title: String::new(),
            old_questions: unanswered(&before.downloads),
            looked: Instant::now(),
            before,
            settings: None,
            starts_once: None,
            tray,
            _server: server,
        })
    }

    fn show_main(&mut self, ctx: &Context) {
        self.visible = true;
        self.hide_first = false;
        win::cloak(self.hwnd, false);
        ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Visible(true));
        if std::mem::take(&mut self.maximise) {
            ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Maximized(true));
        }
        self.front_main = true;
        ctx.request_repaint_of(ViewportId::ROOT);
    }

    fn save_place(&self) {
        if win::is_visible(self.hwnd) {
            _ = std::fs::write(window_file(), win::placement(self.hwnd));
        }
    }

    fn handle(&mut self, e: Event, g: &mut Windows, ctx: &Context) {
        match e {
            // Quit was pressed before this came, and whoever asks starts Swath again.
            Event::Show(_) if self.quits.load(Relaxed) => {}
            Event::Show(took) => {
                _ = took.send(());
                self.handle(Event::Open, g, ctx);
            }
            Event::Open => {
                self.show_main(ctx);
                self.came = true;
            }
            // The person asked for the window, so it may have the keyboard.
            Event::Tray if g.cards.bring_back() => g.front_cards = true,
            Event::Tray => self.handle(Event::Open, g, ctx),
            Event::AddLink => (g.s.adding, g.front_add) = (true, true),
            Event::PauseOrResume => {
                // As the menu entry says, see `Tray::follow`.
                if g.s.snapshot.downloads.iter().any(|d| d.saved && words::can_pause(d)) { g.s.pause_all() } else { g.s.send(Command::ResumeAll) }
            }
            Event::Quit => {
                ctx.send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Close);
                ctx.request_repaint_of(ViewportId::ROOT);
            }
            Event::Seen(b) => {
                if let Some(x) = g.s.setup.as_mut().filter(|x| x.browser == b) {
                    x.connected = true;
                }
            }
            Event::Caught(id) => {
                let set = g.s.settings.clone();
                g.by_itself = Some(Instant::now());
                let new = g.s.snapshot.downloads.iter().find(|d| d.id == id);
                // The quality of a video is a question of its own.
                if set.ask_where || new.is_some_and(|d| d.choices.len() > 1) {
                    g.cards.ask(id, win::window(CARDS).is_some_and(win::is_minimised));
                    g.front_cards |= set.bring_to_front;
                } else if let Some(d) = new {
                    g.s.send(Command::Save { id, dir: d.dir.clone(), name: None });
                    g.cards.run_new(id);
                }
            }
            Event::Clipboard(at, number, text) => self.clipboard = Some((at, number, text)),
        }
    }

    /// "Ask about links I copied". The clipboard is read here and nowhere else, except for a window
    /// that the person opens. No server hears of a link before the answer.
    fn offer_copied(&mut self, g: &mut Windows, ctx: &Context) {
        const SOON: Duration = Duration::from_secs(2);
        let v = ctx.input(|i| i.viewport().clone());
        let focused = v.focused == Some(true);
        // A small window that closes gives the front to the main window, a browser may do the same.
        let by_itself = g.by_itself.is_some_and(|t| t.elapsed() < Duration::from_secs(1));
        self.came |= self.visible && focused && !self.focused && !by_itself;
        self.focused = focused;
        let on = g.s.settings.offer_copied;
        let free = !g.cards.is_urgent(true) && !g.s.adding && g.s.add.links.is_empty() && g.s.setup.is_none() && !g.s.updates.open && !g.main.is_busy(ctx);
        if self.came && self.visible && v.minimized != Some(true) && win::is_visible(self.hwnd) {
            self.came = false;
            if on && free && !g.s.copied.knows(win::clipboard_number()) {
                self.read_clipboard(ctx);
            }
        }
        let Some((at, number, text)) = self.clipboard.take_if(|_| on) else { return self.clipboard = None };
        if !free || at.elapsed() > SOON {
            // Not looked at, so the next time will do.
        } else if ctx.input(|i| i.pointer.any_down()) {
            // The click that brought the person here may still move the window.
            self.clipboard = Some((at, number, text));
            ctx.request_repaint_after(Duration::from_millis(50));
        } else if let Some(links) = g.s.copied.offer(number, &text, &g.s.snapshot.downloads) {
            g.s.add = AddLink::offer(links);
            (g.s.adding, g.front_add) = (true, true);
        }
    }

    /// On a thread of its own, because the program that the text comes from may be slow or hang.
    fn read_clipboard(&self, ctx: &Context) {
        let (at, tell, ctx) = (Instant::now(), self.tell.clone(), ctx.clone());
        std::thread::spawn(move || {
            if let Some((number, text)) = win::clipboard() {
                _ = tell.send(Event::Clipboard(at, number, text));
                ctx.request_repaint_of(ViewportId::ROOT);
            }
        });
    }

    /// Looks at what changed since the last time: finished files, and "when everything is done".
    fn follow(&mut self, g: &mut Windows) {
        let now = g.s.snapshot.clone();
        let was = |id: Id| self.before.downloads.iter().find(|d| d.id == id);
        let mut ended = false;
        let seen = win::window(CARDS).is_some_and(|w| win::is_visible(w) && !win::is_minimised(w));
        for d in now.downloads.iter().rev() {
            let news = was(d.id).is_none_or(|b| b.state != d.state) && !g.cards.is_deleted(d.id);
            if news && d.state == State::Finished {
                g.cards.finish(d, g.s.settings.notify_finished, seen, win::is_in_front(self.hwnd));
                ended = true;
            }
            ended |= news && matches!(d.state, State::Failed(_)) && was(d.id).is_some_and(is_active);
        }
        g.cards.tidy(&now.downloads);
        if now.downloads.iter().any(is_active) || g.s.settings.when_done == WhenDone::Nothing {
            g.cards.power = None;
        } else if ended {
            g.cards.power = Some(Instant::now() + COUNTDOWN);
            // Not in a window that is minimised.
            g.cards.anew = true;
        }
        self.before = now;
    }

    /// Theme, start with Windows and the like, when the settings have changed.
    fn apply(&mut self, set: &Arc<Settings>, copied: &mut Copied, ctx: &Context) {
        if self.settings.as_ref().is_some_and(|old| Arc::ptr_eq(old, set)) {
            return;
        }
        ctx.set_theme(match set.theme {
            Theme::Light => ThemePreference::Light,
            Theme::Dark => ThemePreference::Dark,
            Theme::System => ThemePreference::System,
        });
        if self.settings.as_ref().is_some_and(|old| old.start_with_windows != set.start_with_windows) {
            win::start_with_windows(set.start_with_windows);
        }
        if set.offer_copied && self.settings.as_ref().is_some_and(|old| !old.offer_copied) {
            // Not for what is there already. Reading it also keeps it out of the next start.
            copied.skip(win::clipboard_number());
            self.read_clipboard(ctx);
        }
        self.settings = Some(set.clone());
    }

    /// The entry has to be there before the power can go out. Windows takes it out when it uses it.
    fn plan_start(&mut self, g: &Windows) {
        let needs = needs_a_start(&g.s.snapshot.downloads, &g.s.settings);
        if self.starts_once.replace(needs) != Some(needs) {
            win::start_once(needs);
        }
    }
}

impl eframe::App for Shell {
    // Also runs while the main window is hidden or minimised.
    fn logic(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        if let Some(n) = &mut self.trial {
            *n += 1;
            if *n > 3 {
                println!("{}", update::VERSION);
                std::process::exit(0);
            }
            return ctx.request_repaint();
        }
        let shared = self.w.clone();
        let g = &mut *shared.lock().unwrap();
        let events: Vec<_> = self.events.try_iter().collect();
        g.s.snapshot = g.s.engine.snapshot();
        g.s.refused.add(g.s.engine.refused(), Instant::now());
        events.into_iter().for_each(|e| self.handle(e, g, ctx));
        if self.visible {
            // Only those: a link in "Add a link" has no answer yet either.
            std::mem::take(&mut self.old_questions).into_iter().for_each(|id| g.cards.ask(id, false));
        }
        self.follow(g);
        self.apply(&g.s.settings.clone(), &mut g.s.copied, ctx);
        self.plan_start(g);
        if let Some(id) = g.s.started.take() {
            g.cards.run_new(id);
        }
        if let Some(id) = g.s.new_link.take() {
            g.main.ask_link(id);
            self.show_main(ctx);
        }
        if std::mem::take(&mut g.s.updates.page) {
            g.main.settings = Some(Page::About);
            self.show_main(ctx);
        }
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |t| t.as_secs());
        let goes = !self.quits.load(Relaxed);
        if let Some(old) = goes.then(|| g.s.updates.follow(&g.s.settings, &g.s.engine, ctx, now)).flatten() {
            g.s.updates.leave(&g.s.snapshot.downloads);
            match update::start_next(old) {
                Ok(()) => {
                    self.quits.store(true, Relaxed);
                    self.handle(Event::Quit, g, ctx);
                }
                Err(e) => g.s.updates.step = update::Step::NotInstalled(format!("The new version is there, but does not start: {e}.")),
            }
        }
        // What the pop-up stands for, for when only its taskbar button or the tray icon is left of it.
        let running = g.s.snapshot.downloads.iter().find(|d| g.cards.running() == Some(d.id)).map(words::title);
        if let Some(t) = &mut self.tray {
            t.follow(&g.s.snapshot, running.as_ref().filter(|_| g.cards.in_tray()));
        }
        let title = running.filter(|_| g.cards.is_progress()).or(g.cards.news().map(words::title)).unwrap_or(CARDS.into());
        match win::window(CARDS) {
            None => self.title = CARDS.into(),
            Some(w) if self.title != title => {
                win::set_title(w, &title);
                self.title = title;
            }
            _ => {}
        }
        if let Some(t) = g.cards.opens_in() {
            ctx.request_repaint_after(t);
        }

        let now = Instant::now();
        let last = std::mem::replace(&mut self.looked, now);
        g.cards.power = g.cards.power.map(|end| countdown(end, last, now));
        let left = g.cards.power.map(|end| end.saturating_duration_since(now));
        if let Some(t) = left.filter(|t| !t.is_zero()) {
            ctx.request_repaint_after(t.min(Duration::from_secs(1)));
        } else if left.is_some() {
            g.cards.power = None;
            // The engine stays on: another program may stop the shutdown, and the list is saved every 2 s.
            win::sleep_or_shut_down(g.s.settings.when_done == WhenDone::ShutDown);
        }

        if ctx.input(|i| i.viewport().close_requested()) {
            self.save_place();
            if g.s.settings.keep_running && self.tray.is_some() && !self.quits.load(Relaxed) {
                self.visible = false;
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                ctx.send_viewport_cmd(ViewportCommand::Visible(false));
            } else {
                self.quits.store(true, Relaxed);
            }
        }
        if self.front_main && win::is_visible(self.hwnd) {
            self.front_main = false;
            win::to_front(self.hwnd, false);
        }

        self.offer_copied(g, ctx);

        let time = if win::animations() { kit::motion::OPEN } else { 0.0 };
        if ctx.global_style().animation_time != time {
            ctx.all_styles_mut(|s| s.animation_time = time);
        }
        let minimised = ctx.input(|i| i.viewport().minimized) == Some(true);
        for (title, _) in SMALL.iter().zip([g.cards.is_open(), g.s.adding, g.s.setup.is_some(), g.s.updates.open, g.s.feedback.open]).filter(|w| w.1) {
            let window = win::window(title);
            // Closed from its taskbar button, or Connect was pressed again. egui does not run a minimised window,
            // which would never hear of it.
            let closes = || ctx.input(|i| i.raw.viewports.get(&id(title)).is_some_and(|v| v.close_requested()));
            let again = *title == SETUP && g.s.setup.as_ref().is_some_and(|x| x.fresh);
            if let Some(w) = window.filter(|w| win::is_minimised(*w) && (again || closes())) {
                win::unminimise(w);
            }
            if window.is_some_and(win::is_visible) {
                ctx.request_repaint_of(id(title));
            } else if minimised {
                // Small windows come from `ui`, which a minimised main window skips until one of them is there.
                // Only then: this asks for another frame itself and would never end.
                ctx.send_viewport_cmd(ViewportCommand::RequestPaintWhileHidden);
            }
        }
    }

    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let edge = kit::colors(&ctx).line;
        if self.edge != Some(edge) {
            self.edge = Some(edge);
            win::dress(self.hwnd, edge);
            win::background(self.hwnd, kit::colors(&ctx).shell);
        }
        let mut lock = self.w.lock().unwrap();
        let g = &mut *lock;
        // With a small window open this also runs while minimised, and then there is no room to draw in.
        if self.visible && ctx.input(|i| i.viewport().minimized) != Some(true) {
            g.main.show(ui, &mut g.s);
            g.s.copied.watch(&ctx);
        }
        if self.hide_first {
            self.hide_first = false;
            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
        }
        // Settings changed in this frame take effect in the next `logic`.
        if self.settings.as_ref().is_none_or(|s| !Arc::ptr_eq(s, &g.s.settings)) {
            ctx.request_repaint();
        }
        let (mut cards, add) = (g.cards.is_open(), g.s.adding);
        if std::mem::take(&mut g.cards.anew) && win::window(CARDS).is_some() {
            // Left out of this frame it closes, and the next one opens it where the person is now.
            cards = false;
            ctx.request_repaint();
        }
        let on_top = g.cards.is_urgent(g.s.settings.notify_finished);
        if add {
            g.front_add |= win::window(ADD).is_none();
        } else if std::mem::take(&mut g.front_add) {
            // The box in the main window has taken the wish.
            self.front_main = true;
            ctx.request_repaint();
        }
        let (setup, news, feedback) = (g.s.setup.is_some(), g.s.updates.open, g.s.feedback.open);
        drop(lock);
        if cards {
            self.small(&ctx, CARDS, 262.0, on_top, draw_cards);
        }
        if add {
            self.small(&ctx, ADD, 206.0, false, draw_add);
        }
        if setup {
            self.small(&ctx, SETUP, 399.0, true, draw_setup);
        }
        if news {
            self.small(&ctx, NEWS, 287.0, true, draw_news);
        }
        if feedback {
            // Not on top: people look at what they write about.
            self.small(&ctx, FEEDBACK, 339.0, false, draw_feedback);
        }
    }

    fn raw_input_hook(&mut self, _: &Context, raw: &mut RawInput) {
        let title = match raw.viewport_id {
            v if v == id(CARDS) => CARDS,
            v if v == id(ADD) => ADD,
            v if v == id(SETUP) => SETUP,
            v if v == id(NEWS) => NEWS,
            v if v == id(FEEDBACK) => FEEDBACK,
            _ => return,
        };
        let hidden = win::window(title).is_none_or(|w| !win::is_visible(w));
        let g = &mut *self.w.lock().unwrap();
        match title {
            ADD => g.s.add.hear(raw, hidden),
            SETUP => g.setup.hear(raw, hidden),
            NEWS => g.news.hear(raw, hidden),
            FEEDBACK => g.feedback.hear(raw, hidden),
            _ => g.cards.hear(raw, hidden),
        }
        if title == SETUP && std::mem::take(&mut g.setup.let_go) {
            let (pos, button) = (Pos2::ZERO, PointerButton::Primary);
            let up = Input::PointerButton { pos, button, pressed: false, modifiers: Modifiers::NONE };
            raw.events.splice(0..0, [up, Input::PointerGone]);
        }
    }

    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        self.save_place();
        // Everything goes at once: what has arrived has to reach the disk, and that may take seconds.
        self.tray = None;
        SMALL.iter().filter_map(|t| win::window(t)).chain([self.hwnd]).for_each(win::hide);
        let engine = self.w.lock().unwrap().s.engine.clone();
        engine.stop();
    }
}

fn id(title: &str) -> ViewportId {
    ViewportId::from_hash_of(title)
}

impl Shell {
    /// A window of its own with its own repaints, so it works while the main window is hidden.
    fn small(&self, ctx: &Context, title: &'static str, height: f32, on_top: bool, draw: fn(&mut Ui, &mut Windows) -> bool) {
        let window = ViewportBuilder::default()
            .with_title(title)
            .with_decorations(false)
            .with_resizable(false)
            // Hidden and without the keyboard, until the first frame is there and it is in its place.
            .with_visible(false)
            .with_active(false)
            .with_inner_size([small::WIDTH, height])
            .with_window_level(if on_top { WindowLevel::AlwaysOnTop } else { WindowLevel::Normal });
        let shared = self.w.clone();
        let is_card = title == CARDS;
        ctx.show_viewport_deferred(id(title), window, move |ui, _| {
            let ctx = ui.ctx().clone();
            let hwnd = win::window(title);
            let visible = hwnd.is_some_and(win::is_visible);
            let mut lock = shared.lock().unwrap();
            let g = &mut *lock;
            // Minimised there is no room to draw in.
            let open = hwnd.is_some_and(win::is_minimised) || draw(ui, g);
            g.s.copied.watch(&ctx);
            if !open {
                g.by_itself = Some(Instant::now());
                hwnd.inspect(|w| win::look(*w, 1.0, None, Color32::BLACK));
                // The main window's next frame leaves this window out, and that closes it.
                ctx.send_viewport_cmd(ViewportCommand::Visible(false));
                ctx.request_repaint_of(ViewportId::ROOT);
                return;
            }
            let Some(hwnd) = hwnd else { return };
            let height = small::height(&ctx).unwrap_or(height);
            if !visible {
                let (known, frames) = &mut g.seen[SMALL.iter().position(|t| *t == title).unwrap()];
                if *known != hwnd as isize {
                    (*known, *frames) = (hwnd as isize, 0);
                    reader::connect(&ctx, id(title), hwnd);
                    win::dress(hwnd, kit::colors(&ctx).line);
                    win::keep_picture(hwnd);
                    g.through = is_card && g.cards.lets_through();
                    ctx.send_viewport_cmd(ViewportCommand::MousePassthrough(g.through));
                }
                *frames += 1;
                // Not in its place after so many frames: better there than not at all.
                if win::put(hwnd, small::WIDTH, height, win::window(MAIN).filter(|_| [ADD, NEWS, FEEDBACK].contains(&title))) || *frames > 20 {
                    ctx.send_viewport_cmd(ViewportCommand::Visible(true));
                    if is_card && g.cards.is_progress() && g.s.settings.bring_to_front {
                        win::raise(hwnd);
                    }
                }
                return ctx.request_repaint();
            }
            if let Some(l) = small::look(&ctx) {
                win::look(hwnd, l.solid, l.cover.as_ref().map(|(i, a)| (&**i, *a)), kit::colors(&ctx).line);
            }
            // Not all the time: the person may have moved it half off the screen.
            if (height - ctx.content_rect().height()).abs() >= 1.0 {
                win::make_room(hwnd, height);
            }
            if g.through && is_card {
                win::draw_layered(hwnd);
                g.through = g.cards.lets_through();
                ctx.send_viewport_cmd(ViewportCommand::MousePassthrough(g.through));
            }
            if title == SETUP {
                let folder = g.s.setup.as_ref().filter(|_| std::mem::take(&mut g.setup.pulls)).map(|x| x.folder.clone());
                drop(lock);
                if let Some(folder) = folder {
                    win::drag_folder(hwnd, &folder);
                    shared.lock().unwrap().setup.let_go = true;
                    ctx.request_repaint();
                }
            } else if std::mem::take(if is_card { &mut g.front_cards } else { &mut g.front_add }) {
                win::to_front(hwnd, on_top);
            }
        });
        if win::window(title).is_none_or(|w| !win::is_visible(w)) {
            ctx.request_repaint_of(id(title));
        }
    }
}

fn draw_cards(ui: &mut Ui, g: &mut Windows) -> bool {
    let before = g.cards.power;
    g.cards.show(ui, &mut g.s);
    if g.cards.power != before {
        // "Now" was pressed; the main window's `logic` does it.
        ui.ctx().request_repaint_of(ViewportId::ROOT);
    }
    g.cards.is_open()
}

fn draw_add(ui: &mut Ui, g: &mut Windows) -> bool {
    if !small::add_link(ui, &mut g.s) {
        std::mem::take(&mut g.s.add).close(&g.s);
        g.s.adding = false;
    }
    g.s.adding
}

fn draw_news(ui: &mut Ui, g: &mut Windows) -> bool {
    let open = small::news(ui, &mut g.news, &mut g.s);
    if !open {
        (g.news, g.s.updates.open) = (small::News::default(), false);
    }
    open
}

fn draw_feedback(ui: &mut Ui, g: &mut Windows) -> bool {
    let open = small::feedback(ui, &mut g.feedback, &mut g.s);
    if !open {
        g.feedback = small::Feedback::default();
        g.s.feedback.close();
    }
    open
}

fn draw_setup(ui: &mut Ui, g: &mut Windows) -> bool {
    let open = small::setup(ui, &mut g.setup, &mut g.s);
    if !open {
        (g.setup, g.s.setup) = (small::Setup::default(), None);
    }
    open
}

impl Tray {
    fn new(tell: mpsc::Sender<Event>, ctx: Context, quits: Arc<AtomicBool>) -> Option<Self> {
        let menu = Menu::new();
        let item = |name: &str| MenuItem::new(name, true, None);
        let (open, add, pause, quit) = (item("Open Swath"), item("Add a link"), item("Pause all"), item("Quit"));
        let line = PredefinedMenuItem::separator();
        menu.append_items(&[&open, &add, &pause, &line, &quit]).ok()?;
        let size = win::tray_icon_size();
        let icon = tray_icon::Icon::from_rgba(mark::icon(size), size, size).ok()?;
        let icon = TrayIconBuilder::new()
            .with_tooltip("Swath")
            .with_icon(icon)
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .build()
            .ok()?;

        let send = move |e| {
            _ = tell.send(e);
            ctx.request_repaint_of(ViewportId::ROOT);
        };
        let clicked = send.clone();
        // The second click of a double click is not one more.
        let last = Mutex::new(None);
        TrayIconEvent::set_event_handler(Some(move |e| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
                let before = last.lock().unwrap().replace(Instant::now());
                if before.is_none_or(|t| t.elapsed() > win::double_click()) {
                    clicked(Event::Tray);
                }
            }
        }));
        let ids = [open.id().clone(), add.id().clone(), pause.id().clone(), quit.id().clone()];
        MenuEvent::set_event_handler(Some(Arc::new(move |e| match ids.iter().position(|i| *i == e.id) {
            Some(0) => send(Event::Open),
            Some(1) => send(Event::AddLink),
            Some(2) => send(Event::PauseOrResume),
            Some(3) => {
                // Not only when its turn comes: a new start may ask before that.
                quits.store(true, Relaxed);
                send(Event::Quit);
            }
            _ => {}
        })));
        let now = (true, false);
        Some(Self { icon, tooltip: String::new(), pause, now })
    }

    /// `running`: the download whose window is in the tray.
    fn follow(&mut self, s: &Snapshot, running: Option<&String>) {
        let tooltip = running.map_or(MAIN.into(), |r| format!("{MAIN}: {r}"));
        if self.tooltip != tooltip {
            _ = self.icon.set_tooltip(Some(&tooltip));
            self.tooltip = tooltip;
        }
        // A download that waits for an answer is not mentioned.
        let any = |f: fn(&Download) -> bool| s.downloads.iter().any(|d| d.saved && f(d));
        let now = (any(words::can_pause), any(|d| d.state == State::Paused));
        if self.now != now {
            self.now = now;
            self.pause.set_text(if now.0 || !now.1 { "Pause all" } else { "Resume all" });
            self.pause.set_enabled(now.0 || now.1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_questions_from_before_come_back_with_the_window() {
        let d = |id, saved| Download { id, saved, ..words::sample("https://a.org/file.zip") };
        assert_eq!(unanswered(&[d(4, true), d(3, false), d(2, true), d(1, false)]), [1, 3]);
    }

    #[test]
    fn the_countdown_starts_again_after_a_sleep() {
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        assert_eq!(countdown(at(60), at(9), at(10)), at(60));
        assert_eq!(countdown(at(60), at(59), at(60)), at(60), "over, with somebody there");
        // Asleep from second 10 on, awake again long after the end or shortly before it.
        assert_eq!(countdown(at(60), at(10), at(5000)), at(5060));
        assert_eq!(countdown(at(60), at(10), at(58)), at(118));
    }

    #[test]
    fn an_offer_in_the_moment_of_quit_is_taken_back() {
        use std::io::{Read, Write};
        let dir = std::env::temp_dir().join(format!("swath-offer-quits-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let base = dir.join("files").display().to_string().replace('\\', "/");
        std::fs::write(dir.join("settings.json"), format!("{{\"base_dir\":\"{base}\"}}")).unwrap();
        let engine = Engine::start(dir.clone(), || {}).unwrap();
        let (tell, _events) = mpsc::channel();
        let link = Link { engine: engine.clone(), events: tell, ctx: Context::default(), quits: Default::default() };
        // Quit is pressed while the server still thinks.
        let (server, quits) = (std::net::TcpListener::bind("127.0.0.1:0").unwrap(), link.quits.clone());
        let url = format!("http://{}/a.zip", server.local_addr().unwrap());
        std::thread::spawn(move || {
            for mut c in server.incoming().flatten() {
                _ = c.read(&mut [0; 4096]);
                quits.store(true, Relaxed);
                _ = c.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/zip\r\nContent-Length: 50000000\r\n\r\nPK");
                std::thread::sleep(Duration::from_secs(5));
            }
        });
        let answer = link.answer(ToApp::Offer(Request { url, browser: Some("chrome".into()), ..Default::default() }));
        assert!(matches!(answer, FromApp::Refused), "the browser downloads it itself");
        let start = Instant::now();
        while !engine.snapshot().downloads.is_empty() {
            assert!(start.elapsed() < Duration::from_secs(5), "it is still in the list");
            std::thread::sleep(Duration::from_millis(10));
        }
        engine.stop();
        _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn who_quits_sends_a_new_start_on_its_way() {
        let dir = std::env::temp_dir().join(format!("swath-quits-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let engine = Engine::start(dir.clone(), || {}).unwrap();
        let (tell, events) = mpsc::channel();
        let link = Link { engine: engine.clone(), events: tell, ctx: Context::default(), quits: Default::default() };
        // The window thread takes the first one. Quit comes before the second.
        let window = std::thread::spawn(move || {
            let Ok(Event::Show(took)) = events.recv() else { panic!("not told") };
            took.send(()).unwrap();
            drop(events.recv());
            events
        });
        assert!(matches!(link.answer(ToApp::Show), FromApp::Ok));
        assert!(matches!(link.answer(ToApp::Show), FromApp::Refused));
        let events = window.join().unwrap();
        link.quits.store(true, Relaxed);
        assert!(matches!(link.answer(ToApp::Show), FromApp::Refused) && events.try_recv().is_err());
        // The browser downloads it itself.
        let offer = ToApp::Offer(Request { url: "http://127.0.0.1:1/a.zip".into(), ..Default::default() });
        assert!(matches!(link.answer(offer), FromApp::Refused));
        engine.stop();
        _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn starts_again_only_for_what_goes_on() {
        let on = Settings::default();
        let with = |f: &dyn Fn(&mut Download)| {
            let mut d = Download { state: State::Downloading, ..words::sample("https://a.org/file.zip") };
            f(&mut d);
            // The others ask for nothing.
            let done = Download { state: State::Finished, ..d.clone() };
            needs_a_start(&[done, d], &on)
        };
        assert!(with(&|_| ()));
        for state in [State::Waiting, State::Connecting, State::Checking, State::Retrying { at: 9, why: Why::Offline }] {
            assert!(with(&|d| d.state = state.clone()), "{state:?}");
        }
        for state in [State::Paused, State::Finished, State::Failed(Why::LinkExpired)] {
            assert!(!with(&|d| d.state = state.clone()), "{state:?}");
        }
        assert!(!with(&|d| d.carry_on = false));
        assert!(!with(&|d| d.saved = false), "it has no answer yet");
        assert!(!needs_a_start(&[], &on));
        let d = Download { state: State::Downloading, ..words::sample("https://a.org/file.zip") };
        assert!(!needs_a_start(&[d], &Settings { start_with_windows: true, ..on.clone() }), "Windows starts it anyway");
    }

    #[test]
    fn no_videos_from_youtube() {
        let refused = |video, url: &str, referrer: Option<&str>| {
            no_video_from(&Request { video, url: url.into(), referrer: referrer.map(Into::into), ..Default::default() })
        };
        for url in [
            "https://youtube.com/a",
            "https://WWW.YouTube.com:443/a",
            "https://m.youtube.com./a",
            "https://www.youtube-nocookie.com/embed/a",
            "https://youtu.be/a",
            "https://rr3---sn-abc.googlevideo.com/videoplayback?x=1",
            "https://me:pw@www.youtube.com/a",
        ] {
            assert!(refused(true, url, None), "{url}");
        }
        assert!(refused(true, "https://cdn.example.org/a.m3u8", Some("https://www.youtube.com/watch")));
        assert!(!refused(true, "https://notyoutube.com/a", Some("https://example.org/youtube.com")));
        assert!(!refused(false, "https://www.youtube.com/a", None), "an ordinary file is none of this");
    }

    #[test]
    fn rules_for_browsers() {
        let s = Settings {
            browsers_off: vec!["edge".into()],
            skip_sites: vec!["Example.com".into(), "".into(), "bücher.de".into(), "localhost".into()],
            ..Default::default()
        };
        let r = |browser: Option<&str>, url: &str, referrer: Option<&str>| Request {
            url: url.into(),
            referrer: referrer.map(Into::into),
            browser: browser.map(Into::into),
            ..Default::default()
        };
        let left = |r| leave_to_browser(&s, &r);
        assert!(!left(r(Some("chrome"), "https://a.org/x", None)));
        assert!(left(r(Some("edge"), "https://a.org/x", None)));
        assert!(left(r(Some("chrome"), "https://example.com:8080/x", None)));
        assert!(left(r(Some("chrome"), "https://files.EXAMPLE.com/x", None)));
        assert!(!left(r(Some("chrome"), "https://notexample.com/x", None)));
        assert!(left(r(Some("chrome"), "https://www.xn--bcher-kva.de/x", None)), "as a browser sends it");
        assert!(left(r(Some("chrome"), "http://localhost:3000/x", None)));
        assert!(left(r(Some("firefox"), "https://cdn.net/x", Some("https://www.example.com/page"))));
        // Asked for by hand.
        assert!(!left(r(None, "https://example.com/x", None)));
        assert!(!left(Request { video: true, ..r(Some("edge"), "https://example.com/x", None) }));
    }
}
