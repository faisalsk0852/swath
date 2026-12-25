//! The settings pages, drawn inside the canvas. The left bar belongs to main_window.rs.
use crate::{
    feedback::{self, Topic},
    kit::{self, Font, Kind, icon, motion},
    shared::{Browsers, Engine, Link, Setup, Shared, is_connected},
    small_windows::{check, sent_host},
    update::{self, Step, VERSION},
    win,
    words::{self, here},
};
use eframe::egui::{
    self, Align, Align2, Layout, Rect, Role, Sense, Ui, UiBuilder, WidgetInfo, pos2, vec2,
};
use std::{
    path::{Path, PathBuf},
    sync::mpsc,
    time::Duration,
};
use swath_core::*;

#[derive(Clone, Copy, PartialEq)]
pub enum Page {
    General,
    Speed,
    Downloads,
    Folders,
    Browsers,
    About,
}

impl Page {
    pub const ALL: [(Page, &str, &str); 6] = [
        (Page::General, "General", icon::SETTINGS),
        (Page::Speed, "Speed", icon::SPEED),
        (Page::Downloads, "Downloads", icon::ACTIVE),
        (Page::Folders, "Folders", icon::FOLDER),
        (Page::Browsers, "Browsers", icon::GLOBE),
        (Page::About, "About", icon::INFO),
    ];
}

/// What the person is in the middle of. Nothing here is a setting yet.
#[derive(Default)]
pub struct State {
    rule: Option<Rule>,
    sites: Option<String>,
    /// Why the list of sites was not saved.
    site_problem: String,
    /// A folder that has just got another name: the old and the new one.
    pub renamed: Option<(String, String)>,
    /// A field has just appeared and wants the keyboard.
    focus: bool,
    line: String,
    /// The number typed as another speed cannot be one. The last frame that said so.
    line_wrong: Option<u64>,
    free: Free,
    /// The browser that could not be connected, and why.
    failed: Option<(&'static str, String)>,
}

/// Free space where downloads go. Asked on another thread, because a network share that is
/// gone takes 20 seconds to say so.
#[derive(Default)]
struct Free {
    dir: PathBuf,
    /// The last answer; its inner None means that the drive can't be reached.
    last: Option<Option<u64>>,
    at: f64,
    answer: Option<mpsc::Receiver<Option<u64>>>,
}

impl Free {
    /// The last known answer at once, never older than 10 seconds plus the time a new one takes.
    fn get(&mut self, dir: &Path, time: f64, ask: impl FnOnce(&Path) -> Option<u64> + Send + 'static) -> Option<Option<u64>> {
        if self.dir != dir {
            *self = Free { dir: dir.into(), ..Default::default() };
        }
        if let Some(Ok(answer)) = self.answer.as_ref().map(|a| a.try_recv()) {
            (self.last, self.at, self.answer) = (Some(answer), time, None);
        }
        if self.answer.is_none() && (self.last.is_none() || time - self.at > 10.0) {
            let (tx, rx) = mpsc::channel();
            self.answer = Some(rx);
            let dir = dir.to_owned();
            std::thread::spawn(move || tx.send(ask(&dir)));
        }
        self.last
    }
}

/// A folder rule while it is edited. `at` is None for a new one.
struct Rule {
    at: Option<usize>,
    name: String,
    types: String,
    problem: String,
}

/// Everything below the page title.
pub fn show(ui: &mut Ui, page: Page, state: &mut State, s: &mut Shared, links: &Browsers) {
    // Changes go through a copy, so a page only says what changed.
    let mut new = (*s.settings).clone();
    match page {
        Page::General => general(ui, &mut new),
        Page::Speed => speed(ui, state, &mut new),
        Page::Downloads => downloads(ui, &mut new),
        Page::Folders => folders(ui, state, &mut new),
        Page::Browsers => browsers(ui, state, &mut new, &mut s.setup, links, &s.engine),
        Page::About => about(ui, &mut new, s),
    }
    if new != *s.settings {
        s.change(|old| *old = new);
    }
}

fn switch(ui: &mut Ui, title: &str, about: &str, on: &mut bool) {
    kit::setting(ui, title, about, |ui| _ = kit::toggle(ui, on, title));
}

fn pick<T: PartialEq + Clone>(ui: &mut Ui, title: &str, about: &str, value: &mut T, options: &[(T, &str)]) {
    let options: Vec<_> = options.iter().map(|(v, t)| (v.clone(), t.to_string())).collect();
    kit::setting(ui, title, about, |ui| _ = kit::select(ui, title, value, &options));
}

fn general(ui: &mut Ui, s: &mut Settings) {
    kit::card(ui, |ui| {
        let about = here("Ready to catch downloads as soon as you sign in.");
        switch(ui, here("Start with Windows"), about, &mut s.start_with_windows);
        let about = here("Downloads carry on. Find the app beside the clock.");
        switch(ui, "Keep running when I close the window", about, &mut s.keep_running);
        switch(ui, "Tell me when a file finishes", "", &mut s.notify_finished);
        let about = "Opens \"Add a link\" when you come to Swath with a link copied.";
        switch(ui, "Ask about links I copied", about, &mut s.offer_copied);
        pick(ui, "Show speed in", "", &mut s.speed_unit, &[(SpeedUnit::MBps, "MB/s"), (SpeedUnit::Mbps, "Mbps")]);
    });
}

/// Mbps as MB/s: "12.5 MB/s".
fn as_bytes(mbps: u32) -> String {
    words::speed(mbps as u64 * 125_000, SpeedUnit::MBps)
}

/// The limit is on and has not run out.
fn limited(s: &Settings) -> bool {
    s.limit_on && s.limit_until.is_none_or(|t| t > now())
}

fn set_limit(s: &mut Settings, on: bool) {
    if on && !limited(s) {
        s.limit_until = None;
    }
    s.limit_on = on;
}

fn speed(ui: &mut Ui, state: &mut State, s: &mut Settings) {
    let c = kit::colors(ui.ctx());
    kit::card(ui, |ui| {
        let title = "Your internet speed";
        // Said until the page goes or the menu opens again.
        let frame = ui.ctx().cumulative_frame_nr();
        state.line_wrong = state.line_wrong.filter(|last| frame <= last + 1).map(|_| frame);
        let (about, ink) = match state.line_wrong {
            Some(_) => ("Write a number from 1 to 100,000.", c.failed),
            None => ("Used to work out what a limit leaves for everything else.", c.text_2),
        };
        kit::setting_with(ui, title, about, ink, |ui| line_speed(ui, title, state, s));
    });
    let line = s.line_mbps.max(1);
    let mut limit = s.limit_mbps.clamp(1, line);
    kit::card(ui, |ui| {
        let mut on = limited(s);
        kit::setting(ui, "Limit download speed", "For all downloads together.", |ui| {
            if kit::toggle(ui, &mut on, "Limit download speed").changed() {
                set_limit(s, on);
            }
        });
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            kit::text(ui, &format!("{limit} Mbps"), Font::BodyStrong, c.text);
            kit::text(ui, &as_bytes(limit), Font::Caption, c.text_2);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                kit::text(ui, &format!("Leaves {} Mbps", line - limit), Font::Caption, c.text_2);
            });
        });
        ui.add_space(6.0);
        if kit::slider(ui, "Limit in Mbps", ui.available_width(), &mut limit, 1..=line) {
            s.limit_mbps = limit;
            set_limit(s, true);
        }
        ui.add_space(12.0);
        kit::setting(ui, "Only at set times", "Full speed outside these hours.", |ui| {
            kit::toggle(ui, &mut s.limit_hours_on, "Only at set times");
            limited_hours(ui, s);
        });
    });
    kit::card(ui, |ui| {
        let title = "Downloads at the same time";
        kit::setting(ui, title, "The rest wait in line.", |ui| _ = kit::stepper(ui, title, &mut s.max_active, 1..=10));
        let title = "Most connections per file";
        let about = "Big files start with all of them, small files with fewer. 32 is the limit.";
        kit::setting(ui, title, about, |ui| _ = kit::stepper(ui, title, &mut s.max_connections, 1..=MAX_CONNECTIONS));
    });
}

