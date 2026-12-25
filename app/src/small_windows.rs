//! Content of the small windows. shell.rs opens and places them.
use crate::{
    feedback::{self, Step as Went, Topic},
    kit::{self, Font, Kind, icon, motion},
    main_window::way_on,
    shared::{Engine, Shared},
    win,
    words::{self, here, here_with},
};
use eframe::egui::{
    Align2, Color32, ColorImage, Context, CursorIcon, Event, EventFilter, FocusDirection, Frame, Id as UiId, Key, KeyboardShortcut, Modifiers, PointerButton,
    Popup, PopupCloseBehavior, RawInput, Rect, RectAlign, Response, RichText, Role, ScrollArea, Sense, Shape, Stroke, StrokeKind, TextBuffer, TextEdit, TextFormat, Tooltip, Ui, UiBuilder, Vec2,
    ViewportCommand, ViewportEvent, ViewportId, WidgetInfo,
    epaint::{ClippedShape, RectShape, RoundedRect, tessellator::path::rounded_rectangle},
    pos2,
    text::LayoutJob,
    vec2,
};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};
use swath_core::*;

pub const WIDTH: f32 = 420.0;
/// Clicks and keys meant for another program must not answer a window that has only just appeared.
const DEAF: f64 = 0.5;
/// The keys that press a button or close a window. Each answers once, however long it is held.
const ANSWERS: [Key; 4] = [Key::Enter, Key::Space, Key::Escape, Key::F4];

/// How a window looks while something else comes into it. shell.rs does this to the real one.
#[derive(Clone)]
pub struct Look {
    /// 0: not to be seen, 1: solid.
    pub solid: f32,
    /// A still picture of how it was, behind it, and how solid that is.
    pub cover: Option<(Arc<ColorImage>, f32)>,
}

/// Something else comes into an open window. Each new size stops a window for some 30 ms, so it cannot grow
/// smoothly. It takes its new size at once instead, while only a still picture of it is on the screen.
#[derive(Default)]
enum Turn {
    #[default]
    Rest,
    /// The next frame takes the first step.
    Starts,
    /// The old content stands still, and the window is asked for its picture, since then.
    Still(f64, Arc<Mutex<Option<Arc<ColorImage>>>>),
    /// The old content fades, since then. The picture is behind the window already, without that content.
    Leaves(f64, Option<Arc<ColorImage>>),
    /// The window gets its new size behind the picture, since then.
    Sizes(f64, Option<Arc<ColorImage>>),
    /// The new content comes, since then. The picture stays until the window is solid.
    Comes(f64, Option<Arc<ColorImage>>),
}

/// When a small window last changed its content.
static TURNED: Mutex<Option<Instant>> = Mutex::new(None);

/// A frame of the main window would make a small window stand still in the middle of its change.
pub fn is_turning() -> bool {
    TURNED.lock().unwrap().is_some_and(|t| t.elapsed() < Duration::from_millis(100))
}

/// Seconds that the picture or the new size may take. After that it goes on without.
const LATE: f64 = 0.15;

/// A small window from the moment it opens or shows something else: it is deaf at first, and it moves.
#[derive(Default)]
struct Guard {
    since: f64,
    hidden: bool,
    /// Time of the last frame.
    frame: f64,
    /// What it shows, and what it showed before, for as long as that fades.
    picture: Vec<ClippedShape>,
    before: Vec<ClippedShape>,
    turn: Turn,
    /// Its height goes from one to the other, from this time on.
    height: (f32, f32, f64),
    /// The keys that are down, and those of them that went down before what is here now came.
    down: Vec<Key>,
    held: Vec<Key>,
    /// Letters came, and no answer since then.
    typed: bool,
}

impl Guard {
    /// True while the window is too new to be answered. `hidden`: it is not on the screen yet.
    fn is_deaf(&mut self, now: f64, hidden: bool) -> bool {
        // Showing the window takes a moment, so the clock starts with the first frame after that.
        if std::mem::replace(&mut self.hidden, hidden) || hidden {
            self.since = now;
            self.before.clear();
            self.turn = Turn::Rest;
            self.held.clone_from(&self.down);
        }
        // What this frame reads came at some moment after the last one.
        std::mem::replace(&mut self.frame, now) - self.since < DEAF
    }

    /// Takes out of `input` what was not meant for what is here now. `is_down`: whether a key is down at this moment.
    /// `question`: nothing can be typed here, so whoever types means another program, and so does the key after that.
    fn hear(&mut self, input: &mut RawInput, deaf: bool, question: bool, is_down: impl Fn(Key) -> bool) {
        input.events.retain(|e| match e {
            // The first that a window hears of a key that went down in another one is a repeat.
            Event::WindowFocused(on) => {
                self.down = ANSWERS.into_iter().filter(|k| *on && is_down(*k)).collect();
                self.held.clone_from(&self.down);
                self.typed = false;
                true
            }
            Event::Key { key, pressed: true, .. } => {
                let again = self.down.contains(key);
                if !again {
                    self.down.push(*key);
                }
                let elsewhere = question && self.typed && ANSWERS.contains(key);
                if elsewhere {
                    // A space can stand between two words.
                    self.typed = *key == Key::Space;
                }
                if (deaf || elsewhere) && !self.held.contains(key) {
                    self.held.push(*key);
                }
                !self.held.contains(key) && !(again && ANSWERS.contains(key))
            }
            Event::Key { key, .. } => {
                self.down.retain(|k| k != key);
                self.held.retain(|k| k != key);
                true
            }
            Event::Text(t) => {
                self.typed |= !t.trim().is_empty();
                !deaf
            }
            Event::PointerButton { .. } => {
                self.typed &= deaf;
                !deaf
            }
            Event::Paste(_) => !deaf,
            _ => true,
        });
        if (deaf || self.held.contains(&Key::F4)) && let Some(v) = input.viewports.get_mut(&input.viewport_id) {
            v.events.retain(|e| *e != ViewportEvent::Close);
        }
    }

    fn is_new(&self) -> bool {
        self.frame - self.since < DEAF
    }

    /// Something else comes into the same window.
    fn renew(&mut self, now: f64) {
        self.since = now;
        self.before = std::mem::take(&mut self.picture);
        self.turn = if self.before.is_empty() { Turn::Rest } else { Turn::Starts };
        self.held.clone_from(&self.down);
    }

    /// When the content that is here now began to come. Later than any time while that has not begun.
    fn comes(&self) -> f64 {
        match self.turn {
            Turn::Rest => self.since,
            Turn::Comes(at, _) => at,
            _ => f64::INFINITY,
        }
    }

    /// The frame of a small window with its motion: new content rises a little when the window opens.
    /// Later it comes when the old has gone, because words on top of other words look broken.
    /// For `tools` and the answer see `kit::small_window`.
    fn window(&mut self, ui: &mut Ui, from: &str, tools: &[(&str, &str)], close: &str, add: impl FnOnce(&mut Ui)) -> Option<usize> {
        let t = kit::progress(ui.ctx(), self.comes(), motion::TURN);
        kit::small_window(ui, from, tools, close, |ui| {
            let gone = match self.turn {
                Turn::Starts | Turn::Still(..) => 0.0,
                Turn::Leaves(at, _) => kit::progress(ui.ctx(), at, motion::LEAVE),
                _ => 1.0,
            };
            if gone < 1.0 {
                kit::paint_again(ui.painter(), &self.before, Vec2::ZERO, ui.max_rect().expand(16.0), 1.0 - gone);
            }
            self.picture = kit::picture(ui, |ui| kit::come_in(ui, t, vec2(0.0, 8.0), add));
            self.fit(ui, kit::colors(ui.ctx()).canvas);
        })
    }

    /// One step further, and how the window looks then. `needs` and `shown`: its height in points. `inside`: where
    /// all its content is, and the colour below that.
    fn turn(&mut self, ctx: &Context, needs: f32, shown: f32, now: f64, inside: (Rect, Color32)) {
        *TURNED.lock().unwrap() = Some(Instant::now());
        let fits = (needs - shown).abs() < 1.0;
        let resize = || ctx.send_viewport_cmd(ViewportCommand::InnerSize(vec2(WIDTH, needs)));
        self.turn = match std::mem::take(&mut self.turn) {
            Turn::Starts if kit::seconds(ctx, 1.0) == 0.0 => Turn::Comes(now, None),
            Turn::Starts if fits => Turn::Leaves(now, None),
            Turn::Starts => {
                let here = Arc::new(Mutex::new(None));
                let (there, scale) = (here.clone(), ctx.pixels_per_point());
                ctx.request_screenshot(move |image| *there.lock().unwrap() = Some(without(&image, inside.0 * scale, inside.1)));
                Turn::Still(now, here)
            }
            Turn::Still(at, picture) => match picture.lock().unwrap().take() {
                None if now - at < LATE => Turn::Still(at, picture.clone()),
                image => Turn::Leaves(now, image),
            },
            Turn::Leaves(at, image) if now - at < f64::from(motion::LEAVE) => Turn::Leaves(at, image),
            Turn::Leaves(_, _) if fits => Turn::Comes(now, None),
            Turn::Leaves(_, image) => {
                resize();
                Turn::Sizes(now, image)
            }
            Turn::Sizes(at, image) if !fits && now - at < LATE => Turn::Sizes(at, image),
            Turn::Sizes(_, image) => Turn::Comes(now, image),
            // As long as anything in it may move.
            Turn::Comes(at, image) if now - at < 0.6 => Turn::Comes(at, image),
            _ => Turn::Rest,
        };
        let look = match &self.turn {
            Turn::Leaves(_, Some(i)) => Look { solid: 1.0, cover: Some((i.clone(), 1.0)) },
            Turn::Sizes(_, Some(i)) => Look { solid: 0.0, cover: Some((i.clone(), 1.0)) },
            Turn::Comes(at, Some(i)) => {
                let solid = kit::progress(ctx, *at, motion::SOLID);
                // Behind a smaller window its lower edge is still to be seen.
                let left = 1.0 - kit::progress(ctx, *at + f64::from(motion::SOLID), motion::LEAVE);
                Look { solid, cover: (left > 0.0).then(|| (i.clone(), left)) }
            }
            _ => Look { solid: 1.0, cover: None },
        };
        let id = look_id(ctx.viewport_id());
        ctx.data_mut(|d| d.insert_temp(id, look));
    }

    /// Gives the window the height of its content.
    fn fit(&mut self, ui: &Ui, below: Color32) {
        let (ctx, shown) = (ui.ctx(), ui.ctx().content_rect().height());
        let (needs, now) = ((ui.min_rect().bottom() + 25.0).round(), ui.input(|i| i.time));
        let id = UiId::unique(("height", ctx.viewport_id()));
        ctx.data_mut(|d| d.insert_temp(id, needs));
        if !matches!(self.turn, Turn::Rest) {
            // The canvas as it still is, without its round corners.
            let canvas = Rect::from_min_max(ui.max_rect().min - Vec2::splat(16.0), pos2(ui.max_rect().right() + 16.0, shown - 9.0));
            self.turn(ctx, needs, shown, now, (canvas.shrink(10.0), below));
        }
        if !matches!(self.turn, Turn::Rest | Turn::Comes(..)) {
            ctx.request_repaint();
            self.height = (needs, needs, now);
            return;
        }
        if self.hidden || self.height.1 == 0.0 {
            self.height = (needs, needs, now);
        } else if self.height.1 != needs {
            self.height = (shown, needs, now);
        }
        let (from, to, start) = self.height;
        let height = (from + (to - from) * kit::progress(ctx, start, motion::TURN)).round();
        if (height - shown).abs() >= 1.0 {
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(vec2(WIDTH, height)));
        }
    }

    /// Asks for a frame at the end of it, or the first click after a quiet time would count as early.
    fn wake(&self, ctx: &Context, now: f64) {
        let left = DEAF - (now - self.since);
        if left > 0.0 {
            ctx.request_repaint_after(Duration::from_secs_f64(left));
        }
    }
}

// The pop-up for downloads

/// How long a file that is almost here may take to go from Save straight to the check mark.
const MOMENT: Duration = Duration::from_millis(1500);

/// One window shows one card at a time: the countdown, else the oldest question, else the download
/// the person said yes to last, else the last finished file.
#[derive(Default)]
pub struct Cards {
    /// Downloads that wait for "where to save".
    asks: VecDeque<Id>,
    answered: usize,
    answer: Answer,
    running: Option<Running>,
    finished: Option<Download>,
    copy: CopyButton,
    /// When the computer goes to sleep or shuts down.
    pub power: Option<Instant>,
    /// There is a tray icon to go to.
    pub has_tray: bool,
    /// The window has to open again: what it shows now has nothing to do with what it showed before,
    /// and it may be minimised or on the other monitor.
    pub anew: bool,
    shown: Option<Card>,
    guard: Guard,
    /// Another card has come, and nothing in it has the keyboard yet.
    fresh: bool,
    /// Deleted here, and still in the list: the engine hears of it a moment later.
    deleted: Vec<Id>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Card {
    Power,
    Ask(Id),
    Running(Id),
    Finished(Id),
}

/// The download whose progress has the window.
struct Running {
    id: Id,
    /// Not on the screen before: a small file is complete by then.
    from: Instant,
    /// Sent to the tray icon, so there is no window.
    in_tray: bool,
    /// Cancel was pressed; "delete what has arrived?" is on screen.
    sure: bool,
}

/// What the person has chosen so far in a capture window.
#[derive(Default)]
pub struct Answer {
    dir: Option<PathBuf>,
    always: bool,
    /// The quality of a video. The engine follows a moment later.
    choice: Option<usize>,
    /// Save was pressed.
    go: bool,
    /// Saved, and so close to complete that the window waits for the check mark, until then.
    saved: Option<Instant>,
}

/// What a card wants to happen to its window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    Stay,
    /// Answered or closed.
    Close,
    /// Save was pressed. True: the file is only moments away.
    Saved(bool),
    /// The download is deleted.
    Cancelled,
    ToTray,
}

impl Cards {
    fn top(&self) -> Option<Card> {
        let ask = || self.asks.front().map(|id| Card::Ask(*id));
        let running = self.running.as_ref().filter(|r| !r.in_tray);
        let on = || running.filter(|r| r.from <= Instant::now()).map(|r| Card::Running(r.id));
        let finished = || self.finished.as_ref().filter(|_| running.is_none()).map(|d| Card::Finished(d.id));
        self.power.map(|_| Card::Power).or_else(ask).or_else(on).or_else(finished)
    }

    pub fn is_open(&self) -> bool {
        self.top().is_some()
    }

    /// The card on top is progress: an ordinary window, not above the others.
    pub fn is_progress(&self) -> bool {
        matches!(self.top(), Some(Card::Running(_)))
    }

    /// The finished file that the window is about.
    pub fn news(&self) -> Option<&Download> {
        self.finished.as_ref().filter(|_| matches!(self.top(), Some(Card::Finished(_))))
    }

    /// The download that the window stands for, also while it is minimised or in the tray.
    pub fn running(&self) -> Option<Id> {
        self.running.as_ref().map(|r| r.id)
    }

    pub fn in_tray(&self) -> bool {
        self.running.as_ref().is_some_and(|r| r.in_tray)
    }

    /// Time until a window that waits a moment opens.
    pub fn opens_in(&self) -> Option<Duration> {
        let left = self.running.as_ref()?.from.saturating_duration_since(Instant::now());
        (!left.is_zero()).then_some(left)
    }

    /// Brings the window back from the tray. False: it was not there.
    pub fn bring_back(&mut self) -> bool {
        let back = self.running.as_mut().is_some_and(|r| std::mem::take(&mut r.in_tray));
        // As in `finish`.
        self.finished.take_if(|_| back);
        back
    }

    /// `minimised`: the window is, with an older question in it.
    pub fn ask(&mut self, id: Id, minimised: bool) {
        // An older notice does not come back after this: "Download finished" would read like the answer.
        self.finished = None;
        if !self.asks.contains(&id) {
            self.anew |= self.asks.is_empty() || minimised;
            self.asks.push_back(id);
        }
    }

    /// The person said yes to this one, so it gets the window. It opens after `wait`.
    pub fn run(&mut self, id: Id, wait: Duration) {
        self.finished = None;
        self.running = Some(Running { id, from: Instant::now() + wait, in_tray: false, sure: false });
    }

    /// The same for a download that had no window until now.
    pub fn run_new(&mut self, id: Id) {
        self.run(id, Duration::from_millis(500));
    }

    /// A download is complete. `tell`: the person wants to hear about it. `seen`: the window is open
    /// and not minimised. `in_main`: the main window is in front and shows it.
    pub fn finish(&mut self, d: &Download, tell: bool, seen: bool, in_main: bool) {
        if self.is_deleted(d.id) {
            return;
        }
        let own = self.running() == Some(d.id);
        let on_top = seen && matches!(self.top(), Some(Card::Ask(id) | Card::Running(id)) if id == d.id);
        if own {
            self.running = None;
            if self.asks.front() == Some(&d.id) {
                self.next();
            }
        }
        // The window is for a newer download, and after that this would be old news. The list has it.
        let taken = self.running.as_ref().is_some_and(|r| !r.in_tray);
        if !taken && (on_top || tell && (own || !in_main)) {
            // Also for news while an older one is minimised.
            self.anew |= !seen;
            self.finished = Some(d.clone());
            self.copy = CopyButton::default();
        }
    }

    /// The person has deleted it here, and the engine has not done so yet.
    pub fn is_deleted(&self, id: Id) -> bool {
        self.deleted.contains(&id)
    }

    /// Drops what is about downloads that have gone or were answered somewhere else.
    pub fn tidy(&mut self, list: &[Download]) {
        let waits = self.answer.saved.is_some();
        let front = self.asks.front().copied();
        self.asks.retain(|id| list.iter().any(|d| d.id == *id && (!d.saved || waits && front == Some(*id))));
        if self.asks.front().copied() != front {
            self.answer = Answer::default();
        }
        self.running.take_if(|r| list.iter().all(|d| d.id != r.id || d.state == State::Finished));
        self.deleted.retain(|id| list.iter().any(|d| d.id == *id));
    }

    fn next(&mut self) {
        // As in `ask`, for a file that was complete while the question was open.
        self.finished = None;
        self.asks.pop_front();
        self.answered = if self.asks.is_empty() { 0 } else { self.answered + 1 };
        self.answer = Answer::default();
    }

    /// Notices a new card on top.
    fn notice(&mut self, now: f64) {
        let top = self.top();
        if self.shown != top {
            self.shown = top;
            self.fresh = true;
            self.guard.renew(now);
        }
    }

    /// True while the card is too new to be clicked. `hidden`: the window is not on the screen yet.
    pub fn is_deaf(&mut self, now: f64, hidden: bool) -> bool {
        self.notice(now);
        self.guard.is_deaf(now, hidden)
    }

    /// Before every frame: what the person did, without what was not meant for this card.
    pub fn hear(&mut self, input: &mut RawInput, hidden: bool) {
        let deaf = self.is_deaf(input.time.unwrap_or(0.0), hidden);
        let question = matches!(self.top(), Some(Card::Ask(_)));
        self.guard.hear(input, deaf, question, win::is_down);
    }

    /// Nobody waits for the card on top, so a click in its first moment is for the window below.
    pub fn lets_through(&self) -> bool {
        !matches!(self.top(), Some(Card::Ask(_))) && self.guard.is_new()
    }

