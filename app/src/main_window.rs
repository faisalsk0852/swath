//! The main window: title bar, left bar, download list. Settings pages come from settings_pages.rs.
use crate::{
    kit::{self, Font, Kind, icon, motion},
    settings_pages::{self, Page},
    shared::{Browsers, Shared},
    small_windows as small,
    update::Step,
    win,
    words::{self, here},
};
use eframe::egui::{
    self, Align, Align2, Context, CornerRadius, CursorIcon, Event, EventFilter, FocusDirection, Frame, Key, Layout, Modifiers, Popup,
    PopupAnchor, PopupCloseBehavior, PopupKind, Pos2, Rect, RectAlign, ResizeDirection, Response, Role, ScrollArea, Sense, Shape,
    Stroke, StrokeKind, Ui, UiBuilder, Vec2, ViewportCommand, WidgetInfo,
    containers::menu::SubMenu,
    epaint::{ClippedShape, RectShape},
    layers::ShapeIdx,
    pos2, vec2,
};
use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};
use swath_core::*;

#[derive(Default)]
pub struct MainWindow {
    /// The settings page on screen; None shows the downloads.
    pub settings: Option<Page>,
    /// The speed-limit menu at the bottom of the left bar is open.
    pub limit_open: bool,
    pub view: View,
    pub browsers: Browsers,
}

#[derive(Default)]
pub struct View {
    filter: Filter,
    search: String,
    /// Put the keyboard into the search field in this frame.
    find: bool,
    /// The row that arrow keys start from.
    selected: Option<Id>,
    /// Give the selected row the keyboard as soon as it is drawn.
    grab: bool,
    /// The row moved by arrow keys, so its focus ring shows. A click shows none.
    by_key: bool,
    /// The row with the button that has the keyboard.
    inside: Option<Id>,
    /// The row with its details open.
    open: Option<Id>,
    ask: Option<(Id, Ask)>,
    /// The question is new, so its harmless button gets the keyboard.
    ask_new: bool,
    /// The file that was opened last, and when.
    opened: Option<(Id, f64)>,
    /// The last click on a row, and when. A double click is two of them on the same row.
    clicked: Option<(Id, f64)>,
    /// The rows of the last frame, in their order.
    order: Vec<Id>,
    link: Option<(Id, String)>,
    menu: Option<Menu>,
    /// Where it was in the last frame.
    menu_area: Option<Rect>,
    rows: Rows,
    pages: settings_pages::State,
}

#[derive(Clone, Default, PartialEq)]
enum Filter {
    #[default]
    All,
    Active,
    Done,
    Folder(String),
}

/// A question in a row, asked once before something is lost.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Ask {
    /// The server can't carry on later.
    Pause,
    /// Take an unfinished download off the list.
    Remove,
    /// Move a finished file to the Recycle Bin.
    Recycle,
}

impl Ask {
    /// The question still makes sense. A download that finishes meanwhile must not be answered for.
    fn fits(self, d: &Download) -> bool {
        match self {
            Ask::Pause => matches!(d.state, State::Connecting | State::Downloading) && !words::can_pause(d),
            Ask::Remove => d.state != State::Finished,
            Ask::Recycle => d.state == State::Finished,
        }
    }

    fn text(self, d: &Download) -> String {
        match self {
            Ask::Pause => format!("This server can't resume. Pausing loses the {} received.", words::size(d.done)),
            Ask::Remove => format!("The {} you have will be deleted.", words::size(d.done)),
            Ask::Recycle => here("Move this file to the Recycle Bin?").into(),
        }
    }

    /// The two buttons, and what the second one does.
    fn answers(self, id: Id) -> (&'static str, &'static str, Command) {
        match self {
            Ask::Pause => ("Keep going", "Pause anyway", Command::Pause(id)),
            Ask::Remove => ("Keep", "Remove and delete", Command::Cancel(id)),
            Ask::Recycle => ("Keep", here("Delete file"), Command::Delete(id)),
        }
    }
}

/// What keys and menus do to one download.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Act {
    /// Or go on, when it stands still.
    Pause,
    First,
    Show,
    Copy,
    Remove,
    Trash,
}

#[derive(Clone, Copy)]
struct Menu {
    id: Id,
    /// Which lines it has, see `lines`.
    lines: u8,
    /// It opened by the keyboard in this frame, so the first line gets it.
    grab: bool,
    /// The button that opened it, or the pointer as a rectangle without size.
    at: Rect,
}

enum Item<'a> {
    Head { title: String, now: bool, clear: bool },
    Row(&'a Download),
}

/// Which set of lines the menu of this download has. Another set would move them under the mouse.
fn lines(d: &Download) -> u8 {
    match d.state {
        State::Finished => 0,
        State::Connecting | State::Downloading | State::Checking => 1,
        State::Failed(_) => 2,
        _ => 3,
    }
}

const GAP: f32 = 2.0;

/// A line of the list. A download that finishes leaves its place and comes in at another.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum RowKey {
    Head(egui::Id),
    Row(Id, bool),
}

impl Item<'_> {
    fn key(&self) -> RowKey {
        match self {
            Item::Head { title, .. } => RowKey::Head(egui::Id::unique(title)),
            Item::Row(d) => RowKey::Row(d.id, d.state == State::Finished),
        }
    }
}

/// What the list showed in the last frame, so that a new row opens and one that is gone closes.
#[derive(Default)]
struct Rows {
    frame: u64,
    search: String,
    keys: Vec<RowKey>,
    /// New ones, and since when.
    new: Vec<(RowKey, f64)>,
    gone: Vec<Gone>,
    /// Where the visible ones are and what they look like.
    seen: Vec<(RowKey, Rect, Vec<ClippedShape>)>,
}

struct Gone {
    /// The line above it.
    after: Option<RowKey>,
    since: f64,
    at: Rect,
    look: Vec<ClippedShape>,
}

impl Rows {
    fn update(&mut self, frame: u64, search: &str, keys: Vec<RowKey>, now: f64, time: f32) {
        if frame > self.frame + 1 || self.search != search {
            // Another list, or one that was not on the screen.
            *self = Rows { search: search.into(), keys: keys.clone(), ..Default::default() };
        }
        self.frame = frame;
        // A new one stays a little longer, for its check mark.
        self.new.retain(|n| now - n.1 < 2.0 * time as f64);
        self.gone.retain(|g| now - g.since < time as f64);
        let mut seen = std::mem::take(&mut self.seen);
        if keys == self.keys || time == 0.0 {
            self.keys = keys;
            return;
        }
        let (old, new): (HashSet<_>, HashSet<_>) = (self.keys.iter().copied().collect(), keys.iter().copied().collect());
        let come: Vec<_> = keys.iter().filter(|k| !old.contains(k)).map(|k| (*k, now)).collect();
        // Many at once are not rows that come one by one.
        if come.len() <= 8 {
            self.new.extend(come);
        }
        let mut above = None;
        for k in &self.keys {
            if new.contains(k) {
                above = Some(*k);
                continue;
            }
            self.gone.iter_mut().filter(|g| g.after == Some(*k)).for_each(|g| g.after = above);
            if let Some(i) = seen.iter().position(|s| s.0 == *k) {
                let (_, at, look) = seen.swap_remove(i);
                self.gone.push(Gone { after: above, since: now, at, look });
            }
        }
        self.keys = keys;
    }

    /// Draws what was below `after` while it closes. Returns the height that it still has.
    fn closing(&self, ui: &Ui, after: Option<RowKey>, top: Pos2) -> f32 {
        let mut used = 0.0;
        for g in self.gone.iter().filter(|g| g.after == after) {
            let left = 1.0 - kit::progress(ui.ctx(), g.since, motion::SLIDE);
            let at = Rect::from_min_size(top + vec2(0.0, used), vec2(g.at.width(), g.at.height() * left));
            kit::paint_again(ui.painter(), &g.look, at.min - g.at.min, at.intersect(ui.clip_rect()), left);
            used += (g.at.height() + GAP) * left;
        }
        used
    }
}

impl MainWindow {
    pub fn show(&mut self, ui: &mut Ui, s: &mut Shared) {
        let c = kit::colors(ui.ctx());
        let all = ui.max_rect();
        let big = ui.input(|i| i.viewport().maximized.unwrap_or(false));
        ui.spacing_mut().item_spacing = Vec2::ZERO;
        ui.painter().rect_filled(all, 0.0, c.shell);
        if all.width() < 400.0 || all.height() < 260.0 {
            // Windows reports such sizes while it minimises; egui panics on negative ones.
            return;
        }
        if !big && !kit::is_mac() {
            resize_edges(ui, all);
        }
        if kit::drag_area(ui, all.shrink(6.0), "window").double_clicked() {
            // egui does not hear of it when a Mac's window has changed its size by itself.
            #[cfg(target_os = "macos")]
            win::window("Swath").inspect(|w| win::zoom(*w));
            #[cfg(not(target_os = "macos"))]
            ui.ctx().send_viewport_cmd(ViewportCommand::Maximized(!big));
        }
        let bar = Rect::from_min_size(all.min + vec2(9.0, 9.0), vec2(208.0, all.height() - 18.0));
        let canvas = Rect::from_min_max(pos2(bar.right() + 8.0, bar.top()), all.max - vec2(9.0, 9.0));
        let body = canvas.with_min_y(canvas.top() + 56.0);

        kit::no_repeats(ui.ctx());
        if let Filter::Folder(name) = &self.view.filter
            && s.settings.folders.iter().all(|f| f.name != *name)
        {
            self.view.filter = Filter::All;
        }
        self.keys_anywhere(ui, s);
        self.browsers.look(ui.ctx(), self.settings == Some(Page::Browsers));
        if s.settings.browsers_hidden.iter().any(|b| self.browsers.catches(b)) {
            s.change(|set| set.browsers_hidden.retain(|b| !self.browsers.catches(b)));
        }
        ui.scope_builder(UiBuilder::new().id_salt("bar").max_rect(bar), |ui| {
            kit::surface(ui, c.shell);
            self.left_bar(ui, s, bar);
        });
        // After the left bar, where a click may just have changed the page.
        let (settings_before, side) = self.side(ui.ctx());
        let page = (self.settings, self.settings.is_none().then(|| self.view.filter.clone()));
        let page = kit::change(ui.ctx(), egui::Id::unique("page"), page, motion::PAGE).1;
        let (t, from) = match settings_before {
            _ if side >= 1.0 => (page, vec2(0.0, 6.0)),
            true => (side, vec2(-12.0, 0.0)),
            false => (side, vec2(12.0, 0.0)),
        };
        ui.painter().rect_filled(canvas, 10.0, c.canvas);
        // Without this, dragging in the list would move the window.
        ui.interact(body, ui.scope_id().with("body"), Sense::CLICK | Sense::DRAG);
        ui.scope_builder(UiBuilder::new().id_salt("canvas").max_rect(canvas), |ui| {
            kit::surface(ui, c.canvas);
            ui.set_clip_rect(canvas);
            self.header(ui, canvas, big, t, from);
            let first = self.is_first(s);
            let (t, from) = match kit::change(ui.ctx(), egui::Id::unique("first"), first, motion::PAGE).1 {
                f if f < t => (f, vec2(0.0, 6.0)),
                _ => (t, from),
            };
            // Links that are left in the box when the list takes its place go on in the window.
            s.adding |= !first && !s.add.links.is_empty() && has_any(s);
            // Below the list, which makes room for it. The first screen has a larger way to connect.
            let large = first && !self.browsers.to_connect().is_empty();
            let lost = self.browsers.lost(&s.settings).filter(|_| self.settings.is_none() && !large);
            let room = if lost.is_some() { 54.0 } else { 0.0 };
            let room = if self.settings.is_none() { kit::glide(ui.ctx(), egui::Id::unique("lost room"), room, motion::SLIDE) } else { 0.0 };
            let body = body.with_max_y(body.bottom() - room);
            ui.scope_builder(UiBuilder::new().id_salt("body").max_rect(body), |ui| {
                kit::come_in(ui, t, from, |ui| match self.settings {
                    Some(page) => {
                        // Its own scroll position for every page.
                        ScrollArea::vertical().id_salt(page as u8).auto_shrink(false).show(ui, |ui| {
                            Frame::NONE.inner_margin(egui::Margin { left: 24, right: 24, top: 12, bottom: 16 }).show(ui, |ui| {
                                ui.spacing_mut().item_spacing = vec2(8.0, 12.0);
                                settings_pages::show(ui, page, &mut self.view.pages, s, &self.browsers);
                                if let Some((old, new)) = self.view.pages.renamed.take()
                                    && self.view.filter == Filter::Folder(old)
                                {
                                    self.view.filter = Filter::Folder(new);
                                }
                            });
                        });
                    }
                    None if first => self.first(ui, s),
                    None => self.view.list(ui, s),
                });
            });
            if let Some(browser) = lost {
                let line = Rect::from_min_size(body.left_bottom() + vec2(12.0, 6.0), vec2(body.width() - 24.0, 36.0));
                kit::come_in(ui, t.min(room / 54.0), from, |ui| self.lost_line(ui, s, line, browser));
            }
        });
        self.view.row_menu(ui, s);
        kit::catch_clicks(ui);
    }

    /// Nothing has been downloaded yet, and nothing else is asked for.
    fn is_first(&self, s: &Shared) -> bool {
        self.settings.is_none() && self.view.search.trim().is_empty() && !has_any(s)
    }