fn limited_hours(ui: &mut Ui, s: &mut Settings) {
    let c = kit::colors(ui.ctx());
    let hours = format!("{} to {}", words::clock(s.limit_from), words::clock(s.limit_to));
    let r = kit::choice(ui, "Limited hours", &hours);
    kit::menu(&r, 220.0, |ui| {
        for (name, value) in [("From", &mut s.limit_from), ("To", &mut s.limit_to)] {
            ui.allocate_ui_with_layout(vec2(220.0, 40.0), Layout::left_to_right(Align::Center), |ui| {
                ui.set_min_size(vec2(220.0, 40.0));
                ui.add_space(10.0);
                kit::text(ui, name, Font::Body, c.text);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add_space(4.0);
                    let mut v = *value as u32;
                    if kit::stepper_of(ui, name, &mut v, 0..=23 * 60 + 30, 30, 56.0, |v| words::clock(v as u16)) {
                        *value = v as u16;
                        s.limit_hours_on = true;
                    }
                });
            });
        }
    });
}

/// Drop-down with usual speeds and a field for any other. Enter, Tab and a click elsewhere on the page confirm
/// what was typed. Everything else that closes the menu drops it.
fn line_speed(ui: &mut Ui, title: &str, state: &mut State, s: &mut Settings) {
    let c = kit::colors(ui.ctx());
    let r = kit::choice(ui, title, &format!("{} Mbps", s.line_mbps));
    if r.clicked() {
        state.line_wrong = None;
    }
    let page = ui.clip_rect();
    let (esc, down, click) = ui.input(|i| {
        let click = i.pointer.interact_pos().filter(|_| i.pointer.any_click());
        (i.key_pressed(egui::Key::Escape), i.pointer.any_down(), click)
    });
    let mut chosen = None;
    let menu = kit::menu(&r, 180.0, |ui| {
        for mbps in [50, 100, 200, 300, 500, 1000] {
            let glyph = if mbps == s.line_mbps { icon::DONE } else { "" };
            if kit::menu_row(ui, glyph, &format!("{mbps} Mbps"), "", c.text).clicked() {
                chosen = Some(mbps);
                ui.close();
            }
        }
        kit::menu_line(ui);
        ui.horizontal(|ui| {
            ui.add_space(4.0);
            let field = kit::field(ui, "Another speed in Mbps", &mut state.line, "Other", "", vec2(112.0, 32.0));
            ui.add_space(8.0);
            kit::text(ui, "Mbps", Font::Body, c.text_2);
            state.line.retain(|c| c.is_ascii_digit());
            state.line.truncate(9);
            let confirmed = match click {
                Some(at) => page.contains(at) && !field.rect.expand2(vec2(12.0, 6.0)).contains(at),
                // While the button is down it is not clear yet where the click goes.
                None => field.lost_focus() && !esc && !down,
            };
            if confirmed && chosen.is_none() && !state.line.is_empty() {
                chosen = state.line.parse().ok().filter(|mbps| (1..=100_000).contains(mbps));
                state.line_wrong = chosen.is_none().then(|| ui.ctx().cumulative_frame_nr());
                ui.close();
            }
        });
        ui.add_space(4.0);
    });
    if menu.is_none() {
        state.line.clear();
    }
    s.line_mbps = chosen.unwrap_or(s.line_mbps);
}