    /// The card on top wants an answer, or is news. `tell`: the person wants to hear about finished files.
    pub fn is_urgent(&self, tell: bool) -> bool {
        match self.top() {
            Some(Card::Power | Card::Ask(_)) => true,
            Some(Card::Finished(_)) => tell,
            Some(Card::Running(_)) | None => false,
        }
    }

    pub fn show(&mut self, ui: &mut Ui, s: &mut Shared) {
        let now = ui.input(|i| i.time);
        self.notice(now);
        if std::mem::take(&mut self.fresh) {
            // The buttons of two questions are the same to egui, and Cancel would keep the keyboard.
            ui.memory_mut(|m| m.focused().into_iter().for_each(|f| m.surrender_focus(f)));
            Popup::close_all(ui.ctx());
        }
        self.guard.wake(ui.ctx(), now);
        let closed = ui.input(|i| i.viewport().close_requested());
        let find = |id: Id, s: &Shared| s.snapshot.downloads.iter().find(|d| d.id == id).cloned();
        match self.top() {
            Some(Card::Power) => {
                if !power(ui, self.power.as_mut().unwrap(), &mut self.guard, s) || closed {
                    self.power = None;
                }
            }
            Some(Card::Ask(id)) => {
                let Some(d) = find(id, s) else { return self.next() };
                let all = self.answered + self.asks.len();
                let from = match all {
                    1 => format!("from {}", d.host),
                    _ => format!("from {}, {} of {all}", d.host, self.answered + 1),
                };
                match capture(ui, &d, &from, &mut self.answer, &mut self.guard, s) {
                    Step::Saved(soon) => {
                        self.run(id, Duration::ZERO);
                        if soon {
                            self.answer.saved = Some(Instant::now() + MOMENT);
                        } else {
                            self.next();
                        }
                    }
                    done @ (Step::Close | Step::Cancelled) => {
                        if done == Step::Cancelled {
                            self.deleted.push(id);
                        }
                        // Closed after Save: the download carries on without its window.
                        self.running.take_if(|r| r.id == id);
                        self.next();
                    }
                    _ if self.answer.saved.is_some_and(|t| t <= Instant::now()) => self.next(),
                    _ => {}
                }
            }
            Some(Card::Running(id)) => {
                let (Some(d), Some(r)) = (find(id, s), &mut self.running) else { return self.running = None };
                match progress(ui, &d, &mut r.sure, self.has_tray, &mut self.guard, s) {
                    Step::Stay | Step::Saved(_) => {}
                    Step::Close => self.running = None,
                    Step::Cancelled => {
                        (self.running, self.finished) = (None, None);
                        self.deleted.push(id);
                    }
                    Step::ToTray => r.in_tray = true,
                }
            }
            Some(Card::Finished(_)) => {
                let d = self.finished.clone().unwrap();
                let open = finished(ui, &d, &mut self.copy, &mut self.guard, s);
                // It stays until the person closes it, or until the window is needed for something else.
                if !open || closed {
                    self.finished = None;
                }
            }
            None => {}
        }
        if self.top() != self.shown {
            // Another card can be another kind of window, and that is up to the main window's frame.
            ui.ctx().request_repaint();
            ui.ctx().request_repaint_of(ViewportId::ROOT);
        }
    }
}

/// Shown when a browser hands over a download that waits for an answer.
/// The download may be running already, or be complete. The person asked that nothing here says so:
/// the setting "Start before I press Save" is the place for that.
fn capture(ui: &mut Ui, d: &Download, from: &str, a: &mut Answer, g: &mut Guard, s: &mut Shared) -> Step {
    let (mut enter, esc) = keys(ui);
    let mut step = Step::Stay;
    let mut cancel = esc || ui.input(|i| i.viewport().close_requested());
    let video = !d.choices.is_empty();
    if let Some(until) = a.saved {
        ui.ctx().request_repaint_after(until.saturating_duration_since(Instant::now()));
    }
    let closed = g.window(ui, from, &[], "Close", |ui| {
        ui.spacing_mut().item_spacing = vec2(8.0, 14.0);
        // One scope, so that an open menu or the keyboard focus below survives a new line in here.
        ui.scope(|ui| {
            let size = a.choice.and_then(|n| d.choices.get(n)).map_or(d.size, |q| q.size);
            file(ui, &d.name, &size.map_or("Size unknown".into(), words::size), words::symbol(s.settings.folder_for(&d.name)));
            if video {
                enter |= qualities(ui, d, a, s);
            }
            if matches!(d.state, State::Failed(_) | State::Retrying { .. }) {
                trouble(ui, d, s);
            }
        });
        let mut dir = a.dir.clone().unwrap_or_else(|| d.dir.clone());
        if save_in(ui, &mut dir, None, s) {
            a.dir = Some(dir.clone());
        }
        let ext = Path::new(&d.name).extension().map(|e| e.to_string_lossy().to_lowercase());
        if let Some(e) = ext.as_ref().filter(|_| !video && s.settings.sort_into_folders) {
            kit::checkbox(ui, &mut a.always, &format!("Always save .{e} files here"));
        }
        ui.add_enabled_ui(a.saved.is_none(), |ui| {
            let (no, yes) = if video {
                let [no, yes] = buttons(ui, "Cancel", ["Download"], [true], Kind::Main);
                (no, yes)
            } else {
                // Later is a pause, and a server that sends the file in one piece cannot carry on after it.
                let [no, later, yes] = buttons(ui, "Cancel", ["Later", "Save"], [!words::starts_over(d), true], Kind::Main);
                if no_pause(later).clicked() {
                    s.send(Command::Later { id: d.id, dir: dir.clone() });
                    step = Step::Close;
                }
                (no, yes)
            };
            a.go |= yes.clicked() || enter;
            cancel |= no.clicked();
        });
        // Another quality can have another folder, so the engine's answer to `Choose` comes first.
        if a.go && a.saved.is_none() && !cancel && a.choice.is_none_or(|n| n == d.choice) {
            if let Some(e) = ext.filter(|_| a.always) {
                s.change(|set| always_here(set, &e, &dir));
            }
            s.send(Command::Save { id: d.id, dir, name: None });
            if d.state == State::Paused {
                // "Pause all" was for what the person knew of.
                s.send(Command::Resume(d.id));
            }
            let all_here = d.state == State::Checking && d.size.is_none_or(|t| d.done >= t);
            // The speed is per second.
            let soon = d.state == State::Downloading && d.size.is_some_and(|t| t.saturating_sub(d.done) < d.speed);
            step = Step::Saved(all_here || soon);
        }
    });
    match step {
        _ if !cancel && closed.is_none() => step,
        // It was saved.
        Step::Saved(_) => Step::Close,
        _ if a.saved.is_some() => Step::Close,
        // The person asked for this: no question, and nothing is left of the file.
        _ => {
            s.send(Command::Cancel(d.id));
            Step::Cancelled
        }
    }
}

/// Why it does not go on.
fn trouble(ui: &mut Ui, d: &Download, s: &Shared) {
    let c = kit::colors(ui.ctx());
    if let State::Retrying { .. } = d.state {
        ui.ctx().request_repaint_after(Duration::from_secs(1));
    }
    let color = if let State::Failed(_) = d.state { c.failed } else { c.waiting };
    kit::text(ui, &words::state(d, &s.settings), Font::Body, color);
}

fn no_pause(r: Response) -> Response {
    kit::show_tip(Tooltip::for_disabled(&r), "This server can't pause. It would start again from zero.");
    r
}

/// The same window after Save or Download. `sure`: Cancel was pressed once.
fn progress(ui: &mut Ui, d: &Download, sure: &mut bool, has_tray: bool, g: &mut Guard, s: &mut Shared) -> Step {
    let c = kit::colors(ui.ctx());
    // "Stop and delete" comes to where Cancel was, and "Paste new link" to where Pause was.
    let settle = |ui: &Ui, now: &'static str, time: f64| {
        let all = ui.min_rect();
        kit::settle(ui, UiId::unique(("buttons", d.id)), now, all.with_min_y(all.bottom() - 36.0), time);
    };
    let (_, esc) = keys(ui);
    let mut step = Step::Stay;
    let tools = [(icon::TO_TRAY, here("Minimise to tray")), (icon::MINIMISE, "Minimise")];
    let tools = if has_tray { &tools[..] } else { &tools[1..] };
    let goes_on = !matches!(d.state, State::Paused | State::Failed(_));
    let close = if goes_on { "Close. The download goes on." } else { "Close" };
    let pressed = g.window(ui, &format!("from {}", d.host), tools, close, |ui| {
        ui.spacing_mut().item_spacing = vec2(8.0, 14.0);
        ui.scope(|ui| {
            file(ui, &d.name, &words::progress(d.done, d.size), words::symbol(s.settings.folder_for(&d.name)));
            kit::parts_bar(ui, 370.0, 8.0, &parts(d), c.moss);
            match d.state {
                State::Failed(_) | State::Retrying { .. } => trouble(ui, d, s),
                _ => numbers(ui, d, s),
            }
            if *sure {
                let what = format!("Stop and delete the {} received so far?", words::size(d.done));
                kit::text(ui, &what, Font::Body, c.text);
            }
        });
        if *sure {
            let [keep, delete] = ui
                .horizontal(|ui| {
                    let keep = kit::button(ui, "Keep downloading", Kind::Quiet, false);
                    let [delete] = at_right(ui, [("Stop and delete", Kind::Main, true)]);
                    [keep, delete]
                })
                .inner;
            settle(ui, "Stop and delete", kit::QUESTION);
            // The safe answer has the keyboard.
            if ui.memory(|m| m.focused()).is_none() {
                keep.request_focus();
            }
            if keep.clicked() || esc {
                *sure = false;
                // Or the next Enter would press Cancel, which takes this place.
                keep.surrender_focus();
            } else if delete.clicked() {
                s.send(Command::Cancel(d.id));
                step = Step::Cancelled;
            }
            return;
        }
        let runs = matches!(d.state, State::Connecting | State::Downloading | State::Checking);
        let (label, new_link) = if runs { ("Pause", false) } else { way_on(d) };
        let [cancel, go] = ui
            .horizontal(|ui| {
                auto_resume(ui, d, s);
                let go = !runs || words::can_pause(d);
                at_right(ui, [("Cancel", Kind::Quiet, true), (label, Kind::Tone, go)])
            })
            .inner;
        settle(ui, if label == "Resume" { "Pause" } else { label }, kit::SETTLE);
        let go = if words::starts_over(d) { no_pause(go) } else { go };
        if go.clicked() && new_link {
            s.new_link = Some(d.id);
            step = Step::Close;
        } else if go.clicked() {
            s.send(if runs { Command::Pause(d.id) } else { Command::Resume(d.id) });
        }
        if cancel.clicked() && d.done > 0 {
            *sure = true;
            cancel.surrender_focus();
        } else if cancel.clicked() {
            s.send(Command::Cancel(d.id));
            step = Step::Cancelled;
        }
        if esc {
            step = Step::Close;
        }
    });
    match pressed.map(|n| if n == 0 { icon::CLOSE } else { tools[n - 1].0 }) {
        Some(icon::TO_TRAY) => Step::ToTray,
        Some(icon::CLOSE) => Step::Close,
        _ if ui.input(|i| i.viewport().close_requested()) => Step::Close,
        Some(_) => {
            ui.ctx().send_viewport_cmd(ViewportCommand::Minimized(true));
            step
        }
        None => step,
    }
}

/// Whether it goes on by itself after a power cut. Label and switch are one control, as high as the buttons.
fn auto_resume(ui: &mut Ui, d: &Download, s: &Shared) {
    let c = kit::colors(ui.ctx());
    let label = kit::galley(ui, "Auto-resume", Font::Caption, c.text_2, f32::INFINITY, false);
    let (rect, r) = ui.allocate_exact_size(vec2(label.size().x.ceil() + 48.0, 36.0), Sense::click());
    ui.painter().galley(pos2(rect.left(), rect.center().y - label.size().y / 2.0), label, c.text_2);

    // The engine follows a moment later.
    let id = UiId::unique(("carry on", d.id));
    let mut on = ui.data(|m| m.get_temp(id)).unwrap_or(d.carry_on);
    if on == d.carry_on {
        ui.data_mut(|m| m.remove::<bool>(id));
    }
    let at = Rect::from_center_size(pos2(rect.right() - 20.0, rect.center().y), vec2(40.0, 22.0));
    let r = kit::switch(ui, r, at, &mut on, "Auto-resume after a power cut");
    if r.changed() {
        ui.data_mut(|m| m.insert_temp(id, on));
        s.send(Command::CarryOn { id: d.id, on });
    }

    let hint = if on { "Goes on by itself after a power cut or restart" } else { "Stays paused after a power cut or restart" };
    kit::describe(&r, hint);
    let mut tip = Tooltip::for_widget(&r).gap(3.0);
    tip.popup = tip.popup.open(r.has_focus() || Tooltip::should_show_tooltip(&r, true)).align(RectAlign::TOP_START);
    kit::show_tip(tip, hint);
}

fn parts(d: &Download) -> Vec<(f32, f32)> {
    let share = |a: u64, b: u64| if b == 0 { 0.0 } else { a as f32 / b as f32 };
    match d.size {
        Some(total) if !d.parts.is_empty() => {
            d.parts.iter().map(|p| (share(p.end - p.start, total), share(p.done, p.end - p.start))).collect()
        }
        size => vec![(1.0, share(d.done, size.unwrap_or(0)))],
    }
}

/// "9%      34.8 MB/s   About 3 min left"
fn numbers(ui: &mut Ui, d: &Download, s: &Shared) {
    let c = kit::colors(ui.ctx());
    let (row, r) = ui.allocate_exact_size(vec2(370.0, 20.0), Sense::hover());
    let mut all = match &d.state {
        State::Downloading => words::percent(d).map_or(String::new(), |p| format!("{p}%")),
        State::Waiting => "Waiting, next in line".into(),
        _ => words::state(d, &s.settings),
    };
    kit::put(ui, row.min, Align2::LEFT_TOP, &all, Font::Body, c.text);
    if d.state == State::Downloading {
        // Not known in the first seconds. Its place is kept, so that the speed does not jump.
        let (left, color) = d.eta_secs.map_or((60, Color32::TRANSPARENT), |t| (t, c.text_2));
        let (left, speed) = (words::time_left(left), words::speed(d.speed, s.settings.speed_unit));
        let at = kit::put(ui, row.right_top(), Align2::RIGHT_TOP, &left, Font::Body, color).left_top() - vec2(12.0, 0.0);
        kit::put(ui, at, Align2::RIGHT_TOP, &speed, Font::BodyStrong, c.text);
        all += &format!(", {speed}");
        if d.eta_secs.is_some() {
            all += &format!(", {left}");
        }
    }
    r.widget_info(|| WidgetInfo::labeled(Role::Label, true, &all));
}

fn quality(n: usize) -> UiId {
    UiId::unique(("quality", n))
}

/// The qualities of a video, best first. Up and Down choose; true when Enter was pressed on one.
fn qualities(ui: &mut Ui, d: &Download, a: &mut Answer, s: &Shared) -> bool {
    let c = kit::colors(ui.ctx());
    let before = a.choice.unwrap_or(d.choice);
    let mut now = before;
    let focus = ui.memory(|m| m.focused());
    let on_row = focus.is_some_and(|f| (0..d.choices.len()).any(|n| f == quality(n)));
    let mut moved = false;
    if a.saved.is_none() && (focus.is_none() || on_row) && !Popup::is_any_open(ui.ctx()) {
        let presses = |key| ui.input_mut(|i| i.count_and_consume_key(Modifiers::NONE, key));
        let (down, up) = (presses(Key::ArrowDown), presses(Key::ArrowUp));
        moved = down + up > 0;
        now = (now + down).saturating_sub(up).min(d.choices.len() - 1);
    }
    let enter = on_row && ui.input(|i| i.modifiers.is_none() && i.key_pressed(Key::Enter));
    ui.add_enabled_ui(a.saved.is_none(), |ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        // shortcut: more than eight scroll without a hint, add one when a site has that many.
        ScrollArea::vertical().max_height(8.0 * 38.0).show(ui, |ui| {
            let top = ui.cursor().min;
            let place = |n: usize| Rect::from_min_size(top + vec2(0.0, 38.0 * n as f32), vec2(370.0, 36.0));
            let fills: Vec<_> = d.choices.iter().map(|_| ui.painter().add(Shape::Noop)).collect();
            kit::slide(ui, UiId::unique("quality"), Some(now), top, place, 8.0, c.canvas_tone);
            for (n, q) in d.choices.iter().enumerate() {
                let (rect, _) = ui.allocate_exact_size(vec2(370.0, 36.0), Sense::hover());
                // Tab stops once in the list, at the chosen one.
                let r = ui.interact(rect, quality(n), if n == now { Sense::click() } else { Sense::CLICK });
                let size = q.size.map(words::size).unwrap_or_default();
                r.widget_info(|| WidgetInfo::selected(Role::RadioButton, ui.is_enabled(), n == now, format!("{} {size}", q.label)));
                if r.clicked() {
                    now = n;
                }
                let on = n == now;
                if on && moved {
                    r.request_focus();
                    // egui would move on to the next control.
                    ui.memory_mut(|m| m.move_focus(FocusDirection::None));
                    r.scroll_to_me(None);
                }
                if r.has_focus() {
                    ui.memory_mut(|m| m.set_focus_lock_filter(r.id, EventFilter { vertical_arrows: true, ..Default::default() }));
                }
                ui.painter().set(fills[n], RectShape::filled(rect, 8.0, kit::hover(ui, &r, c.canvas)));
                kit::radio(ui, &r, rect.left_center() + vec2(20.0, 0.0), on);
                let end = kit::put(ui, rect.right_center() - vec2(12.0, 0.0), Align2::RIGHT_CENTER, &size, Font::Caption, kit::ink_2(ui, &r));
                let font = if on { Font::BodyStrong } else { Font::Body };
                let g = kit::galley(ui, &q.label, font, c.text, end.left() - rect.left() - 52.0, true);
                ui.painter().galley(rect.min + vec2(40.0, 8.0), g, c.text);
                kit::focus_ring(ui, &r, rect.shrink(3.0), 5.0);
            }
        });
    });
    if now != before {
        a.choice = Some(now);
        s.send(Command::Choose { id: d.id, choice: now });
    }
    enter
}

/// "Copy", which copies the file itself.
#[derive(Default)]
pub struct CopyButton {
    /// The answer comes from another thread.
    answer: Option<mpsc::Receiver<win::Copying>>,
    last: Option<(win::Copying, f64)>,
    pressed: f64,
}

impl CopyButton {
    /// Seconds that it says "Copied".
    const SAYS: f64 = 1.5;

    /// The file to copy was not there.
    fn is_gone(&self) -> bool {
        matches!(self.last, Some((win::Copying::Gone, _)))
    }

    /// Symbol and text at this time.
    fn face(&mut self, now: f64) -> (&'static str, &'static str) {
        if let Some(how) = self.answer.as_ref().and_then(|a| a.try_recv().ok()) {
            (self.answer, self.last) = (None, Some((how, now)));
        }
        match self.last {
            Some((win::Copying::Done, at)) if now - at < Self::SAYS => (icon::DONE, "Copied"),
            // No room for a symbol next to these words.
            Some((win::Copying::Locked, _)) => ("", "Try again"),
            _ => (icon::COPY, "Copy"),
        }
    }

