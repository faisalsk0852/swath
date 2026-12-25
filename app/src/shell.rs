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
    win,
    words::{self, here},
};
#[cfg(target_os = "macos")]
use crate::{
    feedback::Topic,
    main_window::Act,
    menu_bar::{Entry, MenuBar, State as Item},
    settings_pages,
};
#[cfg(target_os = "macos")]
use eframe::egui::Key;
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
use swath_link::{FromApp, ToApp, refused};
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

/// Why nothing is taken any more after Quit.
const ENDS: &str = "Swath was closing.";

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
    /// A browser has handed over a web page, and Swath looks for its video.
    Page(String, Id),
    /// What is in the clipboard, asked for at this moment.
    Clipboard(Instant, u32, String),
    /// From the menus at the top of the screen.
    #[cfg(target_os = "macos")]
    Chosen(Entry),
}

/// The way from other threads to the window thread.
struct Link {
    engine: Engine,
    events: mpsc::Sender<Event>,
    ctx: Context,
    /// Swath is about to end. Whoever asks for its window has to start it again.
    quits: Arc<AtomicBool>,
    /// The data folder.
    dir: PathBuf,
}

impl Link {
    fn tell(&self, e: Event) {
        _ = self.events.send(e);
        self.ctx.request_repaint_of(ViewportId::ROOT);
    }

    /// Runs on a pipe thread and may take as long as the server of the file does.
    fn answer(&self, m: ToApp) -> FromApp {
        if self.quits.load(Relaxed) && matches!(m, ToApp::Show) {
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
                let (video, asked) = (r.video.then(|| r.url.clone()), Instant::now());
                match self.offer(&s, r) {
                    Ok(id) => FromApp::Accepted { id },
                    Err(why) => {
                        if let Some(url) = video {
                            _ = refused::note(&url, &after(&why, asked), &self.dir);
                        }
                        FromApp::Refused
                    }
                }
            }
        }
    }

    /// An error says why the browser has to do it itself.
    fn offer(&self, s: &Settings, r: Request) -> Result<Id, String> {
        if self.quits.load(Relaxed) {
            return Err(ENDS.into());
        }
        if leave_to_browser(s, &r) {
            return Err("Swath leaves this site alone.".into());
        }
        if no_video_from(&r) {
            return Err(words::plain(&Why::YouTube));
        }
        let (by_hand, asked) = (r.video || r.browser.is_none(), Instant::now());
        // The host gives up after 9 s; a later "Accepted" would leave the person with two copies.
        let id = match self.engine.offer(r.clone(), Duration::from_secs(7)) {
            Ok(id) => id,
            // That can take a minute, so the answer comes first, and a window shows how it goes.
            Err(why) => match page_of(&r, &why) {
                Some(page) if !self.quits.load(Relaxed) => {
                    let look = self.engine.look(page);
                    if r.video {
                        self.note_end(look, r.url, after(&words::plain(&why), asked));
                    }
                    return Ok(look);
                }
                _ => return Err(words::plain(&why)),
            },
        };
        let size = self.engine.snapshot().downloads.iter().find(|d| d.id == id).and_then(|d| d.size);
        let tiny = !by_hand && size.is_some_and(|b| b < s.min_catch_bytes);
        // Nobody would ask about it any more when Quit was pressed meanwhile.
        if tiny || self.quits.load(Relaxed) {
            self.engine.send(Command::Cancel(id));
            return Err(if tiny { "The file is small.".into() } else { ENDS.into() });
        }
        Ok(id)
    }

    /// Notes it when no video comes of a look. `why` is what was wrong with the link itself. The window says how the
    /// look ends, but it is soon closed.
    fn note_end(&self, look: Id, url: String, why: String) {
        let (engine, quits, dir) = (self.engine.clone(), self.quits.clone(), self.dir.clone());
        std::thread::spawn(move || {
            let mut no_helper = false;
            let end = loop {
                match engine.looking(look) {
                    Some(Search::Nothing(w)) => break words::plain(&w),
                    // The person did not want it.
                    None if no_helper => break "yt-dlp is not here.".into(),
                    None | Some(Search::Found(_)) => return,
                    Some(l) => no_helper = l != Search::Looking,
                }
                std::thread::sleep(Duration::from_millis(100));
            };
            if !quits.load(Relaxed) {
                _ = refused::note(&url, &format!("{why} Its page: {end}"), &dir);
            }
        });
    }

    /// The browser has our answer, or it gave up waiting and downloads the file itself.
    fn sent(&self, reply: FromApp, written: bool) {
        match reply {
            FromApp::Accepted { id } if written => self.tell(match self.engine.page(id) {
                Some(page) => Event::Page(page, id),
                None => Event::Caught(id),
            }),
            FromApp::Accepted { id } => {
                self.engine.forget(id);
                self.engine.send(Command::Cancel(id));
            }
            _ => {}
        }
    }
}