/// A round number near `v`, for the three buttons in the menu.
fn round(v: u32) -> u32 {
    let step = match v {
        0..10 => 1,
        10..100 => 5,
        100..1000 => 50,
        _ => 100,
    };
    ((v + step / 2) / step * step).max(1)
}

/// Content of the menu that opens from the speed card in the left bar.
pub fn speed_limit(ui: &mut Ui, shared: &mut Shared) {
    let c = kit::colors(ui.ctx());
    let mut s = (*shared.settings).clone();
    let line = s.line_mbps.max(1);
    let mut limit = s.limit_mbps.clamp(1, line);
    let width = ui.available_width();
    let row = |ui: &mut Ui, h: f32, add: &mut dyn FnMut(&mut Ui)| {
        ui.allocate_ui_with_layout(vec2(width, h), Layout::left_to_right(Align::Center), |ui| {
            ui.set_min_size(vec2(width, h));
            add(ui);
        });
    };
    ui.spacing_mut().item_spacing = vec2(8.0, 12.0);
    row(ui, 22.0, &mut |ui| {
        kit::text(ui, "Limit download speed", Font::BodyStrong, c.text);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let mut on = limited(&s);
            if kit::toggle(ui, &mut on, "Limit download speed").changed() {
                set_limit(&mut s, on);
            }
        });
    });
    let (rect, _) = ui.allocate_exact_size(vec2(width, 28.0), Sense::hover());
    let big = kit::put(ui, rect.min, Align2::LEFT_TOP, &format!("{limit} Mbps"), Font::Heading, c.text);
    // On the baseline of the large number.
    kit::put(ui, big.right_top() + vec2(8.0, 9.0), Align2::LEFT_TOP, &as_bytes(limit), Font::Caption, c.text_2);
    if kit::slider(ui, "Limit in Mbps", width, &mut limit, 1..=line) {
        s.limit_mbps = limit;
        set_limit(&mut s, true);
    }
    kit::text(ui, &format!("Leaves {} Mbps for everything else.", line - limit), Font::Caption, c.text_2);
    row(ui, 32.0, &mut |ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let usual = [round(line / 6), round(line / 3), round(line * 2 / 3)];
        let buttons = usual.map(|mbps| {
            let r = kit::button_sized(ui, &mbps.to_string(), Kind::Tone, Font::BodyStrong, vec2((width - 12.0) / 3.0, 32.0));
            if r.clone().accessible_name(format!("{mbps} Mbps")).clicked() {
                (limit, s.limit_mbps) = (mbps, mbps);
                set_limit(&mut s, true);
            }
            r
        });
        let chosen = usual.iter().position(|m| *m == limit);
        let fill = chosen.map_or(c.text, |n| kit::hover(ui, &buttons[n], c.text));
        let id = egui::Id::unique("usual limits");
        let (at, solid) = kit::slide(ui, id, chosen, buttons[0].rect.min, |n| buttons[n].rect, 8.0, fill);
        // Where the highlight is, the numbers are light.
        let above = ui.painter().with_clip_rect(at.intersect(ui.clip_rect()));
        for (mbps, r) in usual.iter().zip(&buttons).filter(|_| solid > 0.0) {
            let ink = c.canvas.gamma_multiply(solid);
            let g = kit::galley(ui, &mbps.to_string(), Font::BodyStrong, ink, f32::INFINITY, false);
            above.galley(r.rect.center() - g.size() / 2.0, g, ink);
        }
    });
    row(ui, 32.0, &mut |ui| {
        kit::text(ui, "Keep this limit", Font::Body, c.text);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| until(ui, &mut s));
    });
    if s != *shared.settings {
        shared.change(|old| *old = s);
    }
}

fn until(ui: &mut Ui, s: &mut Settings) {
    let c = kit::colors(ui.ctx());
    let at = now();
    let (today, minute) = win::local_time(at);
    let shown = match s.limit_until.filter(|t| *t > at).map(win::local_time) {
        None => "Until I turn it off".into(),
        Some((day, m)) if day == today => format!("Until {}", words::clock(m)),
        Some((_, m)) => format!("Until tomorrow, {}", words::clock(m)),
    };
    let r = kit::choice(ui, "Keep this limit", &shown);
    let morning = at + (24 * 60 - minute as u64 + 8 * 60) * 60;
    let options = [
        ("Until I turn it off", None),
        ("For 1 hour", Some(at + 3600)),
        ("For 3 hours", Some(at + 3 * 3600)),
        ("Until tomorrow, 08:00", Some(morning)),
    ];
    kit::menu(&r, 200.0, |ui| {
        for (label, end) in options {
            let glyph = if end.is_none() && s.limit_until.is_none() { icon::DONE } else { "" };
            if kit::menu_row(ui, glyph, label, "", c.text).clicked() {
                s.limit_on = true;
                s.limit_until = end;
                ui.close();
            }
        }
    });
}