    fn press(&mut self, now: f64, copy: impl FnOnce() -> mpsc::Receiver<win::Copying>) {
        self.pressed = now;
        if self.answer.is_none() {
            (self.answer, self.last) = (Some(copy()), None);
        }
    }
}

/// The same window after the file is complete.
fn finished(ui: &mut Ui, d: &Download, copy: &mut CopyButton, g: &mut Guard, s: &Shared) -> bool {
    let c = kit::colors(ui.ctx());
    let mut open = !keys(ui).1;
    let drawn = kit::progress(ui.ctx(), g.comes(), 0.5);
    let pressed = g.window(ui, &format!("from {}", d.host), &[(icon::MINIMISE, "Minimise")], "Close", |ui| {
        ui.spacing_mut().item_spacing = vec2(8.0, 0.0);
        ui.vertical_centered(|ui| {
            ui.add_space(12.0);
            let (circle, r) = ui.allocate_exact_size(Vec2::splat(64.0), Sense::hover());
            r.widget_info(|| WidgetInfo::labeled(Role::Image, true, "Finished"));
            check(ui, circle, drawn);
            ui.add_space(16.0);
            kit::text(ui, "Download finished", Font::Title, c.text);
            ui.add_space(6.0);
            kit::text_cut(ui, &d.name, Font::BodyStrong, c.text, 370.0);
            ui.add_space(6.0);
            let to = words::folder(d, &s.settings);
            let about = format!("{} in {}, saved in {to}", words::size(d.done), words::took(d.active_secs));
            let (about, color) = if copy.is_gone() { (win::GONE, c.failed) } else { (&*about, c.text_2) };
            kit::text_cut(ui, about, Font::Caption, color, 370.0);
        });
        ui.add_space(22.0);
        ui.horizontal(|ui| {
            let button = |ui: &mut Ui, glyph, label, kind, width| {
                kit::button_with(ui, glyph, label, kind, Font::BodyStrong, vec2(width, 40.0)).clicked()
            };
            if button(ui, icon::OPEN_FOLDER, here("Show in folder"), Kind::Tone, 152.0) {
                win::show_in_folder(&d.path());
                open = false;
            }
            let now = ui.input(|i| i.time);
            let (glyph, label) = copy.face(now);
            if button(ui, glyph, label, Kind::Tone, 96.0) {
                let (ctx, here) = (ui.ctx().clone(), ui.ctx().viewport_id());
                copy.press(now, || win::copy_file(&d.path(), move || ctx.request_repaint_of(here)));
            }
            if label == "Copied" {
                ui.ctx().request_repaint_after(Duration::from_millis(100));
            }
            if button(ui, "", "Open", Kind::Main, 106.0) {
                win::open(&d.path());
                open = false;
            }
        });
    });
    if pressed == Some(1) {
        ui.ctx().send_viewport_cmd(ViewportCommand::Minimized(true));
    }
    open && pressed != Some(0)
}

/// The minute before the computer sleeps or shuts down.
fn power(ui: &mut Ui, at: &mut Instant, g: &mut Guard, s: &Shared) -> bool {
    let c = kit::colors(ui.ctx());
    let (enter, esc) = keys(ui);
    let left = at.saturating_duration_since(Instant::now()).as_secs_f32().ceil() as u32;
    let (what, now) = match s.settings.when_done {
        WhenDone::ShutDown => ("shuts down", "Shut down now"),
        _ => ("goes to sleep", "Sleep now"),
    };
    let mut open = !(enter || esc);
    ui.ctx().request_repaint_after(Duration::from_millis(250));
    let closed = g.window(ui, "", &[], "Close", |ui| {
        ui.spacing_mut().item_spacing = vec2(8.0, 14.0);
        kit::text(ui, "All downloads are done", Font::Title, c.text);
        kit::text(ui, &format!("The computer {what} in {left} s."), Font::Body, c.text);
        let [go, stay] = buttons(ui, now, ["Keep it on"], [true], Kind::Main);
        if go.clicked() {
            *at = Instant::now();
        }
        open &= !stay.clicked();
    });
    open && closed.is_none()
}

// Connect a browser

/// What the person has done in the setup window. `Shared::setup` says what it is about.
#[derive(Default)]
pub struct Setup {
    guard: Guard,
    /// It shows the check mark.
    done: bool,
    /// What Connect copied, and what the button in the window did.
    first: CopyButton,
    again: CopyButton,
    /// They pull at the piece for the browser.
    pub pulls: bool,
    /// They have let go of it, which only Windows has noticed.
    pub let_go: bool,
    /// They still have it in the hand. Only the Mac has to ask when that is over.
    pub drags: bool,
}

impl Setup {
    pub fn hear(&mut self, input: &mut RawInput, hidden: bool) {
        let deaf = self.guard.is_deaf(input.time.unwrap_or(0.0), hidden);
        self.guard.hear(input, deaf, false, win::is_down);
    }
}

/// The pop-up "What's new".
#[derive(Default)]
pub struct News {
    guard: Guard,
}

impl News {
    pub fn hear(&mut self, input: &mut RawInput, hidden: bool) {
        let deaf = self.guard.is_deaf(input.time.unwrap_or(0.0), hidden);
        self.guard.hear(input, deaf, false, win::is_down);
    }
}

/// What changed in the version to come, or in the one that has just come. False when it closes.
pub fn news(ui: &mut Ui, w: &mut News, s: &mut Shared) -> bool {
    let Some(r) = s.updates.about().cloned() else { return false };
    let c = kit::colors(ui.ctx());
    w.guard.wake(ui.ctx(), ui.input(|i| i.time));
    let (enter, esc) = keys(ui);
    let mut open = !esc && !ui.input(|i| i.viewport().close_requested());
    let new = s.updates.available().is_some();
    let closed = w.guard.window(ui, &format!("Version {}", r.version), &[], "Close", |ui| {
        ui.spacing_mut().item_spacing = vec2(8.0, 10.0);
        kit::text(ui, "What's new", Font::Title, c.text);
        if r.notes.is_empty() {
            kit::text(ui, "Small improvements.", Font::Body, c.text);
        }
        for note in &r.notes {
            let g = kit::galley(ui, note, Font::Body, c.text, 350.0, false);
            let (rect, r) = ui.allocate_exact_size(vec2(370.0, g.size().y), Sense::hover());
            r.widget_info(|| WidgetInfo::labeled(Role::Label, true, note));
            ui.painter().circle_filled(rect.min + vec2(3.0, 10.0), 3.0, c.moss);
            ui.painter().galley(rect.min + vec2(18.0, 0.0), g, c.text);
        }
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            if !new {
                let [done] = at_right(ui, [("Done", Kind::Main, true)]);
                open &= !(done.clicked() || enter);
                return;
            }
            let [no, yes] = at_right(ui, [("Not now", Kind::Tone, true), ("Update now", Kind::Main, true)]);
            if yes.clicked() || enter {
                s.updates.install(&s.engine, ui.ctx());
                s.updates.page = true;
                open = false;
            }
            open &= !no.clicked();
        });
    });
    open && closed.is_none()
}

/// The window for a problem or an idea. What is in it is in `Shared::feedback`.
#[derive(Default)]
pub struct Feedback {
    guard: Guard,
    /// It has had its first frame.
    shown: bool,
    /// It says thank you, since then.
    thanks: Option<f64>,
}

impl Feedback {
    pub fn hear(&mut self, input: &mut RawInput, hidden: bool) {
        let deaf = self.guard.is_deaf(input.time.unwrap_or(0.0), hidden);
        self.guard.hear(input, deaf, false, win::is_down);
    }
}

/// False when it closes.
pub fn feedback(ui: &mut Ui, w: &mut Feedback, s: &mut Shared) -> bool {
    let now = ui.input(|i| i.time);
    let text = UiId::unique("feedback");
    s.feedback.follow();
    if w.thanks.is_none() && matches!(s.feedback.step, Went::Sent(..)) {
        w.thanks = Some(now);
        w.guard.renew(now);
        ui.memory_mut(|m| m.focused().into_iter().for_each(|f| m.surrender_focus(f)));
    }
    if !std::mem::replace(&mut w.shown, true) {
        ui.memory_mut(|m| m.request_focus(text));
    }
    w.guard.wake(ui.ctx(), now);
    let (enter, esc) = keys(ui);
    let mut open = !esc && !ui.input(|i| i.viewport().close_requested());
    let from = if s.feedback.topic == Topic::Idea { "Suggest an idea" } else { "Report a problem" };
    let drawn = kit::progress(ui.ctx(), w.guard.comes() + 0.1, 0.3);
    let closed = w.guard.window(ui, from, &[], "Close", |ui| {
        open &= match s.feedback.step.clone() {
            Went::Sent(number, url) => !thank_you(ui, number, &url, s.feedback.topic, drawn) && !enter,
            _ => write(ui, text, s),
        };
    });
    open && closed.is_none()
}

/// False: Cancel was pressed while nothing was on its way.
fn write(ui: &mut Ui, id: UiId, s: &mut Shared) -> bool {
    let c = kit::colors(ui.ctx());
    let f = &mut s.feedback;
    let sending = f.step == Went::Sending;
    ui.spacing_mut().item_spacing = vec2(8.0, 14.0);
    kit::text(ui, if f.topic == Topic::Idea { "What do you miss?" } else { "What went wrong?" }, Font::Title, c.text);
    ui.add_enabled_ui(!sending, |ui| text_box(ui, id, &mut f.text));

    let images: Vec<_> = ui.input(|i| i.events.iter().filter_map(|e| if let Event::PasteImage(p) = e { Some(p.clone()) } else { None }).collect());
    images.iter().for_each(|p| f.paste(p, win::local_time(now()).1));
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 8.0;
        let mut out = None;
        for (i, a) in f.files.iter().enumerate() {
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 38.0), Sense::hover());
            let (row, end) = rect.split_left_right_at_x(rect.right() - 40.0);
            let (about, color) = a.wrong.as_ref().map_or((words::size(a.size), c.text_2), |w| (w.clone(), c.failed));
            let symbol = if a.video { icon::VIDEO } else { icon::IMAGE };
            file_in(&mut ui.new_child(UiBuilder::new().id_salt(("file", i)).max_rect(row)), &a.name, &about, symbol, color);
            if !sending {
                let end = Rect::from_center_size(end.center() + vec2(4.0, 0.0), Vec2::splat(32.0));
                let mut end = ui.new_child(UiBuilder::new().id_salt(("take out", i)).max_rect(end));
                out = kit::icon_button(&mut end, icon::CLOSE, &format!("Take out {}", a.name)).clicked().then_some(i).or(out);
            }
        }
        out.map(|i| f.files.remove(i));
        if f.has_room() {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                let label = if f.files.is_empty() { "Add a picture or video" } else { "Add another" };
                let size = vec2(button_width(ui, label) + 20.0, 36.0);
                if kit::button_with(ui, icon::ATTACH, label, Kind::Tone, Font::BodyStrong, size).clicked()
                    && let Some(p) = win::pick_file("Pictures and videos", &feedback::endings())
                {
                    f.add(&p);
                }
                if f.files.is_empty() {
                    kit::text(ui, here("Or press Ctrl+V"), Font::Caption, c.text_2);
                }
            });
        }
    });

    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 4.0;
        match &f.step {
            Went::Sending => {
                let (done, all) = f.progress();
                if all > 0 {
                    let share = kit::glide(ui.ctx(), id.with("share"), done as f32 / all as f32, 0.4);
                    kit::parts_bar(ui, ui.available_width(), 6.0, &[(1.0, share)], c.moss);
                    ui.add_space(4.0);
                }
                let how = if all > 0 && done < all { format!("Sending, {}", words::progress(done, Some(all))) } else { "Sending".into() };
                kit::text(ui, &how, Font::Caption, c.text_2);
                ui.ctx().request_repaint_after(Duration::from_millis(100));
            }
            Went::Failed(why) => _ = kit::text(ui, why, Font::Caption, c.failed),
            _ => {
                kit::text(ui, "Your words are public on GitHub. Your files are not.", Font::Caption, c.text_2);
                kit::text(ui, here("Swath adds its version and that of Windows, nothing else."), Font::Caption, c.text_2);
            }
        }
    });
    let label = if matches!(f.step, Went::Failed(_)) { "Try again" } else { "Send" };
    let [cancel, go] = buttons(ui, "Cancel", [label], [f.is_ready()], Kind::Main);
    if go.clicked() {
        f.send(&s.engine, ui.ctx());
    }
    if cancel.clicked() && sending {
        f.cancel();
        return true;
    }
    !cancel.clicked()
}

/// Several lines, and Enter begins a new one.
fn text_box(ui: &mut Ui, id: UiId, text: &mut String) {
    const LINE: f32 = 19.0;
    let c = kit::colors(ui.ctx());
    let (rect, back) = ui.allocate_exact_size(vec2(ui.available_width(), 96.0), Sense::CLICK);
    if back.on_hover_cursor(CursorIcon::Text).clicked() {
        ui.memory_mut(|m| m.request_focus(id));
    }
    ui.painter().rect_filled(rect, 8.0, c.canvas_tone);
    let mut inside = ui.new_child(UiBuilder::new().max_rect(rect.shrink2(vec2(12.0, 10.0))));
    let r = ScrollArea::vertical().auto_shrink(false).min_scrolled_height(76.0).show(&mut inside, |ui| {
        // The font of a Mac puts lines closer together than Segoe UI does.
        let mut lay_out = |ui: &Ui, s: &dyn TextBuffer, width: f32| {
            let look = TextFormat { line_height: Some(LINE), ..TextFormat::simple(Font::Body.id(), c.text) };
            let mut job = LayoutJob::single_section(s.as_str().to_owned(), look);
            job.wrap.max_width = width;
            ui.painter().layout_job(job)
        };
        let edit = TextEdit::multiline(text)
            .id(id)
            .frame(Frame::NONE)
            .layouter(&mut lay_out)
            .hint_text(RichText::new("Write it in your own words.").font(Font::Body.id()).line_height(Some(LINE)).color(c.text_2))
            .char_limit(feedback::LETTERS)
            .desired_rows(3)
            .desired_width(f32::INFINITY);
        ui.add(edit).accessible_name("Your words")
    });
    if r.inner.has_focus() {
        ui.painter().rect_stroke(rect, 8.0, Stroke::new(2.0, c.text), StrokeKind::Inside);
    }
}

/// True when Done was pressed.
fn thank_you(ui: &mut Ui, number: u64, url: &str, topic: Topic, drawn: f32) -> bool {
    let c = kit::colors(ui.ctx());
    ui.spacing_mut().item_spacing = vec2(8.0, 0.0);
    ui.vertical_centered(|ui| {
        ui.add_space(12.0);
        let (circle, r) = ui.allocate_exact_size(Vec2::splat(36.0), Sense::hover());
        r.widget_info(|| WidgetInfo::labeled(Role::Image, true, "Sent"));
        check(ui, circle, drawn);
        ui.add_space(8.0);
        kit::text(ui, "Thank you", Font::Title, c.text);
        ui.add_space(8.0);
        let (list, end) = if topic == Topic::Idea { ("ideas", "when it is done") } else { ("problems", "when it is fixed") };
        kit::text(ui, &format!("Number {number} on the list of {list}."), Font::Caption, c.text_2);
        kit::text(ui, &format!("You can see there {end}."), Font::Caption, c.text_2);
        ui.add_space(24.0);
    });
    ui.horizontal(|ui| {
        let [see, done] = at_right(ui, [("See it on GitHub", Kind::Tone, true), ("Done", Kind::Main, true)]);
        if see.clicked() {
            win::browse(url);
        }
        done.clicked()
    })
    .inner
}

/// The steps that no program can do for the person, and then the news that it worked.
pub fn setup(ui: &mut Ui, w: &mut Setup, s: &mut Shared) -> bool {
    let Some(x) = &mut s.setup else { return false };
    let (c, now) = (kit::colors(ui.ctx()), ui.input(|i| i.time));
    let copy = |b: &mut CopyButton, ui: &Ui, text: &str| {
        let (ctx, here) = (ui.ctx().clone(), ui.ctx().viewport_id());
        b.press(now, || win::copy_text(text, move || ctx.request_repaint_of(here)));
    };
    if std::mem::take(&mut x.fresh) {
        *w = Setup { guard: std::mem::take(&mut w.guard), ..Setup::default() };
        w.guard.renew(now);
        copy(&mut w.first, ui, &x.paste);
    }
    if std::mem::replace(&mut w.done, x.connected) != x.connected {
        w.guard.renew(now);
    }
    w.guard.wake(ui.ctx(), now);
    let Setup { guard, first, again, pulls, .. } = w;
    first.face(now);
    let Some(&Browser { name, firefox, .. }) = browser(x.browser) else { return false };
    let (enter, esc) = keys(ui);
    let mut open = !esc && !ui.input(|i| i.viewport().close_requested());
    let drawn = kit::progress(ui.ctx(), guard.comes(), 0.4);
    let title = format!("Connect {name}");
    let closed = guard.window(ui, &title, &[], "Close", |ui| {
        if x.connected {
            open &= !(enter | connected(ui, name, !firefox, drawn));
            return;
        }
        ui.spacing_mut().item_spacing = vec2(12.0, 16.0);
        kit::text(ui, &title, Font::Title, c.text);
        let failed = matches!(first.last, Some((win::Copying::Locked, _)));
        if firefox {
            step(ui, 1, "Press Load Temporary Add-on", &format!("{name} shows the button on the page that just opened."), |_| ());
            let is_there = !failed || matches!(again.last, Some((win::Copying::Done, _)));
            let how = if is_there { "The file name is copied." } else { "Press Copy again first. The clipboard was busy." };
            step(ui, 2, here("Paste, then press Enter"), how, |_| ());
        } else {
            // The folder takes the place of the address.
            let how = if failed || again.pressed > 0.0 {
                here_with("Type {} in {}, then press Enter.", &[&x.paste, name])
            } else {
                here_with("In {}, press Ctrl+V, then Enter. The address is copied.", &[name])
            };
            step(ui, 1, "Open the extensions page", &how, |_| ());
            let how = match x.browser {
                // A window narrower than about 1000 px hides the left side of that page.
                "edge" => "The switch is at the bottom left, or in the page's menu.",
                _ => "The switch is at the top right of that page.",
            };
            step(ui, 2, "Turn on Developer mode", how, |_| ());
            let how = match x.browser {
                // Nobody writes what Opera says there.
                "opera" | "opera-gx" => "Let go in the middle of that page.".into(),
                _ => format!("Let go when {name} says \"Drop to install\"."),
            };
            step(ui, 3, "Drag this onto the page", &how, |ui| {
                ui.add_space(8.0);
                *pulls = piece(ui, &format!("Swath for {name}"));
            });
        }
        let (line, _) = ui.allocate_exact_size(vec2(370.0, 1.0), Sense::hover());
        ui.painter().rect_filled(line, 0.0, c.line);
        ui.horizontal_top(|ui| {
            let (about, label, text, width) = if firefox {
                (format!("{name} forgets Swath when it closes. Then connect it again."), "Copy again", x.paste.clone(), 100.0)
            } else {
                let about = here_with("Cannot drag? Press Load unpacked in {}, then paste the folder.", &[name]);
                (about, "Copy folder", x.folder.display().to_string(), 103.0)
            };
            let left = 370.0 - 12.0 - width;
            ui.allocate_ui(vec2(left, 32.0), |ui| {
                ui.set_min_width(left);
                kit::text(ui, &about, Font::Caption, c.text_2);
            });
            let (glyph, label) = match again.face(now) {
                (_, "Copy") => ("", label),
                face => face,
            };
            if kit::button_with(ui, glyph, label, Kind::Tone, Font::BodyStrong, vec2(width, 32.0)).clicked() {
                copy(again, ui, &text);
            }
            if label == "Copied" {
                ui.ctx().request_repaint_after(Duration::from_millis(100));
            }
        });
    });
    open && closed.is_none()
}

