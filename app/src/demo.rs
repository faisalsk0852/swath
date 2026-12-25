//! Stand-in engine with the content of the Figma frames, for building and checking the windows.
//! `cargo build -p swath --no-default-features --features demo`, then tools/shot.sh
//! With SWATH_LOOK=mac it looks as on a Mac, as far as Windows has the fonts and symbols for it.
use std::{
    path::PathBuf,
    sync::{Arc, Mutex, Once, OnceLock},
    time::{Duration, Instant},
};
use crate::kit::either;
use swath_core::*;

/// As in `swath_link::state`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Link {
    Never,
    Catching,
    #[allow(dead_code)]
    Waiting,
    Closed,
    Gone { open: bool },
}

pub fn link(id: &str) -> Link {
    match (std::env::var("SWATH_DEMO").unwrap_or_default().as_str(), id) {
        ("connect" | "first", _) => Link::Never,
        ("gone" | "lost", "chrome") => Link::Gone { open: true },
        ("gone", "firefox") => Link::Gone { open: false },
        ("gone", _) => Link::Closed,
        (_, "firefox") => Link::Never,
        _ => Link::Catching,
    }
}

pub fn has_browser(id: &str) -> bool {
    let many = std::env::var("SWATH_DEMO").is_ok_and(|s| s == "browsers-many");
    ["chrome", "edge", "firefox"].contains(&id) || many && ["brave", "opera-gx", "zen"].contains(&id)
}

pub fn firefox_forgets() -> bool {
    true
}

#[derive(Clone)]
pub struct Engine(Arc<Mutex<(Vec<Download>, Settings, Vec<(Id, Why)>)>>, Arc<dyn Fn() + Send + Sync>, Arc<Mutex<String>>);