fn downloads(ui: &mut Ui, s: &mut Settings) {
    kit::card(ui, |ui| {
        let about = "Saves time. Uses some data even if you cancel.";
        switch(ui, "Start before I press Save", about, &mut s.start_before_save);
        switch(ui, "Ask where to save each file", "When off, files go straight to their folder.", &mut s.ask_where);
        let exists = [(IfExists::KeepBoth, "Keep both"), (IfExists::Replace, "Replace it")];
        pick(ui, "If the file already exists", "", &mut s.if_exists, &exists);
    });
    kit::card(ui, |ui| {
        let about = "Carries on from where it stopped if the server allows it.";
        let times = [(0, "Never"), (3, "3 times"), (5, "5 times"), (10, "10 times"), (25, "25 times"), (100, "100 times")];
        pick(ui, "Try again when a connection drops", about, &mut s.retries, &times);
    });
    kit::card(ui, |ui| {
        let when = [(RemoveFinished::Never, "Never"), (RemoveFinished::AfterOneDay, "After one day"), (RemoveFinished::AtOnce, "At once")];
        pick(ui, "Remove finished files from the list", "The files stay in their folders.", &mut s.remove_finished, &when);
        let done = [(WhenDone::Nothing, "Do nothing"), (WhenDone::Sleep, here("Put the PC to sleep")), (WhenDone::ShutDown, here("Shut down the PC"))];
        pick(ui, "When everything is done", "", &mut s.when_done, &done);
    });
}

fn folders(ui: &mut Ui, state: &mut State, s: &mut Settings) {
    let c = kit::colors(ui.ctx());
    kit::card(ui, |ui| {
        let drive = words::drive(&s.base_dir);
        let ctx = ui.ctx().clone();
        let free = state.free.get(&s.base_dir, ui.input(|i| i.time), move |dir| {
            let free = win::free_space(dir);
            // A moment later, when the answer has arrived.
            ctx.request_repaint_after(Duration::from_millis(50));
            free
        });
        let free = match free {
            None => "Checking how much space is free.".into(),
            Some(Some(b)) => format!("{drive} has {} free.", words::size(b)),
            Some(None) => format!("{} can't be reached right now.", if drive == "This Mac" { "This folder" } else { &drive }),
        };
        kit::setting(ui, "Save downloads in", &free, |ui| {
            if kit::button(ui, "Change", Kind::Tone, true).clicked()
                && let Some(dir) = win::pick_folder(&s.base_dir)
            {
                s.base_dir = dir;
            }
            let width = (ui.available_width() - 180.0).max(60.0);
            kit::text_cut(ui, &words::place(&s.base_dir), Font::Body, c.text_2, width);
        });
        let about = "You can still pick another folder when you save.";
        switch(ui, "Sort into folders by file type", about, &mut s.sort_into_folders);
    });

    egui::Frame::NONE.fill(c.canvas_tone).corner_radius(10.0).inner_margin(egui::Margin::symmetric(0, 4)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 0.0;
        kit::surface(ui, c.canvas_tone);
        let mut remove = None;
        for i in 0..s.folders.len() {
            if state.rule.as_ref().is_some_and(|r| r.at == Some(i)) {
                edit_rule(ui, state, s);
            } else if rule_line(ui, state, s, i) {
                remove = Some(i);
            }
        }
        if let Some(i) = remove {
            s.folders.remove(i);
        }
        if state.rule.as_ref().is_some_and(|r| r.at.is_none()) {
            edit_rule(ui, state, s);
        }
    });
    let adding = state.rule.as_ref().is_some_and(|r| r.at.is_none());
    if !adding && kit::button(ui, "Add folder", Kind::Tone, false).clicked() {
        state.rule = Some(Rule { at: None, name: String::new(), types: String::new(), problem: String::new() });
        state.focus = true;
    }
}