    /// Does the work of the window "Add a link", with the same state, and has a way to connect a browser.
    fn first(&mut self, ui: &mut Ui, s: &mut Shared) {
        const APART: f32 = 14.0;
        let c = kit::colors(ui.ctx());
        let area = ui.max_rect();
        let now = ui.input(|i| i.time);
        // A page that a browser has handed over has a window of its own, and the box stays as it is.
        let elsewhere = s.add.alone.then(|| std::mem::take(&mut s.add));
        let mut a = std::mem::take(&mut s.add);
        // Links that Swath asks about need no typing, so Download gets the keyboard then.
        let mut write = s.adding && !a.focus && elsewhere.is_none();
        if elsewhere.is_none() && std::mem::take(&mut s.adding) {
            let pasted = |i: &mut egui::InputState| {
                let at = i.events.iter().position(|e| matches!(e, Event::Paste(t) if is_link(t)))?;
                if let Event::Paste(t) = i.events.remove(at) { Some(t) } else { None }
            };
            match ui.input_mut(pasted) {
                Some(links) => a.paste(&links),
                None if a.links.is_empty() => a.fill(s),
                None => {}
            }
            a.is_deaf(now, true);
        }
        a.follow(s, ui.ctx());
        let had = !a.links.is_empty();
        // Links that came by themselves must not be answered by a key meant for something else.
        let deaf = a.is_deaf(now, false);
        if deaf {
            ui.ctx().request_repaint_after(Duration::from_millis(500));
        }
        let (enter, esc) = small::keys(ui);
        let has = !a.links.trim().is_empty();
        let to_connect = self.browsers.to_connect();

        // In the middle, higher when the window is low. The height is the one of the last frame.
        let id = egui::Id::unique("first height");
        let height = ui.data(|d| d.get_temp(id)).unwrap_or(128.0);
        let middle = area.center().y - if has { 28.0 } else { 38.0 };
        let floor = area.bottom() - 28.0;
        // What is below gives way: the words first, then the space, then the button.
        let words = floor - 62.0 - (middle + height / 2.0) >= 40.0;
        let button = floor - if words { 62.0 } else { 36.0 };
        let connects = !to_connect.is_empty() && button - 16.0 - (area.top() + 8.0) >= height;
        let end = if connects { button - 16.0 } else { area.bottom() - 16.0 };
        let top = (middle - height / 2.0).min(end - height).max(area.top() + 8.0);
        let top = kit::glide(ui.ctx(), id.with("top"), top - area.top(), motion::SLIDE);

        let room = area.with_max_y(end);
        let width = (area.width() - 48.0).min(460.0);
        let mut go = false;
        ui.scope_builder(UiBuilder::new().id_salt("links").max_rect(room), |ui| {
            ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                let column = Rect::from_min_size(pos2(area.center().x - width / 2.0, ui.cursor().top() + top), vec2(width, height));
                let r = ui.scope_builder(UiBuilder::new().id_salt("column").max_rect(column).layout(Layout::top_down(Align::Center)), |ui| {
                    ui.spacing_mut().item_spacing = vec2(8.0, APART);
                    let t = kit::change(ui.ctx(), id.with("title"), has, motion::PAGE).1;
                    let title = if has { "Add a link" } else { "No downloads yet" };
                    kit::come_in(ui, t, Vec2::ZERO, |ui| kit::text(ui, title, Font::Title, c.text));
                    let field = small::links_field(ui, &mut a, "Paste a link to download", 16.0, 113.0, 10.0);
                    let line = if has { Stroke::new(2.0, c.text) } else { Stroke::new(1.0, c.outline) };
                    ui.painter().rect_stroke(field, 10.0, line, StrokeKind::Inside);
                    let next = kit::come_in(ui, t, vec2(0.0, 6.0), |ui| {
                        if has {
                            return ui.with_layout(Layout::top_down(Align::Min), |ui| small::links_below(ui, &mut a, "", s)).inner;
                        }
                        kit::text(ui, "Paste several links to add them all at once.", Font::Caption, c.text_2);
                        small::Next::Files(false)
                    });
                    let ready = matches!(next, small::Next::Files(true) | small::Next::GetHelper);
                    // Lies in the field, but the files below say whether it can be pressed.
                    let place = Rect::from_min_size(field.right_bottom() - vec2(106.0, 44.0), vec2(97.0, 36.0));
                    let mut inside = ui.new_child(UiBuilder::new().id_salt("go").max_rect(place));
                    kit::surface(&mut inside, c.canvas_tone);
                    let kind = if has { Kind::Main } else { Kind::Tone };
                    let label = small::main_button(next);
                    let button = |ui: &mut Ui| kit::button_sized(ui, label, kind, Font::BodyStrong, place.size());
                    let yes = inside.add_enabled_ui(ready || !has, button).inner;
                    if std::mem::take(&mut a.focus) {
                        yes.request_focus();
                    }
                    // Without a link the button leads to the place for it.
                    write |= yes.clicked() && !has;
                    go = a.is_ready(next, now) && !deaf && (yes.clicked() || enter) && a.main(next, s).is_some();
                });
                ui.data_mut(|d| d.insert_temp(id, r.response.rect.height()));
            });
        });
        if write {
            // Not before the field is drawn: it gives the keyboard away when the click was not in it.
            let field = small::links_id(ui.ctx());
            ui.memory_mut(|m| m.request_focus(field));
        }
        if go {
            a.press(small::Go::Download, s, ui.ctx());
        }
        a.finish(s, ui.ctx());
        if had && (esc || a.links.is_empty()) {
            std::mem::take(&mut a).close(s);
        }
        s.add = match elsewhere {
            Some(mut page) if has => {
                page.paste(&a.links);
                page.alone = false;
                page
            }
            page => page.unwrap_or(a),
        };

        let t = kit::blend(ui.ctx(), id.with("connect"), connects, motion::PAGE);
        if t > 0.0 {
            let block = Rect::from_min_max(pos2(area.left(), button), pos2(area.right(), floor));
            let layout = Layout::top_down(Align::Center);
            ui.scope_builder(UiBuilder::new().id_salt("connect").max_rect(block).layout(layout), |ui| {
                ui.spacing_mut().item_spacing.y = 10.0;
                kit::come_in(ui, t, vec2(0.0, 6.0), |ui| {
                    let kind = if has { Kind::Tone } else { Kind::Main };
                    if kit::button(ui, "Connect your browser", kind, false).clicked() && connects {
                        let done = match to_connect[..] {
                            [one] => settings_pages::connect(ui.ctx(), one, &mut self.view.pages, &mut s.setup),
                            _ => false,
                        };
                        if !done {
                            self.settings = Some(Page::Browsers);
                        }
                    }
                    if words {
                        let asked = to_connect.iter().any(|b| settings_pages::is_asked(ui.ctx(), b));
                        let text = if asked { "Choose Add in the browser." } else { "Catches the downloads you click there." };
                        kit::text(ui, text, Font::Caption, c.text_2);
                    }
                });
            });
        }
    }

    /// A browser that was connected keeps its downloads to itself. One quiet line says so.
    fn lost_line(&mut self, ui: &mut Ui, s: &mut Shared, rect: Rect, (id, name): (&'static str, &'static str)) {
        let c = kit::colors(ui.ctx());
        ui.painter().rect_filled(rect, 10.0, c.canvas_tone);
        let inside = Rect::from_min_max(rect.min + vec2(12.0, 0.0), rect.max - vec2(4.0, 0.0));
        let row = UiBuilder::new().id_salt("lost").max_rect(inside).layout(Layout::left_to_right(Align::Center));
        ui.scope_builder(row, |ui| {
            kit::surface(ui, c.canvas_tone);
            ui.spacing_mut().item_spacing.x = 4.0;
            kit::text(ui, &words::lost(name, self.browsers.forgets(id)), Font::Caption, c.text_2);
            if kit::button(ui, "Connect", Kind::Quiet, true).accessible_name(format!("Connect {name}")).clicked() {
                self.settings = Some(Page::Browsers);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if kit::icon_button(ui, icon::CLOSE, "Hide").clicked() {
                    s.change(|set| set.browsers_hidden.push(id.into()));
                }
            });
        });
    }

    /// Whether Settings was open before the last change, and how far that change has come.
    fn side(&self, ctx: &Context) -> (bool, f32) {
        kit::change(ctx, egui::Id::unique("side"), self.settings.is_some(), motion::TURN)
    }

    /// Shows a download with the field for its new link.
    pub fn ask_link(&mut self, id: Id) {
        self.settings = None;
        self.view.show_only(Filter::All);
        self.view.search.clear();
        self.view.link = Some((id, String::new()));
    }

    /// Puts the keyboard into the search field.
    pub fn find(&mut self) {
        self.settings = None;
        self.view.find = true;
    }

    /// The download whose row has the keyboard or whose menu is open, for the menu at the top of the screen.
    #[cfg(any(target_os = "macos", test))]
    pub fn selected<'a>(&self, ctx: &Context, s: &'a Snapshot) -> Option<&'a Download> {
        if let Some(m) = self.view.menu.filter(|_| self.settings.is_none()) {
            return s.downloads.iter().find(|d| d.id == m.id);
        }
        let id = self.view.selected.filter(|_| self.settings.is_none() && !self.is_busy(ctx))?;
        let has = self.view.inside == Some(id) || ctx.memory(|m| m.focused()) == Some(row_id(id));
        s.downloads.iter().find(|d| has && d.id == id)
    }

    #[cfg(any(target_os = "macos", test))]
    pub fn act(&mut self, ctx: &Context, s: &Shared, act: Act) {
        if let Some(d) = self.selected(ctx, &s.snapshot) {
            self.view.act(ctx, s, d, act);
            if self.view.menu.take().is_some() {
                (self.view.selected, self.view.grab) = (Some(d.id), self.view.ask.is_none());
            }
        }
    }

    /// The person is typing, or a menu or a question is open.
    pub fn is_busy(&self, ctx: &Context) -> bool {
        busy_with_keys(ctx) || self.limit_open || self.view.menu.is_some() || self.view.ask.is_some()
    }

    fn keys_anywhere(&mut self, ui: &Ui, s: &mut Shared) {
        if ui.input_mut(|i| i.consume_key(kit::command(), Key::F)) {
            self.find();
        }
        if busy_with_keys(ui.ctx()) || self.limit_open || self.view.menu.is_some() {
            return;
        }
        let pasted = ui.input(|i| i.events.iter().any(|e| matches!(e, Event::Paste(t) if is_link(t))));
        if pasted {
            s.adding = true;
        }
        if self.settings.is_some() && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
            self.settings = None;
        }
    }

    fn left_bar(&mut self, ui: &mut Ui, s: &mut Shared, bar: Rect) {
        let c = kit::colors(ui.ctx());
        let snap = s.snapshot.clone();
        let line = |top: f32| Rect::from_min_size(pos2(bar.left(), top), vec2(bar.width(), 36.0));
        let left = kit::either(8.0, 79.0);
        if kit::is_mac() {
            kit::lights(ui, kit::Lights { left: bar.left() + 10.0, middle: bar.top() + 16.0, minimise: true, zoom: true });
        }
        kit::mark(ui, bar.min + vec2(left, 9.0), 14.0);
        kit::put(ui, bar.min + vec2(left + 22.0, 6.0), Align2::LEFT_TOP, "Swath", Font::BodyStrong, c.text);

        // At the same place in both views.
        let card = Rect::from_min_size(pos2(bar.left(), bar.bottom() - 96.0), vec2(bar.width(), 52.0));
        let last = line(bar.bottom() - 36.0);
        let (settings, solid) = (self.settings, ui.opacity());
        ui.multiply_opacity(self.side(ui.ctx()).1);
        if let Some(page) = settings {
            let back = nav(ui, None, line(bar.top() + 40.0), icon::BACK, "Back to downloads", 0, false, true);
            if back.clicked() {
                kit::makes_way(&back);
                self.settings = None;
            }
            let entry = |i: usize| line(bar.top() + 92.0 + 38.0 * i as f32);
            let fills = fills(ui, Page::ALL.len());
            let chosen = Page::ALL.iter().position(|p| p.0 == page);
            kit::slide(ui, egui::Id::unique("settings page"), chosen, bar.min, entry, 8.0, c.raised);
            for (i, (p, name, glyph)) in Page::ALL.into_iter().enumerate() {
                if nav(ui, Some(fills[i]), entry(i), glyph, name, 0, p == page, false).clicked() {
                    self.settings = Some(p);
                }
            }
        } else {
            if nav(ui, None, line(bar.top() + 40.0), icon::ADD, "Add a link", 0, false, true).clicked() {
                s.adding = true;
            }
            let wide = (bar.width() - 12.0) / 3.0;
            let tile = |i: usize| Rect::from_min_size(bar.min + vec2((wide + 6.0) * i as f32, 84.0), vec2(wide, 56.0));
            let tiles = [(Filter::All, "All", icon::ALL), (Filter::Active, "Active", icon::ACTIVE), (Filter::Done, "Done", icon::DONE)];
            let places = fills(ui, tiles.len());
            let chosen = tiles.iter().position(|t| t.0 == self.view.filter);
            kit::slide(ui, egui::Id::unique("tile"), chosen, bar.min, tile, 10.0, c.raised);
            for (i, (filter, name, glyph)) in tiles.into_iter().enumerate() {
                let n = snap.downloads.iter().filter(|d| filter.holds(d, &s.settings)).count();
                if quick(ui, places[i], tile(i), glyph, name, n, chosen == Some(i)).clicked() {
                    self.view.show_only(filter);
                }
            }
            let open = nav(ui, None, last, icon::SETTINGS, "Settings", 0, false, false);
            if open.clicked() {
                // The themes come to its place.
                kit::makes_way(&open);
                self.settings = Some(Page::General);
            }
            let word = match (&s.updates.step, s.updates.available()) {
                (Step::Getting, _) => {
                    let (done, all) = s.updates.progress();
                    Some(format!("Updating, {}%", done * 100 / all.max(1)))
                }
                (_, Some(_)) => Some("Update available".into()),
                _ => None,
            };
            let mut floor = card.top() - 8.0;
            if let Some(word) = word {
                let rect = line(floor - 36.0);
                floor = rect.top() - 8.0;
                let r = nav(ui, None, rect, icon::ROUND, &word, 0, false, true);
                ui.painter().circle_filled(rect.right_center() - vec2(14.0, 0.0), 4.0, c.moss);
                if r.clicked() && s.updates.step == Step::Getting {
                    self.settings = Some(Page::About);
                } else if r.clicked() {
                    s.updates.open = true;
                }
            }
            let folders = Rect::from_min_max(pos2(bar.left(), bar.top() + 152.0), pos2(bar.right(), floor));
            ui.scope_builder(UiBuilder::new().max_rect(folders), |ui| {
                ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                    let mut counts = HashMap::<&str, usize>::new();
                    for d in snap.downloads.iter().filter(|d| d.saved) {
                        *counts.entry(&s.settings.folder_for(&d.name).name).or_default() += 1;
                    }
                    let top = ui.cursor().min;
                    let entry = |i: usize| Rect::from_min_size(top + vec2(0.0, 36.0 * i as f32), vec2(bar.width(), 36.0));
                    let places = fills(ui, s.settings.folders.len());
                    let chosen = s.settings.folders.iter().position(|f| self.view.filter == Filter::Folder(f.name.clone()));
                    kit::slide(ui, egui::Id::unique("folder"), chosen, top, entry, 8.0, c.raised);
                    for (i, f) in s.settings.folders.iter().enumerate() {
                        let n = counts.get(f.name.as_str()).copied().unwrap_or(0);
                        let (rect, _) = ui.allocate_exact_size(vec2(bar.width(), 36.0), Sense::hover());
                        if nav(ui, Some(places[i]), rect, words::symbol(f), &f.name, n, chosen == Some(i), false).clicked() {
                            self.view.show_only(Filter::Folder(f.name.clone()));
                        }
                    }
                });
            });
        }
        let lists = ui.opacity();
        ui.set_opacity(solid);
        self.speed_card(ui, s, card);
        if settings.is_some() {
            ui.set_opacity(lists);
            theme_row(ui, s, last);
        }
    }

    fn speed_card(&mut self, ui: &mut Ui, s: &mut Shared, rect: Rect) {
        let c = kit::colors(ui.ctx());
        let sum = speed(&s.snapshot);
        let speed = words::speed(sum, s.settings.speed_unit);
        let limit = s.snapshot.limit.map_or("No limit".into(), |l| format!("Limit {} Mbps", l / 125_000));
        let r = ui.interact(rect, egui::Id::unique("speed card"), Sense::click());
        r.widget_info(|| WidgetInfo::labeled(Role::Button, true, format!("{speed}. {limit}. Set a limit")));
        kit::pressed(ui, &r, |ui| {
            ui.painter().rect_filled(rect, 10.0, kit::hover(ui, &r, c.shell_tone));
            kit::put(ui, rect.min + vec2(10.0, 10.0), Align2::LEFT_TOP, &speed, Font::BodyStrong, c.text);
            kit::put(ui, pos2(rect.right() - 15.0, rect.top() + 20.0), Align2::CENTER_CENTER, icon::DOWN, Font::IconSmall, kit::ink_2(ui, &r));
            kit::put(ui, pos2(rect.right() - 28.0, rect.top() + 12.0), Align2::RIGHT_TOP, &limit, Font::Caption, kit::ink_2(ui, &r));
            let track = Rect::from_min_size(rect.min + vec2(10.0, 36.0), vec2(rect.width() - 20.0, 4.0));
            ui.painter().rect_filled(track, 2.0, c.raised);
            let share = (sum as f32 / (s.settings.line_mbps.max(1) as f32 * 125_000.0)).min(1.0);
            // The speed is never quite the same; it takes 3 px to set the bar in motion.
            let share = kit::run(ui.ctx(), r.id.with("run"), &[(1.0, share)], 3.0 / track.width())[0].1;
            if share > 0.0 {
                let end = track.left() + (track.width() * share).max(4.0);
                ui.painter().rect_filled(track.with_max_x(end), 2.0, c.moss);
            }
            kit::focus_ring(ui, &r, rect, 10.0);
        });
        if r.clicked() {
            self.limit_open = !self.limit_open;
        }

        // A drop-down inside opens as a second popup; a click in that one must not close this one.
        let nested = Popup::is_any_open(ui.ctx());
        let anchor = PopupAnchor::ParentRect(rect.translate(vec2(-1.0, 0.0)));
        let popup = Popup::new(egui::Id::unique("speed limit"), ui.ctx().clone(), anchor, ui.layer_id())
            .align(RectAlign::TOP_START)
            .gap(15.0)
            .frame(Frame::popup(ui.style()).inner_margin(16.0))
            .accessible_name("Speed limit")
            .close_behavior(PopupCloseBehavior::IgnoreClicks)
            .open_bool(&mut self.limit_open)
            .show(|ui| {
                kit::menu_body(ui, 266.0, |ui| settings_pages::speed_limit(ui, s));
            });
        let elsewhere = popup.as_ref().is_some_and(|p| p.response.clicked_elsewhere());
        kit::unfold(ui.ctx(), r.id.with("menu"), rect, popup);
        if elsewhere && !nested && !r.clicked() {
            self.limit_open = false;
        }
    }

    /// `t` and `from`: how the page comes in.
    fn header(&mut self, ui: &mut Ui, canvas: Rect, big: bool, t: f32, from: Vec2) {
        let c = kit::colors(ui.ctx());
        for (i, (glyph, name, command)) in [
            (icon::CLOSE, "Close", ViewportCommand::Close),
            (if big { icon::RESTORE } else { icon::MAXIMISE }, if big { "Restore" } else { "Maximise" }, ViewportCommand::Maximized(!big)),
            (icon::MINIMISE, "Minimise", ViewportCommand::Minimized(true)),
        ]
        .into_iter()
        .enumerate()
        .filter(|_| !kit::is_mac())
        {
            let rect = Rect::from_min_size(canvas.right_top() - vec2(46.0 * (i + 1) as f32, 0.0), vec2(46.0, 36.0));
            let r = ui.interact(rect, egui::Id::unique(("caption", i)), Sense::click());
            r.widget_info(|| WidgetInfo::labeled(Role::Button, true, name));
            let near = kit::hovered(ui, &r);
            let corner = CornerRadius { ne: if i == 0 { 10 } else { 0 }, ..CornerRadius::ZERO };
            let fill = if i == 0 { c.failed } else { kit::hover(ui, &r, c.canvas_tone) };
            ui.painter().rect_filled(rect, corner, fill.gamma_multiply(near));
            let ink = if i == 0 { c.text.lerp_to_gamma(c.canvas, near) } else { c.text };
            kit::put(ui, rect.center(), Align2::CENTER_CENTER, glyph, Font::IconSmall, ink);
            kit::focus_ring(ui, &r, rect.shrink(5.0), 5.0);
            if r.clicked() {
                ui.ctx().send_viewport_cmd(command);
            }
        }

        let title = match (&self.settings, &self.view.filter) {
            (Some(p), _) => Page::ALL.iter().find(|x| x.0 == *p).map_or("", |x| x.1),
            (None, Filter::All) => "All downloads",
            (None, Filter::Active) => "Active",
            (None, Filter::Done) => "Done",
            (None, Filter::Folder(name)) => name,
        };
        let end = canvas.right() - kit::either(154.0, 24.0);
        let room = end - canvas.left() - 24.0;
        let g = kit::galley(ui, title, Font::Title, c.text, if self.settings.is_some() { room } else { room - 136.0 }, true);
        let used = Rect::from_min_size(canvas.min + vec2(24.0, 21.0), g.size());
        kit::come_in(ui, t, from, |ui| ui.painter().galley(used.min, g, c.text));
        ui.interact(used, egui::Id::unique("title"), Sense::hover())
            .widget_info(|| WidgetInfo::labeled(Role::Heading, true, title));
        if self.settings.is_none() {
            let wide = (end - used.right() - 16.0).min(200.0);
            let field = Rect::from_min_size(pos2(end - wide, canvas.top() + 14.0), vec2(wide, 32.0));
            // It stays when only the list changes.
            let side = self.side(ui.ctx()).1;
            kit::come_in(ui, side, from, |ui| {
                ui.scope_builder(UiBuilder::new().max_rect(field), |ui| {
                    let r = kit::field(ui, "Find a download", &mut self.view.search, "Find a download", icon::SEARCH, field.size());
                    if std::mem::take(&mut self.view.find) {
                        r.request_focus();
                    }
                });
            });
        }
    }
}

impl Filter {
    fn holds(&self, d: &Download, s: &Settings) -> bool {
        d.saved
            && match self {
                Filter::All => true,
                Filter::Active => {
                    matches!(d.state, State::Connecting | State::Downloading | State::Retrying { .. } | State::Checking)
                }
                Filter::Done => d.state == State::Finished,
                Filter::Folder(name) => s.folder_for(&d.name).name == *name,
            }
    }
}