/// A reason and how long it took. That tells a server that said no from one that said nothing.
fn after(why: &str, asked: Instant) -> String {
    format!("{why} After {:.1} s.", asked.elapsed().as_secs_f32())
}

/// The rules for downloads that a browser hands over by itself. "Download with Swath" names no browser,
/// and a video button is pressed by hand as well.
fn leave_to_browser(s: &Settings, r: &Request) -> bool {
    let Some(browser) = r.browser.as_ref().filter(|_| !r.video) else { return false };
    let skipped = |url: &str| {
        let host = host(url).unwrap_or_default();
        s.skip_sites.iter().filter_map(|x| small::sent_host(x.trim())).any(|x| is_site(&host, &x))
    };
    s.browsers_off.contains(browser) || skipped(&r.url) || r.referrer.as_deref().is_some_and(skipped)
}

/// YouTube's terms do not allow downloads. The extension shows no button there; this is the second lock.
fn no_video_from(r: &Request) -> bool {
    let theirs = |url: &str| is_youtube(&host(url).unwrap_or_default());
    r.video && (theirs(&r.url) || r.referrer.as_deref().is_some_and(theirs))
}

/// Where else the video may be when `offer` has found none: behind the link from the browser's menu, or on the page
/// with the button. Never for what a browser hands over by itself.
fn page_of<'a>(r: &'a Request, why: &Why) -> Option<&'a str> {
    match why {
        // The window says why.
        Why::WebPage | Why::YouTube if !r.video && r.browser.is_none() => Some(&r.url),
        Why::Protected | Why::YouTube => None,
        // shortcut: a browser tells another server only which site it is on, and the front page has another video.
        // The extension could send the address of the page itself, with its next version.
        _ if r.video => r.referrer.as_deref().filter(|p| {
            let path = p.split_once("://").and_then(|p| p.1.split_once('/')).map_or("", |p| p.1);
            !path.is_empty()
        }),
        _ => None,
    }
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
    /// Close the add-link window and open it again at once. `Cards::anew` is the same for the pop-up.
    add_anew: bool,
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
    #[cfg(target_os = "macos")]
    mac: Mac,
    _server: swath_link::Server,
}

/// What only the Mac has around the windows.
#[cfg(target_os = "macos")]
#[derive(Default)]
struct Mac {
    menus: Option<MenuBar>,
    /// Files that have finished since the person last looked at the main window.
    unseen: usize,
    /// Keys that the entries of a menu stand for, each with its window.
    typed: Vec<(ViewportId, Input)>,
    /// The pop-up and the add-link window, and since when each is open.
    popups: [Option<(win::HWND, Instant)>; 2],
}

struct Tray {
    icon: TrayIcon,
    tooltip: String,
    /// The first line of the menu on the Mac, which only says what is going on.
    #[cfg(target_os = "macos")]
    news: MenuItem,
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

    let window = kit::frame(ViewportBuilder::default())
        .with_title(MAIN)
        .with_inner_size([960.0, 620.0])
        .with_min_inner_size([720.0, 440.0])
        .with_active(!background)
        // The Mac takes the one in the bundle, which has every size.
        .with_icon(if kit::is_mac() { IconData::default() } else { IconData { rgba: mark::icon(128), width: 128, height: 128 } });
    let options = eframe::NativeOptions { viewport: window, persist_window: false, centered: true, ..Default::default() };
    #[cfg(target_os = "macos")]
    let options = eframe::NativeOptions { event_loop_builder: background.then_some(Box::new(stay_behind)), ..options };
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
            _ = link.set(Link { engine: engine.clone(), events: tell.clone(), ctx: ctx.clone(), quits: quits.clone(), dir: win::data_dir() });
            Ok(Box::new(Shell::new(cc, engine, tell, events, server, quits, background, trial.then_some(0))?))
        }),
    )?;
    update::watch_next(&win::data_dir().join("update.json"));
    Ok(())
}