/// True when the rule should go.
fn rule_line(ui: &mut Ui, state: &mut State, s: &mut Settings, i: usize) -> bool {
    let c = kit::colors(ui.ctx());
    let f = s.folders[i].clone();
    let other = f.types.is_empty();
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::hover());
    let place = words::place(&s.dir_of(&f));
    let types = if other { "Everything else".into() } else { f.types.join(", ") };
    ui.interact(rect, egui::Id::unique(("rule", i)), Sense::hover())
        .widget_info(|| WidgetInfo::labeled(Role::Label, true, format!("{}. {types}. {place}", f.name)));
    kit::put(ui, rect.left_center() + vec2(22.0, 0.0), Align2::CENTER_CENTER, words::symbol(&f), Font::Icon, c.text_2);
    let more = Rect::from_center_size(pos2(rect.right() - 24.0, rect.center().y), vec2(32.0, 32.0));
    // 104 for the name, 160 for the place, the rest for the types; less when the window is small.
    let wide = (more.left() - 12.0 - rect.left() - 158.0).max(0.0);
    let last = 160.0_f32.min(wide * 0.5);
    let columns = [
        (&f.name, Font::Body, c.text, 42.0, 104.0),
        (&types, Font::Caption, c.text_2, 158.0, wide - last - 12.0),
        (&place, Font::Caption, c.text_2, 158.0 + wide - last, last),
    ];
    for (n, (text, font, ink, x, width)) in columns.into_iter().enumerate() {
        let g = kit::galley(ui, text, font, ink, width, true);
        let at = Rect::from_min_size(pos2(rect.left() + x, rect.center().y - g.size().y / 2.0), g.size());
        let elided = g.elided;
        ui.painter().galley(at.min, g, ink);
        if elided {
            kit::tip(ui.interact(at, egui::Id::unique(("rule text", i, n)), Sense::hover()), text);
        }
    }
    // A child of its own, so that the next line keeps its place.
    let mut end = ui.new_child(UiBuilder::new().id_salt(("rule", i)).max_rect(more));
    let r = kit::icon_button(&mut end, icon::MORE, &format!("Change {}", f.name));
    let mut gone = false;
    kit::menu(&r, 220.0, |ui| {
        let line = |ui: &mut Ui, glyph, label| {
            let hit = kit::menu_row(ui, glyph, label, "", c.text).clicked();
            if hit {
                ui.close();
            }
            hit
        };
        if !other && line(ui, icon::DOCUMENT, "Change name and types") {
            let types = f.types.join(", ");
            state.rule = Some(Rule { at: Some(i), name: f.name.clone(), types, problem: String::new() });
            state.focus = true;
        }
        if line(ui, icon::FOLDER, "Choose another place")
            && let Some(dir) = win::pick_folder(&s.dir_of(&f))
        {
            s.folders[i].path = Some(dir);
        }
        if f.path.is_some() && line(ui, icon::BACK, "Back to the usual place") {
            s.folders[i].path = None;
        }
        if !other {
            kit::menu_line(ui);
            if line(ui, icon::REMOVE, "Remove this rule") {
                gone = true;
                state.rule = None;
            }
        }
    });
    gone
}

fn edit_rule(ui: &mut Ui, state: &mut State, s: &mut Settings) {
    let c = kit::colors(ui.ctx());
    let Some(rule) = &mut state.rule else { return };
    let mut done = false;
    egui::Frame::NONE.inner_margin(egui::Margin { left: 42, right: 14, top: 6, bottom: 10 }).show(ui, |ui| {
        ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
        let mut enter = false;
        ui.horizontal(|ui| {
            let name = kit::field(ui, "Folder name", &mut rule.name, "Name", "", vec2(140.0, 32.0));
            let size = vec2(ui.available_width(), 32.0);
            let types = kit::field(ui, "File types", &mut rule.types, "Types, for example: psd, ai, svg", "", size);
            if std::mem::take(&mut state.focus) {
                name.request_focus();
            }
            enter = (name.lost_focus() || types.lost_focus()) && ui.input(|i| i.key_pressed(egui::Key::Enter));
        });
        ui.horizontal(|ui| {
            let save = kit::button(ui, if rule.at.is_some() { "Save" } else { "Add" }, Kind::Tone, true).clicked();
            done = kit::button(ui, "Cancel", Kind::Quiet, true).clicked();
            if !rule.problem.is_empty() {
                kit::text(ui, &rule.problem, Font::Caption, c.failed);
            }
            if save || enter {
                match check_rule(&s.folders, rule.at, &rule.name, &rule.types) {
                    Err(problem) => rule.problem = problem,
                    Ok((name, types)) => {
                        match rule.at {
                            Some(i) => {
                                let f = &mut s.folders[i];
                                state.renamed = Some((std::mem::replace(&mut f.name, name.clone()), name));
                                f.types = types;
                            }
                            None => {
                                // "Other" stays last.
                                let at = s.folders.iter().position(|f| f.types.is_empty()).unwrap_or(s.folders.len());
                                s.folders.insert(at, Folder { name, types, path: None });
                            }
                        }
                        done = true;
                    }
                }
            }
        });
    });
    if done {
        state.rule = None;
    }
}

/// ".ZIP, rar;7z" as lower case types without dots and doubles.
fn parse_types(text: &str) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    for t in text.split(|c: char| c == ',' || c == ';' || c.is_whitespace()) {
        let t = t.trim_start_matches(['*', '.']).to_lowercase();
        if t.is_empty() || out.contains(&t) {
            continue;
        }
        if t.len() > 16 || !t.chars().all(|c| c.is_alphanumeric() || "_-+~".contains(c)) {
            return Err(format!("\u{201C}{t}\u{201D} is not a file type."));
        }
        out.push(t);
    }
    if out.is_empty() { Err("Add at least one file type, for example mp3.".into()) } else { Ok(out) }
}

/// The name becomes a folder on the disk, so it must be one plain name that Windows accepts.
fn check_name(name: &str) -> Result<String, String> {
    let name = name.trim();
    let stem = name.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let numbered = stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.ends_with(|c: char| c.is_ascii_digit());
    let device = numbered || ["CON", "PRN", "AUX", "NUL"].contains(&stem.as_str());
    match name {
        "" => Err("Give the folder a name.".into()),
        _ if name.contains(|c: char| c.is_control() || "<>:\"/\\|?*".contains(c)) => {
            Err("A name can't contain \\ / : * ? \" < > or |.".into())
        }
        _ if name.ends_with('.') || name.chars().count() > 100 || device => Err(here("Windows doesn't allow this name.").into()),
        _ => Ok(name.into()),
    }
}