/// The rows below the title: what is not finished, then finished files by day, newest first.
/// `local` turns unix seconds into (day, minute).
fn items<'a>(
    all: &'a [Download],
    filter: &Filter,
    search: &str,
    s: &Settings,
    today: i64,
    local: impl Fn(u64) -> (i64, u16),
) -> Vec<Item<'a>> {
    let find = search.trim().to_lowercase();
    let hit = |d: &&Download| {
        filter.holds(d, s) && (find.is_empty() || d.name.to_lowercase().contains(&find) || d.host.to_lowercase().contains(&find))
    };
    let (mut done, now): (Vec<_>, Vec<_>) = all.iter().filter(hit).partition(|d| d.state == State::Finished);
    done.sort_by_key(|d| std::cmp::Reverse(d.finished));
    let mut out = Vec::with_capacity(now.len() + done.len() + 8);
    if !now.is_empty() {
        out.push(Item::Head { title: "Now".into(), now: true, clear: false });
        out.extend(now.into_iter().map(Item::Row));
    }
    let (mut last, mut day, mut since) = (None, today, u64::MAX);
    for d in done {
        let at = d.finished.unwrap_or(d.added);
        if at < since {
            let (local_day, minute) = local(at);
            day = local_day.min(today);
            // Later files of the same day need no question to Windows. The first hour does:
            // midnight is an hour off on the day the clocks go forward.
            since = at.saturating_sub(minute as u64 * 60) + 3600;
        }
        if last != Some(day) {
            let title = if day == today { "Finished today".into() } else { words::day(day, today) };
            out.push(Item::Head { title, now: false, clear: last.is_none() });
            last = Some(day);
        }
        out.push(Item::Row(d));
    }
    out
}

fn has_bar(d: &Download) -> bool {
    matches!(d.state, State::Downloading | State::Connecting | State::Checking)
}

fn height(d: &Download, open: bool) -> f32 {
    match (has_bar(d), open) {
        (true, true) => 186.0,
        (true, false) => 80.0,
        (false, true) => 116.0,
        (false, false) => 58.0,
    }
}

/// There is a link in this text.
fn is_link(t: &str) -> bool {
    !small::links(t).0.is_empty()
}

/// The button that brings a download back to work. True: it needs a new link for that.
pub fn way_on(d: &Download) -> (&'static str, bool) {
    match &d.state {
        State::Paused => ("Resume", false),
        State::Waiting => ("Start now", false),
        State::Retrying { .. } => ("Try now", false),
        State::Failed(Why::LinkExpired | Why::NotFound | Why::BadLink) => ("Paste new link", true),
        State::Failed(Why::FileChanged) => ("Start again", false),
        _ => ("Try again", false),
    }
}

/// Of everything the person has said yes to. The rest is not shown before.
fn speed(s: &Snapshot) -> u64 {
    s.downloads.iter().filter(|d| d.saved).map(|d| d.speed).sum()
}

/// The person is typing, or has a menu open.
/// Something is in the list. A file that is only asked about is not.
fn has_any(s: &Shared) -> bool {
    s.snapshot.downloads.iter().any(|d| d.saved)
}

fn busy_with_keys(ctx: &Context) -> bool {
    ctx.text_edit_focused() || Popup::is_any_open(ctx)
}

/// What the keys just pressed ask for, of a row or of its open menu.
fn wish(ui: &Ui) -> Option<Act> {
    let key = |m: Modifiers, k: Key| ui.input_mut(|i| i.consume_key(m, k));
    let (delete, with) = kit::either((Key::Delete, Modifiers::SHIFT), (Key::Backspace, Modifiers::ALT | Modifiers::COMMAND));
    if key(kit::command(), Key::Enter) {
        Some(Act::Show)
    } else if key(with, delete) {
        Some(Act::Trash)
    } else if key(Modifiers::NONE, delete) {
        Some(Act::Remove)
    } else {
        ui.input(|i| i.events.contains(&Event::Copy)).then_some(Act::Copy)
    }
}

fn row_id(id: Id) -> egui::Id {
    egui::Id::unique(("download", id))
}

impl View {
    fn show_only(&mut self, filter: Filter) {
        *self = View { filter, search: std::mem::take(&mut self.search), pages: std::mem::take(&mut self.pages), ..Default::default() };
    }

    fn list(&mut self, ui: &mut Ui, s: &mut Shared) {
        let snap = s.snapshot.clone();
        let (today, _) = win::local_time(now());
        let items = items(&snap.downloads, &self.filter, &self.search, &s.settings, today, win::local_time);
        let nothing = kit::change(ui.ctx(), egui::Id::unique("no rows"), items.is_empty(), motion::PAGE).1;
        if items.is_empty() {
            self.rows = Rows::default();
            return kit::come_in(ui, nothing, vec2(0.0, 6.0), |ui| self.empty(ui));
        }
        let time = ui.input(|i| i.time);
        self.ask = self.ask.filter(|(id, ask)| snap.downloads.iter().any(|d| d.id == *id && ask.fits(d)));
        let rows: Vec<&Download> = items.iter().filter_map(|i| if let Item::Row(d) = i { Some(*d) } else { None }).collect();
        self.go_on(ui, &rows);
        let moved = self.keys(ui, s, &rows);
        let keys: Vec<RowKey> = items.iter().map(Item::key).collect();
        let slide = kit::seconds(ui.ctx(), motion::SLIDE);
        self.rows.update(ui.ctx().cumulative_frame_nr(), &self.search, keys.clone(), time, slide);
        // The details of one row open while those of another one close.
        let (opened, unfolded) = kit::change(ui.ctx(), egui::Id::unique("details"), self.open, motion::SLIDE);

        ScrollArea::vertical().id_salt("list").auto_shrink(false).show_viewport(ui, |ui, view| {
            let left = ui.max_rect().min + vec2(12.0, 0.0);
            let width = ui.max_rect().width() - 24.0;
            let mut shown = false;
            let mut y = self.rows.closing(ui, None, left);
            for (item, key) in items.iter().zip(keys) {
                let full = match item {
                    Item::Head { .. } => 36.0,
                    Item::Row(d) => height(d, self.open == Some(d.id)),
                };
                let visible = y + full >= view.min.y && y <= view.max.y;
                let new = self.rows.new.iter().find(|n| n.0 == key).map(|n| n.1);
                let t = new.map_or(1.0, |at| kit::progress(ui.ctx(), at, motion::SLIDE));
                let h = if visible { kit::glide(ui.ctx(), egui::Id::unique(("height", key)), full, motion::SLIDE) } else { full };
                let rect = Rect::from_min_size(left + vec2(0.0, y), vec2(width, h));
                if let Item::Row(d) = item
                    && moved
                    && self.selected == Some(d.id)
                {
                    ui.scroll_to_rect(rect.expand2(vec2(0.0, 40.0)), None);
                }
                if visible {
                    // Set on this `Ui`, not on a new one, so that every control keeps its id and a click its target.
                    let (clip, solid) = (ui.clip_rect(), ui.opacity());
                    if t < 1.0 || h != full {
                        ui.set_clip_rect(clip.intersect(rect.with_max_y(rect.top() + h * t)));
                        ui.multiply_opacity(t);
                    }
                    let look = kit::picture(ui, |ui| match item {
                        Item::Head { title, now, clear } => self.head(ui, s, &rows, rect, title, *now, *clear),
                        Item::Row(d) => {
                            shown |= matches!(&d.state, State::Retrying { at, .. } if *at > now());
                            let details = match self.open == Some(d.id) {
                                true => unfolded,
                                false if opened == Some(d.id) => 1.0 - unfolded,
                                false => 0.0,
                            };
                            let tick = new.map_or(1.0, |at| kit::progress(ui.ctx(), at, 2.0 * motion::SLIDE));
                            self.row(ui, s, d, rect, today, details, tick);
                        }
                    });
                    ui.set_clip_rect(clip);
                    ui.set_opacity(solid);
                    self.rows.seen.push((key, rect, look));
                }
                y += (h + GAP) * t;
                y += self.rows.closing(ui, Some(key), left + vec2(0.0, y));
            }
            ui.expand_to_include_rect(Rect::from_min_size(ui.max_rect().min, vec2(width, y + 12.0 - GAP)));
            if shown {
                // "Trying again in 0:41" counts down.
                ui.ctx().request_repaint_after(Duration::from_secs(1));
            }
        });
    }

    /// Nothing fits the search or the filter.
    fn empty(&mut self, ui: &mut Ui) {
        let c = kit::colors(ui.ctx());
        let area = ui.max_rect();
        let (title, button) = if !self.search.trim().is_empty() {
            (format!("Nothing here matches \u{201C}{}\u{201D}", self.search.trim()), "Clear search")
        } else {
            let text = match &self.filter {
                Filter::Active => "Nothing is downloading right now".into(),
                Filter::Done => "Nothing has finished yet".into(),
                Filter::Folder(name) => format!("No files for {name} yet"),
                Filter::All => String::new(),
            };
            (text, "Show all downloads")
        };
        let middle = Rect::from_center_size(area.center() - vec2(0.0, 28.0), vec2((area.width() - 48.0).min(420.0), 120.0));
        ui.scope_builder(UiBuilder::new().max_rect(middle).layout(Layout::top_down(Align::Center)), |ui| {
            ui.spacing_mut().item_spacing.y = 6.0;
            let width = ui.available_width();
            kit::text_cut(ui, &title, Font::Title, c.text, width);
            ui.add_space(12.0);
            if kit::button(ui, button, Kind::Tone, false).clicked() {
                match button {
                    "Clear search" => self.search.clear(),
                    _ => self.show_only(Filter::All),
                }
            }
        });
    }

    /// When the selected row has gone, the one that takes its place is next, with the keyboard if the old one had it.
    fn go_on(&mut self, ui: &Ui, rows: &[&Download]) {
        let is_there = |id: &Id| rows.iter().any(|d| d.id == *id);
        if let Some(id) = self.selected.filter(|id| !is_there(id)) {
            let at = self.order.iter().position(|o| *o == id).unwrap_or(0);
            let (before, after) = self.order.split_at(at);
            self.selected = after.iter().chain(before.iter().rev()).copied().find(is_there);
            self.grab |= self.inside == Some(id) || ui.memory(|m| m.focused()) == Some(row_id(id));
        }
        self.order.clear();
        self.order.extend(rows.iter().map(|d| d.id));
    }

    /// Keys for the row that has the keyboard. True when the selection moved.
    fn keys(&mut self, ui: &Ui, s: &mut Shared, rows: &[&Download]) -> bool {
        if busy_with_keys(ui.ctx()) || self.menu.is_some() {
            return false;
        }
        let focus = ui.memory(|m| m.focused());
        let at = rows.iter().position(|d| Some(row_id(d.id)) == focus);
        let key = |m: Modifiers, k: Key| ui.input_mut(|i| i.consume_key(m, k));
        const NONE: Modifiers = Modifiers::NONE;

        let mut moved = false;
        if at.is_some() || focus.is_none() {
            let from = at.or_else(|| rows.iter().position(|d| Some(d.id) == self.selected));
            let to = match from {
                _ if rows.is_empty() => None,
                Some(i) if key(NONE, Key::ArrowDown) => Some((i + 1).min(rows.len() - 1)),
                Some(i) if key(NONE, Key::ArrowUp) => Some(i.saturating_sub(1)),
                None if key(NONE, Key::ArrowDown) || key(NONE, Key::ArrowUp) => Some(0),
                _ if key(NONE, Key::Home) => Some(0),
                _ if key(NONE, Key::End) => Some(rows.len() - 1),
                _ => None,
            };
            if let Some(i) = to {
                self.selected = Some(rows[i].id);
                (self.grab, self.by_key, moved) = (true, true, true);
                // egui would go on to the nearest button in that direction.
                ui.memory_mut(|m| m.move_focus(FocusDirection::None));
            }
        }
        if key(NONE, Key::Escape) {
            if self.ask.take().is_none() && self.link.take().is_none() && self.open.take().is_none() {
                self.search.clear();
            }
        }
        let Some(d) = at.map(|i| rows[i]) else { return moved };
        if let Some(act) = wish(ui) {
            self.act(ui.ctx(), s, d, act);
        } else if key(NONE, Key::Enter) {
            if d.state == State::Finished { self.open_file(ui, d) } else { self.toggle_details(d.id) }
        } else if key(NONE, Key::Space) {
            self.act(ui.ctx(), s, d, Act::Pause);
        } else if key(NONE, Key::Menu) || key(Modifiers::SHIFT, Key::F10) {
            let row = ui.ctx().read_response(row_id(d.id)).map_or(Rect::ZERO, |r| r.rect);
            self.open_menu(ui, d, Rect::from_min_size(row.min + vec2(60.0, 52.0), Vec2::ZERO));
        }
        moved
    }

    fn act(&mut self, ctx: &Context, s: &Shared, d: &Download, act: Act) {
        match act {
            Act::Pause => match d.state {
                State::Finished | State::Checking => {}
                State::Connecting | State::Downloading => self.pause(s, d),
                _ => s.send(Command::Resume(d.id)),
            },
            Act::First => s.send(Command::First(d.id)),
            Act::Show => win::show_in_folder(&d.path()),
            Act::Copy => win::copy(ctx, &d.url),
            Act::Remove => self.remove(s, d, false),
            Act::Trash => self.remove(s, d, true),
        }
    }

    /// Opens a finished file, once for a double click on "Open".
    fn open_file(&mut self, ui: &Ui, d: &Download) {
        let now = ui.input(|i| i.time);
        if self.opened.replace((d.id, now)).is_none_or(|(id, at)| id != d.id || now - at > 0.5) {
            win::open(&d.path());
        }
    }

    fn toggle_details(&mut self, id: Id) {
        self.open = if self.open == Some(id) { None } else { Some(id) };
    }

    fn open_menu(&mut self, ui: &Ui, d: &Download, at: Rect) {
        // The arrow keys work in the menu while nothing else has the keyboard.
        ui.memory_mut(|m| if let Some(id) = m.focused() { m.surrender_focus(id) });
        let grab = !ui.input(|i| i.pointer.any_click());
        self.menu = Some(Menu { id: d.id, lines: lines(d), grab, at });
    }

    fn question(&mut self, id: Id, ask: Ask) {
        (self.ask, self.ask_new, self.link) = (Some((id, ask)), true, None);
    }

    /// Asks first when the server can't carry on later.
    fn pause(&mut self, s: &Shared, d: &Download) {
        if Ask::Pause.fits(d) { self.question(d.id, Ask::Pause) } else { s.send(Command::Pause(d.id)) }
    }