impl Engine {
    pub fn newest(&self, _: &str) -> Result<Release, Why> {
        Err(Why::Offline)
    }
    pub fn get(&self, _: &str, _: usize, _: impl FnMut(u64) -> bool) -> Result<Vec<u8>, Why> {
        Err(Why::Offline)
    }
    pub fn post(&self, _: &str, _: &str, _: Vec<u8>, _: impl Fn() -> bool) -> Result<(u16, Vec<u8>), Why> {
        Err(Why::Offline)
    }
    pub fn start(_: PathBuf, wake: impl Fn() + Send + Sync + 'static) -> std::io::Result<Engine> {
        let mut s = Settings::default();
        s.skip_sites = vec!["example.com".into(), "mail.example.org".into()];
        let screen = std::env::var("SWATH_DEMO").unwrap_or_default();
        s.limit_on = ["limit", "speed"].contains(&screen.as_str());
        if let Some(f) = s.folders.iter_mut().find(|f| crate::kit::is_mac() && f.name == "Programs") {
            (f.name, f.types) = ("Apps".into(), vec!["dmg".into(), "pkg".into()]);
        }
        let midnight = now() - crate::win::local_time(now()).1 as u64 * 60;
        let gb = 1_000_000_000u64;
        let d = |id, name: &str, size: u64, done: u64, state: State| Download {
            id,
            name: name.into(),
            url: format!("https://releases.example.org/{name}"),
            host: "releases.example.org".into(),
            dir: s.dir_of(s.folder_for(name)),
            size: Some(size),
            done,
            finished: (state == State::Finished).then(now),
            state,
            speed: 0,
            eta_secs: None,
            parts: vec![],
            connections: 0,
            can_resume: Some(true),
            added: now(),
            active_secs: 161,
            limit_mbps: None,
            saved: true,
            carry_on: true,
            browser: None,
            choices: vec![],
            choice: 0,
        };
        let mut iso = d(7, "ubuntu-24.04.iso", 58 * gb / 10, 36 * gb / 10, State::Downloading);
        (iso.speed, iso.eta_secs, iso.connections) = (35_400_000, Some(62), 8);
        let each = 58 * gb / 80;
        iso.parts = [72, 66, 70, 20, 68, 71, 64, 69]
            .iter()
            .enumerate()
            .map(|(i, q)| Part {
                start: i as u64 * each,
                end: (i as u64 + 1) * each,
                done: each * q / 100,
                speed: if *q == 20 { 900_000 } else { 4_900_000 },
                live: true,
            })
            .collect();
        let mut list = vec![
            iso,
            d(6, "fonts-archive.zip", 90_000_000, 16_200_000, State::Retrying { at: now() + 42, why: Why::ServerBusy }),
            d(5, "annual-report.pdf", 12_000_000, 0, State::Waiting),
            d(4, either("setup-tool.exe", "setup-tool.pkg"), 80_000_000, 32_800_000, State::Failed(Why::LinkExpired)),
        ];
        // Name, MB, and hours after today's midnight.
        for (i, (name, mb, at)) in [
            ("lecture-07.mp4", 1200, 14.2),
            (either("editor-setup.exe", "editor-setup.dmg"), 96, 13.0 + 5.0 / 60.0),
            ("field-recording.flac", 48, 11.8),
            ("photos-2025.zip", 640, -3.0),
            ("lecture-06.mp4", 1100, -5.5),
            ("invoice-0412.pdf", 1, -9.0),
            ("interview.mp3", 31, -80.0),
            ("handbook.pdf", 8, -82.0),
            ("lecture-05.mp4", 1300, -400.0),
            ("icons.7z", 12, -9000.0),
        ]
        .into_iter()
        .enumerate()
        {
            let mut f = d(100 - i as u64, name, mb * 1_000_000, mb * 1_000_000, State::Finished);
            f.finished = Some((midnight as f64 + at * 3600.0) as u64);
            list.push(f);
        }
        match screen.as_str() {
            // One that the list does not show, as a pattern for `offer`.
            "empty" | "empty-helper" | "first" => {
                list.truncate(1);
                (list[0].saved, list[0].state, list[0].speed) = (false, State::Paused, 0);
            }
            "capture" => list[0].saved = false,
            "progress" => {
                (list[0].done, list[0].speed, list[0].eta_secs) = (540_000_000, 34_800_000, Some(161));
                list[0].parts.iter_mut().zip([13, 11, 9, 3, 10, 11, 8, 10]).for_each(|(p, q)| p.done = each * q / 100);
            }
            "video" => {
                let mut v = d(8, "Harbour at dawn.mp4", 412_000_000, 37_000_000, State::Downloading);
                (v.host, v.saved, v.speed, v.eta_secs) = ("example.org".into(), false, 34_800_000, Some(180));
                v.choices = [("1080p", 412), ("720p", 218), ("480p", 121), ("Sound only", 9)]
                    .map(|(label, mb)| Choice { label: label.into(), size: Some(mb * 1_000_000) })
                    .into();
                list.insert(0, v);
            }
            "limit" | "speed" => (list[0].speed, list[0].eta_secs) = (12_500_000, Some(176)),
            // Names from the real world: very long, Hindi, Arabic.
            "names" => {
                let long = "a-very-long-file-name-that-somebody-gave-to-a-backup-of-everything-they-own-2025-12-24-final-final.tar.gz";
                for (i, name) in [long, "वार्षिक रिपोर्ट २०२५.pdf", "تقرير سنوي ٢٠٢٥.pdf"].into_iter().enumerate() {
                    list[i].name = name.into();
                }
                list[4].name = long.replace(".tar.gz", ".mp4");
                list[5].name = "年度报告.pdf".into();
                list[6].name = format!("Invoice.pdf{}.exe", " ".repeat(300));
                list[3].name = format!("Invoice.pdf{}.exe", "_".repeat(300));
            }
            // The server sends the first file in one piece only.
            "once" => {
                (list[0].can_resume, list[0].connections) = (Some(false), 1);
                list[0].parts = vec![Part { start: 0, end: 58 * gb / 10, done: 36 * gb / 10, speed: 35_400_000, live: true }];
            }
            "parts" => {
                let each = 58 * gb / 320;
                list[0].connections = 32;
                list[0].parts = (0..32u64)
                    .map(|i| Part {
                        start: i * each,
                        end: (i + 1) * each,
                        done: if i % 3 == 0 { each } else { each * (40 + i) / 100 },
                        speed: 900_000 + i * 11_000,
                        live: i % 3 != 0,
                    })
                    .collect();
            }
            // Enough rows to see whether only the visible ones are drawn.
            "many" => {
                for i in 0..5000 {
                    let mut f = d(1000 + i, &format!("photo-{i:04}.jpg"), 3_000_000, 3_000_000, State::Finished);
                    f.finished = Some(midnight - i * 3000);
                    list.push(f);
                }
            }
            _ => {}
        }
        // How it goes with every web page, from the end of the name of the screen.
        let page = screen.split_once('-').map_or("", |s| if s.1 == "several" { "helper" } else { s.1 }).to_owned();
        Ok(Engine(Arc::new(Mutex::new((list, s, vec![]))), Arc::new(wake), Arc::new(Mutex::new(page))))
    }