fn check_rule(all: &[Folder], at: Option<usize>, name: &str, types: &str) -> Result<(String, Vec<String>), String> {
    let (name, types) = (check_name(name)?, parse_types(types)?);
    for (_, f) in all.iter().enumerate().filter(|(i, _)| Some(*i) != at) {
        if f.name.to_lowercase() == name.to_lowercase() {
            return Err(format!("There is already a folder called {}.", f.name));
        }
        if let Some(t) = types.iter().find(|t| f.types.contains(t)) {
            return Err(format!("{t} files already go to {}.", f.name));
        }
    }
    Ok((name, types))
}

fn asked_id(id: &str) -> egui::Id {
    egui::Id::unique(("browser asked", id))
}

/// This browser has asked the person itself. For as long as Swath runs: the answer may come much later.
pub fn is_asked(ctx: &egui::Context, id: &str) -> bool {
    ctx.data(|d| d.get_temp(asked_id(id))).unwrap_or(false)
}

/// Opens what the person needs to connect a browser. False when that failed; the page Browsers says why.
pub fn connect(ctx: &egui::Context, id: &'static str, state: &mut State, setup: &mut Option<Setup>) -> bool {
    let answer = win::browser_setup(id);
    ctx.data_mut(|d| d.insert_temp(asked_id(id), matches!(answer, Ok(None))));
    state.failed = None;
    match answer {
        Ok(None) => {}
        Ok(Some(open)) => *setup = Some(open),
        Err(e) => state.failed = Some((id, e.to_string())),
    }
    state.failed.is_none()
}

fn browsers(ui: &mut Ui, state: &mut State, s: &mut Settings, setup: &mut Option<Setup>, links: &Browsers, engine: &Engine) {
    let c = kit::colors(ui.ctx());
    kit::card(ui, |ui| {
        let mut none = true;
        for (id, name, link) in links.all() {
            let connected = is_connected(link);
            none = false;
            let asked_id = asked_id(id);
            if connected {
                ui.data_mut(|d| d.remove::<bool>(asked_id));
            }
            let asked = is_asked(ui.ctx(), id);
            let mut on = !s.browsers_off.iter().any(|b| b == id);
            let opened = setup.as_ref().is_some_and(|w| w.browser == id && !w.connected);
            let (about, ink) = match link {
                _ if asked => (format!("Waiting for {name}. Choose Add there."), c.text_2),
                _ if opened && !connected => (format!("Waiting for {name}"), c.text_2),
                Link::Gone { .. } => (words::browser(name, link, on, links.forgets(id)), c.waiting),
                _ => (words::browser(name, link, on, false), c.text_2),
            };
            let come = kit::change(ui.ctx(), asked_id.with("connected"), connected, motion::SYMBOL).1;
            kit::setting_with(ui, name, &about, ink, |ui| {
                kit::come_in(ui, come, vec2(0.0, 0.0), |ui| {
                    if connected {
                        if kit::toggle(ui, &mut on, name).changed() {
                            s.browsers_off.retain(|b| b != id);
                            if !on {
                                s.browsers_off.push(id.into());
                            }
                        }
                        return;
                    }
                    let label = if asked { "Ask again" } else { "Connect" };
                    let settle = asked_id.with("settle");
                    if kit::button(ui, label, Kind::Tone, true).accessible_name(format!("{label}: {name}")).clicked() {
                        connect(ui.ctx(), id, state, setup);
                    }
                    kit::settle(ui, settle, asked, ui.min_rect(), kit::SETTLE);
                });
            });
            if let Some((_, e)) = state.failed.as_ref().filter(|f| f.0 == id && !connected) {
                kit::text(ui, &format!("Could not connect: {e}"), Font::Caption, c.failed);
                ui.add_space(8.0);
            }
        }
        if none && links.is_known() {
            kit::setting(ui, "No browser to connect", "Swath works with Chrome, Edge, Firefox and browsers like them.", |_| ());
        }
    });
    kit::card(ui, |ui| {
        switch(ui, "Bring the window to the front", "When you click a download in a browser.", &mut s.bring_to_front);
        let about = "It appears when the mouse is over a video. Not on YouTube, and not for protected videos.";
        switch(ui, "Show a download button on videos", about, &mut s.video_button);
        let helper = engine.helper().map(words::size);
        let about = match &helper {
            Some(size) => format!("With the free helper yt-dlp, {size}. It keeps itself up to date."),
            None => "The free helper yt-dlp comes when a page needs it.".into(),
        };
        kit::setting(ui, "Videos from 1,800 more sites", &about, |ui| {
            if helper.is_some() && kit::button(ui, "Remove", Kind::Tone, true).accessible_name("Remove yt-dlp").clicked() {
                engine.remove_helper();
            }
        });
        const MB: u64 = 1024 * 1024;
        let sizes = [(0, "None"), (MB, "Under 1 MB"), (5 * MB, "Under 5 MB"), (20 * MB, "Under 20 MB"), (100 * MB, "Under 100 MB")];
        pick(ui, "Leave small files to the browser", "", &mut s.min_catch_bytes, &sizes);
        let title = "Never catch from these sites";
        let (about, ink) = match () {
            _ if !state.site_problem.is_empty() => (state.site_problem.clone(), c.failed),
            _ if s.skip_sites.is_empty() => ("No sites yet.".into(), c.text_2),
            _ => (s.skip_sites.join(", "), c.text_2),
        };
        let mut save = false;
        kit::setting_with(ui, title, &about, ink, |ui| {
            let label = if state.sites.is_some() { "Save list" } else { "Edit list" };
            if kit::button(ui, label, Kind::Tone, true).clicked() {
                match state.sites {
                    Some(_) => save = true,
                    None => (state.sites, state.focus) = (Some(s.skip_sites.join(", ")), true),
                }
            }
        });
        if let Some(text) = &mut state.sites {
            let size = vec2(ui.available_width(), 36.0);
            let r = kit::field(ui, title, text, "example.com, mail.example.org", "", size);
            if std::mem::take(&mut state.focus) {
                r.request_focus();
            }
            save |= r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if save {
                match parse_sites(text) {
                    Ok(sites) => (s.skip_sites, state.sites, state.site_problem) = (sites, None, String::new()),
                    Err(problem) => state.site_problem = problem,
                }
            }
            ui.add_space(10.0);
        }
    });
    kit::text(ui, here("Hold Alt while you click to let the browser handle one file."), Font::Caption, c.text_2);
}