    /// Asks first when something on the disk would go. `file`: a finished file goes as well.
    fn remove(&mut self, s: &Shared, d: &Download, file: bool) {
        match d.state == State::Finished {
            true if file => self.question(d.id, Ask::Recycle),
            false if d.done > 0 => self.question(d.id, Ask::Remove),
            _ => s.send(Command::Remove(d.id)),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn head(&self, ui: &mut Ui, s: &Shared, rows: &[&Download], rect: Rect, title: &str, now: bool, clear: bool) {
        let c = kit::colors(ui.ctx());
        let used = kit::put(ui, rect.min + vec2(12.0, 12.0), Align2::LEFT_TOP, title, Font::CaptionStrong, c.text_2);
        ui.interact(used, egui::Id::unique(("group", title)), Sense::hover())
            .widget_info(|| WidgetInfo::labeled(Role::Heading, true, title));
        type Pick = fn(&Download) -> bool;
        let paused: Pick = |d| d.state == State::Paused;
        let any = |f: Pick| rows.iter().any(|d| f(d));
        // What it does to everything, which rows it is for, and what it does to one of them.
        let action: Option<(_, fn(&Shared), Pick, fn(Id) -> Command)> = if clear {
            Some(("Clear list", |s| s.send(Command::ClearFinished), |d| d.state == State::Finished, Command::Remove))
        } else if now && any(words::can_pause) {
            Some(("Pause all", Shared::pause_all, words::can_pause, Command::Pause))
        } else if now && any(paused) {
            Some(("Resume all", |s| s.send(Command::ResumeAll), paused, Command::Resume))
        } else {
            None
        };
        if let Some((label, all, pick, one)) = action {
            let area = Rect::from_min_max(pos2(rect.right() - 120.0, rect.top() + 6.0), pos2(rect.right(), rect.bottom() - 2.0));
            ui.scope_builder(UiBuilder::new().id_salt(title).max_rect(area).layout(Layout::right_to_left(Align::Center)), |ui| {
                if kit::button(ui, label, Kind::Quiet, true).clicked() {
                    // In a folder or a search "all" means what is on the screen.
                    if matches!(self.filter, Filter::Folder(_)) || !self.search.trim().is_empty() {
                        rows.iter().filter(|d| pick(d)).for_each(|d| s.send(one(d.id)));
                    } else {
                        all(s);
                    }
                }
            });
        }
    }

    /// `details` is how far they are open, `tick` how much of the check mark is there.
    #[allow(clippy::too_many_arguments)]
    fn row(&mut self, ui: &mut Ui, s: &mut Shared, d: &Download, rect: Rect, today: i64, details: f32, tick: f32) {
        let c = kit::colors(ui.ctx());
        let id = row_id(d.id);
        let r = ui.interact(rect, id, Sense::click());
        let refused = s.refused.reason(d.id, Instant::now()).map(|(why, left)| {
            ui.ctx().request_repaint_after(left);
            why.to_owned()
        });
        let noted = refused.is_some();
        let state = refused.unwrap_or_else(|| words::state(d, &s.settings));
        r.widget_info(|| WidgetInfo::labeled(Role::ListItem, true, format!("{}. {state}", d.name)));
        if noted {
            // Read out without the person looking for it.
            ui.ctx().accesskit_node_builder(id, |n| n.set_live(egui::accesskit::Live::Polite));
        }
        let focused = r.has_focus();
        if focused {
            // Arrow keys walk the list, not the buttons.
            ui.memory_mut(|m| m.set_focus_lock_filter(id, EventFilter { vertical_arrows: true, ..Default::default() }));
            // Unless the arrow keys have just chosen another one, which comes later.
            if !self.grab {
                self.selected = Some(d.id);
            }
            self.by_key |= matches!(r.focused_via(), Some(FocusDirection::Next | FocusDirection::Previous));
        }
        if self.grab && self.selected == Some(d.id) {
            self.grab = false;
            r.request_focus();
        }
        let time = ui.input(|i| i.time);
        // The other click may have been on a line of a menu, or only have closed one.
        let twice = r.double_clicked() && self.clicked.is_some_and(|(id, at)| id == d.id && time - at < 1.0);
        if r.clicked() {
            self.clicked = Some((d.id, time));
            s.refused.hide(d.id);
            self.toggle_details(d.id);
            self.by_key = false;
            r.request_focus();
        }
        if twice && d.state == State::Finished {
            self.open_file(ui, d);
        }
        if let (true, Some(at)) = (r.secondary_clicked(), r.interact_pointer_pos()) {
            self.open_menu(ui, d, Rect::from_min_size(at, Vec2::ZERO));
        }

        let open = self.open == Some(d.id);
        // The buttons of a row show while the pointer or the keyboard is in it.
        let lively = r.contains_pointer()
            || focused
            || ui.memory(|m| m.had_focus_last_frame(id))
            || self.inside == Some(d.id)
            || self.menu.is_some_and(|m| m.id == d.id);
        let toned = lively || open || has_bar(d);
        let near = kit::blend(ui.ctx(), id.with("near"), lively, motion::TOUCH);
        let tone = if open || has_bar(d) { 1.0 } else { near };
        ui.painter().rect_filled(rect, 10.0, c.canvas_tone.gamma_multiply(tone));
        let tile = Rect::from_min_size(rect.min + vec2(12.0, 11.0), Vec2::splat(36.0));
        ui.painter().rect_filled(tile, 8.0, c.canvas_tone.lerp_to_gamma(c.canvas, tone));
        let symbol = words::symbol(s.settings.folder_for(&d.name));
        kit::put(ui, tile.center(), Align2::CENTER_CENTER, symbol, Font::Icon, c.text_2);

        let ask = self.ask.filter(|a| a.0 == d.id).map(|a| a.1);
        let linking = self.link.as_ref().is_some_and(|l| l.0 == d.id);
        let line = Rect::from_min_max(rect.min + vec2(60.0, 10.0), pos2(rect.right() - 12.0, rect.top() + 48.0));
        let asks = ask.is_some() || linking;
        // Other buttons get other ids. Else a press on Pause could end as a click on "Show in folder", when the
        // file finishes in between. Pause and Resume are one button, which keeps the keyboard.
        let set = match d.state {
            State::Finished => 0,
            State::Connecting | State::Downloading | State::Checking | State::Paused => 1,
            _ => 2,
        };
        let salt = ("row", d.id, set, asks);
        let mut right = ui.new_child(UiBuilder::new().id_salt(salt).max_rect(line).layout(Layout::right_to_left(Align::Center)));
        right.spacing_mut().item_spacing.x = 12.0;
        kit::surface(&mut right, if toned { c.canvas_tone } else { c.canvas });
        let asked = kit::blend(ui.ctx(), id.with("asks"), asks, motion::TOUCH);
        let solid = if asks { asked } else { 1.0 - asked };
        right.multiply_opacity(solid);
        let inside = match ask {
            Some(ask) => self.answer(&mut right, s, d, ask),
            None if linking => self.new_link(&mut right, s, d),
            None => self.actions(&mut right, s, d, lively, near, tick),
        };
        // Another state or a question brings other buttons to the same place. Pause and Resume are the same one.
        let what = (ask, linking, set, if set == 2 { way_on(d).0 } else { "" });
        let time = if ask.is_some() { kit::QUESTION } else { kit::SETTLE };
        kit::settle(ui, id.with("settle"), what, right.min_rect(), time);
        if inside {
            self.inside = Some(d.id);
        } else if self.inside == Some(d.id) {
            self.inside = None;
        }

        let room = (right.min_rect().left() - 12.0 - line.left()).max(0.0);
        let (small, ink) = match (&d.state, ask) {
            (_, Some(ask)) => (ask.text(d), c.text),
            _ if linking => ("Paste a new link to the same file.".into(), c.text),
            (State::Retrying { .. }, _) => (state, c.waiting),
            (State::Failed(_), _) => (state, c.failed),
            _ if noted => (state, c.failed),
            _ => (state, c.text_2),
        };
        let note = kit::blend(ui.ctx(), id.with("note"), noted, motion::SYMBOL);
        let ink = ink.gamma_multiply(solid * if noted { note } else { 1.0 - note });
        let name = kit::galley(ui, &d.name, Font::BodyStrong, c.text, room, true);
        // A question is never cut. In a small window it takes two lines, and the name moves up.
        let mut small_line = kit::galley(ui, &small, Font::Caption, ink, room, ask.is_none() && !noted);
        if noted && small_line.rows.len() > 2 {
            // The whole reason is in the tooltip then.
            small_line = kit::galley(ui, &small, Font::Caption, ink, room, true);
        }
        let (top, below) = if small_line.rows.len() > 1 { (-7.0, 14.0) } else { (0.0, 22.0) };
        for (n, (y, text, g, ink)) in [(top, &d.name, name, c.text), (below, &small, small_line, ink)].into_iter().enumerate() {
            let (elided, at) = (g.elided, Rect::from_min_size(line.min + vec2(0.0, y), g.size()));
            ui.painter().galley(at.min, g, ink);
            if elided {
                kit::tip(ui.interact(at, id.with(n), Sense::hover()), text);
            }
        }

        let bar = bar(d);
        if has_bar(d) {
            let at = Rect::from_min_size(rect.min + vec2(12.0, 58.0), vec2(rect.width() - 24.0, 8.0));
            let parts: Vec<_> = bar.iter().map(|b| (b.share, b.done)).collect();
            ui.scope_builder(UiBuilder::new().id_salt(("bar", d.id)).max_rect(at), |ui| {
                kit::parts_bar(ui, at.width(), 8.0, &parts, c.moss);
            });
        }
        if details > 0.0 {
            kit::come_in(ui, details, Vec2::ZERO, |ui| self.details(ui, s, d, &bar, rect, today));
        }
        if focused && self.by_key {
            ui.painter().rect_stroke(rect, 10.0, Stroke::new(2.0, c.text), StrokeKind::Inside);
        }
    }

    /// The right end of a row, drawn from the right. True when one of its buttons has the keyboard.
    #[allow(clippy::too_many_arguments)]
    fn actions(&mut self, ui: &mut Ui, s: &mut Shared, d: &Download, lively: bool, near: f32, tick: f32) -> bool {
        let c = kit::colors(ui.ctx());
        let caption = |ui: &mut Ui, t: &str| {
            kit::text(ui, t, Font::Caption, c.text_2);
        };
        let mut focus = false;
        let mut hit = |r: &Response| {
            focus |= r.has_focus() || r.gained_focus();
            r.clicked()
        };
        let mut more = None;
        match &d.state {
            State::Finished if lively => {
                ui.multiply_opacity(near);
                let r = kit::icon_button(ui, icon::MORE, "More");
                more = hit(&r).then_some(r.rect);
                if hit(&kit::icon_button(ui, icon::OPEN_FOLDER, here("Show in folder"))) {
                    win::show_in_folder(&d.path());
                }
                if hit(&kit::button(ui, "Open", Kind::Tone, true)) {
                    self.open_file(ui, d);
                }
                kit::text(ui, icon::DONE, Font::Icon, c.moss);
            }
            State::Finished => {
                ui.multiply_opacity(1.0 - near);
                caption(ui, &words::clock(win::local_time(d.finished.unwrap_or(d.added)).1));
                // Drawn once, from the left, when the file is there.
                let clip = ui.clip_rect();
                let end = ui.cursor().right();
                ui.set_clip_rect(clip.with_max_x(end - 16.0 * (1.0 - tick)));
                kit::text(ui, icon::DONE, Font::Icon, c.moss);
                ui.set_clip_rect(clip);
            }
            State::Downloading | State::Connecting | State::Checking | State::Paused => {
                let r = kit::icon_button(ui, icon::MORE, "More");
                more = hit(&r).then_some(r.rect);
                if d.state == State::Paused {
                    if hit(&kit::icon_button(ui, icon::PLAY, "Resume")) {
                        s.send(Command::Resume(d.id));
                    }
                    if let Some(size) = d.size {
                        caption(ui, &words::size(size));
                    }
                } else if d.state != State::Checking && hit(&kit::icon_button(ui, icon::PAUSE, "Pause")) {
                    self.pause(s, d);
                }
                if d.state == State::Downloading {
                    let speed = kit::galley(ui, &words::speed(d.speed, s.settings.speed_unit), Font::BodyStrong, c.text, 200.0, true);
                    let left = d.eta_secs.map_or(String::new(), words::time_left);
                    let left = kit::galley(ui, &left, Font::Caption, c.text_2, 200.0, true);
                    let (at, _) = ui.allocate_exact_size(vec2(speed.size().x.max(left.size().x), 38.0), Sense::hover());
                    ui.painter().galley(pos2(at.right() - speed.size().x, at.top()), speed, c.text);
                    ui.painter().galley(pos2(at.right() - left.size().x, at.top() + 22.0), left, c.text_2);
                }
            }
            State::Waiting | State::Retrying { .. } | State::Failed(_) => {
                let (label, new) = way_on(d);
                if hit(&kit::button(ui, label, Kind::Tone, true)) {
                    if new {
                        self.link = Some((d.id, String::new()));
                        self.find = false;
                    } else {
                        s.send(Command::Resume(d.id));
                    }
                }
                match &d.state {
                    State::Waiting => caption(ui, &d.size.map_or(String::new(), words::size)),
                    State::Retrying { .. } => caption(ui, &words::percent(d).map_or(String::new(), |p| format!("{p}%"))),
                    _ => {}
                }
                // Left of the number, so nothing moves under the pointer when it appears.
                if lively {
                    ui.multiply_opacity(near);
                    let r = kit::icon_button(ui, icon::MORE, "More");
                    more = hit(&r).then_some(r.rect);
                }
            }
        }
        if let Some(at) = more {
            self.open_menu(ui, d, at);
        }
        focus
    }

    /// "Keep" and the button that says what happens. Drawn from the right.
    fn answer(&mut self, ui: &mut Ui, s: &mut Shared, d: &Download, ask: Ask) -> bool {
        let (no, yes, command) = ask.answers(d.id);
        let yes = kit::button(ui, yes, Kind::Tone, true);
        // The next row may move up to here.
        kit::makes_way(&yes);
        let yes = yes.clicked();
        let no = kit::button(ui, no, Kind::Tone, true);
        if std::mem::take(&mut self.ask_new) {
            // Enter right after Delete keeps the file.
            no.request_focus();
        }
        if yes {
            s.change_file(command);
        }
        if yes || no.clicked() {
            self.ask = None;
            // The row, or the next one when this one goes, has the keyboard again.
            (self.selected, self.grab) = (Some(d.id), true);
        }
        true
    }

    fn new_link(&mut self, ui: &mut Ui, s: &mut Shared, d: &Download) -> bool {
        let Some((_, link)) = &mut self.link else { return false };
        let close = kit::icon_button(ui, icon::CLOSE, "Cancel").clicked();
        let send = ui.add_enabled_ui(is_link(link), |ui| kit::button(ui, "Carry on", Kind::Tone, true).clicked()).inner;
        let width = (ui.available_width() - 160.0).clamp(80.0, 260.0);
        let empty = link.is_empty();
        let r = kit::field(ui, "New link", link, "https://", icon::LINK, vec2(width, 32.0));
        let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        if (send || enter) && is_link(link) {
            s.send(Command::NewLink { id: d.id, url: link.trim().into() });
            self.link = None;
        } else if close || (r.lost_focus() && ui.input(|i| i.key_pressed(Key::Escape))) {
            self.link = None;
        } else if empty && !r.has_focus() && !r.lost_focus() && ui.memory(|m| m.focused().is_none()) {
            r.request_focus();
        }
        true
    }

    fn details(&self, ui: &mut Ui, s: &Shared, d: &Download, bar: &[Stretch], rect: Rect, today: i64) {
        let c = kit::colors(ui.ctx());
        let left = rect.left() + 12.0;
        let width = rect.width() - 24.0;
        let mut top = rect.top() + 58.0;
        if has_bar(d) {
            let track = Rect::from_min_size(pos2(left, top), vec2(width, 8.0));
            let places = kit::part_rects(track, &bar.iter().map(|b| (b.share, b.done)).collect::<Vec<_>>());
            if places.iter().all(|p| p.0.width() >= 50.0) {
                for (b, (place, _)) in bar.iter().zip(&places) {
                    let text = match b.speed {
                        Some(v) => words::speed(v, s.settings.speed_unit),
                        None if b.done >= 1.0 => "Done".into(),
                        None => String::new(),
                    };
                    let ink = if b.slow { c.waiting } else { c.text_2 };
                    let g = kit::galley(ui, &text, Font::Caption, ink, place.width(), true);
                    ui.painter().galley(pos2(place.left(), top + 18.0), g, ink);
                }
            } else if let Some((least, most)) = range(bar) {
                // With many connections the numbers have no room below their parts.
                let unit = s.settings.speed_unit;
                let text = format!("Each connection gets {} to {}.", words::speed(least, unit), words::speed(most, unit));
                let g = kit::galley(ui, &text, Font::Caption, c.text_2, width, true);
                ui.painter().galley(pos2(left, top + 18.0), g, c.text_2);
            }
            let g = kit::galley(ui, &connections(d, bar), Font::Caption, c.text_2, width, true);
            ui.painter().galley(pos2(left, top + 44.0), g, c.text_2);
            top += 70.0;
        }
        let when = |t: u64| {
            let (day, minute) = win::local_time(t);
            format!("{}, {}", words::day(day, today), words::clock(minute))
        };
        let last = if d.state == State::Finished {
            ("Time taken", words::took(d.active_secs))
        } else {
            ("Limit this file", d.limit_mbps.map_or("No limit".into(), |l| format!("{l} Mbps")))
        };
        let facts = [("From", d.host.clone()), ("Started", when(d.added)), ("Folder", words::place(&d.dir)), last];
        // The last one is as wide as its text in the design, 68 px.
        let each = (width - 68.0 - 72.0) / 3.0;
        for (i, (name, value)) in facts.iter().enumerate() {
            let w = if i == 3 { 68.0 } else { each };
            let at = Rect::from_min_size(pos2(left + (each + 24.0) * i as f32, top + 6.0), vec2(w, 38.0));
            ui.scope_builder(UiBuilder::new().id_salt(("fact", d.id, i)).max_rect(at), |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                kit::text_cut(ui, name, Font::Caption, c.text_2, w + 12.0);
                kit::text_cut(ui, value, Font::Body, c.text, w + 12.0);
            });
        }
    }

    fn row_menu(&mut self, ui: &mut Ui, s: &mut Shared) {
        let look = egui::Id::unique("row menu");
        let snap = s.snapshot.clone();
        let found = self.menu.and_then(|m| Some((m, snap.downloads.iter().find(|d| d.id == m.id)?)));
        let Some((Menu { id, at, grab, .. }, d)) = found.filter(|(m, d)| m.lines == lines(d)) else {
            if let Some(m) = self.menu.take() {
                // It closes under the mouse, perhaps in the middle of a click. The mouse may also be in the menu beside it.
                let mouse = ui.input(|i| i.pointer.latest_pos()).map(|p| Rect::from_center_size(p, Vec2::splat(16.0)));
                if let Some(area) = [self.menu_area, mouse].into_iter().flatten().reduce(Rect::union) {
                    kit::quiet(ui.ctx(), area);
                }
                (self.selected, self.grab) = (Some(m.id), true);
            }
            kit::unfold::<()>(ui.ctx(), look, Rect::ZERO, None);
            return;
        };
        let mut open = true;
        // A new place is a new menu, so the click that opened it does not close it.
        let popup = egui::Id::unique(("row menu", id, at.min.x as i32, at.min.y as i32));
        let shown = Popup::new(popup, ui.ctx().clone(), at, ui.layer_id())
            .kind(PopupKind::Menu)
            .align(if at.is_positive() { RectAlign::BOTTOM_END } else { RectAlign::BOTTOM_START })
            .accessible_name(d.name.as_str())
            .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
            .open_bool(&mut open)
            .show(|ui| {
                kit::menu_body(ui, 264.0, |ui| {
                    let first = self.menu_lines(ui, s, d);
                    if grab && !ui.is_sizing_pass() {
                        first.request_focus();
                        self.menu.iter_mut().for_each(|m| m.grab = false);
                    }
                })
            });
        self.menu_area = shown.as_ref().map(|s| s.response.rect);
        kit::unfold(ui.ctx(), look, at, shown);
        if !open {
            self.menu = None;
            // Back to the row, so the keyboard carries on where it was. A question or a field that the
            // menu opened keeps it: on the row, Enter would open the file it asks about.
            let asks = self.ask.is_some_and(|a| a.0 == id) || self.link.as_ref().is_some_and(|l| l.0 == id);
            (self.selected, self.grab) = (Some(id), !asks);
        }
    }

    /// Returns the first line.
    fn menu_lines(&mut self, ui: &mut Ui, s: &mut Shared, d: &Download) -> Response {
        let c = kit::colors(ui.ctx());
        // The lines name their keys, so people press them right here. Opened by the mouse no line has the keyboard,
        // and then Enter and Space mean what the first line says.
        let free = ui.memory(|m| m.focused().is_none());
        let first_line = |k| free && ui.input_mut(|i| i.consume_key(Modifiers::NONE, k));
        if let Some(act) = wish(ui).or_else(|| (d.state != State::Finished && first_line(Key::Space)).then_some(Act::Pause)) {
            ui.close();
            self.act(ui.ctx(), s, d, act);
        } else if d.state == State::Finished && first_line(Key::Enter) {
            ui.close();
            self.open_file(ui, d);
        }
        let mut first = None;
        let mut line = |ui: &mut Ui, glyph, label, hint| {
            let r = kit::menu_row(ui, glyph, label, hint, c.text);
            let hit = r.clicked();
            first.get_or_insert(r);
            if hit {
                ui.close();
            }
            hit
        };
        let finished = d.state == State::Finished;
        match d.state {
            State::Finished => {
                if line(ui, icon::PROGRAM, "Open", here("Enter")) {
                    self.open_file(ui, d);
                }
            }
            State::Connecting | State::Downloading | State::Checking => {
                if line(ui, icon::PAUSE, "Pause", "Space") {
                    self.pause(s, d);
                }
            }
            _ => {
                let label = match d.state {
                    State::Waiting => "Start now",
                    State::Paused => "Resume",
                    _ => "Try again",
                };
                if line(ui, icon::PLAY, label, "Space") {
                    s.send(Command::Resume(d.id));
                }
                if matches!(d.state, State::Failed(_)) && line(ui, icon::LINK, "Paste new link", "") {
                    self.link = Some((d.id, String::new()));
                }
            }
        }
        if !finished {
            if line(ui, icon::FIRST, "Download this first", "") {
                self.act(ui.ctx(), s, d, Act::First);
            }
            let r = kit::menu_row(ui, icon::SPEED, "Limit this file", icon::RIGHT, c.text);
            let shown = SubMenu::new().show(ui, &r, |ui| {
                kit::submenu_body(ui, 150.0, |ui| {
                    let most = s.settings.line_mbps;
                    for mbps in [None, Some(10), Some(25), Some(50), Some(100), Some(200)] {
                        if mbps.is_some_and(|m| m >= most) {
                            continue;
                        }
                        let label = mbps.map_or("No limit".into(), |m| format!("{m} Mbps"));
                        let glyph = if d.limit_mbps == mbps { icon::DONE } else { "" };
                        if kit::menu_row(ui, glyph, &label, "", c.text).clicked() {
                            s.send(Command::SetLimit { id: d.id, mbps });
                            ui.close();
                        }
                    }
                })
            });
            kit::unfold(ui.ctx(), r.id.with("menu"), r.rect, shown);
            if kit::menu_check(ui, icon::BOLT, here("Auto-resume after a power cut"), d.carry_on).clicked() {
                s.send(Command::CarryOn { id: d.id, on: !d.carry_on });
                ui.close();
            }
        }
        kit::menu_line(ui);
        if line(ui, icon::OPEN_FOLDER, here("Show in folder"), here("Ctrl+Enter")) {
            self.act(ui.ctx(), s, d, Act::Show);
        }
        let r = kit::menu_row(ui, icon::FOLDER, "Move to another folder", icon::RIGHT, c.text);
        let shown = SubMenu::new().show(ui, &r, |ui| {
            kit::submenu_body(ui, 190.0, |ui| {
                let set = s.settings.clone();
                for f in set.folders.iter().filter(|_| set.sort_into_folders) {
                    let dir = set.dir_of(f);
                    let glyph = if dir == d.dir { icon::DONE } else { words::symbol(f) };
                    if kit::menu_row(ui, glyph, &f.name, "", c.text).clicked() {
                        ui.close();
                        if dir != d.dir {
                            s.change_file(Command::Move { id: d.id, dir });
                        }
                    }
                }
                if kit::menu_row(ui, icon::ADD, "Choose a folder", "", c.text).clicked() {
                    ui.close();
                    if let Some(dir) = win::pick_folder(&d.dir) {
                        s.change_file(Command::Move { id: d.id, dir });
                    }
                }
            })
        });
        kit::unfold(ui.ctx(), r.id.with("menu"), r.rect, shown);
        if finished && line(ui, icon::COPY, "Copy file", "") {
            let told = win::copy_file(&d.path(), || {});
            // The menu is gone when the answer comes, and so may be the row.
            std::thread::spawn(move || {
                match told.recv() {
                    Ok(win::Copying::Locked) => win::say("Another program is using the clipboard. Try again in a moment."),
                    Ok(win::Copying::Gone) => win::say(win::GONE),
                    _ => {}
                }
            });
        }
        if line(ui, icon::COPY, "Copy link", here("Ctrl+C")) {
            self.act(ui.ctx(), s, d, Act::Copy);
        }
        kit::menu_line(ui);
        if line(ui, icon::REMOVE, "Remove from list", here("Del")) {
            self.act(ui.ctx(), s, d, Act::Remove);
        }
        let last = kit::menu_row(ui, icon::DELETE, here("Delete file"), here("Shift+Del"), c.failed);
        if last.clicked() {
            ui.close();
            self.act(ui.ctx(), s, d, Act::Trash);
        }
        first.unwrap_or(last)
    }
}

/// One stretch of the progress bar.
#[derive(Debug, PartialEq)]
struct Stretch {
    share: f32,
    done: f32,
    /// None when no connection works on it.
    speed: Option<u64>,
    slow: bool,
}

/// The parts to draw. Finished neighbours become one, so that 32 connections stay readable.
fn bar(d: &Download) -> Vec<Stretch> {
    let whole = |done: f32| vec![Stretch { share: 1.0, done, speed: None, slow: false }];
    let Some(size) = d.size.filter(|s| *s > 0) else { return whole(0.0) };
    if d.state == State::Checking {
        return whole(1.0);
    }
    if d.parts.is_empty() {
        return whole(d.done as f32 / size as f32);
    }
    let live: Vec<u64> = d.parts.iter().filter(|p| p.live).map(|p| p.speed).collect();
    let mean = live.iter().sum::<u64>() / live.len().max(1) as u64;
    let mut out: Vec<Stretch> = Vec::new();
    for p in d.parts.iter().filter(|p| p.end > p.start) {
        let len = p.end - p.start;
        let (share, done) = (len as f32 / size as f32, p.done as f32 / len as f32);
        match out.last_mut() {
            Some(l) if done >= 1.0 && l.done >= 1.0 => l.share += share,
            _ => out.push(Stretch {
                share,
                done,
                speed: p.live.then_some(p.speed),
                slow: p.live && live.len() > 1 && p.speed * 10 < mean * 3,
            }),
        }
    }
    out
}

/// The slowest and the fastest connection.
fn range(bar: &[Stretch]) -> Option<(u64, u64)> {
    let speeds = || bar.iter().filter_map(|b| b.speed);
    Some((speeds().min()?, speeds().max()?))
}

/// The sentence below the parts.
fn connections(d: &Download, bar: &[Stretch]) -> String {
    let slow = bar.iter().filter(|b| b.slow).count();
    match (slow, d.connections) {
        _ if d.can_resume == Some(false) => "This server sends the file in one piece. After a pause it starts from the beginning.".into(),
        (0, 0) => "Waiting for the server.".into(),
        (0, 1) => "One connection is working.".into(),
        (0, n) => format!("{n} connections are working."),
        (1, _) => "One connection is slow. The others are taking over its part.".into(),
        (n, _) => format!("{n} connections are slow. The others are taking over their parts."),
    }
}

/// Places for the fills of a group, below the highlight that slides over them.
fn fills(ui: &Ui, n: usize) -> Vec<ShapeIdx> {
    (0..n).map(|_| ui.painter().add(Shape::Noop)).collect()
}

/// A line of the left bar: symbol, name, number. `fill` is its place from `fills`.
#[allow(clippy::too_many_arguments)]
fn nav(ui: &mut Ui, fill: Option<ShapeIdx>, rect: Rect, glyph: &str, name: &str, count: usize, selected: bool, filled: bool) -> Response {
    let c = kit::colors(ui.ctx());
    let r = ui.interact(rect, ui.scope_id().with(("nav", name)), Sense::click());
    let label = if count > 0 { format!("{name}, {count}") } else { name.into() };
    r.widget_info(|| {
        if filled { WidgetInfo::labeled(Role::Button, true, &label) } else { WidgetInfo::selected(Role::Tab, true, selected, &label) }
    });
    let color = if filled { kit::hover(ui, &r, c.shell_tone) } else { c.shell_tone.gamma_multiply(kit::hovered(ui, &r)) };
    let below = fill.unwrap_or_else(|| ui.painter().add(Shape::Noop));
    ui.painter().set(below, RectShape::filled(rect, 8.0, color));
    kit::pressed(ui, &r, |ui| {
        let (font, tint) = if selected { (Font::BodyStrong, c.text) } else { (Font::Body, c.text_2) };
        kit::put(ui, rect.left_center() + vec2(18.0, 0.0), Align2::CENTER_CENTER, glyph, Font::Icon, tint);
        let number = if count > 0 { count.to_string() } else { String::new() };
        let end = kit::put(ui, rect.right_center() - vec2(10.0, 0.0), Align2::RIGHT_CENTER, &number, Font::Caption, c.text_2).left();
        let g = kit::galley(ui, name, font, c.text, end - rect.left() - 46.0, true);
        ui.painter().galley(rect.min + vec2(36.0, 8.0), g, c.text);
        kit::focus_ring(ui, &r, rect.shrink(3.0), 5.0);
    });
    r
}

fn quick(ui: &mut Ui, fill: ShapeIdx, rect: Rect, glyph: &str, name: &str, count: usize, selected: bool) -> Response {
    let c = kit::colors(ui.ctx());
    let r = ui.interact(rect, ui.scope_id().with(("quick", name)), Sense::click());
    r.widget_info(|| WidgetInfo::selected(Role::Tab, true, selected, format!("{name}, {count}")));
    ui.painter().set(fill, RectShape::filled(rect, 10.0, kit::hover(ui, &r, c.shell_tone)));
    let ink = if selected { c.text } else { kit::ink_2(ui, &r) };
    kit::pressed(ui, &r, |ui| {
        kit::put(ui, rect.center_top() + vec2(0.0, 18.0), Align2::CENTER_CENTER, glyph, Font::Icon, ink);
        kit::put(ui, rect.center_top() + vec2(0.0, 30.0), Align2::CENTER_TOP, &format!("{name} {count}"), Font::Caption, ink);
        kit::focus_ring(ui, &r, rect.shrink(3.0), 7.0);
    });
    r
}

/// Light, dark or the same as Windows. One Tab stop, arrow keys choose.
fn theme_row(ui: &mut Ui, s: &mut Shared, rect: Rect) {
    const ALL: [(Theme, &str, &str); 3] =
        [(Theme::Light, "Light", icon::LIGHT), (Theme::Dark, "Dark", icon::DARK), (Theme::System, "System", icon::SYSTEM)];
    let c = kit::colors(ui.ctx());
    let id = |n: usize| egui::Id::unique(("theme", n));
    let before = ALL.iter().position(|t| t.0 == s.settings.theme).unwrap_or(2);
    let mut now = before;
    let mut moved = false;
    if ui.memory(|m| m.focused()).is_some_and(|f| (0..ALL.len()).any(|n| f == id(n))) {
        let presses = |key| ui.input_mut(|i| i.count_and_consume_key(Modifiers::NONE, key));
        let on = presses(Key::ArrowRight) + presses(Key::ArrowDown);
        let back = presses(Key::ArrowLeft) + presses(Key::ArrowUp);
        moved = on + back > 0;
        now = (now + on).saturating_sub(back).min(ALL.len() - 1);
    }
    let group = ui.interact(rect, egui::Id::unique("themes"), Sense::hover());
    group.widget_info(|| WidgetInfo::labeled(Role::RadioGroup, true, "Theme"));
    ui.painter().rect_filled(rect, 10.0, c.shell_tone);
    let wide = (rect.width() - 10.0) / 3.0;
    let choice = |n: usize| Rect::from_min_size(rect.min + vec2(3.0 + (wide + 2.0) * n as f32, 3.0), vec2(wide, 30.0));
    ui.scope_builder(UiBuilder::new().id_salt("themes").max_rect(rect).accessibility_parent(group.id), |ui| {
        let fills = fills(ui, ALL.len());
        let above = ui.painter().add(Shape::Noop);
        for (n, (_, name, glyph)) in ALL.into_iter().enumerate() {
            let at = choice(n);
            // Tab stops once, at the chosen one.
            let r = ui.interact(at, id(n), if n == now { Sense::click() } else { Sense::CLICK });
            if r.clicked() {
                now = n;
            }
            r.widget_info(|| WidgetInfo::selected(Role::RadioButton, true, n == now, name));
            if moved && n == now {
                r.request_focus();
                // egui would move on to the next control.
                ui.memory_mut(|m| m.move_focus(FocusDirection::None));
            }
            if r.has_focus() {
                let arrows = EventFilter { horizontal_arrows: true, vertical_arrows: true, ..Default::default() };
                ui.memory_mut(|m| m.set_focus_lock_filter(r.id, arrows));
            }
            ui.painter().set(fills[n], RectShape::filled(at, 8.0, kit::hover(ui, &r, c.shell_tone).gamma_multiply(kit::hovered(ui, &r))));
            kit::pressed(ui, &r, |ui| {
                let g = kit::galley(ui, name, Font::Caption, c.text, wide, false);
                // Symbol 13 px, 5 px between.
                let left = at.center().x - (18.0 + g.size().x) / 2.0;
                let ink = if n == now { c.text } else { c.text_2 };
                kit::put(ui, pos2(left + 6.5, at.center().y), Align2::CENTER_CENTER, glyph, Font::IconCaption, ink);
                ui.painter().galley(pos2(left + 18.0, at.top() + 7.0), g, c.text);
                kit::focus_ring(ui, &r, at.shrink(3.0), 5.0);
            });
            if n == 2 {
                kit::tip(r, here("Follows Windows"));
            }
        }
        // Last, because a click decides where it goes.
        kit::slide_at(ui, above, egui::Id::unique("theme"), Some(now), rect.min, choice, 8.0, c.raised);
    });
    if now != before {
        s.change(|set| set.theme = ALL[now].0);
    }
}

/// The window has no Windows frame, so the outer 6 px resize it.
fn resize_edges(ui: &Ui, all: Rect) {
    let Some(p) = ui.input(|i| i.pointer.latest_pos()).filter(|p| all.contains(*p)) else { return };
    // Corners are easier to hit when they are a little longer than the edge is wide.
    let near = |d: f32, other: f32| d < 6.0 || (d < 14.0 && other < 6.0);
    let edge = |p: Pos2| {
        let (l, r, t, b) = (p.x - all.left(), all.right() - p.x, p.y - all.top(), all.bottom() - p.y);
        let (x, y) = (l.min(r), t.min(b));
        match (near(x, y), near(y, x)) {
            (true, true) => Some(match (l < r, t < b) {
                (true, true) => (ResizeDirection::NorthWest, CursorIcon::ResizeNorthWest),
                (false, true) => (ResizeDirection::NorthEast, CursorIcon::ResizeNorthEast),
                (true, false) => (ResizeDirection::SouthWest, CursorIcon::ResizeSouthWest),
                (false, false) => (ResizeDirection::SouthEast, CursorIcon::ResizeSouthEast),
            }),
            (true, false) if l < r => Some((ResizeDirection::West, CursorIcon::ResizeWest)),
            (true, false) => Some((ResizeDirection::East, CursorIcon::ResizeEast)),
            (false, true) if t < b => Some((ResizeDirection::North, CursorIcon::ResizeNorth)),
            (false, true) => Some((ResizeDirection::South, CursorIcon::ResizeSouth)),
            _ => None,
        }
    };
    if let Some((direction, cursor)) = edge(p) {
        ui.ctx().set_cursor_icon(cursor);
        if ui.input(|i| i.pointer.primary_pressed()) {
            ui.ctx().send_viewport_cmd(ViewportCommand::BeginResize(direction));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shared::Link;

    fn file(id: Id, name: &str, state: State, finished: Option<u64>) -> Download {
        Download { id, name: name.into(), state, finished, ..words::sample("") }
    }

    fn shown(all: &[Download], filter: Filter, search: &str) -> Vec<String> {
        let local = |t: u64| ((t / 86_400) as i64, (t % 86_400 / 60) as u16);
        items(all, &filter, search, &Settings::default(), 20_812, local)
            .into_iter()
            .map(|i| match i {
                Item::Head { title, clear, .. } => format!("{title}{}", if clear { " (clear)" } else { "" }),
                Item::Row(d) => d.id.to_string(),
            })
            .collect()
    }

    #[test]
    fn speed_leaves_out_what_waits_for_an_answer() {
        let running = |saved| Download { speed: 1_000_000, saved, ..file(1, "a.zip", State::Downloading, None) };
        let s = Snapshot { downloads: vec![running(true), running(false)], speed: 2_000_000, limit: None };
        assert_eq!(speed(&s), 1_000_000);
    }

    #[test]
    fn groups_by_day_and_search() {
        const DAY: u64 = 86_400;
        let done = |id, name: &str, at| file(id, name, State::Finished, Some(at));
        let mut hidden = file(9, "hidden.zip", State::Downloading, None);
        hidden.saved = false;
        let all = [
            hidden,
            done(1, "old.zip", 20_808 * DAY),
            file(2, "Now.iso", State::Paused, None),
            done(3, "early.mp3", 20_812 * DAY + 1),
            done(4, "late.mp3", 20_812 * DAY + 80_000),
            done(5, "last.pdf", 20_811 * DAY + 86_399),
        ];
        let full = ["Now", "2", "Finished today (clear)", "4", "3", "Yesterday", "5", "21 December", "1"];
        assert_eq!(shown(&all, Filter::All, ""), full);
        assert_eq!(shown(&all, Filter::All, " EXAMPLE.org "), full);
        assert_eq!(shown(&all, Filter::All, "now"), ["Now", "2"]);
        assert_eq!(shown(&all, Filter::Done, "old"), ["21 December (clear)", "1"]);
        assert_eq!(shown(&all, Filter::Folder("Music".into()), ""), ["Finished today (clear)", "4", "3"]);
        assert!(shown(&all, Filter::Active, "").is_empty());
    }

    #[test]
    fn finished_neighbours_become_one_part() {
        let part = |start, end, done, speed, live| Part { start, end, done, speed, live };
        let mut d = file(1, "a.iso", State::Downloading, None);
        d.parts = vec![part(0, 25, 25, 0, false), part(25, 50, 25, 0, false), part(50, 75, 5, 10, true), part(75, 100, 0, 90, true)];
        let b = bar(&d);
        assert_eq!(b.iter().map(|p| (p.share, p.done)).collect::<Vec<_>>(), [(0.5, 1.0), (0.25, 0.2), (0.25, 0.0)]);
        assert_eq!(b.iter().map(|p| p.slow).collect::<Vec<_>>(), [false, true, false]);
        d.size = None;
        assert_eq!(bar(&d).len(), 1);
    }

    #[test]
    fn questions_follow_the_state() {
        let mut d = file(1, "a.iso", State::Downloading, None);
        assert!(words::can_pause(&d) && !Ask::Pause.fits(&d), "the server can carry on");
        d.can_resume = Some(false);
        assert!(!words::can_pause(&d) && Ask::Pause.fits(&d));
        assert_eq!(Ask::Pause.text(&d), "This server can't resume. Pausing loses the 50 bytes received.");
        assert_eq!(words::can_pause(&Download { done: 0, ..d.clone() }), true, "nothing to lose yet");

        // It finishes while a question is open.
        assert!(Ask::Remove.fits(&d) && !Ask::Recycle.fits(&d));
        d.state = State::Finished;
        assert!(!Ask::Remove.fits(&d) && !Ask::Pause.fits(&d) && Ask::Recycle.fits(&d));

        // Every button does what its question says.
        assert!(matches!(Ask::Remove.answers(1), ("Keep", "Remove and delete", Command::Cancel(1))));
        assert!(matches!(Ask::Recycle.answers(1), ("Keep", yes, Command::Delete(1)) if yes == here("Delete file")));
        assert!(matches!(Ask::Pause.answers(1), ("Keep going", "Pause anyway", Command::Pause(1))));

        d.state = State::Paused;
        assert_eq!(words::state(&d, &Settings::default()), "Paused. It will start from the beginning.");
        d.can_resume = Some(true);
        assert_eq!(words::state(&d, &Settings::default()), "Paused at 50%");
    }

    #[test]
    fn links() {
        assert!(is_link(" HTTPS://example.org/a.zip\n"));
        assert!(!is_link("https://") && !is_link("ftp://example.org") && !is_link("hello"));
    }

    /// The window without a screen, at 60 frames per second.
    struct Bench {
        ctx: Context,
        s: Shared,
        main: MainWindow,
        list: Vec<Download>,
        /// The window has the keyboard.
        front: bool,
        size: Vec2,
        /// The place of everything that has a name.
        places: HashMap<String, Rect>,
        frame: u32,
        dir: std::path::PathBuf,
    }

    /// What one frame shows and says.
    struct Frame {
        /// Every shape with its place and colours.
        look: Vec<String>,
        /// What a screen reader gets, in its order: role, name, words, place.
        said: Vec<String>,
        /// The text for the clipboard.
        #[cfg_attr(not(feature = "demo"), allow(dead_code))]
        copied: Option<String>,
        wait: Duration,
    }

    impl Bench {
        fn new(name: &str, list: Vec<Download>, moving: bool) -> Self {
            let dir = std::env::temp_dir().join(format!("swath-main-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let engine = crate::shared::Engine::start(dir.clone(), || {}).unwrap();
            let ctx = Context::default();
            kit::install(&ctx);
            ctx.enable_accesskit();
            if !moving {
                ctx.all_styles_mut(|s| s.animation_time = 0.0);
            }
            let (snapshot, settings) = (engine.snapshot(), engine.settings());
            let s = Shared { engine, snapshot, settings, adding: false, add: Default::default(), new_link: None, copied: Default::default(), setup: None, started: None, found: None, refused: Default::default(), updates: Default::default(), feedback: Default::default() };
            let mut b = Self { ctx, s, main: MainWindow::default(), list, front: false, size: vec2(960.0, 620.0), places: HashMap::new(), frame: 0, dir };
            b.main.browsers.ask = |_| Link::Never;
            b.main.browsers.has = |_| true;
            b.rest();
            b
        }

        fn draw(&mut self, events: Vec<egui::Event>) -> Frame {
            self.frame += 1;
            let mut input = egui::RawInput {
                events,
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), self.size)),
                time: Some(self.frame as f64 / 60.0),
                ..Default::default()
            };
            input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().focused = Some(self.front);
            self.s.snapshot = std::sync::Arc::new(Snapshot { downloads: self.list.clone(), ..Default::default() });
            let mut out = self.ctx.clone().run_ui(input, |ui| self.main.show(ui, &mut self.s));
            out.textures_delta.clear();
            let tree = out.platform_output.accesskit_update.take().unwrap();
            let nodes: HashMap<_, _> = tree.nodes.iter().map(|(id, n)| (*id, n)).collect();
            let (mut said, mut next) = (vec![], vec![tree.tree.unwrap().root]);
            while let Some(n) = next.pop().and_then(|id| nodes.get(&id)) {
                said.push(format!("{:?} {:?} {:?} {:?} {:?}", n.role(), n.label(), n.value(), n.toggled(), n.bounds()));
                if let (Some(name), Some(r)) = (n.label().or(n.value()), n.bounds()) {
                    self.places.insert(name.into(), Rect::from_min_max(pos2(r.x0 as f32, r.y0 as f32), pos2(r.x1 as f32, r.y1 as f32)));
                }
                next.extend(n.children().iter().rev());
            }
            let look = out.shapes.iter().map(|s| format!("{:?} {:?}", s.clip_rect, s.shape.visual_bounding_rect())).collect();
            let copied = out.platform_output.commands.iter().find_map(|c| if let egui::OutputCommand::CopyText(t) = c { Some(t.clone()) } else { None });
            Frame { look, said, copied, wait: out.viewport_output[&egui::ViewportId::ROOT].repaint_delay }
        }

        fn rest(&mut self) -> Frame {
            (0..45).for_each(|_| _ = self.draw(vec![]));
            self.draw(vec![])
        }

        /// Until nothing moves and the browsers have been asked.
        fn answered(&mut self) -> Frame {
            self.draw(vec![]);
            while self.main.browsers.is_asking() {
                std::thread::sleep(Duration::from_millis(1));
                // Time stands still meanwhile.
                self.frame -= 1;
                self.draw(vec![]);
            }
            self.rest()
        }

        /// A quick double click, with some frames between the events as on a screen.
        #[cfg(feature = "demo")]
        fn twice(&mut self, p: Pos2) {
            self.draw(vec![egui::Event::PointerMoved(p)]);
            for pressed in [true, false, true, false] {
                let button = egui::PointerButton::Primary;
                self.draw(vec![egui::Event::PointerButton { pos: p, button, pressed, modifiers: Modifiers::NONE }]);
                (0..3).for_each(|_| _ = self.draw(vec![]));
            }
        }

        /// Down and up again.
        fn key(&mut self, key: Key, modifiers: Modifiers) {
            for pressed in [true, false] {
                self.draw(vec![egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers }]);
            }
        }

        /// The menu of the row whose name begins like this, by the right mouse button.
        #[cfg(feature = "demo")]
        fn menu(&mut self, name: &str) -> Frame {
            self.look();
            let pos = self.places.iter().find(|p| p.0.starts_with(name)).unwrap().1.center() - vec2(100.0, 0.0);
            let press = |pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Secondary, pressed, modifiers: Modifiers::NONE };
            self.draw(vec![egui::Event::PointerMoved(pos), press(true), press(false)]);
            self.rest();
            self.look()
        }

        /// What is there now, and only that.
        fn look(&mut self) -> Frame {
            self.places.clear();
            self.draw(vec![])
        }

        /// The list as the engine has it.
        #[cfg(feature = "demo")]
        fn sync(&mut self) {
            self.list = self.s.engine.snapshot().downloads.clone();
        }

        /// How often this file was opened or shown.
        #[cfg(feature = "demo")]
        fn opened(name: &str) -> usize {
            win::OPENED.lock().unwrap().iter().filter(|p| p.ends_with(name)).count()
        }

        fn press(&mut self, name: &str) -> Frame {
            self.places.clear();
            self.draw(vec![]);
            let p = self.places[name].center();
            self.click(p.x, p.y)
        }

        fn click(&mut self, x: f32, y: f32) -> Frame {
            let pos = pos2(x, y);
            let button = |pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            self.draw(vec![egui::Event::PointerMoved(pos)]);
            self.draw(vec![button(true)]);
            self.draw(vec![button(false)])
        }
    }