    pub fn snapshot(&self) -> Arc<Snapshot> {
        let g = self.0.lock().unwrap();
        Arc::new(Snapshot {
            speed: g.0.iter().map(|d| d.speed).sum(),
            limit: g.1.limit_now(now(), 12 * 60),
            downloads: g.0.clone(),
        })
    }

    pub fn refused(&self) -> Vec<(Id, Why)> {
        std::mem::take(&mut self.0.lock().unwrap().2)
    }

    pub fn settings(&self) -> Arc<Settings> {
        Arc::new(self.0.lock().unwrap().1.clone())
    }

    pub fn send(&self, c: Command) {
        let mut g = self.0.lock().unwrap();
        let mut set = |id: Id, f: &mut dyn FnMut(&mut Download)| g.0.iter_mut().filter(|d| d.id == id).for_each(|d| f(d));
        match c {
            Command::Save { id, dir, .. } => set(id, &mut |d| (d.saved, d.dir) = (true, dir.clone())),
            Command::Later { id, .. } => set(id, &mut |d| (d.saved, d.state) = (true, State::Paused)),
            // The kind of file, and with it the folder, can change.
            Command::Choose { id, choice } => {
                let rules = g.1.clone();
                g.0.iter_mut().filter(|d| d.id == id).for_each(|d| {
                    let end = if d.choices[choice].label == "Sound only" { "m4a" } else { "mp4" };
                    d.name = std::path::Path::new(&d.name).with_extension(end).display().to_string();
                    (d.choice, d.size, d.done, d.dir) = (choice, d.choices[choice].size, 0, rules.dir_of(rules.folder_for(&d.name)));
                });
            }
            Command::CarryOn { id, on } => set(id, &mut |d| d.carry_on = on),
            Command::Pause(id) => set(id, &mut |d| (d.state, d.speed) = (State::Paused, 0)),
            Command::Resume(id) => set(id, &mut |d| (d.state, d.speed) = (State::Downloading, 35_400_000)),
            Command::Cancel(id) | Command::Remove(id) | Command::Delete(id) => g.0.retain(|d| d.id != id),
            Command::ResumeAll => {
                let all = g.0.iter_mut().filter(|d| d.state == State::Paused);
                all.for_each(|d| (d.state, d.speed) = (State::Downloading, 35_400_000));
            }
            Command::PauseAll => {
                let all = g.0.iter_mut().filter(|d| !matches!(d.state, State::Finished | State::Failed(_)));
                all.for_each(|d| (d.state, d.speed) = (State::Paused, 0));
            }
            Command::ClearFinished => g.0.retain(|d| d.state != State::Finished),
            Command::SetSettings(s) => g.1 = *s,
            Command::Move { id, .. } => {
                let changed = "The file has changed since the download.";
                g.2.push((id, Why::Other(changed.into())));
            }
            _ => {}
        }
        drop(g);
        (self.1)();
    }

    pub fn offer(&self, r: Request, _wait: Duration) -> Result<Id, Why> {
        let mut g = self.0.lock().unwrap();
        let mut d = g.0.first().cloned().ok_or(Why::Offline)?;
        let name = r.url.rsplit('/').next().unwrap_or_default().to_string();
        if name.starts_with("missing") {
            return Err(Why::NotFound);
        }
        // As on most sites, the address of a page has no ending.
        if !name.contains('.') {
            return Err(if r.url.contains("youtube.com") { Why::YouTube } else { Why::WebPage });
        }
        (d.id, d.name, d.url) = (500 + g.0.len() as u64, name, r.url);
        (d.size, d.done, d.speed, d.eta_secs, d.connections) = (Some(2_100_000_000), 0, 0, None, 0);
        (d.saved, d.state) = (false, State::Downloading);
        d.parts.clear();
        let id = d.id;
        g.0.insert(0, d);
        Ok(id)
    }

    pub fn look(&self, _: &str) -> Id {
        1
    }
    pub fn forget(&self, _: Id) {}
    pub fn looking(&self, _: Id) -> Option<Search> {
        let other = |s: &str| Search::Nothing(Why::Other(s.into()));
        Some(match self.2.lock().unwrap().as_str() {
            "helper" => Search::NeedsHelper(None),
            "damaged" => Search::NeedsHelper(Some(Why::Other("The file arrived damaged.".into()))),
            "getting" => Search::Getting(9_000_000, HELPER_SIZE),
            "found" => Search::Found(8),
            "none" => Search::Nothing(Why::NoVideo),
            "protected" => Search::Nothing(Why::Protected),
            "offline" => Search::Nothing(Why::Offline),
            "signin" => other("This page wants you to sign in. Swath can't do that for you."),
            _ => Search::Looking,
        })
    }
    pub fn page_is(&self, state: &str) {
        *self.2.lock().unwrap() = state.into();
    }
    pub fn get_helper(&self) {
        self.page_is("getting");
    }
    pub fn helper(&self) -> Option<u64> {
        (*self.2.lock().unwrap() != "bare").then_some(HELPER_SIZE)
    }
    pub fn remove_helper(&self) {
        self.page_is("bare");
    }