fn about(ui: &mut Ui, set: &mut Settings, s: &mut Shared) {
    s.updates.look(&s.engine, ui.ctx(), now());
    kit::card(ui, |ui| {
        newest(ui, s);
        let about = "Once a day, at GitHub. Nothing about you or your downloads is sent.";
        switch(ui, "Check for updates by itself", about, &mut set.check_updates);
    });
    kit::card(ui, |ui| {
        let open = feedback::is_open_to_all();
        let mut form = |title: &str, about: &str, label: &str, topic: Topic| {
            let about = if open { about } else { "Opens a form at GitHub, which needs an account there." };
            kit::setting(ui, title, about, |ui| {
                if kit::button(ui, label, Kind::Tone, true).clicked() {
                    tell_us(s, topic);
                }
            });
        };
        form("Something does not work", "Write what happened and press Send. No account needed.", "Report a problem", Topic::Problem);
        form("An idea for Swath", "Say what you miss. No account needed.", "Suggest an idea", Topic::Idea);
    });
}

/// Opens the window for a problem or an idea, or the form at GitHub.
pub fn tell_us(s: &mut Shared, topic: Topic) {
    match topic {
        _ if feedback::is_open_to_all() => s.feedback.start(topic),
        Topic::Problem => _ = update::form("problem").map(|url| win::browse(&url)),
        Topic::Idea => _ = update::form("idea").map(|url| win::browse(&url)),
    }
}

/// Which version this is, and everything on the way to the next one.
fn newest(ui: &mut Ui, s: &mut Shared) {
    let c = kit::colors(ui.ctx());
    let runs = s.snapshot.downloads.iter().filter(|d| d.saved && !matches!(d.state, swath_core::State::Finished | swath_core::State::Paused | swath_core::State::Failed(_))).count();
    let yours = match runs {
        1 => "Your download".to_owned(),
        n => format!("Your {n} downloads"),
    };
    let sign = |glyph: &'static str| {
        move |ui: &Ui, at: Rect| {
            ui.painter().rect_filled(at, 8.0, c.canvas);
            kit::put(ui, at.center(), Align2::CENTER_CENTER, glyph, Font::Icon, c.text_2);
        }
    };
    let next = s.updates.available().map(|r| (r.version.clone(), r.size));
    // The buttons stand from the right to the left.
    let button = |ui: &mut Ui, label: &str, kind: Kind| {
        ui.spacing_mut().item_spacing.x = 8.0;
        kit::button(ui, label, kind, true).clicked()
    };
    let (engine, ctx) = (s.engine.clone(), ui.ctx().clone());
    let u = &mut s.updates;
    match (u.step.clone(), next) {
        (Step::Checking, _) => kit::setting_after(ui, "Checking for updates", "This takes a moment.", sign(icon::ROUND), |_| ()),
        (Step::Getting, Some((version, _))) => {
            let (done, all) = u.progress();
            let mut about = if done < all { format!("{}.", words::progress(done, Some(all))) } else { "Checking the file.".into() };
            if runs > 0 {
                about += &format!(" {yours} pause{} for a moment, then go{} on by {}.", if runs == 1 { "s" } else { "" }, if runs == 1 { "es" } else { "" }, if runs == 1 { "itself" } else { "themselves" });
            }
            kit::setting_after(ui, &format!("Getting Swath {version}"), &about, sign(icon::ROUND), |ui| {
                if ui.add_enabled_ui(done < all, |ui| button(ui, "Cancel", Kind::Tone)).inner {
                    u.cancel();
                }
            });
            ui.add_space(2.0);
            let share = done as f32 / all.max(1) as f32;
            kit::parts_bar(ui, ui.available_width(), 6.0, &[(1.0, share)], c.moss);
            ui.add_space(10.0);
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        (Step::NotChecked(why), _) => kit::setting_after(ui, "Could not check for updates", &why, sign(icon::WARNING), |ui| {
            if button(ui, "Try again", Kind::Tone) {
                u.check(&engine, &ctx, true);
            }
        }),
        (Step::NotInstalled(why), Some(_)) => {
            let about = format!("{why} You still have Swath {VERSION}, and nothing is lost.");
            kit::setting_after(ui, "The update did not work", &about, sign(icon::WARNING), |ui| {
                if button(ui, "Try again", Kind::Main) {
                    u.install(&engine, &ctx);
                }
            });
        }
        (_, Some((version, size))) => {
            let after = if runs > 0 { "Swath closes for a moment, then your downloads go on." } else { "Swath closes for a moment and opens again." };
            let about = format!("{}. {after}", words::size(size));
            kit::setting_after(ui, &format!("Swath {version} is available"), &about, sign(icon::ACTIVE), |ui| {
                if button(ui, "Update now", Kind::Main) {
                    u.install(&engine, &ctx);
                }
                if button(ui, "What's new", Kind::Tone) {
                    u.open = true;
                }
            });
        }
        _ if !u.has_home() => {
            kit::setting_after(ui, &format!("Swath {VERSION}"), "Updates come here as soon as Swath is on GitHub.", sign(icon::ROUND), |_| ())
        }
        _ => {
            let when = u.checked().map(|t| words::checked(win::local_time(t), win::local_time(now()).0));
            let more = match when {
                _ if u.fresh && runs > 0 => format!("{yours} go{} on.", if runs == 1 { "es" } else { "" }),
                Some(when) => when,
                None => "Not checked yet.".into(),
            };
            let id = ui.scope_id().with("up to date");
            let drawn = kit::blend(ui.ctx(), id, true, 0.4);
            kit::setting_after(ui, "Swath is up to date", &format!("Version {VERSION}. {more}"), |ui, at| check(ui, at, drawn), |ui| {
                if button(ui, "Check for updates", Kind::Tone) {
                    u.check(&engine, &ctx, true);
                }
                if u.fresh && u.about().is_some_and(|r| !r.notes.is_empty()) && button(ui, "What's new", Kind::Tone) {
                    u.open = true;
                }
            });
        }
    }
}