    #[cfg(feature = "demo")]
    fn delete() -> Key {
        kit::either(Key::Delete, Key::Backspace)
    }

    /// What is different, line by line.
    fn differs(a: &Frame, b: &Frame) -> Vec<String> {
        let pairs = |a: &[String], b: &[String]| {
            (0..a.len().max(b.len())).filter(|i| a.get(*i) != b.get(*i)).map(|i| format!("{:?} {:?}", a.get(i), b.get(i))).collect::<Vec<_>>()
        };
        [pairs(&a.look, &b.look), pairs(&a.said, &b.said)].concat()
    }

    impl Drop for Bench {
        fn drop(&mut self) {
            self.s.engine.stop();
            _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn some() -> Vec<Download> {
        let done = |id: Id| file(id, &format!("photo-{id}.zip"), State::Finished, Some(1_700_000_000 - id));
        vec![file(1, "a.iso", State::Paused, None), file(2, "b.iso", State::Paused, None), done(3), done(4)]
    }

    /// Settings, a page of it, and back; a switch; a row that opens; a row that is gone.
    const TOUR: [(f32, f32); 6] = [(60.0, 593.0), (100.0, 157.0), (100.0, 119.0), (893.0, 261.0), (100.0, 68.0), (500.0, 130.0)];

    #[test]
    fn motion_changes_nothing_but_the_picture() {
        let mut b = Bench::new("motion", some(), true);
        for (x, y) in TOUR {
            b.click(x, y);
            let first = b.draw(vec![]);
            assert_eq!(first.wait, Duration::ZERO, "moves after {x} {y}");
            let last = b.rest();
            assert_ne!(first.look, last.look, "{x} {y}");
            if (x, y) != TOUR[5] {
                // Opening details move the rows below them; everything else has its final place at once.
                assert_eq!(first.said, last.said, "{x} {y}");
            }
            assert!(last.wait > Duration::from_secs(1), "still at work after {x} {y}: {:?}", last.wait);
        }
    }

    #[test]
    fn without_motion_everything_changes_at_once() {
        let mut b = Bench::new("at-once", some(), false);
        for (x, y) in TOUR {
            b.click(x, y);
            let first = b.draw(vec![]);
            // egui itself draws once more after a click, and once when the place takes clicks again.
            assert!(b.draw(vec![]).wait > Duration::from_millis(500), "{x} {y}");
            let last = b.rest();
            assert_eq!(differs(&first, &last), [""; 0], "{x} {y}");
        }
        b.list.remove(0);
        b.draw(vec![]);
        let first = b.draw(vec![]);
        let last = b.rest();
        assert_eq!(differs(&first, &last), [""; 0]);
    }

    #[test]
    fn clicks_count_during_a_motion() {
        let mut b = Bench::new("clicks", some(), true);
        b.click(60.0, 593.0);
        b.click(100.0, 157.0);
        assert!(b.main.settings == Some(Page::Speed));
        b.click(100.0, 68.0);
        assert!(b.main.settings.is_none());
        b.click(113.0, 121.0);
        assert!(b.main.view.filter == Filter::Active);
    }

    #[test]
    fn rows_open_and_close() {
        let mut b = Bench::new("rows", some(), true);
        b.list.remove(0);
        b.list.push(file(5, "new.iso", State::Paused, None));
        let first = b.draw(vec![]);
        assert!(said(&first, "new.iso") && !said(&first, "a.iso"), "what is gone cannot be reached");
        assert_eq!((b.main.view.rows.new.len(), b.main.view.rows.gone.len()), (1, 1));
        assert_eq!(first.wait, Duration::ZERO);
        let last = b.rest();
        assert!(b.main.view.rows.new.is_empty() && b.main.view.rows.gone.is_empty());
        assert!(last.wait > Duration::from_secs(1));

        // Another list is not a motion of rows.
        b.click(185.0, 121.0);
        assert!(b.main.view.rows.new.is_empty() && b.main.view.rows.gone.is_empty());
    }

    #[test]
    fn the_theme_row_is_one_group() {
        let mut b = Bench::new("theme", some(), true);
        let press = |b: &mut Bench, key| {
            let event = |pressed| egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE };
            b.draw(vec![event(true), event(false)]);
        };
        b.main.settings = Some(Page::General);
        let last = b.rest();
        let place = |words: &str| last.said.iter().position(|s| s.contains(words)).unwrap();
        assert!(["RadioGroup Some(\"Theme\")", "RadioButton Some(\"Light\")", "RadioButton Some(\"Dark\")", "RadioButton Some(\"System\")"].map(place).is_sorted());

        b.click(40.0, 593.0);
        assert!(b.s.settings.theme == Theme::Light);
        // As Tab does; a click with the mouse takes no focus.
        b.ctx.memory_mut(|m| m.request_focus(egui::Id::unique(("theme", 0_usize))));
        b.draw(vec![]);
        for (key, theme) in [
            (Key::ArrowRight, Theme::Dark),
            (Key::ArrowDown, Theme::System),
            (Key::ArrowRight, Theme::System),
            (Key::ArrowLeft, Theme::Dark),
        ] {
            press(&mut b, key);
            assert_eq!(b.s.settings.theme, theme, "{key:?}");
        }
        // The next Tab leaves the row.
        press(&mut b, Key::Tab);
        press(&mut b, Key::ArrowLeft);
        assert!(b.s.settings.theme == Theme::Dark);
    }