    pub fn stop(&self) {}

    #[cfg(test)]
    pub fn put(&self, list: Vec<Download>) {
        self.0.lock().unwrap().0 = list;
    }
}

/// Saves the window as a BMP file, then closes it: SWATH_SHOT=<file.bmp>. Call once per frame.
pub fn shot(ctx: &eframe::egui::Context) {
    use eframe::egui::ViewportCommand;
    let Ok(path) = std::env::var("SWATH_SHOT") else { return };
    ctx.request_repaint();
    // The first frames lack fonts and settled sizes, and every step of SWATH_DO takes four.
    if ctx.cumulative_frame_nr() < 10 + 4 * steps().len() as u64 {
        return;
    }
    // Then everything that moves has to come to rest, unless SWATH_MS asks for the middle of it.
    static REST: OnceLock<Instant> = OnceLock::new();
    static DONE: Once = Once::new();
    let moving = std::env::var_os("SWATH_MS").is_none() && REST.get_or_init(Instant::now).elapsed() < Duration::from_millis(700);
    if moving || DONE.is_completed() {
        return;
    }
    DONE.call_once(|| {});
    let ctx2 = ctx.clone();
    ctx.request_screenshot(move |im| {
        let (w, h) = (im.resolution()[0] as u32, im.resolution()[1] as u32);
        let mut b = b"BM".to_vec();
        for v in [54 + w * h * 4, 0, 54, 40, w, h.wrapping_neg(), 1 | 32 << 16, 0, w * h * 4, 0, 0, 0, 0] {
            b.extend(v.to_le_bytes());
        }
        for p in im.pixels() {
            b.extend([p.b(), p.g(), p.r(), 255]);
        }
        std::fs::write(path, b).expect("write screenshot");
        ctx2.send_viewport_cmd(ViewportCommand::Close);
    });
}

/// SWATH_DO="move 500 300; down 500 300; click 500 300; right 500 300; key Down; paste text": input for a picture.
fn steps() -> Vec<Vec<String>> {
    let all = std::env::var("SWATH_DO").unwrap_or_default();
    all.split(';').map(|s| s.split_whitespace().map(String::from).collect()).filter(|s: &Vec<_>| !s.is_empty()).collect()
}

fn act(frame: u64, input: &mut eframe::egui::RawInput, engine: &Engine) {
    use eframe::egui::{Event, Key, Modifiers, PointerButton, pos2};
    let Some(step) = (frame >= 6 && frame % 4 == 2).then(|| steps().into_iter().nth((frame as usize - 6) / 4)).flatten() else { return };
    let n = |i: usize| step[i].parse::<f32>().expect("a number");
    match step[0].as_str() {
        "key" => {
            let (mut modifiers, mut key) = (Modifiers::NONE, Key::Enter);
            for part in step[1].split('+') {
                match part {
                    "Ctrl" => modifiers = modifiers | Modifiers::CTRL | Modifiers::COMMAND,
                    "Shift" => modifiers = modifiers | Modifiers::SHIFT,
                    "Alt" => modifiers = modifiers | Modifiers::ALT,
                    k => key = Key::from_name(k).expect("a key"),
                }
            }
            input.events.push(Event::ModifiersChanged(modifiers));
            for pressed in [true, false] {
                input.events.push(Event::Key { key, physical_key: None, pressed, repeat: false, modifiers });
            }
        }
        // The first download completes.
        "finish" => {
            let d = &mut engine.0.lock().unwrap().0[0];
            (d.state, d.done, d.finished, d.speed) = (State::Finished, d.size.unwrap_or(0), Some(now()), 0);
        }
        "text" => input.events.push(Event::Text(step[1..].join(" "))),
        "paste" => input.events.push(Event::Paste(step[1..].join(" ").replace("\\n", "\n"))),
        what => {
            let pos = pos2(n(1), n(2));
            input.events.push(Event::PointerMoved(pos));
            let button = if what == "right" { PointerButton::Secondary } else { PointerButton::Primary };
            for pressed in [true, false].into_iter().filter(|p| what != "move" && (*p || what != "down")) {
                input.events.push(Event::PointerButton { pos, button, pressed, modifiers: Modifiers::NONE });
            }
        }
    }
}