/// A number in a circle, what to do, and a line about how.
fn step(ui: &mut Ui, n: usize, what: &str, how: &str, more: impl FnOnce(&mut Ui)) {
    let c = kit::colors(ui.ctx());
    ui.horizontal_top(|ui| {
        let (circle, _) = ui.allocate_exact_size(Vec2::splat(24.0), Sense::hover());
        ui.painter().circle_filled(circle.center(), 12.0, c.text);
        kit::put(ui, circle.center(), Align2::CENTER_CENTER, &n.to_string(), Font::CaptionStrong, c.canvas);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            kit::text(ui, what, Font::BodyStrong, c.text);
            kit::text(ui, how, Font::Caption, c.text_2);
            more(ui);
        });
    });
}

/// The extension as a thing to drag. True when the person has begun to pull.
fn piece(ui: &mut Ui, label: &str) -> bool {
    let c = kit::colors(ui.ctx());
    // Not for the keyboard, which has "Copy folder".
    let (rect, r) = ui.allocate_exact_size(vec2(334.0, 48.0), Sense::CLICK | Sense::DRAG);
    r.widget_info(|| WidgetInfo::labeled(Role::Label, true, format!("{label}. Drag it with the mouse.")));
    if r.is_pointer_button_down_on() {
        // Nothing else follows in this `ui`.
        ui.multiply_opacity(0.7);
    }
    let mut edge = vec![];
    rounded_rectangle(&mut edge, RoundedRect::new(rect.shrink(0.5), 9.5));
    edge.extend(edge.first().copied());
    ui.painter().rect_filled(rect, 10.0, c.raised);
    ui.painter().extend(Shape::dashed_line(&edge, Stroke::new(1.0, c.outline), 4.0, 4.0));
    kit::put(ui, rect.left_center() + vec2(23.0, 0.0), Align2::CENTER_CENTER, icon::PIECE, Font::Icon, c.text);
    kit::put(ui, rect.left_center() + vec2(43.0, 0.0), Align2::LEFT_CENTER, label, Font::BodyStrong, c.text);
    kit::put(ui, rect.right_center() - vec2(23.0, 0.0), Align2::CENTER_CENTER, icon::GRIP, Font::Icon, c.text_2);
    r.on_hover_cursor(CursorIcon::PointingHand).drag_started_by(PointerButton::Primary)
}

/// True when Done was pressed. `chromium`: it runs an extension from a folder in Developer mode only.
fn connected(ui: &mut Ui, name: &str, chromium: bool, drawn: f32) -> bool {
    let c = kit::colors(ui.ctx());
    ui.spacing_mut().item_spacing.y = 0.0;
    ui.vertical_centered(|ui| {
        ui.add_space(16.0);
        let (circle, r) = ui.allocate_exact_size(Vec2::splat(64.0), Sense::hover());
        r.widget_info(|| WidgetInfo::labeled(Role::Image, true, "Connected"));
        check(ui, circle, drawn);
        ui.add_space(18.0);
        kit::text(ui, &format!("{name} is connected"), Font::Title, c.text);
        ui.add_space(8.0);
        kit::text(ui, &format!("Click any download in {name}. Swath opens by itself."), Font::Body, c.text_2);
        if chromium {
            ui.add_space(8.0);
            // Edge asks at some starts, with the wrong answer preselected.
            let note = if name == "Edge" {
                "Leave Developer mode on. If Edge asks, choose \"Not now\".".into()
            } else {
                format!("Leave Developer mode on, or {name} turns Swath off.")
            };
            kit::text(ui, &note, Font::Caption, c.text_2);
        }
        ui.add_space(22.0);
        kit::button_sized(ui, "Done", Kind::Main, Font::BodyStrong, vec2(120.0, 36.0)).clicked()
    })
    .inner
}

// Add a link

#[derive(Default)]
pub struct AddLink {
    pub links: String,
    /// It has been filled in, by itself or by the person.
    pub open: bool,
    /// It opened by itself, so it is deaf for a moment.
    by_itself: bool,
    guard: Guard,
    /// Give Download the keyboard.
    pub focus: bool,
    from_clipboard: bool,
    /// The text has changed; look at the links from this moment on.
    check_at: Option<Instant>,
    found: Vec<Found>,
    answers: Option<(mpsc::Sender<Answered>, mpsc::Receiver<Answered>)>,
    /// None: each file in the folder for its type.
    dir: Option<PathBuf>,
    /// A button was pressed; it takes effect when every link has its answer.
    go: Option<Go>,
    /// From the button on a video or the browser's menu: only that page, and nothing to type.
    pub alone: bool,
    /// Since when the button says "Get it".
    asks: Option<f64>,
}

type Answered = (String, Result<Id, Why>);

struct Found {
    url: String,
    /// None: the server has not answered yet, or yt-dlp still looks for the video on this page.
    result: Option<Result<Id, Why>>,
    /// The link opens a web page. See `Engine::look`.
    look: Option<Id>,
}

impl Found {
    /// How far it is with a web page. None: the link is something else.
    fn page(&self, engine: &Engine) -> Option<Search> {
        match &self.result {
            // Known without looking.
            Some(Err(Why::YouTube)) => Some(Search::Nothing(Why::YouTube)),
            _ => self.look.and_then(|id| engine.looking(id)),
        }
    }

    /// Nobody wants an answer any more.
    fn drop(&self, engine: &Engine) {
        self.look.into_iter().for_each(|id| engine.forget(id));
        if let Some(Ok(id)) = self.result {
            engine.send(Command::Cancel(id));
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Go {
    Download,
    Later,
}

/// What people can do with the links now.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Next {
    /// Download them. False: not yet, or not these.
    Files(bool),
    GetHelper,
    /// Wait for the program, or for the video of a page.
    Getting,
    Looking,
    /// Read why there is none.
    Nothing,
}

/// The links in a text, separated by spaces or lines, and the pieces that are none.
pub fn links(text: &str) -> (Vec<&str>, Vec<&str>) {
    let (mut good, mut bad) = (vec![], vec![]);
    for word in text.split_whitespace() {
        // What people put around links or between them.
        let word = word.trim_matches(['<', '>', '"', ',', ';']);
        let list = if host(word).is_some() { &mut good } else { &mut bad };
        if !word.is_empty() && !list.contains(&word) {
            list.push(word);
        }
    }
    (good, bad)
}

/// The first piece that looks like a link and is none. Next to real links other words do not matter:
/// a list from a website has "Part 1" and "500 MB" in it.
fn no_link<'a>(good: &[&str], bad: &[&'a str]) -> Option<&'a str> {
    let meant = |w: &&&str| good.is_empty() || w.contains("://") || w.contains('.') && w.contains('/');
    bad.iter().find(meant).copied()
}

/// The name of a site as browsers send it: "bücher.de" is "xn--bcher-kva.de". None: this is no site. One name
/// alone is an ending, which would stand for every site with it, or a word that matches nothing.
// shortcut: "co.uk" passes, a list of public endings when somebody types one.
pub fn sent_host(host: &str) -> Option<String> {
    let sent = url::Host::parse(host).ok()?.to_string();
    let part = |p: &str| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    (sent.split('.').all(part) && (host.contains('.') || sent == "localhost")).then_some(sent)
}

/// The file name in a link, for the time before the server has told the real one.
fn name_in(url: &str) -> &str {
    let path = url.split(['?', '#']).next().unwrap_or_default();
    path.rsplit('/').next().filter(|n| !n.is_empty()).unwrap_or(url)
}

impl AddLink {
    /// For links that the person has copied: nothing to type, only Download to press.
    pub fn offer(links: String) -> Self {
        Self { links, open: true, from_clipboard: true, focus: true, by_itself: true, ..Self::default() }
    }

    /// For a page that a browser has handed over. `look` is on its way.
    pub fn page(url: String, look: Id) -> Self {
        let found = vec![Found { url: url.clone(), result: None, look: Some(look) }];
        Self { links: url, found, open: true, by_itself: true, alone: true, ..Self::default() }
    }

    /// The same next to links that are here already.
    pub fn add_page(&mut self, url: String, look: Id) {
        self.paste(&url);
        self.alone = false;
        self.found.push(Found { url, result: None, look: Some(look) });
    }

    pub fn is_deaf(&mut self, now: f64, hidden: bool) -> bool {
        self.guard.is_deaf(now, hidden) && self.by_itself
    }

    pub fn hear(&mut self, input: &mut RawInput, hidden: bool) {
        let deaf = self.is_deaf(input.time.unwrap_or(0.0), hidden);
        self.guard.hear(input, deaf, false, win::is_down);
    }

    /// Pasted while the field does not have the keyboard: one more line. Before `follow`, which asks about it at once.
    pub fn paste(&mut self, text: &str) {
        if !self.links.is_empty() && !self.links.ends_with('\n') {
            self.links.push('\n');
        }
        self.links += text.trim();
        (self.open, self.check_at) = (true, Some(Instant::now()));
    }

    /// With links that the person has copied. Only filled in: some links work once, so nothing is fetched
    /// before the person says so.
    pub fn fill(&mut self, s: &mut Shared) {
        self.open = true;
        self.links = s.copied.by_hand().unwrap_or_default();
        self.from_clipboard = !self.links.is_empty();
    }

    /// In every frame, before anything else of it is drawn.
    pub fn follow(&mut self, s: &Shared, ctx: &Context) {
        self.listen(&s.engine);
        if self.check_at.is_some_and(|t| t <= Instant::now()) {
            self.check(s, ctx);
        }
        for f in self.found.iter_mut().filter(|f| f.result.is_none()) {
            match f.look.and_then(|id| s.engine.looking(id)) {
                Some(Search::Found(id)) => f.result = Some(Ok(id)),
                Some(Search::Nothing(why)) => f.result = Some(Err(why)),
                _ => {}
            }
        }
    }

    /// What the window is about when no link can be downloaded before something has happened with its page.
    fn page_state(&self, engine: &Engine) -> Option<Search> {
        if let [f] = &self.found[..] {
            return f.page(engine);
        }
        let mut all = self.found.iter().filter(|f| !matches!(f.result, Some(Err(_)))).map(|f| f.page(engine)).peekable();
        let first = all.peek()?.clone();
        let helper = |l: Option<Search>| matches!(l, Some(Search::NeedsHelper(_) | Search::Getting(..)));
        first.filter(|_| all.all(helper))
    }

    pub fn press(&mut self, go: Go, s: &Shared, ctx: &Context) {
        self.go = Some(go);
        // Pressing again asks the ones that failed once more.
        self.found.extract_if(.., |f| matches!(f.result, Some(Err(_)))).for_each(|f| f.drop(&s.engine));
        self.check(s, ctx);
    }

    /// In every frame, at the end: hands the files over as soon as every link has its answer.
    /// True when nothing is left to do here.
    pub fn finish(&mut self, s: &mut Shared, ctx: &Context) -> bool {
        if let [Found { look: Some(look), result: Some(Ok(id)), .. }] = self.found[..] {
            // Which quality is a question of its own, and has its own window.
            s.engine.forget(look);
            s.found = Some(id);
            *self = Self { open: true, ..Self::default() };
            ctx.request_repaint_of(ViewportId::ROOT);
            return true;
        }
        // Whoever wants the files must not wait for a page that wants something first.
        let is_known = |f: &Found| f.result.is_some() || matches!(f.page(&s.engine), Some(Search::NeedsHelper(_)));
        let Some(go) = self.go.filter(|_| self.found.iter().all(is_known)) else { return false };
        let done = self.hand_over(go, s);
        ctx.request_repaint();
        ctx.request_repaint_of(ViewportId::ROOT);
        done
    }

    /// Starts asking about new links and drops the ones that are no longer in the text.
    fn check(&mut self, s: &Shared, ctx: &Context) {
        self.check_at = None;
        self.from_clipboard = false;
        let now: Vec<String> = links(&self.links).0.into_iter().map(Into::into).collect();
        self.found.extract_if(.., |f| !now.contains(&f.url)).for_each(|f| f.drop(&s.engine));
        let new: Vec<String> = now.into_iter().filter(|u| self.found.iter().all(|f| f.url != *u)).collect();
        self.found.extend(new.iter().map(|u| Found { url: u.clone(), result: None, look: None }));
        let tell = &self.answers.get_or_insert_with(mpsc::channel).0;
        let workers = new.len().min(4);
        let new = Arc::new(Mutex::new(new.into_iter()));
        for _ in 0..workers {
            let (new, tell, engine, ctx, here) = (new.clone(), tell.clone(), s.engine.clone(), ctx.clone(), ctx.viewport_id());
            std::thread::spawn(move || {
                loop {
                    let Some(url) = new.lock().unwrap().next() else { return };
                    let r = engine.offer(Request { url: url.clone(), ..Default::default() }, Duration::from_secs(30));
                    if let Err(mpsc::SendError((_, r))) = tell.send((url, r)) {
                        // The window was closed in the meantime.
                        if let Ok(id) = r {
                            engine.send(Command::Cancel(id));
                        }
                        return;
                    }
                    ctx.request_repaint_of(here);
                }
            });
        }
    }

    fn listen(&mut self, engine: &Engine) {
        for (url, r) in self.answers.iter().flat_map(|a| a.1.try_iter()) {
            match self.found.iter_mut().find(|f| f.url == url) {
                // Not a file, but perhaps a page with a video.
                Some(f) if f.result.is_none() && r == Err(Why::WebPage) => f.look = Some(engine.look(&url)),
                Some(f) if f.result.is_none() => f.result = Some(r),
                // Taken out of the text while we asked.
                _ => _ = r.map(|id| engine.send(Command::Cancel(id))),
            }
        }
    }

    /// May the main button be pressed? "Get it" comes to where Download was, and a click or an Enter that was meant
    /// for that must not load a program.
    pub fn is_ready(&mut self, next: Next, now: f64) -> bool {
        self.asks = (next == Next::GetHelper).then(|| self.asks.unwrap_or(now));
        next == Next::Files(true) || self.asks.is_some_and(|t| now - t >= DEAF)
    }

    /// The main button was pressed.
    pub fn main(&self, next: Next, s: &Shared) -> Option<Go> {
        if next == Next::GetHelper {
            s.engine.get_helper();
            return None;
        }
        Some(Go::Download)
    }

    /// Hands the files over. True when nothing is left to do here.
    fn hand_over(&mut self, go: Go, s: &mut Shared) -> bool {
        self.go = None;
        if let (Go::Download, [Found { result: Some(Ok(id)), .. }]) = (go, &self.found[..]) {
            s.started = Some(*id);
        }
        self.found.retain(|f| {
            let Some(Ok(id)) = f.result else { return true };
            f.look.into_iter().for_each(|look| s.engine.forget(look));
            if let Some(d) = s.engine.snapshot().downloads.iter().find(|d| d.id == id) {
                let dir = self.dir.clone().unwrap_or_else(|| d.dir.clone());
                s.send(match go {
                    Go::Download => Command::Save { id, dir, name: None },
                    Go::Later => Command::Later { id, dir },
                });
            }
            false
        });
        // What the servers refused stays, with the reason.
        self.links = self.found.iter().map(|f| f.url.as_str()).collect::<Vec<_>>().join("\n");
        self.found.is_empty()
    }

    /// Forgets everything that was not handed over.
    pub fn close(mut self, s: &Shared) {
        self.listen(&s.engine);
        self.found.iter().for_each(|f| f.drop(&s.engine));
    }
}

/// The window. False when it closes.
pub fn add_link(ui: &mut Ui, s: &mut Shared) -> bool {
    let mut a = std::mem::take(&mut s.add);
    let stays = add_link_in(ui, &mut a, s);
    s.add = a;
    stays
}

fn add_link_in(ui: &mut Ui, a: &mut AddLink, s: &mut Shared) -> bool {
    if !a.open {
        a.fill(s);
        // Not inside: asking for the window needs the lock that `memory_mut` holds.
        let field = links_id(ui.ctx());
        ui.memory_mut(|m| m.request_focus(field));
    }
    if a.by_itself {
        a.guard.wake(ui.ctx(), ui.input(|i| i.time));
    }
    a.follow(s, ui.ctx());
    let (enter, esc) = keys(ui);
    let mut open = !esc && !ui.input(|i| i.viewport().close_requested());
    let mut go = None;
    let mut g = std::mem::take(&mut a.guard);
    let from = if a.alone { format!("from {}", host(&a.links).unwrap_or_default()) } else { "Add a link".into() };
    let closed = g.window(ui, &from, &[], "Close", |ui| {
        ui.spacing_mut().item_spacing = vec2(8.0, 14.0);
        if !a.alone {
            links_field(ui, a, "https://", 12.0, 14.0, 8.0);
        }
        let tip = if a.alone { "" } else { "Paste several links to add them all at once." };
        let next = links_below(ui, a, tip, s);
        let label = main_button(next);
        let (no, later, yes) = match next {
            Next::Files(ready) => {
                let [no, later, yes] = buttons(ui, "Cancel", ["Later", label], [ready; 2], Kind::Main);
                (no, Some(later), Some(yes))
            }
            _ if next == Next::Getting || a.alone && next == Next::Looking => {
                let [no] = buttons(ui, "Cancel", [], [], Kind::Main);
                (no, None, None)
            }
            _ => {
                let [no, yes] = buttons(ui, "Cancel", [label], [next == Next::GetHelper], Kind::Main);
                (no, None, Some(yes))
            }
        };
        if std::mem::take(&mut a.focus) {
            yes.iter().for_each(|yes| yes.request_focus());
        }
        open &= !no.clicked();
        let ready = a.is_ready(next, ui.input(|i| i.time));
        go = match () {
            _ if ready && (enter || yes.is_some_and(|yes| yes.clicked())) => a.main(next, s),
            _ if later.is_some_and(|later| later.clicked()) => Some(Go::Later),
            _ => None,
        };
    });
    a.guard = g;
    if let Some(go) = go {
        a.press(go, s, ui.ctx());
    }
    open &= !a.finish(s, ui.ctx());
    open && closed.is_none()
}

/// What the main button of a box with links says.
pub fn main_button(next: Next) -> &'static str {
    if next == Next::GetHelper { "Get it" } else { "Download" }
}