    fn said(f: &Frame, words: &str) -> bool {
        f.said.iter().any(|s| s.contains(words))
    }

    /// Only with the demo, where nothing starts a browser.
    /// The server of the demo is never there.
    #[cfg(feature = "demo")]
    #[test]
    fn updates_on_the_page_and_in_the_left_bar() {
        use crate::update::VERSION;
        let release = |v: &str| Release { version: v.into(), notes: vec!["Faster".into()], size: 12_000_000, zip: "z".into(), signature: "s".into() };
        let mut b = Bench::new("updates", some(), true);
        b.s.updates.pretend(release(VERSION), now() - 60, 0);
        assert!(!said(&b.rest(), "Update available"));
        b.main.settings = Some(Page::About);
        let f = b.rest();
        assert!(said(&f, "Swath is up to date. Version") && said(&f, "Checked today at") && said(&f, "Check for updates\"") && !said(&f, "What's new"));
        // Asked by hand, and nobody answers: the reason, and another try.
        b.press("Check for updates");
        let offline = |b: &mut Bench| (0..300).any(|_| {
            std::thread::sleep(Duration::from_millis(2));
            b.s.updates.follow(&b.s.settings.clone(), &b.s.engine.clone(), &b.ctx.clone(), now());
            said(&b.draw(vec![]), "Could not check for updates. You're offline.")
        });
        assert!(offline(&mut b) && said(&b.rest(), "Try again"));
        b.s.updates.step = Step::Rest;

        b.s.updates.pretend(release("9.2.0"), now() - 60, 5_000_000);
        let f = b.rest();
        assert!(said(&f, "Swath 9.2.0 is available. 12 MB.") && said(&f, "Update now"));
        b.press("What's new");
        assert!(std::mem::take(&mut b.s.updates.open));
        b.main.settings = None;
        assert!(said(&b.rest(), "Update available"));
        b.press("Update available");
        assert!(std::mem::take(&mut b.s.updates.open) && b.main.settings.is_none());
        // While it comes the line leads to the page.
        b.s.updates.step = Step::Getting;
        assert!(said(&b.rest(), "Updating, 41%"));
        b.press("Updating, 41%");
        assert!(b.main.settings == Some(Page::About) && said(&b.rest(), "Getting Swath 9.2.0. 5.0 of 12 MB."));
        b.s.updates.step = Step::NotInstalled("The file arrived damaged.".into());
        assert!(said(&b.rest(), &format!("The update did not work. The file arrived damaged. You still have Swath {VERSION}, and nothing is lost.")));
    }

    #[cfg(feature = "demo")]
    #[test]
    fn feedback_begins_on_the_page_about() {
        use crate::feedback::Topic;
        let mut b = Bench::new("feedback-page", some(), true);
        b.main.settings = Some(Page::About);
        assert!(said(&b.rest(), "Write what happened and press Send. No account needed."));
        b.press("Suggest an idea");
        assert!(b.s.feedback.open && b.s.feedback.topic == Topic::Idea);
        b.s.feedback.close();
        b.press("Report a problem");
        assert!(b.s.feedback.open && b.s.feedback.topic == Topic::Problem);
    }

    #[cfg(feature = "demo")]
    #[test]
    fn a_browser_connects_while_the_page_is_open() {
        let mut b = Bench::new("browser", some(), true);
        b.main.settings = Some(Page::Browsers);
        assert!(said(&b.answered(), "Connect: Chrome"));
        b.press("Connect: Chrome");
        let waits = b.answered();
        assert!(b.s.setup.as_ref().is_some_and(|x| x.browser == "chrome"), "the setup window opens");
        assert!(said(&waits, "Chrome. Waiting for Chrome\"") && said(&waits, "Connect: Chrome"));
        // Closed without an answer.
        b.s.setup = None;
        assert!(!said(&b.rest(), "Waiting"));
        b.press("Connect: Chrome");

        // Firefox asks by itself, so there is no window for it.
        b.press("Connect: Firefox");
        let waits = b.answered();
        assert!(b.s.setup.as_ref().is_some_and(|x| x.browser == "chrome"));
        assert!(said(&waits, "Waiting for Firefox. Choose Add there.") && said(&waits, "Ask again: Firefox"));
        // An answer that comes asks for a frame, and the new button under the mouse takes clicks again.
        assert!((0..30).any(|_| b.draw(vec![]).wait > Duration::from_secs(1)), "waiting costs nothing");
        // Another page in between does not end the waiting.
        b.main.settings = None;
        b.main.view.show_only(Filter::Done);
        b.rest();
        b.main.settings = Some(Page::Browsers);
        assert!(said(&b.answered(), "Ask again: Firefox"));

        b.s.setup.as_mut().unwrap().connected = true;
        b.main.browsers.ask = |id| if id == "edge" { Link::Closed } else { Link::Catching };
        (0..20).for_each(|_| _ = b.draw(vec![]));
        let all = b.answered();
        assert!(said(&all, "Chrome. Catching downloads") && said(&all, "Edge. Catches downloads when Edge is open"));
        assert!(!said(&all, "Waiting") && !said(&all, "Connect: ") && !said(&all, "Ask again"));

        b.main.browsers.ask = |_| Link::Gone { open: true };
        (0..20).for_each(|_| _ = b.draw(vec![]));
        let all = b.answered();
        assert!(said(&all, "Chrome no longer has Swath. Connect it again.") && said(&all, "Connect: Chrome"));
        assert!(said(&all, "Firefox forgets Swath when it closes. Connect it again.") && !said(&all, "Choose Add"));
    }