const TITLE: &str = "Swath demo";

/// One screen in a window of its own, chosen by SWATH_DEMO and SWATH_THEME. See tools/shot.sh.
pub fn run() -> eframe::Result {
    use crate::{kit, main_window::MainWindow, settings_pages::Page, shared::{Setup, Shared}, small_windows as small};
    use eframe::egui::{Theme, ThemePreference, Ui, ViewportBuilder};

    struct Demo(Shared, MainWindow, small::Cards, small::Setup, String, small::News, small::Feedback);
    impl eframe::App for Demo {
        fn raw_input_hook(&mut self, ctx: &eframe::egui::Context, input: &mut eframe::egui::RawInput) {
            // The real pointer may rest on the window; a picture must not depend on it.
            if std::env::var_os("SWATH_SHOT").is_some() {
                use eframe::egui::Event::{MouseMoved, PointerButton, PointerGone, PointerMoved};
                input.events.retain(|e| !matches!(e, MouseMoved(_) | PointerButton { .. } | PointerGone | PointerMoved(_)));
                // A clock that counts frames, so that a picture shows the same moment of a motion every time.
                if let Some(ms) = std::env::var("SWATH_MS").ok().and_then(|t| t.parse::<f64>().ok()) {
                    input.time = Some(ctx.cumulative_frame_nr() as f64 * ms / 1000.0);
                }
                act(ctx.cumulative_frame_nr(), input, &self.0.engine);
            }
        }

        fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
            shot(ui.ctx());
            let Demo(s, main, cards, setup, screen, ..) = self;
            s.snapshot = s.engine.snapshot();
            // As the shell does.
            let refused = s.engine.refused();
            s.refused.add(refused, Instant::now());
            ui.ctx().set_theme(match s.settings.theme {
                swath_core::Theme::Light => ThemePreference::Light,
                swath_core::Theme::Dark => ThemePreference::Dark,
                swath_core::Theme::System => ThemePreference::System,
            });
            let list = s.snapshot.clone();
            let done = list.downloads.iter().find(|d| cards.running() == Some(d.id) && d.state == State::Finished);
            done.into_iter().for_each(|d| cards.finish(d, true, true, false));
            match screen.as_str() {
                _ if cards.is_open() => cards.show(ui, s),
                _ if s.setup.is_some() && is_setup(screen) => _ = small::setup(ui, setup, s),
                _ if screen.starts_with("add") || screen.starts_with("page") => _ = small::add_link(ui, s),
                "news" => _ = small::news(ui, &mut self.5, s),
                _ if screen.starts_with("feedback") => _ = small::feedback(ui, &mut self.6, s),
                _ => main.show(ui, s),
            }
            #[cfg(target_os = "macos")]
            if let (Some(w), Some(l)) = (crate::win::window(TITLE), kit::lights_of(ui.ctx(), ui.ctx().viewport_id())) {
                crate::win::place_buttons(w, l.left, l.middle);
                crate::win::allow_buttons(w, l.minimise, l.zoom);
            }
        }
    }

    let screen = std::env::var("SWATH_DEMO").unwrap_or_default();
    fn is_setup(screen: &str) -> bool {
        screen.starts_with("setup-") || screen == "connected"
    }
    let is_small = is_setup(&screen) || ["capture", "video", "progress", "finished", "news"].contains(&screen.as_str()) || ["feedback", "add", "page"].iter().any(|s| screen.starts_with(s));
    let main = MainWindow {
        settings: Page::ALL.iter().find(|p| p.1.to_lowercase() == screen.split("-").next().unwrap_or("").replace("away", "folders").replace("connect", "browsers").replace("gone", "browsers")).map(|p| p.0),
        limit_open: screen == "limit",
        ..Default::default()
    };
    let engine = Engine::start(PathBuf::new(), || {}).expect("demo engine");
    let mut s = Shared { snapshot: engine.snapshot(), settings: engine.settings(), engine, adding: false, add: Default::default(), new_link: None, copied: Default::default(), setup: None, started: None, found: None, refused: Default::default(), updates: Default::default(), feedback: Default::default() };
    let dark = std::env::var("SWATH_THEME").is_ok_and(|t| t == "dark");
    s.change(|set| set.theme = if dark { swath_core::Theme::Dark } else { swath_core::Theme::Light });
    let mut cards = small::Cards::default();
    cards.has_tray = true;
    match screen.as_str() {
        "capture" | "video" => cards.ask(s.snapshot.downloads[0].id, false),
        "progress" => cards.run(s.snapshot.downloads[0].id, Duration::ZERO),
        "finished" => cards.finish(&s.snapshot.downloads[4], true, false, false),
        "add" => s.add.paste("https://example.org/files/photo-library.zip"),
        "add-youtube" => s.add.paste("https://www.youtube.com/watch?v=aqz-KE-bpKQ"),
        "add-several" => s.add.paste("https://example.org/files/photo-library.zip https://example.org/files/handbook.pdf https://vimeo.com/76979871"),
        "empty-helper" => s.add.paste("https://vimeo.com/76979871"),
        _ if screen.starts_with("add-") => s.add.paste("https://vimeo.com/76979871"),
        _ if screen.starts_with("page-") => s.add = small::AddLink::page("https://vimeo.com/76979871".into(), 1),
        _ => {}
    }
    if is_setup(&screen) {
        let b = browser(screen.trim_start_matches("setup-")).unwrap_or(&BROWSERS[0]);
        let folder = PathBuf::from(r"C:\Program Files\Swath\extension\chromium");
        s.setup = Some(Setup { browser: b.id, folder, paste: b.page.into(), fresh: true, connected: screen == "connected" });
    }
    if screen.starts_with("about") || ["news", "update"].contains(&screen.as_str()) {
        use crate::update::{Step, VERSION};
        let notes = ["Download videos from Facebook", "Paste many links at once, also with text between them", "Pop-ups change smoothly", "Fixed: no video button in tabs that were already open"];
        let version = if ["about", "about-updated"].contains(&screen.as_str()) { VERSION } else { "9.2.0" };
        let r = Release { version: version.into(), notes: notes.map(Into::into).into(), size: 12_000_000, zip: String::new(), signature: String::new() };
        s.updates.pretend(r, now() - 60, 5_000_000);
        s.updates.fresh = screen == "about-updated";
        s.updates.step = match screen.as_str() {
            "about-checking" => Step::Checking,
            "about-getting" => Step::Getting,
            "about-offline" => Step::NotChecked("You're offline. Try again when the connection is back.".into()),
            "about-failed" => Step::NotInstalled("The file arrived damaged.".into()),
            _ => Step::Rest,
        };
    }
    if screen.starts_with("feedback") {
        use crate::feedback::{Step, Topic};
        s.feedback.start(if screen == "feedback-idea" { Topic::Idea } else { Topic::Problem });
        if screen != "feedback-idea" {
            s.feedback.text = "I clicked a download in Chrome, and the pop-up did not open. It happens on every second click.".into();
        }
        let both = [("Screenshot 14.21.png", 340_000), ("recording.mp4", 18_000_000)];
        match screen.as_str() {
            "feedback" => s.feedback.pretend(&both, Step::Writing, 0),
            "feedback-sending" => s.feedback.pretend(&both, Step::Sending, 7_700_000),
            "feedback-sent" => s.feedback.pretend(&[], Step::Sent(12, String::new()), 0),
            "feedback-wrong" => s.feedback.pretend(&[("long-recording.mp4", 61_000_000)], Step::Failed("Could not send it. You're offline. Your text and files stay here.".into()), 0),
            _ => {}
        }
    }
    if screen == "away" {
        // A network share that never answers; the address is reserved for examples.
        s.change(|set| set.base_dir = r"\\192.0.2.1\Downloads".into());
    }
    // SWATH_SIZE=720x440
    let size = std::env::var("SWATH_SIZE").ok().and_then(|t| {
        let (w, h) = t.split_once('x')?;
        Some([w.parse().ok()?, h.parse().ok()?])
    });
    let window = kit::frame(ViewportBuilder::default())
        .with_inner_size(size.unwrap_or(if is_small { [420.0, 318.0] } else { [960.0, 620.0] }));
    eframe::run_native(
        TITLE,
        eframe::NativeOptions { viewport: window, persist_window: false, ..Default::default() },
        Box::new(move |cc| {
            kit::install(&cc.egui_ctx);
            cc.egui_ctx.set_theme(ThemePreference::from(if dark { Theme::Dark } else { Theme::Light }));
            Ok(Box::new(Demo(s, main, cards, small::Setup::default(), screen, small::News::default(), small::Feedback::default())))
        }),
    )
}