/// On its own winit brings the app to the front at every start, and into the Dock.
#[cfg(target_os = "macos")]
fn stay_behind(b: &mut eframe::EventLoopBuilder<eframe::UserEvent>) {
    use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
    b.with_activate_ignoring_other_apps(false).with_activation_policy(ActivationPolicy::Accessory);
}

fn window_file() -> PathBuf {
    win::data_dir().join("window.txt")
}

/// How far all running downloads are together, and how many there are. When none runs, how many files have finished
/// `unseen`.
#[cfg(any(target_os = "macos", test))]
fn dock(list: &[Download], unseen: usize) -> (Option<f32>, usize) {
    let runs: Vec<_> = list.iter().filter(|d| d.saved && is_active(d) && d.state != State::Waiting).collect();
    // One without a size says nothing about how far it is.
    let (done, all) = runs.iter().filter_map(|d| Some((d.done, d.size?))).fold((0, 0), |sum, d| (sum.0 + d.0, sum.1 + d.1));
    match runs.len() {
        0 => (None, unseen),
        n => ((all > 0).then(|| (done as f32 / all as f32).min(1.0)), n),
    }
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
        #[cfg(target_os = "macos")]
        win::show_in_dock(!background);
        let (before, settings) = (engine.snapshot(), engine.settings());
        if settings.start_with_windows {
            win::start_with_windows(true);
        }
        _ = win::register_browsers();
        let tray = if trial.is_some() { None } else { Tray::new(tell.clone(), cc.egui_ctx.clone(), quits.clone()) };
        #[cfg(target_os = "macos")]
        let mac = Mac { menus: if trial.is_some() { None } else { menus(tell.clone(), cc.egui_ctx.clone(), quits.clone()) }, ..Default::default() };
        let mut cards = Cards::default();
        cards.has_tray = tray.is_some();
        let copied = Copied::load(win::data_dir().join("copied.txt"));
        let mut updates = Updates::load(win::data_dir().join("update.json"));
        updates.arrived().into_iter().for_each(|id| engine.send(Command::Resume(id)));
        update::clean_up();
        let s = Shared { engine, snapshot: before.clone(), settings, adding: false, add: Default::default(), new_link: None, copied, setup: None, started: None, found: None, refused: Default::default(), updates, feedback: Default::default() };
        let mut main = MainWindow::default();
        if s.updates.fresh || s.updates.step != update::Step::Rest {
            main.settings = Some(Page::About);
        }
        let setup = small::Setup::default();
        let (news, feedback) = (small::News::default(), small::Feedback::default());
        let w = Windows { s, main, cards, setup, news, feedback, front_cards: false, front_add: false, add_anew: false, seen: [(0, 0); 5], through: false, by_itself: None };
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
            #[cfg(target_os = "macos")]
            mac,
            _server: server,
        })
    }

    fn show_main(&mut self, ctx: &Context) {
        #[cfg(target_os = "macos")]
        win::show_in_dock(true);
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
            Event::Tray if g.cards.bring_back() => {
                g.front_cards = true;
                // On the Mac this is the entry "Open Swath", which means the main window too.
                if kit::is_mac() {
                    self.handle(Event::Open, g, ctx);
                }
            }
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
            Event::Page(url, look) => {
                g.by_itself = Some(Instant::now());
                // Next to links that wait there already it is one more of them.
                if g.s.adding || !g.s.add.links.trim().is_empty() { g.s.add.add_page(url, look) } else { g.s.add = AddLink::page(url, look) }
                g.s.adding = true;
                g.front_add |= g.s.settings.bring_to_front;
            }
            Event::Clipboard(at, number, text) => self.clipboard = Some((at, number, text)),
            #[cfg(target_os = "macos")]
            Event::Chosen(entry) => self.chosen(entry, g, ctx),
        }
    }

    /// Does what an entry of the menus at the top of the screen says.
    #[cfg(target_os = "macos")]
    fn chosen(&mut self, entry: Entry, g: &mut Windows, ctx: &Context) {
        let last = g.main.settings.unwrap_or(Page::General);
        let mut page = |shell: &mut Self, p| {
            g.main.settings = Some(p);
            shell.show_main(ctx);
        };
        let front = front();
        match entry {
            Entry::About => page(self, Page::About),
            Entry::Settings => page(self, last),
            Entry::Updates => {
                page(self, Page::About);
                g.s.updates.check(&g.s.engine, ctx, true);
            }
            Entry::Find => {
                self.show_main(ctx);
                g.main.find();
            }
            Entry::Quit => self.handle(Event::Quit, g, ctx),
            Entry::Add => self.handle(Event::AddLink, g, ctx),
            Entry::PauseAll => self.handle(Event::PauseOrResume, g, ctx),
            Entry::Clear => g.s.send(Command::ClearFinished),
            Entry::Do(act) => g.main.act(ctx, &g.s, act),
            Entry::Problem => settings_pages::tell_us(&mut g.s, Topic::Problem),
            Entry::Idea => settings_pages::tell_us(&mut g.s, Topic::Idea),
            Entry::Minimise => _ = front.inspect(|w| win::minimise(w.1)),
            Entry::Zoom => _ = front.inspect(|w| win::zoom(w.1)),
            Entry::Close | Entry::Undo | Entry::Redo | Entry::Cut | Entry::Copy | Entry::Paste | Entry::SelectAll => {
                let Some((window, _)) = front else { return };
                let key = |key, with| {
                    let modifiers = Modifiers::MAC_CMD | Modifiers::COMMAND | with;
                    [true, false].map(|pressed| Input::Key { key, physical_key: None, pressed, repeat: false, modifiers }).to_vec()
                };
                let typed = match entry {
                    Entry::Close => return ask_window(ctx, window, ViewportCommand::Close),
                    // egui reads the clipboard.
                    Entry::Paste => return ask_window(ctx, window, ViewportCommand::RequestPaste),
                    Entry::Cut => vec![Input::Cut],
                    Entry::Copy => vec![Input::Copy],
                    Entry::Undo => key(Key::Z, Modifiers::NONE),
                    Entry::Redo => key(Key::Z, Modifiers::SHIFT),
                    _ => key(Key::A, Modifiers::NONE),
                };
                self.mac.typed.extend(typed.into_iter().map(|t| (window, t)));
                ctx.request_repaint_of(window);
            }
        }
        ctx.request_repaint_of(ViewportId::ROOT);
    }

    /// The menus at the top of the screen and the icon in the Dock.
    #[cfg(target_os = "macos")]
    fn follow_mac(&mut self, g: &Windows, ctx: &Context) {
        let list = &g.s.snapshot.downloads;
        if win::is_in_front(self.hwnd) {
            self.mac.unseen = 0;
        }
        let small = g.cards.is_open() || g.s.adding || g.s.setup.is_some() || g.s.updates.open || g.s.feedback.open;
        if win::come_back(small, self.hwnd, self.visible) {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
        let (share, count) = dock(list, self.mac.unseen);
        win::dock(share, count);
        let Some(menus) = &mut self.mac.menus else { return };
        let front = front();
        let in_main = front.is_some_and(|w| w.0 == ViewportId::ROOT);
        let small = front.and_then(|w| kit::lights_of(ctx, w.0));
        let row = g.main.selected(ctx, &g.s.snapshot).filter(|_| in_main);
        let typing = !in_main || ctx.text_edit_focused();
        let runs = row.is_some_and(|d| matches!(d.state, State::Connecting | State::Downloading));
        let (pause, all) = (if runs { "Pause" } else { "Resume" }, self.tray.as_ref().map(|t| (t.now.0 || t.now.1, t.all())));
        menus.follow(|entry| -> Item {
            let on = match entry {
                Entry::Updates => g.s.updates.has_home() && !matches!(g.s.updates.step, update::Step::Checking | update::Step::Getting),
                Entry::Undo | Entry::Redo | Entry::Cut | Entry::SelectAll => typing,
                Entry::Copy => typing || row.is_some(),
                Entry::Close => front.is_some(),
                Entry::Minimise => small.is_some_and(|l| l.minimise),
                Entry::Zoom => small.is_some_and(|l| l.zoom),
                Entry::Do(Act::Pause) => {
                    return (row.is_some_and(|d| !matches!(d.state, State::Finished | State::Checking)), Some(if row.is_some() { pause } else { "Pause" }));
                }
                Entry::Do(Act::First) => row.is_some_and(|d| d.state != State::Finished),
                Entry::Do(_) => row.is_some(),
                Entry::PauseAll => return all.map_or((false, None), |(on, name)| (on, Some(name))),
                Entry::Clear => list.iter().any(|d| d.saved && d.state == State::Finished),
                _ => true,
            };
            (on, None)
        });
    }

    /// A small window that macOS does not show opens once more, in the way that works beside a program that fills the screen.
    /// shortcut: only one that has just opened. It does not follow a person who goes to such a program later.
    #[cfg(target_os = "macos")]
    fn show_beside_full_screen(&mut self, g: &mut Windows, ctx: &Context) {
        const A_MOMENT: Duration = Duration::from_millis(300);
        const NEW: Duration = Duration::from_secs(2);
        let mut unseen = [false; 2];
        for ((title, popup), unseen) in [CARDS, ADD].into_iter().zip(&mut self.mac.popups).zip(&mut unseen) {
            let window = win::window(title).filter(|w| win::is_visible(*w));
            *popup = window.map(|w| popup.filter(|p| p.0 == w).unwrap_or_else(|| (w, Instant::now())));
            let Some((w, since)) = *popup else { continue };
            match since.elapsed() {
                t if t < A_MOMENT => ctx.request_repaint_after(A_MOMENT - t),
                t => *unseen = t < NEW && !win::is_seen(w),
            }
        }
        if unseen.contains(&true) && win::leave_dock() {
            g.cards.anew |= unseen[0];
            g.front_cards |= unseen[0] && g.s.settings.bring_to_front;
            g.add_anew |= unseen[1];
            // A main window that nobody sees leaves out the frame that does it.
            ctx.send_viewport_cmd(ViewportCommand::RequestPaintWhileHidden);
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
                #[cfg(target_os = "macos")]
                {
                    self.mac.unseen += 1;
                }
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
        #[cfg(target_os = "macos")]
        if set.when_done == WhenDone::ShutDown && self.settings.as_ref().is_some_and(|old| old.when_done != set.when_done) {
            win::may_shut_down();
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
        if let Some(id) = g.s.found.take() {
            g.cards.ask(id, win::window(CARDS).is_some_and(win::is_minimised));
            g.front_cards = true;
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
            #[cfg(target_os = "macos")]
            t.say(&g.s.snapshot, g.s.settings.speed_unit);
        }
        #[cfg(target_os = "macos")]
        {
            self.follow_mac(g, ctx);
            self.show_beside_full_screen(g, ctx);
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
                #[cfg(target_os = "macos")]
                {
                    // At once, or macOS would hide it in its own way.
                    win::hide(self.hwnd);
                    win::show_in_dock(false);
                }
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
        // The Mac's window also counts as hidden while it is closed or behind other windows.
        let minimised = ctx.input(|i| if kit::is_mac() { i.viewport().visible() == Some(false) } else { i.viewport().minimized == Some(true) });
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
            #[cfg(target_os = "macos")]
            place_buttons(&ctx, self.hwnd);
        }
        if self.hide_first {
            self.hide_first = false;
            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
        }
        // Settings changed in this frame take effect in the next `logic`.
        if self.settings.as_ref().is_none_or(|s| !Arc::ptr_eq(s, &g.s.settings)) {
            ctx.request_repaint();
        }
        let (mut cards, mut add) = (g.cards.is_open(), g.s.adding);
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
        if std::mem::take(&mut g.add_anew) && win::window(ADD).is_some() {
            add = false;
            ctx.request_repaint();
        }
        let (setup, news, feedback) = (g.s.setup.is_some(), g.s.updates.open, g.s.feedback.open);
        // The page of a video comes from a click in the browser, like a pop-up, and stays above it. On a Mac an ordinary
        // window also takes the person away from a program that fills the screen.
        let from_browser = g.s.add.alone;
        drop(lock);
        if cards {
            self.small(&ctx, CARDS, 262.0, on_top, draw_cards);
        }
        if add {
            self.small(&ctx, ADD, 206.0, from_browser, draw_add);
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
        #[cfg(target_os = "macos")]
        raw.events.extend(self.mac.typed.extract_if(.., |t| t.0 == raw.viewport_id).map(|t| t.1));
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

/// The window of ours that has the keyboard.
#[cfg(target_os = "macos")]
fn front() -> Option<(ViewportId, win::HWND)> {
    let all = [(MAIN, ViewportId::ROOT)].into_iter().chain(SMALL.map(|t| (t, id(t))));
    all.filter_map(|(title, id)| Some((id, win::window(title)?))).find(|w| win::is_in_front(w.1))
}

#[cfg(target_os = "macos")]
fn ask_window(ctx: &Context, window: ViewportId, what: ViewportCommand) {
    ctx.send_viewport_cmd_to(window, what);
    ctx.request_repaint_of(window);
}

/// AppKit puts them back whenever it lays out the title bar, so this is for every frame.
#[cfg(target_os = "macos")]
fn place_buttons(ctx: &Context, w: win::HWND) {
    if let Some(l) = kit::lights_of(ctx, ctx.viewport_id()) {
        let zoom = ctx.zoom_factor();
        win::place_buttons(w, l.left * zoom, l.middle * zoom);
        win::allow_buttons(w, l.minimise, l.zoom);
    }
}

/// The menus at the top of the screen, and the icon in the Dock.
#[cfg(target_os = "macos")]
fn menus(tell: mpsc::Sender<Event>, ctx: Context, quits: Arc<AtomicBool>) -> Option<MenuBar> {
    let send = move |e| {
        _ = tell.send(e);
        ctx.request_repaint_of(ViewportId::ROOT);
    };
    let again = send.clone();
    win::on_reopen(move || again(Event::Open));
    win::plain_menus();
    let menus = MenuBar::new(move |entry| {
        if front().is_none() {
            // A dialog of the system has the keyboard, and Swath waits for it. What is about one of our windows
            // must not come true later, when the dialog has gone.
            match entry {
                _ if let Some(what) = entry.edits() => return win::edit(what),
                Entry::Close | Entry::Minimise | Entry::Zoom | Entry::Do(_) => return,
                _ => {}
            }
        }
        // As in the menu of the tray icon.
        quits.fetch_or(entry == Entry::Quit, Relaxed);
        send(Event::Chosen(entry));
    });
    menus.ok()
}

impl Shell {
    /// A window of its own with its own repaints, so it works while the main window is hidden.
    fn small(&self, ctx: &Context, title: &'static str, height: f32, on_top: bool, draw: fn(&mut Ui, &mut Windows) -> bool) {
        let window = kit::frame(ViewportBuilder::default())
            .with_title(title)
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
            #[cfg(target_os = "macos")]
            place_buttons(&ctx, hwnd);
            let height = small::height(&ctx).unwrap_or(height);
            let (known, frames) = &mut g.seen[SMALL.iter().position(|t| *t == title).unwrap()];
            // While the person hides the whole app, the Mac calls every window visible, also a new one.
            if !visible || *known != hwnd as isize {
                if *known != hwnd as isize {
                    (*known, *frames) = (hwnd as isize, 0);
                    reader::connect(&ctx, id(title), hwnd);
                    win::dress(hwnd, kit::colors(&ctx).line);
                    win::keep_picture(hwnd);
                    g.through = is_card && g.cards.lets_through();
                    ctx.send_viewport_cmd(ViewportCommand::MousePassthrough(g.through));
                }
                *frames += 1;
                // Over the main window only when the person is there: a browser on another screen opens some of these too.
                let over = win::window(MAIN).filter(|m| [ADD, NEWS, FEEDBACK].contains(&title) && win::is_in_front(*m));
                // Not in its place after so many frames: better there than not at all.
                if win::put(hwnd, small::WIDTH, height, over) || *frames > 20 {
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
                // The Mac's drag goes on when `drag_folder` is over, and egui hears nothing of the mouse meanwhile.
                #[cfg(target_os = "macos")]
                if g.setup.drags {
                    g.setup.let_go = win::drag_ended();
                    g.setup.drags = !g.setup.let_go;
                    ctx.request_repaint_after(Duration::from_millis(50));
                }
                drop(lock);
                if let Some(folder) = folder {
                    win::drag_folder(hwnd, &folder);
                    let setup = &mut shared.lock().unwrap().setup;
                    (setup.let_go, setup.drags) = (!kit::is_mac(), kit::is_mac());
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

/// "2 downloads, 35.4 MB/s"
#[cfg(any(target_os = "macos", test))]
fn going_on(list: &[Download], unit: SpeedUnit) -> String {
    let speed = || words::speed(list.iter().filter(|d| d.saved).map(|d| d.speed).sum(), unit);
    match dock(list, 0).1 {
        0 => "Nothing is downloading".into(),
        1 => format!("1 download, {}", speed()),
        n => format!("{n} downloads, {}", speed()),
    }
}

impl Tray {
    fn new(tell: mpsc::Sender<Event>, ctx: Context, quits: Arc<AtomicBool>) -> Option<Self> {
        let menu = Menu::new();
        let item = |name: &str| MenuItem::new(name, true, None);
        let (open, add, pause, quit) = (item("Open Swath"), item(here("Add a link")), item(here("Pause all")), item(here("Quit")));
        let line = PredefinedMenuItem::separator();
        #[cfg(target_os = "macos")]
        let news = MenuItem::new("", false, None);
        #[cfg(target_os = "macos")]
        menu.append_items(&[&news, &PredefinedMenuItem::separator()]).ok()?;
        menu.append_items(&[&open, &add, &pause, &line, &quit]).ok()?;
        let size = win::tray_icon_size();
        let picture = if kit::is_mac() { mark::bars(size) } else { mark::icon(size) };
        let picture = tray_icon::Icon::from_rgba(picture, size, size).ok()?;
        let icon = TrayIconBuilder::new();
        // macOS gives it the colour that the menu bar needs.
        #[cfg(target_os = "macos")]
        let icon = icon.with_icon_templated(picture);
        #[cfg(not(target_os = "macos"))]
        let icon = icon.with_icon(picture);
        let icon = icon
            .with_tooltip("Swath")
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(kit::is_mac())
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
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e
                && !kit::is_mac()
            {
                let before = last.lock().unwrap().replace(Instant::now());
                if before.is_none_or(|t| t.elapsed() > win::double_click()) {
                    clicked(Event::Tray);
                }
            }
        }));
        let ids = [open.id().clone(), add.id().clone(), pause.id().clone(), quit.id().clone()];
        MenuEvent::set_event_handler(Some(Arc::new(move |e| match ids.iter().position(|i| *i == e.id) {
            Some(0) => send(if kit::is_mac() { Event::Tray } else { Event::Open }),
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
        #[cfg(target_os = "macos")]
        return Some(Self { icon, tooltip: String::new(), news, pause, now });
        #[cfg(not(target_os = "macos"))]
        Some(Self { icon, tooltip: String::new(), pause, now })
    }

    /// The entry for everything at once.
    fn all(&self) -> &'static str {
        here(if self.now.0 || !self.now.1 { "Pause all" } else { "Resume all" })
    }

    #[cfg(target_os = "macos")]
    fn say(&self, s: &Snapshot, unit: SpeedUnit) {
        let news = going_on(&s.downloads, unit);
        if self.news.text() != news {
            self.news.set_text(news);
        }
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
            self.pause.set_text(self.all());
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
    fn the_dock_shows_what_runs_and_then_what_is_new() {
        let d = |state, done, size| Download { state, done, size, speed: 2_000_000, ..words::sample("") };
        let done = d(State::Finished, 100, Some(100));
        assert_eq!(dock(&[], 0), (None, 0));
        assert_eq!(dock(&[done.clone(), d(State::Paused, 1, Some(9))], 1), (None, 1));
        let two = [d(State::Downloading, 100, Some(100)), d(State::Connecting, 24, Some(100)), d(State::Waiting, 0, Some(900)), done];
        assert_eq!(dock(&two, 1), (Some(0.62), 2));
        assert_eq!(dock(&[d(State::Downloading, 5, None)], 0), (None, 1), "nobody knows how large it is");
        assert_eq!(dock(&[Download { saved: false, ..two[0].clone() }], 0), (None, 0), "it has no answer yet");

        assert_eq!(going_on(&two[..2], SpeedUnit::MBps), "2 downloads, 4.0 MB/s");
        assert_eq!(going_on(&two[..1], SpeedUnit::Mbps), "1 download, 16 Mbps");
        assert_eq!(going_on(&two[2..3], SpeedUnit::MBps), "Nothing is downloading");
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
        let link = Link { engine: engine.clone(), events: tell, ctx: Context::default(), quits: Default::default(), dir: dir.clone() };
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
    fn a_refused_video_leaves_its_reason() {
        use std::io::{Read, Write};
        let dir = std::env::temp_dir().join(format!("swath-refused-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let engine = Engine::start(dir.clone(), || {}).unwrap();
        let (tell, _events) = mpsc::channel();
        let link = Link { engine: engine.clone(), events: tell, ctx: Context::default(), quits: Default::default(), dir: dir.clone() };
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/title.mp4?key=1", server.local_addr().unwrap());
        std::thread::spawn(move || {
            for mut c in server.incoming().flatten() {
                _ = c.read(&mut [0; 4096]);
                _ = c.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            }
        });
        let offer = |video| link.answer(ToApp::Offer(Request { url: url.clone(), video, ..Default::default() }));
        let noted = || std::fs::read_to_string(dir.join(refused::FILE)).unwrap_or_default();
        assert!(matches!(offer(false), FromApp::Refused) && noted().is_empty(), "the browser has that file");
        assert!(matches!(offer(true), FromApp::Refused));
        assert!(noted().contains(" UTC, 127.0.0.1: The server has a problem (403). After "), "{}", noted());
        // The page with the button may still have the video. The browser hears "accepted" before that is known.
        let from = |page: &str| {
            let r = Request { url: url.clone(), video: true, referrer: Some(page.into()), ..Default::default() };
            let FromApp::Accepted { id } = link.answer(ToApp::Offer(r)) else { panic!("{page} was not asked") };
            id
        };
        let comes = |words: &str| {
            let start = Instant::now();
            while !noted().contains(words) {
                assert!(start.elapsed() < Duration::from_secs(5), "{words}: {}", noted());
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        from("https://a.org/?of=https://www.youtube.com/watch?v=a");
        comes(" s. Its page: Swath doesn't download videos from YouTube.");
        // Without yt-dlp the window asks for it, until somebody closes it.
        let look = from("https://a.org/watch/1");
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(noted().lines().count(), 2);
        engine.forget(look);
        comes(" s. Its page: yt-dlp is not here.");
        let r = Request { url: "https://www.youtube.com/a".into(), video: true, ..Default::default() };
        assert!(matches!(link.answer(ToApp::Offer(r)), FromApp::Refused));
        assert!(noted().contains("www.youtube.com: Swath doesn't download videos from YouTube."), "{}", noted());
        engine.stop();
        _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn who_quits_sends_a_new_start_on_its_way() {
        let dir = std::env::temp_dir().join(format!("swath-quits-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let engine = Engine::start(dir.clone(), || {}).unwrap();
        let (tell, events) = mpsc::channel();
        let link = Link { engine: engine.clone(), events: tell, ctx: Context::default(), quits: Default::default(), dir: dir.clone() };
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
    fn where_else_a_video_may_be() {
        let (link, page) = ("https://a.org/watch/1", "https://b.org/film?x=1");
        let r = |video: bool, browser: Option<&str>, referrer: &str| Request {
            url: link.into(),
            referrer: Some(referrer.into()),
            browser: browser.map(Into::into),
            video,
            ..Default::default()
        };
        // From the menu
        assert_eq!(page_of(&r(false, None, page), &Why::WebPage), Some(link));
        assert_eq!(page_of(&r(false, None, page), &Why::YouTube), Some(link));
        assert_eq!(page_of(&r(false, None, page), &Why::NotFound), None);
        // Caught by itself
        assert_eq!(page_of(&r(false, Some("chrome"), page), &Why::WebPage), None);
        // The button
        for why in [Why::WebPage, Why::LinkExpired, Why::Dropped, Why::Other("No.".into())] {
            assert_eq!(page_of(&r(true, None, page), &why), Some(page));
            assert_eq!(page_of(&r(true, None, "https://b.org/"), &why), None);
            assert_eq!(page_of(&r(true, None, "https://b.org"), &why), None);
        }
        for why in [Why::Protected, Why::YouTube] {
            assert_eq!(page_of(&r(true, None, page), &why), None);
        }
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