    #[cfg(feature = "demo")]
    #[test]
    fn the_page_shows_the_browsers_that_are_installed() {
        let mut b = Bench::new("installed", some(), true);
        b.main.settings = Some(Page::Browsers);
        b.main.browsers.has = |id| ["brave", "zen"].contains(&id);
        b.main.browsers.ask = |id| if id == "brave" { Link::Never } else { Link::Gone { open: false } };
        let page = b.answered();
        assert!(said(&page, "Connect: Brave") && said(&page, "Zen forgets Swath when it closes. Connect it again."));
        assert!(!said(&page, "Chrome") && !said(&page, "Edge") && !said(&page, "Firefox"));
        b.press("Connect: Brave");
        assert!(b.s.setup.as_ref().is_some_and(|x| x.browser == "brave" && x.paste == "brave://extensions"));
        b.press("Connect: Zen");
        assert!(said(&b.answered(), "Waiting for Zen. Choose Add there."), "Zen asks by itself, as Firefox does");

        // Every one there is, in the smallest window: the page scrolls to its end.
        b.main.browsers.has = |_| true;
        b.size = vec2(720.0, 440.0);
        (0..200).for_each(|_| _ = b.draw(vec![]));
        assert!(said(&b.answered(), "Connect: Floorp"));
        assert!(b.places["Edit list"].top() > b.size.y);
        let (unit, phase, source) = (egui::MouseWheelUnit::Point, egui::TouchPhase::Move, egui::MouseWheelSource::Unknown);
        let down = egui::Event::MouseWheel { unit, delta: vec2(0.0, -5000.0), phase, source, modifiers: Modifiers::NONE };
        b.draw(vec![egui::Event::PointerMoved(pos2(460.0, 300.0)), down]);
        b.rest();
        assert!(b.places["Edit list"].bottom() < b.size.y, "{:?}", b.places["Edit list"]);

        b.main.browsers.has = |_| false;
        (0..200).for_each(|_| _ = b.draw(vec![]));
        assert!(said(&b.answered(), "No browser to connect"));
    }

    #[test]
    fn one_line_says_that_a_browser_lost_swath() {
        use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
        static ASKED: AtomicU32 = AtomicU32::new(0);
        let line = "Chrome no longer has Swath.";
        let gone = |id: &str| {
            ASKED.fetch_add(u32::from(id == "chrome"), Relaxed);
            if id == "chrome" { Link::Gone { open: true } } else { Link::Gone { open: false } }
        };
        let come = |b: &mut Bench| {
            b.front = false;
            b.draw(vec![]);
            b.front = true;
            b.answered()
        };
        let mut b = Bench::new("lost", some(), true);
        b.main.browsers.ask = gone;
        assert!(!said(&b.answered(), line) && ASKED.load(Relaxed) == 0, "nobody is looking");
        let f = come(&mut b);
        assert!(said(&f, line) && !said(&f, "Edge no longer"), "only a browser that is open");
        assert!(ASKED.load(Relaxed) == 1 && f.wait > Duration::from_secs(3600), "asked once: {:?}", f.wait);
        assert!(said(&f, "photo-3.zip"), "the list is still there");

        b.press("Connect Chrome");
        assert!(b.main.settings == Some(Page::Browsers));
        assert!(!said(&b.answered(), "Hide"));
        b.main.settings = None;
        assert!(said(&b.answered(), line));

        // The cross counts until Chrome has Swath again.
        b.press("Hide");
        assert!(!said(&b.answered(), line) && b.s.settings.browsers_hidden == ["chrome"]);
        assert!(!said(&come(&mut b), line));
        b.main.browsers.ask = |_| Link::Catching;
        assert!(!said(&come(&mut b), line) && b.s.settings.browsers_hidden.is_empty());
        b.main.browsers.ask = gone;
        assert!(said(&come(&mut b), line));
        // Switched off, it is meant to be quiet.
        b.s.change(|s| s.browsers_off.push("chrome".into()));
        assert!(!said(&b.rest(), line));

        // A browser that has just started gets time to load its extensions.
        b.s.change(|s| s.browsers_off.clear());
        b.main.browsers.ask = |_| Link::Waiting;
        let f = come(&mut b);
        assert!(!said(&f, line) && f.wait > Duration::from_secs(10) && f.wait < Duration::from_secs(17), "{:?}", f.wait);
        b.main.browsers.ask = gone;
        b.frame += 17 * 60;
        assert!(said(&b.answered(), line));
    }

    #[test]
    fn the_first_screen_offers_to_connect_a_browser() {
        let (button, tip) = ("Connect your browser", "Catches the downloads you click there.");
        let look = |b: &mut Bench, ask, has| {
            (b.main.browsers.ask, b.main.browsers.has, b.main.settings, b.s.setup) = (ask, has, None, None);
            b.front = false;
            b.draw(vec![]);
            b.front = true;
            b.answered()
        };
        let mut b = Bench::new("first", vec![], true);
        let f = b.rest();
        assert!(said(&f, "No downloads yet") && !said(&f, button), "nobody knows yet");
        let f = look(&mut b, |_| Link::Never, |_| false);
        assert!(!said(&f, button), "nothing to connect");
        let f = look(&mut b, |_| Link::Never, |_| true);
        assert!(said(&f, button) && said(&f, tip) && said(&f, "Paste several links to add them all at once."));
        // Only one browser is there, so there is nothing to choose.
        look(&mut b, |_| Link::Never, |id| id == "edge");
        b.press(button);
        if cfg!(feature = "demo") {
            assert!(b.main.settings.is_none() && b.s.setup.as_ref().is_some_and(|x| x.browser == "edge"));
        }
        look(&mut b, |_| Link::Never, |_| true);
        b.press(button);
        assert!(b.main.settings == Some(Page::Browsers) && b.s.setup.is_none());
        let f = look(&mut b, |_| Link::Gone { open: true }, |_| true);
        assert!(said(&f, button) && !said(&f, "no longer has Swath"), "said once");
        let f = look(&mut b, |id| if id == "edge" { Link::Closed } else { Link::Never }, |_| true);
        assert!(!said(&f, button), "one is enough");
        // With a list there is no room for it.
        b.list = some();
        assert!(!said(&look(&mut b, |_| Link::Never, |_| true), button));
    }