/// Host names from what a person typed or pasted: "https://Example.com/a, mail.example.org".
/// They stay as they were typed; `sent_host` gives the form to compare.
fn parse_sites(text: &str) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    let mut known = vec![];
    for typed in text.split([',', ';', '\n']).map(str::trim).filter(|t| !t.is_empty()) {
        let t = typed.split_once("://").map_or(typed, |x| x.1);
        let t = t.trim_start_matches("*.").split(['/', '?', '#', ':']).next().unwrap_or("");
        let t = t.trim_matches('.').to_lowercase();
        let sent = sent_host(&t).ok_or_else(|| format!("\u{201C}{typed}\u{201D} is not a site. Write it like example.com, with commas between."))?;
        if !known.contains(&sent) {
            known.push(sent);
            out.push(t);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn types_and_names() {
        assert_eq!(parse_types(" .ZIP, rar;7z\n*.zip ").unwrap(), ["zip", "rar", "7z"]);
        assert!(parse_types(" , .").is_err() && parse_types("a/b").is_err() && parse_types("mp3|exe").is_err());
        assert_eq!(check_name("  My files ").unwrap(), "My files");
        for bad in ["", "..", ".", "a/b", "a\\b", "C:", "nul", "Com1.x", "end.", "a\u{7}"] {
            assert!(check_name(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn rules_do_not_overlap() {
        let all = Settings::default().folders;
        assert!(check_rule(&all, None, "Fonts", "ttf otf").is_ok());
        assert_eq!(check_rule(&all, None, "Sound", "mp3").unwrap_err(), "mp3 files already go to Music.");
        assert!(check_rule(&all, None, "MUSIC", "mid").is_err());
        assert!(check_rule(&all, Some(3), "Songs", "mp3, mid").is_ok());
    }

    #[test]
    fn sites_become_host_names() {
        let sites = parse_sites("https://Example.com/a?b, mail.example.org; *.cdn.net\nexample.com, localhost,www.test.org.").unwrap();
        assert_eq!(sites, ["example.com", "mail.example.org", "cdn.net", "localhost", "www.test.org"]);
        // Shown as typed, compared as sent.
        assert_eq!(parse_sites("Bücher.de, xn--bcher-kva.de, http://localhost:3000").unwrap(), ["bücher.de", "localhost"]);
        assert_eq!(parse_sites(" , ").unwrap(), [""; 0]);
        // One of these would leave every .com download to the browser, or match nothing.
        for bad in ["com", ".com", "*.com", "example com", "youtube", "me@b.org", "a..b", "5"] {
            let problem = parse_sites(&format!("a.org, {bad}")).unwrap_err();
            assert!(problem.starts_with(&format!("\u{201C}{bad}\u{201D} is not a site.")), "{problem}");
        }
    }

    #[test]
    fn free_space_never_waits() {
        let start = std::time::Instant::now();
        let (hold, held) = mpsc::channel::<()>();
        let mut free = Free::default();
        let slow = move |_: &Path| held.recv().ok().and(Some(5));
        assert_eq!(free.get(Path::new("a"), 0.0, slow), None);
        assert_eq!(free.get(Path::new("a"), 30.0, |_| panic!("asked twice")), None);
        hold.send(()).unwrap();
        while free.get(Path::new("a"), 31.0, |_| panic!("asked twice")).is_none() {
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(1));
        }
        // Old enough to ask again: the last answer stays until the new one is there.
        let (_hold, held) = mpsc::channel::<()>();
        assert_eq!(free.get(Path::new("a"), 50.0, move |_| held.recv().ok().and(None)), Some(Some(5)));
        assert_eq!(free.get(Path::new("b"), 50.0, |_| None), None);
    }

    #[test]
    fn quick_limits_are_round() {
        let three = |line: u32| [round(line / 6), round(line / 3), round(line * 2 / 3)];
        assert_eq!(three(300), [50, 100, 200]);
        assert_eq!(three(100), [15, 35, 65]);
        assert_eq!(three(1), [1, 1, 1]);
    }
}