/// Below the field: the link that is none, or `tip`; then the files and where they go, or how it goes with a page.
pub fn links_below(ui: &mut Ui, a: &mut AddLink, tip: &str, s: &mut Shared) -> Next {
    let c = kit::colors(ui.ctx());
    let links_now = a.links.clone();
    let (good, bad) = links(&links_now);
    let wrong = no_link(&good, &bad);
    if let Some(b) = wrong {
        kit::text_cut(ui, &format!("Not a web link: {b}"), Font::Caption, c.failed, ui.available_width());
    } else if !tip.is_empty() {
        kit::text(ui, tip, Font::Caption, c.text_2);
    }
    let look = a.page_state(&s.engine).filter(|_| !good.is_empty() && wrong.is_none());
    match look {
        Some(l) => {
            let (title, line) = words::look(&l);
            file(ui, &title, &line, icon::VIDEO);
            match l {
                Search::Getting(done, all) => {
                    let part = if all > 0 { done as f32 / all as f32 } else { 0.0 };
                    let bar = kit::parts_bar(ui, ui.available_width(), 8.0, &[(1.0, part)], c.moss);
                    bar.widget_info(|| WidgetInfo::labeled(Role::ProgressIndicator, true, "yt-dlp"));
                    Next::Getting
                }
                Search::NeedsHelper(_) => Next::GetHelper,
                Search::Nothing(_) => Next::Nothing,
                _ => Next::Looking,
            }
        }
        None => {
            if !good.is_empty() {
                files(ui, a, &good, s);
            }
            Next::Files(!good.is_empty() && wrong.is_none() && a.go.is_none())
        }
    }
}

/// The file, or all of them together, and where they go.
fn files(ui: &mut Ui, a: &mut AddLink, good: &[&str], s: &mut Shared) {
    let c = kit::colors(ui.ctx());
    let new = |f: &Found| match &f.result {
        Some(Ok(id)) => s.snapshot.downloads.iter().find(|d| d.id == *id),
        _ => None,
    };
    let refused = |w: &Why| match w {
        Why::Offline => "You're offline. Try again when the connection is back.".into(),
        w => words::plain(w),
    };
    if let [url] = good {
        let f = a.found.iter().find(|f| f.url == *url);
        let d = f.and_then(new);
        let name = d.map_or(name_in(url), |d| &d.name);
        let symbol = words::symbol(s.settings.folder_for(name));
        let about = match (d, f.map(|f| &f.result)) {
            (Some(d), _) => {
                let size = d.size.map_or("Size unknown".into(), words::size);
                size + if d.can_resume == Some(false) { ", cannot be paused" } else { ", can be paused and resumed" }
            }
            (None, None) if a.from_clipboard => "From the clipboard".into(),
            (None, Some(Some(Err(w)))) => refused(w),
            _ => format!("Asking {} about the file", host(url).unwrap_or_default()),
        };
        let bad = matches!(f, Some(Found { result: Some(Err(_)), .. }));
        file_in(ui, name, &about, symbol, if bad { c.failed } else { c.text_2 });
        let default = d.map_or_else(|| s.settings.dir_of(s.settings.folder_for(name)), |d| d.dir.clone());
        let mut dir = a.dir.clone().unwrap_or(default);
        if save_in(ui, &mut dir, None, s) {
            a.dir = Some(dir);
        }
        return;
    }
    let (here, sum) = a.found.iter().filter_map(new).fold((0, 0), |(n, sum), d| (n + 1, sum + d.size.unwrap_or(0)));
    let asking = a.found.iter().filter(|f| f.result.is_none() && !matches!(f.page(&s.engine), Some(Search::NeedsHelper(_)))).count();
    let about = match () {
        _ if a.from_clipboard => "From the clipboard".into(),
        _ if asking > 0 => format!("Asking the servers, {} of {} done", good.len() - asking, good.len()),
        _ => format!("{} together", words::size(sum)),
    };
    let count = if asking + here == 0 { good.len() } else { asking + here };
    file(ui, &format!("{count} file{}", if count == 1 { "" } else { "s" }), &about, icon::ALL);
    let left_out: Vec<_> = a
        .found
        .iter()
        .filter_map(|f| match (&f.result, f.page(&s.engine)) {
            (Some(Err(w)), _) => Some((format!("{}: {}", name_in(&f.url), refused(w)), c.failed)),
            // By itself it has room for its question.
            (_, Some(Search::NeedsHelper(_))) => {
                Some((format!("{} needs a helper. Swath asks next.", host(&f.url).unwrap_or_default()), c.text_2))
            }
            _ => None,
        })
        .collect();
    for (line, color) in left_out.iter().take(4) {
        kit::text_cut(ui, line, Font::Caption, *color, ui.available_width());
    }
    if left_out.len() > 4 {
        kit::text(ui, &format!("and {} more", left_out.len() - 4), Font::Caption, c.text_2);
    }
    let mut dir = a.dir.clone().unwrap_or_default();
    if save_in(ui, &mut dir, Some("Sorted by type"), s) {
        a.dir = Some(dir);
    }
}

/// Each window has its own.
pub fn links_id(ctx: &Context) -> UiId {
    UiId::unique(("links", ctx.viewport_id()))
}

/// Links that are pasted into the field next to another one get a line of their own.
fn paste_as_lines(ui: &Ui, text: &str) {
    let id = links_id(ui.ctx());
    if !ui.memory(|m| m.has_focus(id)) {
        return;
    }
    let caret = TextEdit::load_state(ui.ctx(), id).and_then(|s| s.cursor.char_range()).map(|r| r.as_sorted_char_range());
    let (from, to) = caret.map_or((usize::MAX, usize::MAX), |r| (r.start.into(), r.end.into()));
    let apart = |c: Option<char>| if c.is_none_or(char::is_whitespace) { "" } else { "\n" };
    let (before, after) = (apart(text.chars().take(from).last()), apart(text.chars().nth(to)));
    ui.input_mut(|i| {
        for e in &mut i.events {
            // Part of a link belongs where the caret is.
            if let Event::Paste(t) = e
                && t.split_whitespace().next().is_some_and(|t| host(t).is_some())
            {
                *t = format!("{before}{}{after}", t.trim());
            }
        }
    });
}

/// Like `kit::field`, for one or more lines, as wide as there is room. Enter is left to the window.
/// `pad`: the space around the text. `right`: what is kept free at the right end. `round`: the radius.
pub fn links_field(ui: &mut Ui, a: &mut AddLink, hint: &str, pad: f32, right: f32, round: f32) -> Rect {
    let c = kit::colors(ui.ctx());
    let lines = (1 + a.links.matches('\n').count()).min(5) as f32;
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 2.0 * pad + 20.0 * lines), Sense::hover());
    ui.painter().rect_filled(rect, round, c.canvas_tone);
    kit::put(ui, rect.min + Vec2::splat(pad + 10.0), Align2::CENTER_CENTER, icon::LINK, Font::Icon, c.text_2);
    let inner = Rect::from_min_max(rect.min + vec2(pad + 28.0, pad), rect.max - vec2(right, pad));
    let shift_enter = KeyboardShortcut::new(Modifiers::SHIFT, Key::Enter);
    paste_as_lines(ui, &a.links);
    // A child of its own: the frame above has taken the room already.
    let mut inside = ui.new_child(UiBuilder::new().max_rect(inner));
    let area = ScrollArea::both().auto_shrink(false).min_scrolled_height(20.0);
    let r = area.show(&mut inside, |ui| {
        let hint = RichText::new(hint).font(Font::Body.id()).line_height(Some(20.0)).color(c.text_2);
        // A long link stays on one line, as in every address bar.
        let mut lay_out = |ui: &Ui, s: &dyn TextBuffer, _: f32| kit::galley(ui, s.as_str(), Font::Body, c.text, f32::INFINITY, false);
        let edit = TextEdit::multiline(&mut a.links)
            .id(links_id(ui.ctx()))
            .frame(Frame::NONE)
            .hint_text(hint)
            .desired_rows(1)
            .desired_width(f32::INFINITY)
            .layouter(&mut lay_out)
            .return_key(shift_enter);
        ui.add(edit).accessible_name("Links, one per line")
    });
    let r = r.inner;
    if r.has_focus() {
        ui.painter().rect_stroke(rect, round, Stroke::new(2.0, c.text), StrokeKind::Inside);
    }
    if r.changed() {
        // Typing gets a moment, so that half a link does not reach the server.
        let pasted = ui.input(|i| i.events.iter().any(|e| matches!(e, Event::Paste(_))));
        let wait = Duration::from_millis(if pasted { 0 } else { 600 });
        (a.open, a.check_at) = (true, Some(Instant::now() + wait));
        ui.ctx().request_repaint_after(wait);
    }
    rect
}

// Shared pieces

/// Enter and Esc, unless a menu or a control with the keyboard uses them.
pub fn keys(ui: &Ui) -> (bool, bool) {
    let busy = Popup::is_any_open(ui.ctx());
    let focus = ui.memory(|m| m.focused()).is_some_and(|f| f != links_id(ui.ctx()));
    ui.input(|i| {
        let plain = i.modifiers.is_none();
        (!busy && !focus && plain && i.key_pressed(Key::Enter), !busy && i.key_pressed(Key::Escape))
    })
}

/// The picture with nothing in this part of it.
fn without(image: &ColorImage, part: Rect, below: Color32) -> Arc<ColorImage> {
    let mut image = image.clone();
    let [width, height] = image.resolution();
    let px = |v: f32, most: usize| (v.round().max(0.0) as usize).min(most);
    for y in px(part.top(), height)..px(part.bottom(), height) {
        for x in px(part.left(), width)..px(part.right(), width) {
            image[(x, y)] = below;
        }
    }
    Arc::new(image)
}

fn look_id(window: ViewportId) -> UiId {
    UiId::unique(("look", window))
}

/// How a small window has to look at this moment. None: nothing has ever changed in it.
pub fn look(ctx: &Context) -> Option<Look> {
    let id = look_id(ctx.viewport_id());
    ctx.data(|d| d.get_temp(id))
}

/// The height that a small window needs, once it has been drawn.
pub fn height(ctx: &Context) -> Option<f32> {
    let id = UiId::unique(("height", ctx.viewport_id()));
    ctx.data(|d| d.get_temp(id))
}

fn file(ui: &mut Ui, name: &str, about: &str, symbol: &str) {
    file_in(ui, name, about, symbol, kit::colors(ui.ctx()).text_2);
}

fn file_in(ui: &mut Ui, name: &str, about: &str, symbol: &str, color: Color32) {
    let c = kit::colors(ui.ctx());
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing = vec2(12.0, 2.0);
        let (r, _) = ui.allocate_exact_size(vec2(36.0, 38.0), Sense::hover());
        let tile = Rect::from_center_size(r.center(), Vec2::splat(36.0));
        ui.painter().rect_filled(tile, 8.0, c.canvas_tone);
        kit::put(ui, tile.center(), Align2::CENTER_CENTER, symbol, Font::Icon, c.text_2);
        ui.vertical(|ui| {
            let width = ui.available_width();
            kit::text_cut(ui, name, Font::BodyStrong, c.text, width);
            kit::text_cut(ui, about, Font::Caption, color, width);
        });
    });
}

/// Where to save: the folder rules and "Choose another folder". True when changed.
/// `instead` is the name to show while `dir` is empty.
fn save_in(ui: &mut Ui, dir: &mut PathBuf, instead: Option<&str>, s: &Shared) -> bool {
    let c = kit::colors(ui.ctx());
    let set = &s.settings;
    let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), 44.0), Sense::click());
    let (name, place) = match instead {
        Some(n) if dir.as_os_str().is_empty() => (n.to_string(), String::new()),
        _ => (words::folder_name(dir, set), words::place(dir)),
    };
    r.widget_info(|| WidgetInfo {
        current_text_value: Some(name.clone()),
        ..WidgetInfo::labeled(Role::ComboBox, ui.is_enabled(), "Save in")
    });
    ui.painter().rect_filled(rect, 8.0, kit::hover(ui, &r, c.canvas_tone));
    let mid = rect.center().y;
    kit::put(ui, pos2(rect.left() + 20.0, mid), Align2::CENTER_CENTER, icon::FOLDER, Font::Icon, c.text_2);
    kit::put(ui, pos2(rect.right() - 17.0, mid), Align2::CENTER_CENTER, icon::DOWN, Font::IconSmall, c.text_2);
    let g = kit::galley(ui, &name, Font::BodyStrong, c.text, 200.0, true);
    let at = pos2(rect.left() + 38.0, mid - g.size().y / 2.0);
    let left = at.x + g.size().x + 10.0;
    ui.painter().galley(at, g, c.text);
    let ink = kit::ink_2(ui, &r);
    let g = kit::galley(ui, &place, Font::Caption, ink, rect.right() - 32.0 - left, true);
    ui.painter().galley(pos2(left, mid - g.size().y / 2.0), g, ink);
    kit::focus_ring(ui, &r, rect, 8.0);

    let (before, mut choose) = (dir.clone(), false);
    // Without sorting, or with two rules for one folder, one line is enough.
    let mut list: Vec<(PathBuf, &Folder)> = vec![];
    for f in &set.folders {
        let d = set.dir_of(f);
        if list.iter().all(|x| x.0 != d) {
            list.push((d, f));
        }
    }
    // The menu cannot leave this small window, so it moves up and scrolls instead.
    let (all, rest) = (ui.ctx().content_rect(), 47.0 + 14.0);
    let room = (34.0 * list.len() as f32).min(all.height() - rest - 16.0);
    let top = (rect.bottom() + 4.0).min(all.bottom() - 8.0 - room - rest);
    let menu = Popup::menu(&r).at_position(pos2(rect.left(), top)).gap(0.0).close_behavior(PopupCloseBehavior::CloseOnClickOutside);
    let shown = menu.show(|ui| {
        kit::menu_body(ui, rect.width() - 14.0, |ui| {
            ScrollArea::vertical().max_height(room).show(ui, |ui| {
                for (d, f) in &list {
                    if kit::menu_row(ui, words::symbol(f), &words::folder_name(d, set), "", c.text).clicked() {
                        *dir = d.clone();
                        ui.close();
                    }
                }
            });
            kit::menu_line(ui);
            if kit::menu_row(ui, icon::OPEN_FOLDER, "Choose another folder", "", c.text).clicked() {
                choose = true;
                ui.close();
            }
        })
    });
    kit::unfold(ui.ctx(), r.id.with("menu"), rect, shown);
    if choose && let Some(d) = win::pick_folder(if dir.as_os_str().is_empty() { &set.base_dir } else { dir }) {
        *dir = d;
    }
    *dir != before
}

/// One quiet button at the left, the others at the right, the last one of this kind. Tab comes to the left one
/// last: it is Cancel, which deletes, and somebody may still be typing.
fn buttons<const M: usize, const N: usize>(ui: &mut Ui, left: &str, right: [&str; M], ready: [bool; M], last: Kind) -> [Response; N] {
    let row = ui.horizontal(|ui| {
        let place = ui.allocate_space(vec2(button_width(ui, left), 36.0)).1;
        let kind = |i| if i + 1 == M { last } else { Kind::Tone };
        let right = at_right(ui, std::array::from_fn::<_, M, _>(|i| (right[i], kind(i), ready[i])));
        let left = kit::button(&mut ui.new_child(UiBuilder::new().max_rect(place)), left, Kind::Quiet, false);
        std::iter::once(left).chain(right).collect::<Vec<_>>()
    });
    row.inner.try_into().expect("one response for each button")
}

/// As `kit::button` makes it.
fn button_width(ui: &Ui, label: &str) -> f32 {
    kit::galley(ui, label, Font::BodyStrong, Color32::PLACEHOLDER, f32::INFINITY, false).size().x.ceil() + 32.0
}

/// The buttons at the right edge of a row: label, kind, and whether it can be pressed.
fn at_right<const N: usize>(ui: &mut Ui, all: [(&str, Kind, bool); N]) -> [Response; N] {
    let used = all.iter().map(|b| button_width(ui, b.0) + 8.0).sum::<f32>() - 8.0;
    ui.add_space((ui.available_width() - used).max(0.0));
    all.map(|(label, kind, ready)| ui.add_enabled_ui(ready, |ui| kit::button(ui, label, kind, false)).inner)
}

/// The round check mark of Figma, 64 wide, scaled to `circle`; the stroke is drawn up to `drawn`.
pub fn check(ui: &Ui, circle: Rect, drawn: f32) {
    let c = kit::colors(ui.ctx());
    let k = circle.width() / 64.0;
    ui.painter().circle_filled(circle.center(), 32.0 * k, c.moss);
    let [a, b, e] = [(19.5, 33.0), (27.5, 41.0), (44.5, 23.0)].map(|(x, y)| circle.min + vec2(x, y) * k);
    let line = kit::drawn(&[a, b, e], drawn);
    for p in &line {
        ui.painter().circle_filled(*p, 2.0 * k, c.canvas);
    }
    ui.painter().add(Shape::line(line, Stroke::new(4.0 * k, c.canvas)));
}