    #[cfg(feature = "demo")]
    #[test]
    fn the_first_screen_does_what_the_window_does() {
        let pattern = Download { saved: false, state: State::Paused, ..file(1, "pattern.zip", State::Paused, None) };
        // With what the engine has, until these words are there.
        let until = |b: &mut Bench, words: &str| {
            for _ in 0..3000 {
                b.list = b.s.engine.snapshot().downloads.clone();
                if said(&b.draw(vec![]), words) {
                    return b.rest();
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            panic!("{words:?} does not come: {:#?}", b.draw(vec![]).said);
        };
        let paste = |b: &mut Bench, links: &str| _ = b.draw(vec![egui::Event::Paste(links.into())]);
        let mut b = Bench::new("box", vec![], true);
        b.s.engine.put(vec![pattern]);
        assert!(said(&until(&mut b, "No downloads yet"), "Button Some(\"Download\")"));

        paste(&mut b, "https://example.org/files/photo-library.zip");
        let f = until(&mut b, "2.1 GB, can be paused and resumed");
        assert!(said(&f, "Add a link") && said(&f, "Save in") && !said(&f, "No downloads yet"));
        assert!(!b.s.adding && b.s.add.links == "https://example.org/files/photo-library.zip", "pasted once, and no window");
        assert_eq!(b.s.engine.snapshot().downloads.len(), 2);
        // Esc drops what was asked for, and so does an empty box.
        b.key(Key::Escape, Modifiers::NONE);
        until(&mut b, "No downloads yet");
        assert_eq!(b.s.engine.snapshot().downloads.len(), 1);
        paste(&mut b, "https://example.org/a.zip");
        until(&mut b, "2.1 GB");
        b.key(Key::A, Modifiers::COMMAND);
        b.key(Key::Backspace, Modifiers::NONE);
        until(&mut b, "No downloads yet");
        assert_eq!(b.s.engine.snapshot().downloads.len(), 1);

        // "Add a link" gives the keyboard to the box.
        b.ctx.memory_mut(|m| m.stop_text_input());
        b.press("Add a link");
        assert!(!b.s.adding);
        assert!(b.ctx.text_edit_focused(), "{:?} {:?}", b.ctx.memory(|m| m.focused()), b.draw(vec![]).said);
        b.key(Key::Escape, Modifiers::NONE);

        // One of the links is dead: the others start, and this one goes on in the window.
        b.ctx.memory_mut(|m| m.stop_text_input());
        paste(&mut b, "https://example.org/a.zip\nhttps://example.org/missing.zip\nhttps://example.org/b.iso");
        until(&mut b, "missing.zip: The file is no longer on the server.");
        assert!(b.s.started.is_none());
        b.press("Download");
        let f = until(&mut b, "Pause all");
        assert!(said(&f, "a.zip") && said(&f, "b.iso") && !said(&f, "No downloads yet"));
        assert!(b.s.adding && b.s.add.links == "https://example.org/missing.zip");

        // Alone it opens the progress window, by Enter too.
        let again = |b: &mut Bench| {
            let pattern = b.s.engine.snapshot().downloads.iter().find(|d| d.id == 1).unwrap().clone();
            b.s.engine.put(vec![pattern]);
            (b.s.adding, b.s.add, b.s.started) = (false, Default::default(), None);
            until(b, "No downloads yet");
        };
        again(&mut b);
        paste(&mut b, "https://example.org/c.zip");
        until(&mut b, "2.1 GB");
        b.key(Key::Enter, Modifiers::NONE);
        until(&mut b, "Pause all");
        assert!(b.s.started.is_some() && !b.s.adding && b.s.add.links.is_empty());

        // A copied link comes by itself: no server hears of it, and a key that was on its way does nothing.
        again(&mut b);
        (b.s.add, b.s.adding) = (small::AddLink::offer("https://example.org/d.zip".into()), true);
        b.draw(vec![]);
        b.draw(vec![]);
        b.key(Key::Enter, Modifiers::NONE);
        let f = b.rest();
        assert!(!b.s.adding && said(&f, "From the clipboard") && b.s.engine.snapshot().downloads.len() == 1);
        b.rest();
        b.key(Key::Enter, Modifiers::NONE);
        until(&mut b, "Pause all");
        assert!(b.s.started.is_some());
    }

    #[test]
    fn nothing_overlaps_on_the_first_screen() {
        let one = "https://127.0.0.1:1/a.zip";
        let many = "https://127.0.0.1:1/a.zip\nhttps://127.0.0.1:1/b.zip\nnotalink";
        for (links, size) in ["", one, many].into_iter().flat_map(|l| [440.0, 480.0, 520.0, 620.0, 900.0].map(|h| (l, vec2(720.0, h)))) {
            let mut b = Bench::new("room", vec![], true);
            (b.size, b.front) = (size, true);
            // Only filled in, as after "Add a link": nobody is asked.
            (b.s.add.links, b.s.add.open) = (links.into(), true);
            b.answered();
            b.places.clear();
            let f = b.rest();
            let last = b.places[if links.is_empty() { "Paste several links to add them all at once." } else { "Save in" }];
            let title = b.places[if links.is_empty() { "No downloads yet" } else { "Add a link" }];
            assert!(title.top() >= 65.0 && last.bottom() <= size.y - 9.0, "{size:?} {title:?} {last:?}");
            match b.places.get("Connect your browser") {
                Some(r) => assert!(r.top() - last.bottom() >= 16.0 && r.bottom() <= size.y - 37.0, "{size:?} {r:?} {last:?}"),
                None => assert!(links == many && size.y < 500.0, "{size:?}"),
            }
            let words = said(&f, "Catches the downloads you click there.");
            assert!(!words || b.places["Connect your browser"].top() - last.bottom() >= 40.0, "the words go first");
            assert!(words || !links.is_empty() && size.y < 600.0, "{links:?} {size:?}");
        }
    }

    #[cfg(feature = "demo")]
    #[test]
    fn carrying_on_after_a_restart_is_a_choice_for_each_file() {
        let mut b = Bench::new("carry-on", some(), true);
        b.s.engine.put(some());
        let entry = here("Auto-resume after a power cut");
        let menu = |b: &mut Bench, name: &str| {
            let row = b.places.iter().find(|p| p.0.starts_with(name)).unwrap().1.center();
            let press = |pressed| egui::Event::PointerButton {
                pos: row,
                button: egui::PointerButton::Secondary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            let events = vec![egui::Event::PointerMoved(row), press(true), press(false)];
            b.draw(events);
            b.rest()
        };
        let on = format!("MenuItemCheckBox Some({entry:?}) None Some(True)");
        assert!(said(&menu(&mut b, "a.iso"), &on));
        b.press(entry);
        assert!(!said(&b.rest(), entry), "the menu closes");
        let now = b.s.engine.snapshot().downloads.iter().map(|d| d.carry_on).collect::<Vec<_>>();
        assert_eq!(now, [false, true, true, true]);

        b.list[0].carry_on = false;
        b.places.clear();
        b.draw(vec![]);
        assert!(said(&menu(&mut b, "a.iso"), &on.replace("True", "False")));
        b.press(entry);
        assert!(b.s.engine.snapshot().downloads[0].carry_on);

        b.places.clear();
        b.rest();
        let done = menu(&mut b, "photo-3.zip");
        assert!(said(&done, "Remove from list") && !said(&done, entry), "nothing is left to carry on");
    }

    #[test]
    fn a_file_that_stayed_says_why() {
        let mut b = Bench::new("refused", some(), true);
        let why = "Not deleted. The file has changed.";
        let refuse = |b: &mut Bench| {
            b.s.refused.wanted(&Command::Delete(3));
            b.s.refused.add(vec![(3, Why::Other("The file has changed.".into()))], Instant::now());
        };
        assert!(!said(&b.rest(), why));
        refuse(&mut b);
        assert!(said(&b.draw(vec![]), &format!("photo-3.zip. {why}")), "a screen reader gets it with the name");
        let still = b.rest();
        assert!(still.wait > Duration::from_secs(6) && still.wait <= Duration::from_secs(8), "drawn again when it ends: {:?}", still.wait);

        let row = b.main.view.rows.seen.iter().find(|s| s.0 == RowKey::Row(3, true)).unwrap().1;
        b.click(row.left() + 100.0, row.center().y);
        assert!(!said(&b.rest(), why), "gone after a click");
        refuse(&mut b);
        assert!(said(&b.rest(), why));
    }

    /// A download from a server that sends the file in one piece.
    #[cfg(feature = "demo")]
    fn in_one_piece(name: &str) -> Download {
        Download { can_resume: Some(false), size: Some(5_000_000_000), done: 4_900_000_000, ..file(1, name, State::Downloading, None) }
    }

    #[cfg(feature = "demo")]
    #[test]
    fn a_question_takes_no_click_at_first() {
        let mut b = Bench::new("early", vec![in_one_piece("early.iso")], true);
        b.s.engine.put(b.list.clone());
        b.look();
        let pause = b.places["Pause"].center();
        b.twice(pause);
        assert_eq!(b.main.view.ask, Some((1, Ask::Pause)), "the question is still there");
        assert_eq!(b.s.engine.snapshot().downloads[0].state, State::Downloading);
        // A little later the same button is meant.
        (0..18).for_each(|_| _ = b.draw(vec![]));
        b.press("Pause anyway");
        assert_eq!(b.s.engine.snapshot().downloads[0].state, State::Paused);

        // By the keyboard the safe answer comes first, so nothing has to wait.
        let mut b = Bench::new("early2", vec![in_one_piece("early.iso")], true);
        b.s.engine.put(b.list.clone());
        b.key(Key::ArrowDown, Modifiers::NONE);
        b.rest();
        b.key(Key::Space, Modifiers::NONE);
        assert!(b.main.view.ask.is_some());
        b.key(Key::Enter, Modifiers::NONE);
        b.draw(vec![]);
        assert!(b.main.view.ask.is_none() && b.s.engine.snapshot().downloads[0].state == State::Downloading);
    }

    #[cfg(feature = "demo")]
    #[test]
    fn a_row_that_finishes_takes_no_click_at_first() {
        let mut b = Bench::new("done", vec![Download { can_resume: Some(true), ..in_one_piece("late.exe") }], true);
        b.look();
        let pause = b.places["Pause"].center();
        b.draw(vec![egui::Event::PointerMoved(pause)]);
        b.rest();
        (b.list[0].state, b.list[0].finished) = (State::Finished, Some(now()));
        b.draw(vec![]);
        b.twice(pause);
        assert_eq!(Bench::opened("late.exe"), 0);

        // It finishes between the press and the release.
        let mut b = Bench::new("done2", vec![Download { can_resume: Some(true), ..in_one_piece("later.exe") }], true);
        b.look();
        let pause = b.places["Pause"].center();
        let press = |pressed| {
            let button = egui::PointerButton::Primary;
            vec![egui::Event::PointerButton { pos: pause, button, pressed, modifiers: Modifiers::NONE }]
        };
        b.draw(vec![egui::Event::PointerMoved(pause)]);
        b.draw(press(true));
        (b.list[0].state, b.list[0].finished) = (State::Finished, Some(now()));
        b.draw(vec![]);
        b.draw(press(false));
        b.draw(vec![]);
        assert_eq!(Bench::opened("later.exe"), 0);
    }

    #[cfg(feature = "demo")]
    #[test]
    fn a_double_click_in_the_menu_reaches_nothing_behind_it() {
        let list: Vec<_> = (1..12).map(|id| file(id, &format!("menu-{id}.exe"), State::Finished, Some(1_700_000_000 - id))).collect();
        for line in ["Copy link", "Remove from list", here("Delete file")] {
            let mut b = Bench::new("behind", list.clone(), true);
            b.s.engine.put(list.clone());
            b.menu("menu-1.exe");
            let p = b.places[line].center();
            b.twice(p);
            b.sync();
            b.rest();
            assert!(b.main.view.open.is_none() && b.main.view.menu.is_none(), "{line}");
            assert_eq!(b.main.view.ask.is_some(), line == here("Delete file"));
        }
        // The click that only closes a menu is not the first half of a double click.
        let mut b = Bench::new("behind2", list.clone(), true);
        b.menu("menu-1.exe");
        // Left of the menu.
        let p = pos2(300.0, b.places.iter().find(|p| p.0.starts_with("menu-8.exe")).unwrap().1.center().y);
        b.twice(p);
        b.rest();
        let opened = || (1..12).map(|n| Bench::opened(&format!("menu-{n}.exe"))).sum::<usize>();
        assert_eq!(opened(), 0);
        b.twice(p);
        assert_eq!(opened(), 1, "on the row itself it opens the file");
    }

    #[cfg(feature = "demo")]
    #[test]
    fn the_menu_closes_when_its_lines_change() {
        for (line, held) in ["Pause", "Move to another folder", "Copy link", here("Delete file")].into_iter().flat_map(|l| [(l, false), (l, true)]) {
            let running = Download { can_resume: Some(true), ..in_one_piece("change.exe") };
            let mut b = Bench::new("change", vec![running.clone()], true);
            b.menu("change.exe");
            let p = b.places[line].center();
            let press = |pressed| {
                let button = egui::PointerButton::Primary;
                vec![egui::Event::PointerButton { pos: p, button, pressed, modifiers: Modifiers::NONE }]
            };
            b.draw(vec![egui::Event::PointerMoved(p)]);
            // The words of the state may change as they like.
            b.list[0].state = State::Connecting;
            b.draw(vec![]);
            assert!(b.main.view.menu.is_some());
            if held {
                b.draw(press(true));
            }
            b.list = vec![Download { state: State::Finished, finished: Some(now()), ..running }];
            b.s.engine.put(b.list.clone());
            b.draw(vec![]);
            assert!(b.main.view.menu.is_none(), "{line}");
            if !held {
                b.draw(press(true));
            }
            b.draw(press(false));
            b.draw(vec![]);
            assert!(b.main.view.ask.is_none() && b.main.view.open.is_none(), "{line} {held}");
            assert!(Bench::opened("change.exe") == 0 && b.s.engine.snapshot().downloads.len() == 1, "{line} {held}");
        }
    }

    #[test]
    fn arrow_keys_walk_the_list() {
        let list: Vec<_> = (1..9).map(|id| file(id, &format!("photo-{id}.zip"), State::Finished, Some(1_700_000_000 - id))).collect();
        let mut b = Bench::new("arrows", list, true);
        let mut way = vec![];
        for key in [Key::ArrowDown, Key::ArrowDown, Key::ArrowDown, Key::ArrowUp, Key::ArrowDown, Key::End, Key::ArrowDown, Key::Home] {
            b.key(key, Modifiers::NONE);
            b.draw(vec![]);
            assert_eq!(b.ctx.memory(|m| m.focused()), b.main.view.selected.map(row_id));
            way.extend(b.main.view.selected);
        }
        assert_eq!(way, [1, 2, 3, 2, 3, 8, 8, 1]);
    }

    #[test]
    fn another_speed_counts_only_when_it_is_meant() {
        let range = "Write a number from 1 to 100,000.";
        for (typed, way, speed) in [
            ("7", "Enter", 7),
            ("7", "Tab", 7),
            // Below the menu, in the menu beside the field, and in the field itself.
            ("7", "elsewhere", 7),
            ("7", "Mbps", 7),
            ("7", "in the field", 100),
            ("7", "Escape", 100),
            ("7", "300 Mbps", 300),
            ("7", "Ctrl+F", 100),
            ("7", "left bar", 100),
            ("100000", "Enter", 100_000),
            ("0", "Enter", 100),
            ("1000000", "elsewhere", 100),
            ("0", "Escape", 100),
            ("", "elsewhere", 100),
        ] {
            let case = format!("{typed:?} {way}");
            let mut b = Bench::new("other", some(), true);
            b.s.change(|s| s.line_mbps = 100);
            b.main.settings = Some(Page::Speed);
            b.rest();
            b.press("Your internet speed");
            b.rest();
            b.look();
            let field = b.places["Another speed in Mbps"];
            b.click(field.center().x, field.center().y);
            b.draw(vec![egui::Event::Text(typed.into())]);
            assert_eq!(b.s.settings.line_mbps, 100, "typing alone changes nothing");
            match way {
                "Escape" => b.key(Key::Escape, Modifiers::NONE),
                "Enter" => b.key(Key::Enter, Modifiers::NONE),
                "Tab" => b.key(Key::Tab, Modifiers::NONE),
                "elsewhere" => _ = b.click(500.0, 600.0),
                "left bar" => _ = b.click(100.0, 450.0),
                "Mbps" => _ = b.click(field.right() + 40.0, field.center().y),
                "in the field" => _ = b.click(field.left() + 2.0, field.center().y),
                "Ctrl+F" => {
                    b.key(Key::F, kit::command());
                    assert!(b.main.settings.is_none());
                    b.rest();
                    b.main.settings = Some(Page::Speed);
                }
                line => _ = b.press(line),
            }
            b.rest();
            assert_eq!(b.s.settings.line_mbps, speed, "{case}");
            let wrong = ["0", "1000000"].contains(&typed) && way != "Escape";
            assert_eq!(said(&b.look(), range), wrong, "{case}");
            if way == "in the field" {
                b.key(Key::Escape, Modifiers::NONE);
                b.rest();
            }
            // Nothing is left over for the next time.
            b.main.settings = Some(Page::General);
            b.rest();
            b.main.settings = Some(Page::Speed);
            assert!(!said(&b.rest(), range), "{case}");
            b.press("Your internet speed");
            b.rest();
            b.click(500.0, 600.0);
            b.rest();
            assert_eq!(b.s.settings.line_mbps, speed, "{case}, later");
        }
    }

    #[test]
    fn a_slower_line_leaves_the_limit_as_it_was() {
        let mut b = Bench::new("line", some(), true);
        b.s.change(|s| (s.limit_on, s.limit_mbps, s.line_mbps) = (true, 100, 300));
        b.main.settings = Some(Page::Speed);
        for (line, shown) in [("50 Mbps", 50), ("300 Mbps", 100)] {
            b.rest();
            b.press("Your internet speed");
            b.rest();
            b.press(line);
            b.rest();
            assert_eq!(b.s.settings.limit_mbps, 100, "what the person has chosen");
            assert_eq!(b.s.settings.limit_now(0, 0), Some(shown * 125_000));
            let leaves = format!("Leaves {} Mbps", u64::from(b.s.settings.line_mbps) - shown);
            assert!(said(&b.look(), &format!("Some(\"{shown} Mbps\")")) && said(&b.look(), &leaves), "{line}");
        }
    }

    #[test]
    fn a_held_key_goes_on_in_a_number() {
        let mut b = Bench::new("number", some(), true);
        b.main.settings = Some(Page::Speed);
        b.rest();
        b.look();
        let more = b.places.iter().find(|p| p.0.starts_with("Downloads at the same time: more")).unwrap().1.center();
        let is_there = |b: &Bench| {
            let focus = b.ctx.memory(|m| m.focused()).and_then(|f| b.ctx.read_response(f));
            focus.is_some_and(|r| (r.rect.center() - more).length() < 1.0)
        };
        for _ in 0..60 {
            if is_there(&b) {
                break;
            }
            b.key(Key::Tab, Modifiers::NONE);
            b.draw(vec![]);
        }
        assert!(is_there(&b));
        let before = b.s.settings.max_active;
        for key in [Key::Space, Key::Enter] {
            for pressed in [true, true, true, false] {
                b.draw(vec![egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE }]);
            }
        }
        assert_eq!(b.s.settings.max_active, before + 6);
    }

    #[cfg(feature = "demo")]
    #[test]
    fn buttons_that_were_there_answer_at_once() {
        let running = Download { can_resume: Some(true), ..in_one_piece("quick.iso") };
        let mut b = Bench::new("quick", vec![running], true);
        b.s.engine.put(b.list.clone());
        for wanted in [State::Paused, State::Downloading, State::Paused] {
            let name = if wanted == State::Paused { "Pause" } else { "Resume" };
            b.press(name);
            b.sync();
            b.draw(vec![]);
            assert_eq!(b.list[0].state, wanted, "{name}");
        }
        // The same for the whole list, and for a tile and back.
        for wanted in [State::Downloading, State::Paused] {
            b.press(if wanted == State::Paused { "Pause all" } else { "Resume all" });
            b.sync();
            b.draw(vec![]);
            assert_eq!(b.list[0].state, wanted);
        }
        for (tile, filter) in [("Done, 0", Filter::Done), ("All, 1", Filter::All)] {
            b.press(tile);
            assert!(b.main.view.filter == filter, "{tile}");
        }
    }

    #[test]
    fn a_double_click_on_settings_chooses_no_theme() {
        let mut b = Bench::new("twice", some(), true);
        let theme = b.s.settings.theme;
        for (name, open) in [("Settings", true), ("Back to downloads", false)] {
            b.look();
            let p = b.places[name].center();
            for _ in 0..2 {
                b.click(p.x, p.y);
                (0..3).for_each(|_| _ = b.draw(vec![]));
            }
            assert_eq!(b.main.settings.is_some(), open, "{name}");
            assert!(b.s.settings.theme == theme && !b.s.adding, "{name}");
            b.rest();
        }
    }

    #[test]
    fn the_list_follows_a_renamed_folder() {
        let mut b = Bench::new("rename", vec![file(1, "song.mp3", State::Finished, Some(1_700_000_000))], true);
        b.press("Music, 1");
        b.main.settings = Some(Page::Folders);
        b.rest();
        b.press("Change Music");
        b.rest();
        b.press("Change name and types");
        b.rest();
        b.key(Key::A, Modifiers::COMMAND);
        b.draw(vec![egui::Event::Text("Songs".into())]);
        b.press("Save");
        b.rest();
        assert!(b.main.view.filter == Filter::Folder("Songs".into()));
        b.press("Back to downloads");
        b.rest();
        assert!(said(&b.look(), "song.mp3"));
        // A folder without a rule cannot be shown.
        b.s.change(|s| s.folders.retain(|f| f.name != "Songs"));
        b.rest();
        assert!(b.main.view.filter == Filter::All && said(&b.look(), "song.mp3"));
    }

    #[cfg(feature = "demo")]
    #[test]
    fn a_file_opens_once_for_one_wish() {
        let done = |id: Id| file(id, &format!("once-{id}.exe"), State::Finished, Some(1_700_000_000 - id));
        let mut b = Bench::new("once", vec![done(1), done(2), done(3)], true);
        b.s.engine.put(b.list.clone());
        let hold = |b: &mut Bench, key| {
            for _ in 0..20 {
                b.draw(vec![egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }]);
            }
            b.draw(vec![egui::Event::Key { key, physical_key: None, pressed: false, repeat: false, modifiers: Modifiers::NONE }]);
        };
        b.key(Key::ArrowDown, Modifiers::NONE);
        b.rest();
        hold(&mut b, Key::Enter);
        assert_eq!(Bench::opened("once-1.exe"), 1, "Enter held down on the row");
        // Tab goes to the first button of the row.
        b.key(Key::Tab, Modifiers::NONE);
        b.rest();
        let before = Bench::opened("once-1.exe");
        hold(&mut b, Key::Enter);
        assert!(Bench::opened("once-1.exe") <= before + 1, "and on a button");

        let mut b = Bench::new("once2", vec![done(1), done(2), done(3)], true);
        b.look();
        let row = b.places.iter().find(|p| p.0.starts_with("once-2.exe")).unwrap().1.center();
        b.draw(vec![egui::Event::PointerMoved(row)]);
        b.rest();
        b.look();
        let p = b.places["Open"].center();
        b.twice(p);
        assert_eq!(Bench::opened("once-2.exe"), 1, "a double click on Open");
        b.rest();
        b.click(p.x, p.y);
        assert_eq!(Bench::opened("once-2.exe"), 2, "and once more later");

        // Delete held down takes one file, not all of them.
        let mut b = Bench::new("once3", vec![done(1), done(2), done(3)], true);
        b.s.engine.put(b.list.clone());
        b.key(Key::ArrowDown, Modifiers::NONE);
        b.rest();
        for _ in 0..20 {
            b.draw(vec![egui::Event::Key { key: delete(), physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }]);
            b.sync();
        }
        assert_eq!(b.list.len(), 2);
    }

    #[cfg(feature = "demo")]
    #[test]
    fn the_row_menu_works_by_keyboard() {
        let at = |b: &mut Bench| {
            b.rest();
            b.look();
            let focus = b.ctx.memory(|m| m.focused()).and_then(|f| b.ctx.read_response(f)).map_or(Rect::NOTHING, |r| r.rect);
            b.places.iter().find(|p| (p.1.center() - focus.center()).length() < 2.0).map(|p| p.0.clone()).unwrap_or_default()
        };
        let list: Vec<_> = (1..4).map(|id| file(id, &format!("photo-{id}.zip"), State::Finished, Some(1_700_000_000 - id))).collect();
        let mut b = Bench::new("keys", list.clone(), true);
        b.s.engine.put(list);
        b.key(Key::ArrowDown, Modifiers::NONE);
        b.key(Key::ArrowDown, Modifiers::NONE);
        b.rest();
        b.key(Key::F10, Modifiers::SHIFT);
        assert_eq!(at(&mut b), "Open", "the first line");
        for next in [here("Show in folder"), "Move to another folder", "Copy file", "Copy link", "Remove from list"] {
            b.key(Key::ArrowDown, Modifiers::NONE);
            assert_eq!(at(&mut b), next);
        }
        b.key(Key::ArrowUp, Modifiers::NONE);
        assert_eq!(at(&mut b), "Copy link");
        b.key(Key::Escape, Modifiers::NONE);
        assert!(at(&mut b).starts_with("photo-2.zip") && b.main.view.menu.is_none(), "back on the row");
        // Opened by the mouse it has no line yet, and the arrows find it.
        b.menu("photo-2.zip");
        b.key(Key::ArrowDown, Modifiers::NONE);
        assert_eq!(at(&mut b), "Open");
        b.key(Key::ArrowUp, Modifiers::NONE);
        b.key(Key::ArrowUp, Modifiers::NONE);
        assert_eq!(at(&mut b), "Remove from list");
        b.key(Key::Enter, Modifiers::NONE);
        b.sync();
        assert!(at(&mut b).starts_with("photo-3.zip") && b.list.len() == 2, "the next row");
    }

    /// The menu names the keys, so they have to work while it is open.
    #[cfg(feature = "demo")]
    #[test]
    fn the_keys_in_the_row_menu_work() {
        let list: Vec<_> = (1..4).map(|id| file(id, &format!("photo-{id}.zip"), State::Finished, Some(1_700_000_000 - id))).collect();
        let mut b = Bench::new("menu-keys", list.clone(), true);
        b.s.engine.put(list);
        b.menu("photo-2.zip");
        assert!(b.main.view.menu.is_some());
        assert_eq!(b.main.selected(&b.ctx, &b.s.snapshot).map(|d| d.id), Some(2), "the menu at the top is about it too");
        let copied = b.draw(vec![Event::Copy]);
        assert_eq!(copied.copied.as_deref(), Some(&*b.list[1].url));
        b.rest();
        assert!(b.main.view.menu.is_none(), "done, so it closes");
        // To the recycle bin: with a question, and that one gets the keyboard.
        b.menu("photo-2.zip");
        b.key(delete(), if kit::is_mac() { Modifiers::ALT | Modifiers::COMMAND } else { Modifiers::SHIFT });
        b.rest();
        assert_eq!((b.main.view.ask, b.main.view.menu.is_none()), (Some((2, Ask::Recycle)), true));
        b.key(Key::Escape, Modifiers::NONE);
        // Off the list, from the menu at the top of a Mac's screen this time.
        b.menu("photo-2.zip");
        b.main.act(&b.ctx, &b.s, Act::Remove);
        b.sync();
        b.rest();
        assert!(b.main.view.menu.is_none() && b.list.iter().map(|d| d.id).eq([1, 3]));
        b.menu("photo-3.zip");
        b.key(delete(), Modifiers::NONE);
        b.sync();
        assert!(b.list.iter().map(|d| d.id).eq([1]));
    }

    #[cfg(feature = "demo")]
    #[test]
    fn the_keyboard_goes_on_to_the_next_row() {
        let mut list: Vec<_> = (1..6).map(|id| file(id, &format!("photo-{id}.zip"), State::Finished, Some(1_700_000_000 - id))).collect();
        list.push(Download { done: 50, ..file(6, "half.iso", State::Paused, None) });
        let mut b = Bench::new("next", list.clone(), true);
        b.s.engine.put(list);
        let at = |b: &mut Bench| {
            b.sync();
            b.rest();
            let focus = b.ctx.memory(|m| m.focused());
            b.list.iter().find(|d| Some(row_id(d.id)) == focus).map(|d| d.id)
        };
        // The unfinished one stands above the finished ones.
        (0..4).for_each(|_| b.key(Key::ArrowDown, Modifiers::NONE));
        assert_eq!(at(&mut b), Some(3));
        b.key(delete(), Modifiers::NONE);
        assert_eq!(at(&mut b), Some(4), "the one below");
        b.key(Key::ArrowDown, Modifiers::NONE);
        b.key(delete(), Modifiers::NONE);
        assert_eq!(at(&mut b), Some(4), "at the end the one above");
        // Also after a question.
        b.key(Key::Home, Modifiers::NONE);
        b.key(delete(), Modifiers::NONE);
        assert_eq!(at(&mut b), None, "the question has it");
        b.key(Key::Enter, Modifiers::NONE);
        assert_eq!(at(&mut b), Some(6), "kept, and the keyboard is back");
        b.key(delete(), Modifiers::NONE);
        b.rest();
        b.press("Remove and delete");
        assert_eq!(at(&mut b), Some(1));
    }

    #[test]
    fn the_menu_bar_is_about_the_row_with_the_keyboard() {
        let mut b = Bench::new("bar", some(), true);
        let row = |b: &Bench| b.main.selected(&b.ctx, &b.s.snapshot).map(|d| d.id);
        assert_eq!(row(&b), None);
        b.key(Key::ArrowDown, Modifiers::NONE);
        b.rest();
        assert_eq!(row(&b), Some(1));
        b.main.act(&b.ctx, &b.s, Act::Trash);
        b.rest();
        assert_eq!((row(&b), b.main.view.ask), (None, Some((1, Ask::Remove))), "the question comes first");
        b.key(Key::Escape, Modifiers::NONE);
        b.key(Key::ArrowDown, Modifiers::NONE);
        b.rest();
        assert!(row(&b).is_some());
        // Somebody types, or looks at something else.
        b.main.find();
        b.rest();
        assert!(b.ctx.text_edit_focused() && row(&b).is_none());
        b.main.settings = Some(Page::General);
        b.rest();
        assert_eq!(row(&b), None);
    }

    #[test]
    fn a_long_list_stays_quick() {
        let all = |n: Id| (1..n).map(|id| file(id, &format!("photo-{id}.zip"), State::Finished, Some(1_700_000_000 - id))).collect::<Vec<_>>();
        let mut b = Bench::new("long", all(1001), true);
        let time = |b: &mut Bench| {
            let start = std::time::Instant::now();
            (0..10).for_each(|_| _ = b.draw(vec![]));
            start.elapsed() / 10
        };
        let still = time(&mut b);
        b.list = all(1002);
        let moving = time(&mut b);
        // Without optimisation; the finished program is many times faster.
        assert!(still < Duration::from_millis(60) && moving < Duration::from_millis(60), "{still:?} {moving:?}");
        println!("1,000 rows: {still:?} still, {moving:?} moving");
    }
}