/// "Always save .iso files here": the type moves to the rule with this folder, or gets a new rule.
fn always_here(s: &mut Settings, ext: &str, dir: &Path) {
    let has = |f: &Folder| f.types.iter().any(|t| t == ext);
    let here = s.folders.iter().find(|f| s.dir_of(f) == dir).map(|f| f.name.clone());
    if s.folders.iter().any(|f| has(f) && Some(&f.name) == here.as_ref()) {
        return;
    }
    // No types means "everything else", so a rule that loses its last one has to go.
    s.folders.retain_mut(|f| {
        let had = has(f);
        f.types.retain(|t| t != ext);
        !had || !f.types.is_empty() || Some(&f.name) == here.as_ref()
    });
    match here.and_then(|n| s.folders.iter_mut().find(|f| f.name == n)) {
        // "Everything else" takes the type by itself now.
        Some(f) if f.types.is_empty() => {}
        Some(f) => f.types.push(ext.into()),
        None => {
            let mut name = dir.file_name().map_or_else(|| dir.display().to_string(), |n| n.to_string_lossy().into());
            while s.folders.iter().any(|f| f.name == name) {
                name += " 2";
            }
            s.folders.insert(0, Folder { name, types: vec![ext.into()], path: Some(dir.into()) });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> Settings {
        Settings { base_dir: "D:/x".into(), ..Default::default() }
    }

    fn goes_to(s: &Settings, name: &str) -> PathBuf {
        s.dir_of(s.folder_for(name))
    }

    /// The pop-up without a screen.
    struct Bench {
        ctx: Context,
        s: Shared,
        cards: Cards,
        time: Option<f64>,
        /// The middle of every text on the screen.
        places: std::collections::HashMap<String, eframe::egui::Pos2>,
        dir: PathBuf,
    }

    impl Bench {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("swath-window-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let base = dir.join("files").display().to_string().replace('\\', "/");
            std::fs::write(dir.join("settings.json"), format!("{{\"base_dir\":\"{base}\"}}")).unwrap();
            let engine = Engine::start(dir.clone(), || {}).unwrap();
            let (snapshot, settings) = (engine.snapshot(), engine.settings());
            let ctx = Context::default();
            kit::install(&ctx);
            let s = Shared { engine, snapshot, settings, adding: false, add: Default::default(), new_link: None, copied: Default::default(), setup: None, started: None, found: None, refused: Default::default(), updates: Default::default(), feedback: Default::default() };
            Self { ctx, s, cards: Cards::default(), time: None, places: Default::default(), dir }
        }

        /// One frame with this download in the list. What it says, and whether the window stays.
        fn draw(&mut self, d: &Download, events: Vec<Event>) -> (String, bool) {
            self.s.snapshot = std::sync::Arc::new(Snapshot { downloads: vec![d.clone()], ..Default::default() });
            self.show(events, |ui, b| {
                b.cards.show(ui, &mut b.s);
                b.cards.is_open()
            })
        }

        /// One frame of any window: what it says, and what `add` returns.
        fn show(&mut self, events: Vec<Event>, mut add: impl FnMut(&mut Ui, &mut Self) -> bool) -> (String, bool) {
            fn read(s: &Shape, all: &mut String, places: &mut std::collections::HashMap<String, eframe::egui::Pos2>) {
                match s {
                    Shape::Text(t) => {
                        *all += &format!("{}\n", t.galley.text());
                        places.insert(t.galley.text().into(), t.visual_bounding_rect().center());
                    }
                    Shape::Vec(v) => v.iter().for_each(|s| read(s, all, places)),
                    _ => {}
                }
            }
            let size = Rect::from_min_size(pos2(0.0, 0.0), vec2(WIDTH, 500.0));
            let input = RawInput { events, screen_rect: Some(size), time: self.time, ..Default::default() };
            let mut open = false;
            let mut out = self.ctx.clone().run_ui(input, |ui| open = add(ui, self));
            out.textures_delta.clear();
            let mut all = String::new();
            self.places.clear();
            out.shapes.iter().for_each(|s| read(&s.shape, &mut all, &mut self.places));
            (all, open)
        }

        /// One frame of the pop-up as in the shell, which looks at the input before egui does. What egui got.
        fn frame(&mut self, at: f64, events: Vec<Event>) -> Vec<Event> {
            let mut input = RawInput { events, time: Some(at), ..Default::default() };
            self.cards.hear(&mut input, false);
            self.time = Some(at);
            self.show(input.events.clone(), |ui, b| {
                b.cards.show(ui, &mut b.s);
                b.cards.is_open()
            });
            input.events
        }

        /// Questions about downloads 1, 2 and so on, on the screen for a second.
        fn with_questions(name: &str, n: u64) -> Self {
            let mut b = Self::new(name);
            let downloads = (1..=n).map(|id| Download { id, ..unanswered() }).collect();
            b.s.snapshot = Arc::new(Snapshot { downloads, ..Default::default() });
            (1..=n).for_each(|id| b.cards.ask(id, false));
            [0.0, 0.3, 0.6, 1.0].into_iter().for_each(|at| _ = b.frame(at, vec![]));
            b
        }

        fn press(&mut self, d: &Download, key: Key) -> bool {
            let event = |pressed| Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE };
            self.draw(d, vec![]);
            self.draw(d, vec![event(true), event(false)]).1
        }
    }

    impl Drop for Bench {
        fn drop(&mut self) {
            self.s.engine.stop();
            _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// 214 of 580 MB have arrived, and nobody has pressed Save yet.
    fn unanswered() -> Download {
        let part = Part { start: 0, end: 580_000_000, done: 214_000_000, speed: 35_000_000, live: true };
        Download {
            size: Some(580_000_000),
            done: 214_000_000,
            speed: 35_000_000,
            eta_secs: Some(11),
            parts: vec![part],
            connections: 1,
            can_resume: Some(true),
            saved: false,
            ..words::sample("https://a.org/file.zip")
        }
    }

    #[test]
    fn nothing_shows_that_it_has_started() {
        let mut b = Bench::new("quiet");
        let quality = |label: &str, mb: u64| Choice { label: label.into(), size: Some(mb * 1_000_000) };
        let choices = vec![quality("1080p", 580), quality("Sound only", 9)];
        let states = [
            State::Waiting,
            State::Connecting,
            State::Downloading,
            State::Checking,
            State::Failed(Why::LinkExpired),
            State::Failed(Why::DiskFull { need: 580_000_000 }),
            State::Retrying { at: now() + 60, why: Why::ServerError(503) },
        ];
        for state in states {
            for choices in [vec![], choices.clone()] {
                let d = Download { state: state.clone(), choices, ..unanswered() };
                b.cards.ask(d.id, false);
                b.draw(&d, vec![]);
                let (said, open) = b.draw(&d, vec![]);
                assert!(open && said.contains("580 MB"), "{said}");
                for no in ["%", "214", "MB/s", "Mbps", "left", "already", "Already", "here.", "so far", "Checking", "Joining"] {
                    assert!(!said.contains(no), "{no:?} in {state:?}: {said}");
                }
                match state {
                    State::Failed(Why::DiskFull { .. }) => assert!(said.contains("Not enough space")),
                    State::Failed(_) => assert!(said.contains("Link expired")),
                    State::Retrying { .. } => assert!(said.contains("Trying again")),
                    _ => {}
                }
            }
        }
    }

    #[test]
    fn progress_follows_the_download() {
        let mut b = Bench::new("progress");
        let d = Download { saved: true, ..unanswered() };
        b.cards.run(d.id, Duration::ZERO);
        let mut says = |state: State, can_resume, yes: &[&str]| {
            let d = Download { state, can_resume: Some(can_resume), ..d.clone() };
            b.draw(&d, vec![]);
            let (said, open) = b.draw(&d, vec![]);
            assert!(open);
            yes.iter().for_each(|t| assert!(said.contains(t), "{t:?} is missing: {said}"));
        };
        says(State::Downloading, true, &["214 of 580 MB", "36%", "35.0 MB/s", "left", "Cancel", "Pause"]);
        says(State::Paused, true, &["36%", "Resume"]);
        says(State::Waiting, true, &["Waiting, next in line", "Start now"]);
        says(State::Retrying { at: now() + 60, why: Why::ServerBusy }, true, &["Trying again", "Try now"]);
        says(State::Failed(Why::LinkExpired), true, &["Link expired", "Paste new link"]);
        says(State::Failed(Why::ServerError(503)), true, &["Try again"]);

        // A server that cannot go on: Tab goes past Pause to the first button in the title bar.
        // The Mac has its own buttons there.
        for (can_resume, tabs) in kit::either([(true, 5), (false, 4)], [(true, 3), (false, 2)]) {
            let mut b = Bench::new("tabs");
            b.cards.run(d.id, Duration::ZERO);
            let d = Download { can_resume: Some(can_resume), ..d.clone() };
            let next = |b: &mut Bench| {
                b.press(&d, Key::Tab);
                b.draw(&d, vec![]);
                b.ctx.memory(|m| m.focused()).unwrap()
            };
            let one = next(&mut b);
            let round = (1..9).find(|_| next(&mut b) == one);
            assert_eq!(round, Some(tabs), "can go on: {can_resume}");
        }
    }

    #[cfg(feature = "demo")]
    #[test]
    fn stop_and_delete_takes_no_click_at_first() {
        let mut b = Bench::new("early");
        let d = b.s.snapshot.downloads[0].clone();
        b.cards.run(d.id, Duration::ZERO);
        let there = |b: &Bench| b.s.engine.snapshot().downloads.iter().any(|x| x.id == d.id);
        let wait = |b: &mut Bench, n| (0..n).for_each(|_| _ = b.draw(&d, vec![]));
        let click = |b: &mut Bench, pos| {
            b.draw(&d, vec![Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                b.draw(&d, vec![Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE }]);
                wait(b, 3);
            }
        };
        wait(&mut b, 60);
        // The second click of a double click lands on the answer, which stands at the same place.
        let cancel = b.places["Cancel"];
        click(&mut b, cancel);
        let delete = b.places["Stop and delete"];
        assert!((delete.x - cancel.x).abs() < 60.0, "this is where it was: {delete:?} {cancel:?}");
        click(&mut b, pos2(cancel.x, delete.y));
        assert!(there(&b) && b.draw(&d, vec![]).0.contains("Stop and delete"));
        // "Keep downloading" is not where the switch for the power cut stands.
        wait(&mut b, 50);
        let keep = b.places["Keep downloading"];
        click(&mut b, keep);
        click(&mut b, keep);
        assert!(b.draw(&d, vec![]).0.contains("Pause") && b.s.engine.snapshot().downloads.iter().find(|x| x.id == d.id).unwrap().carry_on);
        wait(&mut b, 50);
        let cancel = b.places["Cancel"];
        click(&mut b, cancel);
        wait(&mut b, 50);
        let delete = b.places["Stop and delete"];
        click(&mut b, delete);
        assert!(!there(&b), "a little later it is meant");
    }

    #[test]
    fn nothing_overlaps_beside_the_switch() {
        let states = [
            State::Downloading,
            State::Paused,
            State::Waiting,
            State::Retrying { at: now() + 60, why: Why::ServerBusy },
            State::Failed(Why::LinkExpired),
            State::Failed(Why::FileChanged),
            State::Failed(Why::ServerError(503)),
        ];
        for scale in [1.0, 1.25, 1.5] {
            let mut b = Bench::new("overlap");
            b.ctx.set_pixels_per_point(scale);
            for state in &states {
                let d = Download { saved: true, state: state.clone(), ..unanswered() };
                b.cards.run(d.id, Duration::ZERO);
                let mut row = vec![];
                // The Mac's title bar has nothing for Tab, so it comes round earlier.
                for _ in 0..kit::either(5, 3) {
                    b.press(&d, Key::Tab);
                    b.draw(&d, vec![]);
                    let r = b.ctx.memory(|m| m.focused()).and_then(|f| b.ctx.read_response(f)).unwrap().rect;
                    if r.top() > 100.0 {
                        row.push(r);
                    }
                }
                row.sort_by(|a, b| a.left().total_cmp(&b.left()));
                assert_eq!(row.len(), 3, "switch, Cancel and the way on: {state:?}");
                assert!(row[0].left() == 25.0 && (row[2].right() - 395.0).abs() < 1.0, "{row:?}");
                assert!((row[2].left() - row[1].right() - 8.0).abs() < 1.0, "{row:?}");
                assert!(row[1].left() - row[0].right() >= 16.0, "{state:?} at {scale}: {row:?}");
            }
        }
    }

    #[cfg(feature = "demo")]
    #[test]
    fn the_switch_decides_what_a_power_cut_does() {
        let mut b = Bench::new("carry");
        let d = b.s.snapshot.downloads[0].clone();
        let now = |b: &Bench| b.s.engine.snapshot().downloads.iter().find(|x| x.id == d.id).unwrap().carry_on;
        let hint = |on| if on { "Goes on by itself after a power cut or restart" } else { "Stays paused after a power cut or restart" };
        b.cards.run(d.id, Duration::ZERO);
        assert!(!b.draw(&d, vec![]).0.contains("after a power cut"), "nobody has asked");
        assert!(b.press(&d, Key::Tab));
        assert!(now(&b), "on by default");
        for on in [false, true, false] {
            // The engine is late: the list still says what was before.
            let before = Download { carry_on: !on, ..d.clone() };
            assert!(b.press(&before, Key::Space));
            b.draw(&before, vec![]);
            let said = b.draw(&before, vec![]).0;
            assert!(said.contains(hint(on)) && !said.contains(hint(!on)), "{said}");
            assert_eq!(now(&b), on);
        }
        // Somebody has changed it in the main window.
        b.draw(&Download { carry_on: false, ..d.clone() }, vec![]);
        b.draw(&Download { carry_on: true, ..d.clone() }, vec![]);
        assert!(b.draw(&Download { carry_on: true, ..d.clone() }, vec![]).0.contains(hint(true)));
    }

    #[test]
    fn a_new_link_is_asked_for_in_the_main_window() {
        let mut b = Bench::new("link");
        let d = Download { saved: true, state: State::Failed(Why::LinkExpired), ..unanswered() };
        b.cards.run(d.id, Duration::ZERO);
        (0..3).for_each(|_| assert!(b.press(&d, Key::Tab)));
        assert!(!b.press(&d, Key::Enter));
        assert_eq!(b.s.new_link, Some(d.id));
    }

    // These need an engine that has a download without a server.
    #[cfg(feature = "demo")]
    #[test]
    fn cancel_asks_once_for_a_file_that_was_wanted() {
        let mut b = Bench::new("sure");
        let d = b.s.snapshot.downloads[0].clone();
        let is_there = |b: &Bench| b.s.engine.snapshot().downloads.iter().any(|x| x.id == d.id);
        b.cards.run(d.id, Duration::ZERO);
        // The switch comes first.
        (0..2).for_each(|_| assert!(b.press(&d, Key::Tab)));
        for no in [Key::Enter, Key::Escape] {
            assert!(b.press(&d, Key::Enter));
            assert!(b.draw(&d, vec![]).0.contains("Stop and delete the 3.6 GB received so far?"));
            assert!(b.press(&d, no), "the safe answer has the keyboard");
            assert!(!b.draw(&d, vec![]).0.contains("so far?"));
            // The question took the focus with it.
            while !b.ctx.memory(|m| m.focused()).is_some_and(|f| b.ctx.read_response(f).is_some_and(|r| (200.0..300.0).contains(&r.rect.left()))) {
                b.press(&d, Key::Tab);
            }
        }
        b.press(&d, Key::Enter);
        b.press(&d, Key::Tab);
        assert!(is_there(&b));
        // An older file is complete by now, and still "Download finished" is no answer to this.
        b.cards.finish(&Download { id: 99, ..d.clone() }, true, true, false);
        assert!(!b.press(&d, Key::Enter));
        assert!(!is_there(&b));

        // Closing it is no answer to anything.
        let mut b = Bench::new("closed");
        b.cards.run(d.id, Duration::ZERO);
        b.draw(&d, vec![]);
        assert!(!b.press(&d, Key::Escape));
        assert!(is_there(&b));
    }

    #[test]
    fn the_newest_download_has_the_window() {
        let d = |id| Download { id, saved: true, state: State::Finished, ..unanswered() };
        let mut c = Cards::default();
        c.run_new(1);
        assert!(!c.is_open() && c.opens_in().is_some(), "a small file needs no progress");
        c.run(1, Duration::ZERO);
        assert!(c.top() == Some(Card::Running(1)) && !c.is_urgent(true));
        // A question takes it over and opens where the person is. Then the window is for the new one.
        c.ask(2, false);
        assert!(c.top() == Some(Card::Ask(2)) && c.is_urgent(false) && c.anew);
        c.next();
        c.run(2, Duration::ZERO);
        assert_eq!(c.top(), Some(Card::Running(2)));
        // The older one is complete. The list has the news, and nothing comes up later.
        for in_main in [true, false] {
            c.finish(&d(1), true, true, in_main);
            assert_eq!(c.top(), Some(Card::Running(2)));
        }
        c.running = None;
        assert_eq!(c.top(), None);
        // In the tray the window is free, until it comes back.
        c.run(2, Duration::ZERO);
        c.running.as_mut().unwrap().in_tray = true;
        c.finish(&d(1), true, false, false);
        assert_eq!(c.top(), Some(Card::Finished(1)));
        assert!(c.bring_back());
        c.running = None;
        assert_eq!(c.top(), None);
    }

    #[test]
    fn no_old_notice_after_an_answer() {
        let d = |id| Download { id, saved: true, state: State::Finished, ..unanswered() };
        // The notice was open, or its file was complete while the question was.
        for early in [true, false] {
            let mut c = Cards::default();
            if early {
                c.finish(&d(1), true, false, false);
                assert_eq!(c.top(), Some(Card::Finished(1)));
            }
            c.ask(2, false);
            if !early {
                c.finish(&d(1), true, true, false);
            }
            assert_eq!(c.top(), Some(Card::Ask(2)));
            // Save, Later and Cancel all end here.
            c.next();
            assert_eq!(c.top(), None);
        }
        let mut c = Cards::default();
        c.finish(&d(1), true, false, false);
        c.run(2, Duration::ZERO);
        c.running = None;
        assert_eq!(c.top(), None, "progress took its place");
    }

    #[test]
    fn the_tray_icon_and_the_check_mark_bring_it_back() {
        let d = Download { id: 1, saved: true, state: State::Finished, ..unanswered() };
        let run = |in_tray| {
            let mut c = Cards::default();
            c.run(1, Duration::ZERO);
            c.running.as_mut().unwrap().in_tray = in_tray;
            c
        };
        let mut c = run(true);
        assert!(!c.is_open() && c.in_tray());
        assert!(c.bring_back() && c.is_open());
        assert!(!c.bring_back(), "it is there, so the click is for the main window");
        // In the tray or minimised, with the wish to hear about it and without.
        for in_tray in [true, false] {
            let mut c = run(in_tray);
            c.finish(&d, true, false, true);
            assert!(c.top() == Some(Card::Finished(1)) && c.anew);
            let mut c = run(in_tray);
            c.finish(&d, false, false, false);
            assert!(!c.is_open());
        }
        // On the screen it always shows the check mark, but comes above the others only if wanted.
        let mut c = run(false);
        c.finish(&d, false, true, false);
        assert!(c.is_open() && !c.anew && !c.is_urgent(false) && c.is_urgent(true));
    }

    #[test]
    fn a_file_that_is_almost_here_goes_straight_to_the_check_mark() {
        let mut b = Bench::new("soon");
        for (done, soon) in [(214_000_000, false), (560_000_000, true)] {
            let d = Download { done, ..unanswered() };
            b.cards.ask(d.id, false);
            b.draw(&d, vec![]);
            b.press(&d, Key::Enter);
            let shows = if soon { Card::Ask(d.id) } else { Card::Running(d.id) };
            assert_eq!(b.cards.top(), Some(shows));
            let list = [Download { saved: true, ..d.clone() }];
            b.cards.tidy(&list);
            assert_eq!(b.cards.top(), Some(shows));
            b.cards.finish(&d, false, true, true);
            assert_eq!(b.cards.top(), Some(Card::Finished(d.id)));
            b.cards = Cards::default();
        }
    }

    #[test]
    fn old_and_new_words_never_lie_on_top_of_each_other() {
        let mut b = Bench::new("turn");
        let runs = Download { saved: true, state: State::Downloading, ..unanswered() };
        b.cards.run(runs.id, Duration::ZERO);
        for at in [0.0, 0.3, 0.6, 1.0] {
            b.time = Some(at);
            b.draw(&runs, vec![]);
        }
        let done = Download { state: State::Finished, ..runs };
        b.cards.finish(&done, true, true, false);
        let mut seen = vec![];
        for n in 0..41 {
            b.time = Some(1.1 + f64::from(n) / 60.0);
            let words = b.draw(&done, vec![]).0;
            seen.push((words.contains("Pause"), words.contains("Download finished")));
        }
        assert!(!seen.contains(&(true, true)), "{seen:?}");
        assert!(seen[1].0 && seen[40].1, "{seen:?}");
        // No picture came and no new size, as here without a window: it goes on all the same.
        for n in 41..100 {
            b.time = Some(1.1 + f64::from(n) / 60.0);
            b.draw(&done, vec![]);
        }
        let look = b.ctx.data(|d| d.get_temp::<Look>(look_id(ViewportId::ROOT))).unwrap();
        assert!(look.solid == 1.0 && look.cover.is_none());
        assert!(matches!(b.cards.guard.turn, Turn::Rest));
    }

    #[test]
    fn a_minimised_notice_makes_room_for_newer_news() {
        let mut c = Cards::default();
        let d = |id| Download { id, saved: true, state: State::Finished, ..unanswered() };
        c.finish(&d(1), true, false, false);
        c.anew = false;
        assert_eq!(c.news().map(words::title).as_deref(), Some(&*format!("Finished. {}", d(1).name)));
        // The window is minimised, so the next file opens it again.
        c.finish(&d(2), true, false, false);
        assert!(c.anew && c.top() == Some(Card::Finished(2)));
    }

    #[test]
    fn a_finished_notice_stays_until_it_is_closed() {
        let mut b = Bench::new("notice");
        let d = Download { saved: true, state: State::Finished, ..unanswered() };
        b.cards.finish(&d, true, false, false);
        let mut at = |time, events| {
            b.time = Some(time);
            b.draw(&d, events).1
        };
        assert!(at(100.0, vec![]) && at(111.0, vec![]) && at(9_000.0, vec![]));
        assert!(!at(9_001.0, vec![key(Key::Escape, true)]));
    }

    #[test]
    fn copy_says_copied_only_when_it_is() {
        let mut c = CopyButton::default();
        let press = |c: &mut CopyButton, now| {
            let (tell, told) = mpsc::channel();
            c.press(now, || told);
            tell
        };
        assert_eq!(c.face(1.0), (icon::COPY, "Copy"));
        press(&mut c, 1.0).send(win::Copying::Done).unwrap();
        assert_eq!(c.face(1.1), (icon::DONE, "Copied"));
        assert_eq!(c.face(2.5), (icon::DONE, "Copied"));
        assert_eq!(c.face(2.7), (icon::COPY, "Copy"));
        let tell = press(&mut c, 3.0);
        assert_eq!(c.face(9.0).1, "Copy", "no answer yet");
        tell.send(win::Copying::Locked).unwrap();
        assert_eq!(c.face(9.1), ("", "Try again"));
        assert_eq!(c.face(99.0).1, "Try again");
        press(&mut c, 99.0).send(win::Copying::Gone).unwrap();
        assert_eq!(c.face(99.1).1, "Copy");
        assert_eq!(c.pressed, 99.0);
    }

    #[test]
    fn the_setup_window_follows_the_extension() {
        let paste = kit::either("Ctrl+V", "⌘V");
        let mut b = Bench::new("setup");
        let mut w = Setup::default();
        let new = |browser, paste: &str| {
            let (folder, paste) = ("D:/Swath/extension".into(), paste.into());
            Some(crate::shared::Setup { browser, folder, paste, fresh: true, connected: false })
        };
        let says = |b: &mut Bench, w: &mut Setup, yes: &[&str], no: &[&str]| {
            // Until the clipboard has answered, on its own thread.
            while { b.show(vec![], |ui, b| setup(ui, w, &mut b.s)); w.first.answer.is_some() } {
                std::thread::sleep(Duration::from_millis(1));
            }
            // What was there before has gone by then.
            let (mut said, mut open) = (String::new(), true);
            for _ in 0..60 {
                b.time = Some(b.time.unwrap_or(0.0) + 1.0 / 60.0);
                (said, open) = b.show(vec![], |ui, b| setup(ui, w, &mut b.s));
            }
            assert!(open);
            yes.iter().for_each(|t| assert!(said.contains(t), "{t:?} is missing: {said}"));
            no.iter().for_each(|t| assert!(!said.contains(t), "{t:?}: {said}"));
        };
        b.s.setup = new("chrome", "chrome://extensions");
        says(&mut b, &mut w, &[&here_with("In {}, press Ctrl+V, then Enter. The address is copied.", &["Chrome"]), "top right", "Swath for Chrome", "Copy folder"], &["is connected"]);
        assert!(!b.s.setup.as_ref().unwrap().fresh);
        // The clipboard was taken, or has the folder by now: the address is on the screen instead.
        w.first.last = Some((win::Copying::Locked, 0.0));
        says(&mut b, &mut w, &["Type chrome://extensions in Chrome"], &[paste]);

        // Connect for another browser takes the window over.
        b.s.setup = new("edge", "edge://extensions");
        says(&mut b, &mut w, &[&here_with("In {}, press Ctrl+V, then Enter. The address is copied.", &["Edge"]), "bottom left", "Swath for Edge"], &["Chrome"]);
        b.s.setup.as_mut().unwrap().connected = true;
        says(&mut b, &mut w, &["Edge is connected", "If Edge asks, choose \"Not now\".", "Done"], &["Turn on"]);

        // The browsers that are built on others have their own name and address, Opera also words of its own.
        b.s.setup = new("brave", "brave://extensions");
        says(&mut b, &mut w, &["Connect Brave", "Let go when Brave says", "Swath for Brave", "top right"], &["Edge", "Chrome"]);
        w.first.last = Some((win::Copying::Locked, 0.0));
        says(&mut b, &mut w, &["Type brave://extensions in Brave"], &[paste]);
        b.s.setup.as_mut().unwrap().connected = true;
        says(&mut b, &mut w, &["Brave is connected", "or Brave turns Swath off."], &["Not now"]);
        b.s.setup = new("opera-gx", "opera://extensions");
        says(&mut b, &mut w, &["Connect Opera GX", "Let go in the middle of that page.", "Load unpacked in Opera GX"], &["Drop to install"]);
        b.s.setup = new("zen", "D:/Swath/extension/manifest.json");
        says(&mut b, &mut w, &["Zen shows the button", "Zen forgets Swath when it closes."], &["Firefox", "Developer mode"]);

        b.s.setup = new("firefox", "D:/Swath/extension/manifest.json");
        says(&mut b, &mut w, &["Load Temporary Add-on", "The file name is copied.", "Copy again"], &["Developer mode", "is connected"]);
        w.first.last = Some((win::Copying::Locked, 0.0));
        says(&mut b, &mut w, &["Press Copy again first."], &["is copied"]);
        w.again.last = Some((win::Copying::Done, 0.0));
        says(&mut b, &mut w, &["The file name is copied."], &[]);
        b.s.setup.as_mut().unwrap().connected = true;
        says(&mut b, &mut w, &["Firefox is connected"], &["Developer mode"]);

        let event = |key, pressed| Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE };
        for key in [Key::Enter, Key::Escape] {
            assert!(!b.show(vec![event(key, true), event(key, false)], |ui, b| setup(ui, &mut w, &mut b.s)).1, "{key:?}");
        }
        b.s.setup.as_mut().unwrap().connected = false;
        assert!(b.show(vec![event(Key::Enter, true)], |ui, b| setup(ui, &mut w, &mut b.s)).1, "no button to press yet");
    }

    #[test]
    fn pulling_the_piece_starts_the_drag_once() {
        let mut b = Bench::new("piece");
        let mut w = Setup::default();
        let folder = "D:/Swath/extension".into();
        b.s.setup = Some(crate::shared::Setup { browser: "chrome", folder, paste: "x".into(), fresh: true, connected: false });
        let button = |x, pressed| Event::PointerButton { pos: pos2(x, 285.0), button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        let mut pulls = |events| {
            b.show(events, |ui, b| setup(ui, &mut w, &mut b.s));
            std::mem::take(&mut w.pulls)
        };
        let to = |x| Event::PointerMoved(pos2(x, 285.0));
        assert!(!pulls(vec![]) && !pulls(vec![to(200.0)]));
        assert!(!pulls(vec![button(200.0, true)]) && !pulls(vec![to(202.0)]), "pressed, not pulled");
        assert!(pulls(vec![to(215.0)]));
        assert!(!pulls(vec![to(230.0)]) && !pulls(vec![button(230.0, false)]));
        // The next one.
        assert!(!pulls(vec![to(200.0)]) && !pulls(vec![button(200.0, true)]) && pulls(vec![to(220.0)]));
    }

    // These need an engine that has a download without a server.
    #[cfg(feature = "demo")]
    #[test]
    fn cancel_and_escape_delete_at_once() {
        for (name, key, tabs) in [("esc", Key::Escape, 0), ("cancel", Key::Enter, 5)] {
            for all_here in [false, true] {
                let mut b = Bench::new(name);
                let first = b.s.snapshot.downloads[0].clone();
                let size = first.size.unwrap();
                let state = if all_here { State::Checking } else { State::Downloading };
                let d = Download { saved: false, state, done: if all_here { size } else { size / 2 }, ..first };
                b.cards.ask(d.id, false);
                // Folder, check box, Later and Save come first.
                (0..tabs).for_each(|_| assert!(b.press(&d, Key::Tab)));
                assert!(!b.press(&d, key), "{name}: no question");
                assert!(b.s.engine.snapshot().downloads.iter().all(|x| x.id != d.id), "{name}: deleted");
            }
        }
    }

    #[cfg(feature = "demo")]
    #[test]
    fn keys_choose_a_quality() {
        let mut b = Bench::new("keys");
        let mut list = b.s.snapshot.downloads.clone();
        let quality = |label: &str| Choice { label: label.into(), size: Some(9_000_000) };
        list[0].choices = vec![quality("1080p"), quality("720p"), quality("Sound only")];
        list[0].name = "Harbour at dawn.mp4".into();
        list[0].saved = false;
        let id = list[0].id;
        b.s.engine.put(list);
        b.cards.ask(id, false);
        let mut press = |key| {
            let d = b.s.engine.snapshot().downloads.iter().find(|d| d.id == id).unwrap().clone();
            let open = b.press(&d, key);
            let d = b.s.engine.snapshot().downloads.iter().find(|d| d.id == id).unwrap().clone();
            (d.choice, d.saved, open)
        };
        assert_eq!(press(Key::ArrowUp), (0, false, true));
        assert_eq!(press(Key::ArrowDown), (1, false, true));
        assert_eq!(press(Key::ArrowDown), (2, false, true));
        assert_eq!(press(Key::ArrowDown), (2, false, true));
        assert_eq!(press(Key::Enter), (2, true, true));
        assert_eq!(b.cards.running(), Some(id), "the same window goes on");
        let d = b.s.engine.snapshot().downloads.iter().find(|d| d.id == id).unwrap().clone();
        assert_eq!(d.dir, b.s.settings.dir_of(b.s.settings.folder_for("a.m4a")), "sound goes to Music");
    }

    #[test]
    fn always_save_changes_one_rule() {
        let mut s = settings();
        always_here(&mut s, "iso", Path::new("D:/x/Compressed"));
        assert_eq!(s, settings(), "it was there already");

        always_here(&mut s, "iso", Path::new("D:/x/Video"));
        assert_eq!(goes_to(&s, "a.iso"), Path::new("D:/x/Video"));
        assert_eq!(goes_to(&s, "a.zip"), Path::new("D:/x/Compressed"));

        always_here(&mut s, "iso", Path::new("D:/x"));
        assert_eq!(goes_to(&s, "a.iso"), Path::new("D:/x"), "back to everything else");
        assert!(s.folders.last().unwrap().types.is_empty());

        always_here(&mut s, "iso", Path::new("E:/Video"));
        assert_eq!(goes_to(&s, "a.iso"), Path::new("E:/Video"));
        assert_eq!(goes_to(&s, "a.mp4"), Path::new("D:/x/Video"), "the other Video stays");
        assert_eq!(s.folders.iter().filter(|f| f.types.is_empty()).count(), 1);

        // The new rule had only this type: it goes, instead of catching everything.
        always_here(&mut s, "iso", Path::new("D:/x/Music"));
        assert_eq!(goes_to(&s, "a.iso"), Path::new("D:/x/Music"));
        assert_eq!(s.folders.len(), settings().folders.len());
        assert_eq!(goes_to(&s, "a.unknown"), Path::new("D:/x"));
    }

    fn key(key: Key, pressed: bool) -> Event {
        Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE }
    }

    #[test]
    fn a_held_key_answers_one_question() {
        for k in [Key::Escape, Key::Enter] {
            let mut b = Bench::with_questions("held", 3);
            // Windows repeats a key that is held, and egui-winit does not say that it is a repeat.
            for n in 0..70 {
                b.frame(1.1 + n as f64 * 0.03, vec![key(k, true)]);
            }
            assert_eq!(b.cards.asks, [2, 3], "{k:?}");
            b.frame(3.3, vec![key(k, false)]);
            b.frame(3.4, vec![key(k, true)]);
            assert_eq!(b.cards.asks, [3], "{k:?}, pressed again");
        }
    }

    #[test]
    fn a_key_that_went_down_in_another_window_is_no_answer() {
        let mut g = Guard::default();
        let mut hears = |events: Vec<Event>, down: &[Key]| {
            let mut input = RawInput { events, ..Default::default() };
            g.hear(&mut input, false, false, |k| down.contains(&k));
            input.events.iter().filter(|e| matches!(e, Event::Key { pressed: true, .. })).count()
        };
        assert_eq!(hears(vec![Event::WindowFocused(true)], &[Key::Enter]), 0);
        assert_eq!(hears(vec![key(Key::Enter, true)], &[]), 0);
        assert_eq!(hears(vec![key(Key::Escape, true)], &[]), 1, "another key is an answer");
        assert_eq!(hears(vec![key(Key::Enter, false), key(Key::Enter, true)], &[]), 1);
        // Its release went to the window that got the keyboard.
        hears(vec![Event::WindowFocused(false)], &[]);
        assert_eq!(hears(vec![Event::WindowFocused(true), key(Key::Enter, true)], &[]), 1);
        // Typing goes on: only the keys that answer do not repeat.
        assert_eq!(hears(vec![key(Key::Backspace, true), key(Key::Backspace, true), key(Key::Backspace, true)], &[]), 3);
    }

    #[test]
    fn closing_the_window_is_no_answer_at_first() {
        let close = |g: &mut Guard, deaf, events| {
            let mut input = RawInput { events, ..Default::default() };
            input.viewports.entry(input.viewport_id).or_default().events.push(ViewportEvent::Close);
            g.hear(&mut input, deaf, false, |_| false);
            input.viewports[&input.viewport_id].close_requested()
        };
        assert!(!close(&mut Guard::default(), true, vec![]), "Alt+F4 was for the window before");
        assert!(close(&mut Guard::default(), false, vec![]));
        assert!(close(&mut Guard::default(), false, vec![key(Key::F4, true)]));
        // Held, it asks to close again and again.
        let mut g = Guard::default();
        close(&mut g, true, vec![key(Key::F4, true)]);
        assert!(!close(&mut g, false, vec![key(Key::F4, true)]));
        assert!(!close(&mut g, false, vec![]));
        assert!(close(&mut g, false, vec![key(Key::F4, false)]));
    }

    /// Where Tab stops, from no focus until it comes round.
    fn stops(b: &mut Bench) -> Vec<Rect> {
        let mut all = vec![];
        for _ in 0..12 {
            let at = b.time.unwrap() + 0.1;
            b.frame(at, vec![key(Key::Tab, true), key(Key::Tab, false)]);
            b.frame(at + 0.05, vec![]);
            let r = b.ctx.memory(|m| m.focused()).and_then(|f| b.ctx.read_response(f)).unwrap().rect;
            if all.contains(&r) {
                break;
            }
            all.push(r);
        }
        all
    }

    #[test]
    fn tab_comes_to_cancel_and_close_last() {
        let is_close = |r: &Rect| r.top() < 40.0 && r.right() > 400.0;
        for video in [false, true] {
            let mut b = Bench::with_questions(if video { "order-video" } else { "order" }, 1);
            if video {
                let choice = |label: &str| Choice { label: label.into(), size: Some(9_000_000) };
                let choices = vec![choice("1080p"), choice("720p")];
                b.s.snapshot = Arc::new(Snapshot { downloads: vec![Download { id: 1, choices, ..unanswered() }], ..Default::default() });
                b.frame(1.05, vec![]);
            }
            let all = stops(&mut b);
            let bottom = all.iter().map(|r| r.bottom()).fold(0.0, f32::max);
            let place = |find: &dyn Fn(&Rect) -> bool| all.iter().position(find).unwrap_or_else(|| panic!("{all:?}"));
            let main = place(&|r| r.bottom() == bottom && (r.right() - 395.0).abs() < 1.0);
            let cancel = place(&|r| r.bottom() == bottom && r.left() == 25.0);
            assert!(main < cancel, "{all:?}");
            match kit::is_mac() {
                true => assert_eq!(cancel + 1, all.len(), "the window has its own button: {all:?}"),
                false => assert_eq!((cancel + 2, place(&is_close) + 1), (all.len(), all.len()), "{all:?}"),
            }
        }
        // The other cards.
        let d = Download { id: 1, saved: true, ..unanswered() };
        for finished in [false, true] {
            let mut b = Bench::new(if finished { "order-done" } else { "order-runs" });
            b.s.snapshot = Arc::new(Snapshot { downloads: vec![d.clone()], ..Default::default() });
            if finished { b.cards.finish(&d, true, true, false) } else { b.cards.run(1, Duration::ZERO) }
            [0.0, 0.3, 1.0].into_iter().for_each(|at| _ = b.frame(at, vec![]));
            let all = stops(&mut b);
            assert_eq!((is_close(all.last().unwrap()), all.iter().filter(|r| is_close(r)).count()), kit::either((true, 1), (false, 0)), "{all:?}");
        }
    }

    #[test]
    fn who_types_on_answers_nothing() {
        let types = |b: &mut Bench, text: &str| {
            for c in text.chars() {
                let at = b.time.unwrap() + 0.05;
                let k = Key::from_name(&c.to_uppercase().to_string()).unwrap_or(Key::Space);
                b.frame(at, vec![key(k, true), Event::Text(c.into()), key(k, false)]);
            }
        };
        let press = |b: &mut Bench, k| {
            let at = b.time.unwrap() + 0.1;
            b.frame(at, vec![key(k, true), key(k, false)]);
            b.frame(at + 0.05, vec![]);
        };
        // A form in the browser, and the question has taken the keyboard.
        for tabs in 0..7 {
            let mut b = Bench::with_questions(&format!("form-{tabs}"), 1);
            types(&mut b, "Anna");
            (0..tabs).for_each(|_| press(&mut b, Key::Tab));
            types(&mut b, "Maria Smith");
            press(&mut b, Key::Enter);
            assert_eq!(b.cards.asks, [1], "after {tabs} times Tab");
            assert!(b.cards.running.is_none() && !b.cards.answer.always && !Popup::is_any_open(&b.ctx));
        }
        // Only the next one, then the person has seen the question.
        for k in [Key::Escape, Key::Enter] {
            let mut b = Bench::with_questions("typed", 1);
            types(&mut b, "Anna");
            press(&mut b, k);
            assert_eq!(b.cards.asks, [1], "{k:?}");
            press(&mut b, k);
            assert!(b.cards.asks.is_empty(), "{k:?}, pressed again");
        }
        // Typed while the question was too new to hear anything.
        let mut b = Bench::with_questions("typed-early", 2);
        b.cards.next();
        b.frame(1.1, vec![Event::Text("a".into())]);
        b.frame(1.7, vec![]);
        press(&mut b, Key::Escape);
        assert_eq!(b.cards.asks, [2]);
    }

    #[test]
    fn a_question_brings_a_minimised_window_back() {
        let mut c = Cards::default();
        c.ask(1, false);
        assert!(std::mem::take(&mut c.anew));
        c.ask(2, false);
        assert!(!c.anew, "it is on the screen, and says 1 of 2");
        c.ask(3, true);
        assert!(c.anew);
    }

    #[test]
    fn each_question_starts_with_its_own_focus() {
        let mut b = Bench::with_questions("focus", 3);
        let focus = |b: &Bench| b.ctx.memory(|m| m.focused());
        let mut at = 1.0;
        let mut press = |b: &mut Bench, k| {
            at += 0.1;
            b.frame(at, vec![key(k, true), key(k, false)]);
            at += 0.1;
            b.frame(at, vec![]);
        };
        // Folder, check box, Later, Save, Cancel.
        (0..5).for_each(|_| press(&mut b, Key::Tab));
        assert!(focus(&b).is_some());
        press(&mut b, Key::Enter);
        assert_eq!(b.cards.asks, [2, 3], "Cancel was pressed");
        assert_eq!(focus(&b), None);
        [2.5, 3.0].into_iter().for_each(|at| _ = b.frame(at, vec![]));
        b.frame(3.1, vec![key(Key::Enter, true), key(Key::Enter, false)]);
        assert_eq!((b.cards.asks.len(), b.cards.running()), (1, Some(2)), "Enter saves, as for the first one");
    }

    #[test]
    fn a_deleted_file_is_no_news() {
        // It was complete before the engine heard of "Stop and delete".
        let done = |id| Download { state: State::Finished, saved: true, ..Download { id, ..unanswered() } };
        let mut b = Bench::with_questions("deleted", 2);
        b.frame(1.1, vec![key(Key::Escape, true), key(Key::Escape, false)]);
        assert!(b.cards.is_deleted(1) && !b.cards.is_deleted(2), "a question answered with Cancel");
        b.cards.finish(&done(1), true, true, false);
        assert!(b.cards.finished.is_none());

        let mut b = Bench::new("deleted-running");
        b.s.snapshot = Arc::new(Snapshot { downloads: vec![Download { saved: true, ..unanswered() }], ..Default::default() });
        let id = unanswered().id;
        b.cards.run(id, Duration::ZERO);
        [0.0, 0.3, 1.0].into_iter().for_each(|at| _ = b.frame(at, vec![]));
        b.cards.running.as_mut().unwrap().sure = true;
        while b.cards.running.is_some() {
            // The order of Tab is not what this is about.
            let at = b.time.unwrap() + 1.0;
            assert!(at < 30.0, "Stop and delete was never reached");
            b.frame(at, vec![key(Key::Tab, true), key(Key::Tab, false)]);
            let on = b.ctx.memory(|m| m.focused()).and_then(|f| b.ctx.read_response(f)).is_some_and(|r| r.rect.left() > 200.0 && r.rect.top() > 100.0);
            if on {
                b.frame(at + 0.5, vec![key(Key::Enter, true), key(Key::Enter, false)]);
            }
        }
        assert!(b.cards.is_deleted(id));
        b.cards.finish(&done(id), true, true, false);
        assert!(!b.cards.is_open());
        // Gone from the list, so it is forgotten here as well.
        b.cards.tidy(&[]);
        assert!(!b.cards.is_deleted(id));
    }

    #[test]
    fn new_cards_are_deaf_for_half_a_second() {
        let mut c = Cards::default();
        c.ask(1, false);
        c.ask(2, false);
        assert!(c.is_deaf(10.0, true));
        c.notice(10.0);
        // On the screen from here on.
        assert!(c.is_deaf(10.2, false));
        c.notice(10.2);
        // Late frame: the click may have come before 10.7.
        assert!(c.is_deaf(10.75, false));
        assert!(!c.is_deaf(10.8, false));
        c.next();
        c.notice(10.8);
        assert!(c.is_deaf(11.3, false));
        assert!(!c.is_deaf(11.4, false));
    }

    #[test]
    fn the_empty_window_waits_for_typing() {
        let mut b = Bench::new("add");
        let show = |b: &mut Bench, events| b.show(events, |ui, b| add_link(ui, &mut b.s));
        let (said, open) = show(&mut b, vec![]);
        assert!(open && said.contains("Paste several links"), "{said}");
        show(&mut b, vec![Event::Text("ftp://a".into())]);
        assert_eq!(b.s.add.links, "ftp://a", "the field has the keyboard");
        assert!(show(&mut b, vec![]).0.contains("Not a web link: ftp://a"));
        let esc = Event::Key { key: Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE };
        assert!(!show(&mut b, vec![esc]).1);
    }

    #[test]
    fn every_paste_gets_a_line_of_its_own() {
        let mut b = Bench::new("pastes");
        b.s.add.open = true;
        let ctx = b.ctx.clone();
        let mut draw = |events: Vec<Event>| {
            b.show(events, |ui, b| {
                let mut a = std::mem::take(&mut b.s.add);
                links_field(ui, &mut a, "", 12.0, 14.0, 8.0);
                b.s.add = a;
                true
            });
            b.s.add.links.clone()
        };
        draw(vec![]);
        let id = links_id(&ctx);
        ctx.memory_mut(|m| m.request_focus(id));
        draw(vec![]);
        let paste = |t: &str| vec![Event::Paste(t.into())];
        let key = |key, modifiers| vec![Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }];
        assert_eq!(draw(paste("https://a.org/a.zip")), "https://a.org/a.zip");
        assert_eq!(draw(paste("https://a.org/b.zip\r\n")), "https://a.org/a.zip\nhttps://a.org/b.zip");
        // Part of a link belongs where the caret is.
        assert_eq!(draw(paste("?x=1")), "https://a.org/a.zip\nhttps://a.org/b.zip?x=1");
        // In front of another one, and in place of all of them.
        draw(key(Key::Home, Modifiers::COMMAND));
        draw(key(Key::Home, Modifiers::NONE));
        draw(key(Key::A, Modifiers::COMMAND));
        assert_eq!(draw(paste("https://a.org/c.zip")), "https://a.org/c.zip");
        draw(key(Key::Home, Modifiers::NONE));
        assert_eq!(draw(paste("https://a.org/d.zip")), "https://a.org/d.zip\nhttps://a.org/c.zip");
    }

    #[test]
    fn hosts_in_the_form_of_the_browsers() {
        let sent = |h| sent_host(h).unwrap_or_default();
        assert_eq!(sent("bücher.de"), "xn--bcher-kva.de");
        assert_eq!(sent("xn--bcher-kva.de"), "xn--bcher-kva.de");
        assert_eq!([sent("Example.COM"), sent("localhost"), sent("127.0.0.1")], ["example.com", "localhost", "127.0.0.1"]);
        assert!(["", "a..b", "me@a.org", "50%", "a,b", "what?", "com", "com.", "youtube", "example com", "5"].iter().all(|h| sent_host(h).is_none()));
    }

    #[cfg(feature = "real")]
    #[test]
    fn a_long_list_from_a_website_arrives_complete() {
        use std::{io::{Read, Write}, net::TcpListener};
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = server.local_addr().unwrap();
        std::thread::spawn(move || {
            for c in server.incoming() {
                std::thread::spawn(move || {
                    let (mut c, mut asked) = (c.unwrap(), [0; 4096]);
                    _ = c.read(&mut asked);
                    _ = c.write_all(&[&b"HTTP/1.1 200 OK\r\nContent-Length: 70000\r\nConnection: close\r\n\r\n"[..], &[7; 70_000]].concat());
                });
            }
        });
        let mut b = Bench::new("list");
        let list: String = (1..=60).map(|n| format!("Part {n}: http://{at}/part{n}.rar (500 MB), \n")).collect();
        b.s.add = AddLink { open: true, ..Default::default() };
        let mut events = vec![Event::Paste(list)];
        let (mut said, mut asked) = (String::new(), false);
        let end = Instant::now() + Duration::from_secs(60);
        for n in 0.. {
            assert!(Instant::now() < end, "{said}");
            b.s.snapshot = b.s.engine.snapshot();
            let ctx = b.ctx.clone();
            if n == 0 {
                ctx.memory_mut(|m| m.request_focus(UiId::unique(("links", ViewportId::ROOT))));
            }
            b.time = Some(f64::from(n) * 0.02);
            let open;
            (said, open) = b.show(if n == 1 { std::mem::take(&mut events) } else { vec![] }, |ui, b| add_link(ui, &mut b.s));
            if !asked && said.contains("60 files") && said.contains("together") {
                assert!(!said.contains("Not a web link"), "{said}");
                let s = std::mem::take(&mut b.s.add);
                b.s.add = AddLink { go: Some(Go::Download), ..s };
                asked = true;
            }
            if !open {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let done = |b: &Bench| b.s.engine.snapshot().downloads.iter().filter(|d| d.saved && d.state == State::Finished).count();
        while done(&b) < 60 {
            assert!(Instant::now() < end, "{} of 60", done(&b));
            std::thread::sleep(Duration::from_millis(20));
        }
        let files = std::fs::read_dir(b.dir.join("files/Compressed")).unwrap();
        assert!(files.map(|f| f.unwrap()).filter(|f| f.metadata().unwrap().len() == 70_000).count() == 60);
    }

    /// Draws "Add a link" until these words are there, and a little longer. False when it has closed.
    #[cfg(feature = "demo")]
    fn add_until(b: &mut Bench, words: &str) -> (String, bool) {
        for _ in 0..3000 {
            b.s.snapshot = b.s.engine.snapshot();
            b.time = Some(b.time.unwrap_or(0.0) + 0.02);
            let (said, open) = b.show(vec![], |ui, b| add_link(ui, &mut b.s));
            if said.contains(words) || !open {
                return (said, open);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        panic!("{words:?} does not come");
    }

    #[cfg(feature = "demo")]
    #[test]
    fn a_page_from_the_question_to_its_video() {
        let enter = |b: &mut Bench, later: f64| {
            b.time = Some(b.time.unwrap() + later);
            b.show(vec![key(Key::Enter, true)], |ui, b| add_link(ui, &mut b.s));
            b.show(vec![key(Key::Enter, false)], |ui, b| add_link(ui, &mut b.s))
        };
        let has = |said: &str, yes: &[&str], no: &[&str]| {
            let lines: Vec<_> = said.lines().collect();
            assert!(yes.iter().all(|w| lines.contains(w)) && !no.iter().any(|w| lines.contains(w)), "{said}");
        };
        for alone in [false, true] {
            let mut b = Bench::new(if alone { "page-alone" } else { "page" });
            b.s.engine.page_is("helper");
            b.s.add = AddLink { open: true, ..Default::default() };
            if alone { b.s.add = AddLink::page("https://vimeo.com/76979871".into(), 1) } else { b.s.add.paste("https://vimeo.com/76979871") }
            let (said, _) = add_until(&mut b, "This page needs a helper");
            let mb = kit::either(24, 38);
            has(&said, &[&format!("yt-dlp finds the video. Free, {mb} MB, from GitHub."), "Cancel", "Get it"], &["Download", "Later"]);
            assert_eq!(said.contains("from vimeo.com"), alone);
            assert_eq!(said.contains("Paste several links"), !alone);
            // Meant for "Download", which was there a moment ago.
            enter(&mut b, 0.01);
            let (said, _) = add_until(&mut b, "This page needs a helper");
            has(&said, &["Get it"], &[]);
            enter(&mut b, 1.0);
            let (said, _) = add_until(&mut b, "Getting yt-dlp");
            has(&said, &[&format!("9 of {mb} MB"), "Cancel"], &["Get it", "Download", "Later"]);
            b.s.engine.page_is("looking");
            let (said, _) = add_until(&mut b, "Looking for the video");
            has(&said, &["This takes a few seconds.", "Cancel"], &["Later", "Get it"]);
            assert_eq!(said.lines().any(|l| l == "Download"), !alone);
            assert!(enter(&mut b, 1.0).1 && b.s.found.is_none());
            // Its qualities have a window of their own.
            b.s.engine.page_is("found");
            assert!(!add_until(&mut b, "never").1);
            assert_eq!(b.s.found, Some(8));
            assert!(b.s.add.links.is_empty() && b.s.started.is_none());
        }
        for (state, title) in [("none", "No video on this page"), ("protected", "This video is copy-protected"), ("offline", "You're offline"), ("signin", "This page wants you to sign in")] {
            let mut b = Bench::new("page-no");
            b.s.engine.page_is(state);
            b.s.add = AddLink { open: true, ..Default::default() };
            b.s.add.paste("https://vimeo.com/76979871");
            let (said, _) = add_until(&mut b, title);
            has(&said, &["Download", "Cancel"], &["Later", "Get it"]);
            assert!(enter(&mut b, 1.0).1);
        }
    }

    #[cfg(feature = "demo")]
    #[test]
    fn a_page_does_not_hold_up_files() {
        let mut b = Bench::new("page-files");
        b.s.engine.page_is("helper");
        b.s.add = AddLink { open: true, ..Default::default() };
        b.s.add.paste("https://example.org/a.zip https://example.org/b.zip https://vimeo.com/76979871");
        let (said, _) = add_until(&mut b, "4.2 GB together");
        assert!(said.contains("2 files") && said.contains("vimeo.com needs a helper. Swath asks next.") && !said.contains("Get it"), "{said}");
        let mut a = std::mem::take(&mut b.s.add);
        a.press(Go::Download, &b.s, &b.ctx);
        b.s.add = a;
        let (said, open) = add_until(&mut b, "Get it");
        assert!(open && said.contains("This page needs a helper") && b.s.add.links == "https://vimeo.com/76979871", "{said}");
        assert_eq!(b.s.engine.snapshot().downloads.iter().filter(|d| d.id >= 500 && d.saved).count(), 2);
    }

    #[test]
    fn whats_new_leads_to_the_update_or_away() {
        let mut b = Bench::new("news");
        let r = |v: &str| Release { version: v.into(), notes: vec!["Faster".into(), "Smoother".into()], size: 1, zip: "z".into(), signature: "s".into() };
        let mut w = News::default();
        let mut show = |b: &mut Bench, at: f64, e: Vec<Event>| {
            b.time = Some(at);
            b.show(e, |ui, b| news(ui, &mut w, &mut b.s))
        };
        assert!(!show(&mut b, 0.0, vec![]).1, "nothing to tell");
        b.s.updates.pretend(r("99.0.0"), 1, 0);
        show(&mut b, 1.0, vec![]);
        let (said, open) = show(&mut b, 2.0, vec![]);
        assert!(open && ["Version 99.0.0", "What's new", "Faster", "Smoother", "Not now", "Update now"].iter().all(|t| said.contains(t)), "{said}");
        assert!(!show(&mut b, 3.0, vec![key(Key::Escape, true)]).1 && b.s.updates.step == crate::update::Step::Rest);
        show(&mut b, 4.0, vec![key(Key::Escape, false)]);
        assert!(!show(&mut b, 5.0, vec![key(Key::Enter, true)]).1);
        assert!(b.s.updates.step == crate::update::Step::Getting && b.s.updates.page);
        // About the version that is here there is only something to read.
        b.s.updates.pretend(r(crate::update::VERSION), 1, 0);
        show(&mut b, 6.0, vec![key(Key::Enter, false)]);
        let said = show(&mut b, 7.0, vec![]).0;
        assert!(said.contains("Done") && !said.contains("Update now"), "{said}");
    }

    #[cfg(feature = "demo")]
    #[test]
    fn feedback_goes_out_or_stays_in_the_window() {
        let mut b = Bench::new("feedback");
        let mut w = Feedback::default();
        let mut at = 0.0;
        let mut show = |b: &mut Bench, e: Vec<Event>| {
            at += 1.0;
            b.time = Some(at);
            b.show(e, |ui, b| feedback(ui, &mut w, &mut b.s))
        };
        b.s.feedback.start(Topic::Idea);
        let both = |b: &mut Bench, show: &mut dyn FnMut(&mut Bench, Vec<Event>) -> (String, bool), e| {
            show(b, e);
            show(b, vec![])
        };
        let (said, open) = both(&mut b, &mut show, vec![]);
        let all = ["Suggest an idea", "What do you miss?", "Write it in your own words.", "Add a picture or video", here("Or press Ctrl+V"), "Your words are public on GitHub. Your files are not.", "Cancel", "Send"];
        assert!(open && all.iter().all(|t| said.contains(t)), "{said}");
        // Nothing to send yet. The text box has the keyboard from the start, and Enter is a new line there.
        let click = |p: eframe::egui::Pos2| {
            let button = |pressed| Event::PointerButton { pos: p, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            vec![Event::PointerMoved(p), button(true), button(false)]
        };
        let send = b.places["Send"];
        both(&mut b, &mut show, click(send));
        assert!(b.s.feedback.step == Went::Writing);
        b.ctx.memory_mut(|m| m.request_focus(UiId::unique("feedback")));
        both(&mut b, &mut show, vec![Event::Text("A clock".into()), key(Key::Enter, true), key(Key::Enter, false), Event::Text("please".into())]);
        assert_eq!(b.s.feedback.text, "A clock\nplease");
        // A screenshot comes with Ctrl+V and goes again.
        let (said, _) = both(&mut b, &mut show, vec![Event::PasteImage(ColorImage::filled([4, 4], Color32::RED).into())]);
        assert!(said.contains("Screenshot ") && said.contains("Add another") && !said.contains(here("Or press Ctrl+V")), "{said}");
        b.s.feedback.files.clear();
        // The demo has no internet.
        both(&mut b, &mut show, vec![]);
        let send = b.places["Send"];
        show(&mut b, click(send));
        let failed = (0..300).any(|_| {
            std::thread::sleep(Duration::from_millis(2));
            show(&mut b, vec![]).0.contains("Could not send it. You're offline. Your text stays here.")
        });
        let (said, open) = show(&mut b, vec![]);
        assert!(failed && open && said.contains("Try again") && said.contains("please"), "{said}");
        // On its way: Cancel brings the form back and does not close it.
        b.s.feedback.pretend(&[("a.mp4", 18_000_000)], Went::Sending, 7_700_000);
        let (said, _) = both(&mut b, &mut show, vec![]);
        assert!(said.contains("Sending, 7.7 of 18 MB") && !said.contains("Add another"), "{said}");
        let cancel = b.places["Cancel"];
        assert!(show(&mut b, click(cancel)).1 && b.s.feedback.step == Went::Writing && b.s.feedback.text.contains("clock"));
        b.s.feedback.pretend(&[], Went::Sent(12, String::new()), 0);
        // The form fades out first.
        (0..10).for_each(|_| _ = show(&mut b, vec![]));
        let (said, _) = show(&mut b, vec![]);
        assert!(["Thank you", "Number 12 on the list of ideas.", "You can see there when it is done.", "See it on GitHub"].iter().all(|t| said.contains(t)), "{said}");
        assert!(!show(&mut b, vec![key(Key::Enter, true)]).1);
    }

    #[test]
    fn words_between_links_do_not_matter() {
        let wrong = |t: &str| {
            let (good, bad) = links(t);
            (good.len(), no_link(&good, &bad).map(String::from))
        };
        assert_eq!(wrong("Part 1: <https://a.org/1.rar>, 500 MB; 1/2\nhttps://a.org/2.rar;"), (2, None));
        assert_eq!(wrong("https://a.org/1.rar a.org/2.rar"), (1, Some("a.org/2.rar".into())), "a file that would be missing");
        assert_eq!(wrong("https://a.org/1.rar ftp://a.org/2"), (1, Some("ftp://a.org/2".into())));
        assert_eq!(wrong("only words"), (0, Some("only".into())));
    }

    #[test]
    fn finds_links() {
        let (good, bad) = links(" https://a.org/x.zip\r\nHTTP://B.org:8080/y?z=1\nhttps://a.org/x.zip\n\n");
        assert_eq!((good, bad), (vec!["https://a.org/x.zip", "HTTP://B.org:8080/y?z=1"], vec![]));
        for no in ["example.org/a.zip", "ftp://a.org/x", "file:///c:/x", "https://", "https:///x", "javascript://a"] {
            assert_eq!(links(no).0, Vec::<&str>::new(), "{no}");
        }
        assert_eq!(host("https://me:pw@Example.org:444/a").as_deref(), Some("example.org"));
        assert_eq!(host("http://[::1]:80/a").as_deref(), Some("[::1]"));
        assert_eq!(host("https://good.org\\@evil.org/").as_deref(), Some("good.org"));
        assert_eq!(name_in("https://a.org/files/x.zip?k=/1"), "x.zip");
    }
}
