//! Colours, fonts and controls. Values come from docs/SPEC.md and the Figma page "Zen design".
//! Signatures are fixed: both window files build against them.
use eframe::egui::{
    self, Align, Align2, Color32, Context, CornerRadius, CursorIcon, Event, EventFilter, FontFamily, FontId, FontTweak, Frame, Galley, Id, InnerResponse, Key,
    LayerId, Layout, Margin, Modifiers, Order, Painter, Popup, Pos2, Rect, RectAlign, Response, Role, Sense, Shadow, Shape, Stroke, StrokeKind, TextEdit, TextFormat,
    TextStyle, Tooltip, Ui, UiBuilder, Vec2, ViewportBuilder, ViewportId, WidgetInfo,
    emath::TSTransform,
    epaint::{ClippedShape, RectShape, text::VariationCoords},
    layers::ShapeIdx,
    lerp, pos2,
    text::{ByteIndex, FontData, FontDefinitions, LayoutJob, LayoutSection, TextWrapping},
    vec2,
};
use std::{
    borrow::Cow,
    collections::HashMap,
    ops::RangeInclusive,
    path::PathBuf,
    sync::{Arc, LazyLock},
};

/// The look and the ways of the Mac. The demo has them on Windows too, with SWATH_LOOK=mac.
pub fn is_mac() -> bool {
    static LOOK: LazyLock<bool> = LazyLock::new(|| cfg!(feature = "demo") && std::env::var("SWATH_LOOK").is_ok_and(|l| l == "mac"));
    cfg!(target_os = "macos") || *LOOK
}

/// For the few places where the two differ. Words are in `words::here`.
pub fn either<T>(windows: T, mac: T) -> T {
    if is_mac() { mac } else { windows }
}

/// The key that shortcuts have.
pub fn command() -> Modifiers {
    either(Modifiers::CTRL, Modifiers::COMMAND)
}

#[derive(Clone, Copy)]
pub struct Colors {
    pub shell: Color32,
    pub shell_tone: Color32,
    pub raised: Color32,
    pub canvas: Color32,
    pub canvas_tone: Color32,
    pub line: Color32,
    pub outline: Color32,
    pub text: Color32,
    pub text_2: Color32,
    pub track: Color32,
    pub moss: Color32,
    pub waiting: Color32,
    pub failed: Color32,
}

const fn c(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

pub const LIGHT: Colors = Colors {
    shell: c(0xDFE0D8),
    shell_tone: c(0xD2D3CA),
    raised: c(0xF6F6F2),
    canvas: c(0xFAFAF7),
    canvas_tone: c(0xEFEFEA),
    line: c(0xCDCEC5),
    outline: c(0x7E8077),
    text: c(0x23241F),
    text_2: c(0x565850),
    track: c(0xD6D7CE),
    moss: c(0x3F6B52),
    waiting: c(0x7D4F0C),
    failed: c(0xA8382B),
};

pub const DARK: Colors = Colors {
    shell: c(0x1C1D1A),
    shell_tone: c(0x2C2D29),
    raised: c(0x393B35),
    canvas: c(0x272824),
    canvas_tone: c(0x31332E),
    line: c(0x3A3C36),
    outline: c(0x82847A),
    text: c(0xE6E5DA),
    text_2: c(0xA9AAA0),
    track: c(0x43453E),
    moss: c(0x9CC7A8),
    waiting: c(0xDDB06A),
    failed: c(0xF0968A),
};

/// Of the theme in use; between the two for a moment when it changes.
pub fn colors(ctx: &Context) -> Colors {
    let dark = if ctx.theme() == egui::Theme::Dark { 1.0 } else { 0.0 };
    // Every window has its own frames, and one that was hidden starts with the new colours.
    match glide(ctx, Id::unique(("theme", ctx.viewport_id())), dark, motion::THEME) {
        0.0 => LIGHT,
        1.0 => DARK,
        t => between(&LIGHT, &DARK, t),
    }
}

fn between(a: &Colors, b: &Colors, t: f32) -> Colors {
    let mix = |a: Color32, b: Color32| a.lerp_to_gamma(b, t);
    Colors {
        shell: mix(a.shell, b.shell),
        shell_tone: mix(a.shell_tone, b.shell_tone),
        raised: mix(a.raised, b.raised),
        canvas: mix(a.canvas, b.canvas),
        canvas_tone: mix(a.canvas_tone, b.canvas_tone),
        line: mix(a.line, b.line),
        outline: mix(a.outline, b.outline),
        text: mix(a.text, b.text),
        text_2: mix(a.text_2, b.text_2),
        track: mix(a.track, b.track),
        moss: mix(a.moss, b.moss),
        waiting: mix(a.waiting, b.waiting),
        failed: mix(a.failed, b.failed),
    }
}

// Motion. One curve, one list of times, a few patterns. All of it follows "Animation effects" in
// Windows through `Style::animation_time`: 0 there means that everything changes at once.

/// Seconds.
pub mod motion {
    /// Press and hover.
    pub const TOUCH: f32 = 0.1;
    /// Knobs, highlights and rows of the list.
    pub const SLIDE: f32 = 0.18;
    /// Ticks, dots and symbols that change their meaning.
    pub const SYMBOL: f32 = 0.14;
    /// A settings page or another list.
    pub const PAGE: f32 = 0.16;
    /// Main window to Settings and back, and the content of a pop-up.
    pub const TURN: f32 = 0.2;
    /// The old content of a pop-up, before the new one comes.
    pub const LEAVE: f32 = 0.09;
    /// A pop-up of a new size, from nothing to solid.
    pub const SOLID: f32 = 0.16;
    pub const THEME: f32 = 0.2;
    /// Menus. The style has this time too, because egui fades new pop-ups in by itself.
    pub const OPEN: f32 = 0.14;
    pub const CLOSE: f32 = 0.08;
}

/// The one curve, cubic-bezier(0.165, 0.84, 0.44, 1): quick at first, with a long soft end.
fn curve(t: f32) -> f32 {
    let at = |a: f32, b: f32, u: f32| 3.0 * a * u * (1.0 - u).powi(2) + 3.0 * b * u * u * (1.0 - u) + u.powi(3);
    if t <= 0.0 || t >= 1.0 {
        return t.clamp(0.0, 1.0);
    }
    let (mut low, mut high) = (0.0, 1.0);
    for _ in 0..16 {
        let u = (low + high) / 2.0;
        if at(0.165, 0.44, u) < t { low = u } else { high = u }
    }
    at(0.84, 1.0, low)
}

/// A value on the way to its target.
#[derive(Clone, Copy, Debug)]
struct Way {
    from: f32,
    to: f32,
    start: f64,
    /// The last frame that asked for it.
    frame: u64,
}

impl Way {
    fn rest(at: f32, frame: u64) -> Way {
        Way { from: at, to: at, start: f64::NEG_INFINITY, frame }
    }

    fn moves(&self, now: f64, time: f32) -> bool {
        now - self.start < time as f64
    }

    fn at(&self, now: f64, time: f32) -> f32 {
        // Exact at the end, so that callers can compare.
        if self.moves(now, time) { lerp(self.from..=self.to, curve((now - self.start) as f32 / time)) } else { self.to }
    }

    /// A new target counts from where the value is now.
    fn aim(&mut self, to: f32, now: f64, time: f32) {
        if to != self.to {
            *self = Way { from: self.at(now, time), to, start: now, ..*self };
        }
    }
}

/// `time`, or 0 when Windows wants no animations.
pub fn seconds(ctx: &Context, time: f32) -> f32 {
    if ctx.global_style().animation_time > 0.0 { time } else { 0.0 }
}

fn way(ctx: &Context, id: Id, to: f32, time: f32, first: f32) -> f32 {
    let time = seconds(ctx, time);
    let (now, frame) = (ctx.input(|i| i.time), ctx.cumulative_frame_nr());
    let (value, moves) = ctx.data_mut(|d| {
        let w = d.get_temp_mut_or_insert_with(id, || Way::rest(first, frame));
        if frame > w.frame + 1 {
            *w = Way::rest(first, frame);
        }
        w.frame = frame;
        w.aim(to, now, time);
        (w.at(now, time), w.moves(now, time))
    });
    if moves {
        ctx.request_repaint();
    }
    value
}

/// Eases to `to` and turns round where it is. What was not on the screen just now starts at its target.
pub fn glide(ctx: &Context, id: Id, to: f32, time: f32) -> f32 {
    way(ctx, id, to, time, to)
}

/// 0 to 1 while `on`, and back. Takes no memory at 0, so it is right for things there are many of.
pub fn blend(ctx: &Context, id: Id, on: bool, time: f32) -> f32 {
    if !on && ctx.data(|d| d.get_temp::<Way>(id)).is_none() {
        return 0.0;
    }
    let t = way(ctx, id, if on { 1.0 } else { 0.0 }, time, 0.0);
    if !on && t == 0.0 {
        ctx.data_mut(|d| d.remove::<Way>(id));
    }
    t
}

/// What was there before `is`, and how far the change has come, 0 to 1. A change that is taken back
/// turns round where it is.
pub fn change<T: Clone + PartialEq + Send + Sync + 'static>(ctx: &Context, id: Id, is: T, time: f32) -> (T, f32) {
    let time = seconds(ctx, time);
    let (now, frame) = (ctx.input(|i| i.time), ctx.cumulative_frame_nr());
    let (was, t, moves) = ctx.data_mut(|d| {
        let (was, last, w) = d.get_temp_mut_or_insert_with(id, || (is.clone(), is.clone(), Way::rest(1.0, frame)));
        if frame > w.frame + 1 {
            (*was, *last, *w) = (is.clone(), is.clone(), Way::rest(1.0, frame));
        }
        w.frame = frame;
        if *last != is {
            let from = if *was == is { 1.0 - w.at(now, time) } else { 0.0 };
            *was = std::mem::replace(last, is);
            *w = Way { from, to: 1.0, start: now, frame };
        }
        (was.clone(), w.at(now, time), w.moves(now, time))
    });
    if moves {
        ctx.request_repaint();
    }
    (was, t)
}

/// 0 to 1 since `start`, a time from `input(|i| i.time)`.
pub fn progress(ctx: &Context, start: f64, time: f32) -> f32 {
    let w = Way { from: 0.0, to: 1.0, start, frame: 0 };
    let (now, time) = (ctx.input(|i| i.time), seconds(ctx, time));
    if w.moves(now, time) {
        ctx.request_repaint();
    }
    w.at(now, time)
}

/// Numbers that come in a few times a second, on their way from the last ones to the new ones.
#[derive(Clone)]
struct Run {
    from: Vec<(f32, f32)>,
    to: Vec<(f32, f32)>,
    /// When `to` came, and how long the way takes.
    at: f64,
    time: f32,
    frame: u64,
}

impl Run {
    fn now(&self, now: f64) -> Vec<(f32, f32)> {
        let t = if self.time > 0.0 { ((now - self.at) as f32 / self.time).clamp(0.0, 1.0) } else { 1.0 };
        let mix = |(a, b): (&(f32, f32), &(f32, f32))| (lerp(a.0..=b.0, t), lerp(a.1..=b.1, t));
        if t < 1.0 { self.from.iter().zip(&self.to).map(mix).collect() } else { self.to.clone() }
    }

    fn aim(&mut self, to: &[(f32, f32)], now: f64, step: f32) {
        if self.to == to {
            return;
        }
        let shown = self.now(now);
        let far = shown.iter().zip(to).map(|(a, b)| (a.0 * a.1 - b.0 * b.1).abs()).fold(0.0, f32::max);
        // About as long as it takes until the next ones are here.
        let time = if to.len() == shown.len() && far >= step { ((now - self.at) as f32).clamp(0.1, 0.5) } else { 0.0 };
        *self = Run { from: shown, to: to.to_vec(), at: now, time, ..*self };
    }
}

/// Lets the parts of a bar grow evenly between two updates. The one motion without the curve, because
/// slowing down before every update would look like a stutter. Changes below `step`, a share of the bar,
/// show at once: a large file moves less than a pixel each time and needs no frames in between.
pub fn run(ctx: &Context, id: Id, to: &[(f32, f32)], step: f32) -> Vec<(f32, f32)> {
    let (now, frame, on) = (ctx.input(|i| i.time), ctx.cumulative_frame_nr(), seconds(ctx, 1.0) > 0.0);
    let (shown, moves) = ctx.data_mut(|d| {
        let new = || Run { from: vec![], to: to.to_vec(), at: now, time: 0.0, frame };
        let r = d.get_temp_mut_or_insert_with(id, new);
        if !on || frame > r.frame + 1 {
            *r = new();
        }
        r.frame = frame;
        r.aim(to, now, step);
        (r.now(now), now - r.at < r.time as f64)
    });
    if moves {
        ctx.request_repaint();
    }
    shown
}

/// Marks the place in the picture for `transform`.
fn first_shape(ui: &Ui) -> ShapeIdx {
    ui.ctx().graphics_mut(|g| g.entry(ui.layer_id()).next_idx())
}

/// Moves what was painted since `from`, inside `clip`. Only the picture: controls stay where they are, so
/// a click lands where it belongs. Text is blurred a little until this stops, and sharp then.
fn transform(ui: &Ui, from: ShapeIdx, how: TSTransform, clip: Rect) {
    ui.ctx().graphics_mut(|g| {
        let list = g.entry(ui.layer_id());
        let end = list.next_idx();
        list.transform_after_rounding_range(from, end, how);
        for i in from.0..end.0 {
            list.mutate_shape(ShapeIdx(i), |s| s.clip_rect = s.clip_rect.intersect(clip));
        }
    });
}

fn scaled(scale: f32, around: Pos2) -> TSTransform {
    TSTransform::new(around.to_vec2() * (1.0 - scale), scale)
}

/// Fades in what `add` paints and moves it into place, `from` away at `t` 0. See `change` for `t`.
pub fn come_in<R>(ui: &mut Ui, t: f32, from: Vec2, add: impl FnOnce(&mut Ui) -> R) -> R {
    if t >= 1.0 {
        return add(ui);
    }
    let (start, before) = (first_shape(ui), ui.opacity());
    ui.multiply_opacity(t);
    let r = add(ui);
    ui.set_opacity(before);
    transform(ui, start, TSTransform::from_translation(from * (1.0 - t)), ui.clip_rect());
    r
}

/// What `add` paints, kept for `paint_again`.
pub fn picture(ui: &mut Ui, add: impl FnOnce(&mut Ui)) -> Vec<ClippedShape> {
    let from = first_shape(ui);
    add(ui);
    ui.ctx().graphics(|g| g.get(ui.layer_id()).map_or(vec![], |l| l.all_entries().skip(from.0).cloned().collect()))
}

/// Something that is gone, for as long as it takes to fade. Nothing in it can be clicked or read out.
pub fn paint_again(p: &Painter, shapes: &[ClippedShape], by: Vec2, clip: Rect, opacity: f32) {
    let mut p = p.clone();
    p.multiply_opacity(opacity);
    for s in shapes {
        p.set_clip_rect(s.clip_rect.translate(by).intersect(clip));
        let mut shape = s.shape.clone();
        shape.translate(by);
        p.add(shape);
    }
}

/// Shrinks what was painted since `from` to 98 % while the person holds it.
fn press(ui: &Ui, r: &Response, from: ShapeIdx) {
    let held = blend(ui.ctx(), r.id.with("held"), r.is_pointer_button_down_on(), motion::TOUCH);
    if held > 0.0 {
        transform(ui, from, scaled(1.0 - 0.02 * held, r.rect.center()), Rect::EVERYTHING);
    }
}

/// The same for controls that are drawn elsewhere.
pub fn pressed<R>(ui: &mut Ui, r: &Response, add: impl FnOnce(&mut Ui) -> R) -> R {
    let from = first_shape(ui);
    let out = add(ui);
    press(ui, r, from);
    out
}

/// The highlight of a group of choices: slides from the old to the new one, and fades when the choice
/// comes from or goes to another group. Draw it above the fills and below the words. `origin` is a point
/// that moves along with the group, so that scrolling is not a motion. Returns where it is and how solid.
pub fn slide(ui: &Ui, id: Id, chosen: Option<usize>, origin: Pos2, rect: impl Fn(usize) -> Rect, radius: f32, fill: Color32) -> (Rect, f32) {
    let place = ui.painter().add(Shape::Noop);
    slide_at(ui, place, id, chosen, origin, rect, radius, fill)
}

/// The same at a place in the picture that was kept free with `Shape::Noop`.
#[allow(clippy::too_many_arguments)]
pub fn slide_at(
    ui: &Ui,
    place: ShapeIdx,
    id: Id,
    chosen: Option<usize>,
    origin: Pos2,
    rect: impl Fn(usize) -> Rect,
    radius: f32,
    fill: Color32,
) -> (Rect, f32) {
    let ctx = ui.ctx();
    let (was, t) = change(ctx, id, chosen, motion::SLIDE);
    let (at, solid) = match (was, chosen) {
        (was, Some(n)) => {
            let to = rect(n);
            let x = glide(ctx, id.with("x"), to.left() - origin.x, motion::SLIDE);
            let y = glide(ctx, id.with("y"), to.top() - origin.y, motion::SLIDE);
            (Rect::from_min_size(origin + vec2(x, y), to.size()), if was.is_some() { 1.0 } else { t })
        }
        (Some(n), None) if t < 1.0 => (rect(n), 1.0 - t),
        _ => return (Rect::NOTHING, 0.0),
    };
    ui.painter().set(place, RectShape::filled(at, radius, fill.gamma_multiply(solid)));
    (at, solid)
}

/// A symbol that can change its meaning: the old one fades, the new one grows from 80 %.
pub fn symbol(ui: &Ui, id: Id, at: Pos2, glyph: &str, font: Font, color: Color32) {
    let (was, t) = change(ui.ctx(), id, glyph.chars().next(), motion::SYMBOL);
    if t >= 1.0 {
        put(ui, at, Align2::CENTER_CENTER, glyph, font, color);
        return;
    }
    put(ui, at, Align2::CENTER_CENTER, &was.map(String::from).unwrap_or_default(), font, color.gamma_multiply(1.0 - t));
    let from = first_shape(ui);
    put(ui, at, Align2::CENTER_CENTER, glyph, font, color.gamma_multiply(t));
    transform(ui, from, scaled(0.8 + 0.2 * t, at), Rect::EVERYTHING);
}

/// The last picture of a pop-up, to fade it out when it is gone.
#[derive(Clone)]
struct Shown {
    shapes: Arc<Vec<ClippedShape>>,
    open: Way,
    close: Way,
}

/// Lets a pop-up grow from 97 % at the place it belongs to, and fade when it closes. Call it every frame
/// with what `Popup::show` returned.
pub fn unfold<R>(ctx: &Context, id: Id, place: Rect, shown: Option<InnerResponse<R>>) -> Option<R> {
    let (now, frame) = (ctx.input(|i| i.time), ctx.cumulative_frame_nr());
    let old = ctx.data(|d| d.get_temp::<Shown>(id));
    let Some(shown) = shown else {
        let Some(mut old) = old else { return None };
        let time = seconds(ctx, motion::CLOSE);
        if old.open.frame + 1 == frame && old.close.start < old.open.start {
            old.close = Way { from: 1.0, to: 0.0, start: now, frame };
        }
        if !old.close.moves(now, time) {
            ctx.data_mut(|d| d.remove::<Shown>(id));
            return None;
        }
        let layer = LayerId::new(Order::Foreground, id.with("closing"));
        paint_again(&ctx.layer_painter(layer), &old.shapes, Vec2::ZERO, Rect::EVERYTHING, old.close.at(now, time));
        ctx.data_mut(|d| d.insert_temp(id, old));
        ctx.request_repaint();
        return None;
    };
    let time = seconds(ctx, motion::OPEN);
    let mut open = Way { from: 0.0, to: 1.0, start: now, frame };
    if let Some(old) = old.filter(|o| o.open.frame + 1 >= frame) {
        open.start = old.open.start;
    }
    let layer = shown.response.layer_id;
    let t = open.at(now, time);
    let shapes = ctx.graphics_mut(|g| {
        let list = g.entry(layer);
        let shapes = Arc::new(list.all_entries().cloned().collect());
        if t < 1.0 {
            let r = shown.response.rect;
            list.transform_after_rounding(scaled(0.97 + 0.03 * t, place.center().clamp(r.min, r.max)));
        }
        shapes
    });
    ctx.data_mut(|d| d.insert_temp(id, Shown { shapes, open, close: Way::rest(0.0, frame) }));
    if open.moves(now, time) {
        ctx.request_repaint();
    }
    Some(shown.inner)
}

/// Text styles from Figma: Title is Constantia 24/32, the rest Segoe UI. On the Mac New York and San Francisco, which
/// is larger, so it gets one point less in lines of the same height.
#[derive(Clone, Copy, PartialEq)]
pub enum Font {
    Title,         // 24/32 Constantia
    Heading,       // 20/28 semibold
    Body,          // 14/20
    BodyStrong,    // 14/20 semibold
    Caption,       // 12/16
    CaptionStrong, // 12/16 semibold
    Icon,          // 16 Segoe Fluent Icons
    IconCaption,   // 13 Segoe Fluent Icons, beside Caption
    IconMiddle,    // 12 Segoe Fluent Icons
    IconSmall,     // 10 Segoe Fluent Icons
}

const STRONG: &str = "strong";
const TITLE: &str = "title";
const ICONS: &str = "icons";

impl Font {
    pub fn id(self) -> FontId {
        let (size, family) = match self {
            Font::Title => (24.0, TITLE),
            Font::Heading => (either(20.0, 19.0), STRONG),
            Font::BodyStrong => (either(14.0, 13.0), STRONG),
            Font::CaptionStrong => (either(12.0, 11.0), STRONG),
            Font::Icon => (16.0, ICONS),
            Font::IconCaption => (13.0, ICONS),
            Font::IconMiddle => (12.0, ICONS),
            Font::IconSmall => (10.0, ICONS),
            Font::Body => return FontId::proportional(either(14.0, 13.0)),
            Font::Caption => return FontId::proportional(either(12.0, 11.0)),
        };
        FontId::new(size, FontFamily::Name(family.into()))
    }

    fn line_height(self) -> f32 {
        match self {
            Font::Title => 32.0,
            Font::Heading => 28.0,
            Font::Body | Font::BodyStrong => 20.0,
            Font::Caption | Font::CaptionStrong | Font::Icon | Font::IconCaption => 16.0,
            Font::IconMiddle | Font::IconSmall => 12.0,
        }
    }

    /// The size of Apple's symbol in the same place.
    #[cfg(target_os = "macos")]
    fn points(self) -> Option<f32> {
        match self {
            Font::Icon => Some(14.0),
            Font::IconCaption => Some(12.0),
            Font::IconMiddle => Some(11.0),
            Font::IconSmall => Some(10.0),
            _ => None,
        }
    }
}

/// Segoe Fluent Icons. On the Mac Apple's symbols take their place, see `apple`.
pub mod icon {
    pub const TO_TRAY: &str = "\u{E90E}";
    pub const MINIMISE: &str = "\u{E921}";
    pub const MAXIMISE: &str = "\u{E922}";
    pub const RESTORE: &str = "\u{E923}";
    pub const CLOSE: &str = "\u{E8BB}";
    pub const PAUSE: &str = "\u{E769}";
    pub const PLAY: &str = "\u{E768}";
    pub const MORE: &str = "\u{E712}";
    pub const DOWN: &str = "\u{E70D}";
    pub const RIGHT: &str = "\u{E76C}";
    pub const FOLDER: &str = "\u{E8B7}";
    pub const OPEN_FOLDER: &str = "\u{E838}";
    pub const ALL: &str = "\u{E71D}";
    pub const ACTIVE: &str = "\u{E896}";
    pub const DONE: &str = "\u{E73E}";
    pub const ZIP: &str = "\u{F012}";
    pub const DOCUMENT: &str = "\u{E8A5}";
    pub const IMAGE: &str = "\u{E8B9}";
    pub const MUSIC: &str = "\u{EC4F}";
    pub const PROGRAM: &str = "\u{ECAA}";
    pub const VIDEO: &str = "\u{E714}";
    pub const ADD: &str = "\u{E710}";
    pub const LESS: &str = "\u{E738}";
    pub const SETTINGS: &str = "\u{E713}";
    pub const LINK: &str = "\u{E71B}";
    pub const SEARCH: &str = "\u{E721}";
    pub const BACK: &str = "\u{E72B}";
    pub const SPEED: &str = "\u{EC4A}";
    pub const GLOBE: &str = "\u{E774}";
    pub const BOLT: &str = "\u{E945}";
    pub const LIGHT: &str = "\u{E706}";
    pub const DARK: &str = "\u{E708}";
    pub const SYSTEM: &str = "\u{E7F4}";
    pub const DELETE: &str = "\u{E74D}";
    pub const COPY: &str = "\u{E8C8}";
    pub const FIRST: &str = "\u{E74A}";
    pub const PIECE: &str = "\u{EA86}";
    pub const GRIP: &str = "\u{E76F}";
    pub const REMOVE: &str = "\u{E711}";
    pub const INFO: &str = "\u{E946}";
    pub const ROUND: &str = "\u{E895}";
    pub const WARNING: &str = "\u{E7BA}";
    pub const ATTACH: &str = "\u{E723}";

    /// What Apple calls the same picture. All of them are in macOS 13.
    #[cfg(any(target_os = "macos", test))]
    pub fn apple(glyph: &str) -> Option<&'static str> {
        Some(match glyph {
            TO_TRAY => "arrow.up.to.line",
            CLOSE | REMOVE => "xmark",
            PAUSE => "pause.fill",
            PLAY => "play.fill",
            MORE => "ellipsis",
            DOWN => "chevron.down",
            RIGHT => "chevron.right",
            FOLDER | OPEN_FOLDER => "folder",
            ALL => "list.bullet",
            ACTIVE => "arrow.down",
            DONE => "checkmark",
            ZIP => "doc.zipper",
            DOCUMENT => "doc",
            IMAGE => "photo",
            MUSIC => "music.note",
            PROGRAM => "square.grid.2x2",
            VIDEO => "video",
            ADD => "plus",
            LESS => "minus",
            SETTINGS => "gearshape",
            LINK => "link",
            SEARCH => "magnifyingglass",
            BACK => "arrow.left",
            SPEED => "gauge.medium",
            GLOBE => "globe",
            BOLT => "bolt",
            LIGHT => "sun.max",
            DARK => "moon",
            SYSTEM => "display",
            DELETE => "trash",
            COPY => "doc.on.doc",
            FIRST => "arrow.up",
            PIECE => "puzzlepiece.extension",
            GRIP => "line.3.horizontal",
            INFO => "info.circle",
            ROUND => "arrow.triangle.2.circlepath",
            WARNING => "exclamationmark.triangle",
            ATTACH => "paperclip",
            // The Mac's windows have their own buttons.
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    /// Ink fill. One per window.
    Main,
    /// canvas_tone fill (canvas fill inside a card).
    Tone,
    /// No fill until hovered.
    Quiet,
}

/// Loads the fonts of the system and sets spacing, focus ring and both themes. Call once.
pub fn install(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    // The fonts that come with egui stay last, so a missing file only changes the look.
    let last = fonts.families[&FontFamily::Proportional].clone();
    // Each file with its weight and size, for one that has them all inside.
    // shortcut: without the spacing that Apple gives each size, when small words look too tight or too loose.
    let one = |file| (file, 0.0, 0.0);
    let (dir, files) = if cfg!(target_os = "macos") {
        let (text, strong) = (("SFNS.ttf", 400.0, 17.0), ("SFNS.ttf", 600.0, 17.0));
        // For the keys, such as \u{232B}, should the first one lack them.
        let keys = one("Apple Symbols.ttf");
        // The symbols are pictures, but egui wants a font for every name.
        (PathBuf::from("/System/Library/Fonts"), [vec![text, keys], vec![strong, text, keys], vec![("NewYork.ttf", 400.0, 24.0), text], vec![text]])
    } else {
        let text = one("segoeui.ttf");
        // Windows 10 has the same symbols in segmdl2.ttf.
        let icons = vec![one("SegoeIcons.ttf"), one("segmdl2.ttf")];
        let dir = PathBuf::from(std::env::var_os("WINDIR").unwrap_or("C:\\Windows".into())).join("Fonts");
        let mut all = [vec![text], vec![one("seguisb.ttf"), text], vec![one("constan.ttf"), text], icons];
        if is_mac() {
            all.iter_mut().for_each(|f| f.push(one("seguisym.ttf")));
        }
        (dir, all)
    };
    let mut read = HashMap::new();
    let families = [FontFamily::Proportional].into_iter().chain([STRONG, TITLE, ICONS].map(|n| FontFamily::Name(n.into())));
    for (family, files) in families.zip(files) {
        let mut names = Vec::new();
        for (file, weight, size) in files {
            let bytes = read.entry(file).or_insert_with(|| Some(FontData::from_owned(std::fs::read(dir.join(file)).ok()?)));
            let Some(font) = bytes.clone() else { continue };
            let name = format!("{file} {weight}");
            let coords = if weight > 0.0 { VariationCoords::new([(b"wght", weight), (b"opsz", size)]) } else { Default::default() };
            fonts.font_data.insert(name.clone(), Arc::new(font.tweak(FontTweak { coords, ..Default::default() })));
            names.push(name);
        }
        names.dedup();
        names.extend(last.iter().cloned());
        fonts.families.insert(family, names);
    }
    ctx.set_fonts(fonts);

    for (theme, c) in [(egui::Theme::Light, LIGHT), (egui::Theme::Dark, DARK)] {
        ctx.style_mut_of(theme, |s| {
            for (style, font) in [
                (TextStyle::Body, Font::Body),
                (TextStyle::Button, Font::Body),
                (TextStyle::Small, Font::Caption),
                (TextStyle::Heading, Font::Title),
            ] {
                s.text_styles.insert(style, font.id());
            }
            s.interaction.selectable_labels = false;
            s.animation_time = motion::OPEN;
            s.scroll_animation = egui::style::ScrollAnimation::none();
            s.spacing.item_spacing = vec2(8.0, 8.0);
            s.spacing.interact_size = vec2(20.0, 20.0);
            s.spacing.menu_margin = Margin::same(6);
            s.spacing.scroll.bar_width = 8.0;
            s.spacing.scroll.floating_width = 4.0;
            s.spacing.scroll.bar_outer_margin = 3.0;
            let v = &mut s.visuals;
            v.panel_fill = c.canvas;
            v.window_fill = c.canvas;
            v.window_stroke = Stroke::new(1.0, c.line);
            v.menu_corner_radius = CornerRadius::same(12);
            v.popup_shadow = Shadow { offset: [0, 8], blur: 24, spread: 0, color: Color32::from_black_alpha(41) };
            v.text_edit_bg_color = Some(Color32::TRANSPARENT);
            v.selection.bg_fill = c.moss.gamma_multiply(0.3);
            v.selection.stroke = Stroke::new(1.0, c.text);
            v.weak_text_color = Some(c.text_2);
            v.text_cursor.stroke = Stroke::new(1.5, c.text);
            v.hyperlink_color = c.moss;
            for w in [&mut v.widgets.noninteractive, &mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active] {
                w.fg_stroke.color = c.text;
                w.bg_fill = c.outline;
            }
            v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, c.line);
        });
    }
}

/// One paragraph, or one line cut with "…" when `cut` is set. A file name is cut in the middle:
/// "Invoice.pdf….exe" must never look like a document.
pub fn galley(ui: &Ui, s: &str, font: Font, color: Color32, width: f32, cut: bool) -> Arc<Galley> {
    if !cut {
        return lay_out(ui, s, font, color, TextWrapping::wrap_at_width(width));
    }
    let s = &*one_space(s);
    let whole = lay_out(ui, s, font, color, TextWrapping::truncate_at_width(width));
    let Some(dot) = extension(s).filter(|_| whole.elided) else { return whole };
    // A few letters before the extension as well, when there is room.
    let before = s[..dot].char_indices().rev().nth(5).map_or(0, |(i, _)| i);
    for end in [before, dot] {
        let places: Vec<usize> = s[..end].char_indices().map(|(i, _)| i).collect();
        let (mut low, mut high, mut best) = (0, places.len(), None);
        while low < high {
            let n = (low + high) / 2;
            let short = format!("{}…{}", s[..places[n]].trim_end(), &s[end..]);
            let g = lay_out(ui, &short, font, color, TextWrapping::no_max_width());
            if g.size().x <= width { (low, best) = (n + 1, Some(g)) } else { high = n }
        }
        if let Some(g) = best {
            // Callers show the full name in a tooltip when this is set.
            let mut g = Arc::unwrap_or_clone(g);
            g.elided = true;
            return Arc::new(g);
        }
    }
    whole
}

/// Where the last extension starts, when the text ends like a file name.
fn extension(s: &str) -> Option<usize> {
    let dot = s.rfind('.')?;
    let end = &s[dot + 1..];
    // The longest one that Windows runs is "settingcontent-ms".
    (!end.is_empty() && end.len() <= 24 && !end.contains(|c: char| c.is_whitespace() || "\\/".contains(c))).then_some(dot)
}

/// Many spaces in a row would push the end of a name out of sight.
fn one_space(s: &str) -> Cow<'_, str> {
    let mut last = false;
    let double = s.chars().any(|c| std::mem::replace(&mut last, c.is_whitespace()) && last);
    if double { s.split_whitespace().collect::<Vec<_>>().join(" ").into() } else { s.into() }
}

fn lay_out(ui: &Ui, s: &str, font: Font, color: Color32, wrap: TextWrapping) -> Arc<Galley> {
    let format = TextFormat { line_height: Some(font.line_height()), ..TextFormat::simple(font.id(), color) };
    let mut job = LayoutJob { wrap, ..Default::default() };
    for piece in visual_order(s) {
        // LayoutJob::append would join pieces of the same format, and they must be shaped one by one.
        let start = job.text.len();
        job.text += piece;
        job.sections.push(LayoutSection::new(ByteIndex(start)..ByteIndex(job.text.len()), format.clone()));
    }
    ui.painter().layout_job(job)
}

/// Arabic and Hebrew names mixed with Latin letters or digits, in pieces from left to right.
/// Without this the shaper turns the whole name around and ".pdf" becomes "fdp.".
// shortcut: right-to-left words inside a left-to-right line only, until epaint orders text itself
fn visual_order(s: &str) -> Vec<&str> {
    let right = |c: char| {
        matches!(c, '\u{590}'..='\u{65F}' | '\u{66E}'..='\u{6EF}' | '\u{6FA}'..='\u{8FF}' | '\u{FB1D}'..='\u{FDFF}' | '\u{FE70}'..='\u{FEFC}')
    };
    let (mut out, mut rest) = (Vec::new(), s);
    while let Some(start) = rest.find(right) {
        out.push(&rest[..start]);
        rest = &rest[start..];
        let stop = rest.find(|c: char| c.is_alphabetic() && !right(c)).unwrap_or(rest.len());
        let end = rest[..stop].rfind(|c: char| right(c) || c.is_numeric()).map_or(stop, |i| i + rest[i..].chars().next().map_or(0, char::len_utf8));
        let (mut words, after) = rest.split_at(end);
        // Words run to the left, the numbers between them still read from left to right.
        // One piece per digit, because the shaper turns Arabic digits around as well.
        let (at, mut digits) = (out.len(), 0);
        while let Some(c) = words.chars().next() {
            let digit = c.is_numeric();
            let n = if digit { c.len_utf8() } else { words.find(char::is_numeric).unwrap_or(words.len()) };
            digits = if digit { digits } else { 0 };
            out.insert(at + digits, &words[..n]);
            digits += digit as usize;
            words = &words[n..];
        }
        rest = after;
    }
    out.push(rest);
    out
}

/// One of Apple's symbols in place of a glyph of `icon`. None: these are words.
#[cfg(target_os = "macos")]
fn apple(ui: &Ui, at: Pos2, align: Align2, glyph: &str, font: Font, color: Color32) -> Option<Rect> {
    let points = font.points()?;
    let (ctx, scale) = (ui.ctx(), ui.ctx().pixels_per_point());
    let id = Id::unique(("apple", glyph, points as u32, scale.to_bits()));
    let known = ctx.data(|d| d.get_temp::<Option<egui::TextureHandle>>(id));
    let texture = known.unwrap_or_else(|| {
        let picture = icon::apple(glyph).and_then(|name| crate::win::symbol(name, points, scale, glyph == icon::MORE));
        let new = picture.map(|p| ctx.load_texture("symbol", p, egui::TextureOptions::LINEAR));
        ctx.data_mut(|d| d.insert_temp(id, new.clone()));
        new
    });
    // One that is missing leaves its place empty.
    let size = texture.as_ref().map_or(Vec2::ZERO, |t| t.resolution_vec2() / scale);
    let corner = align.anchor_size(at, size).min;
    let rect = Rect::from_min_size(pos2((corner.x * scale).round() / scale, (corner.y * scale).round() / scale), size);
    if let Some(t) = texture {
        ui.painter().image(t.id(), rect, Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)), color);
    }
    Some(rect)
}

/// Draws one line at a fixed place, for screens that lay themselves out. Returns its rectangle.
pub fn put(ui: &Ui, at: Pos2, align: Align2, s: &str, font: Font, color: Color32) -> Rect {
    #[cfg(target_os = "macos")]
    if let Some(rect) = apple(ui, at, align, s, font, color) {
        return rect;
    }
    let g = galley(ui, s, font, color, f32::INFINITY, false);
    let rect = align.anchor_size(at, g.size());
    ui.painter().galley(rect.min, g, color);
    rect
}

fn label(ui: &mut Ui, s: &str, g: Arc<Galley>, color: Color32) -> Response {
    let (rect, r) = ui.allocate_exact_size(g.size(), Sense::hover());
    r.widget_info(|| WidgetInfo::labeled(Role::Label, true, s));
    ui.painter().galley(rect.min, g, color);
    r
}

pub fn text(ui: &mut Ui, s: &str, font: Font, color: Color32) -> Response {
    #[cfg(target_os = "macos")]
    if font.points().is_some() {
        let (rect, r) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
        apple(ui, rect.center(), Align2::CENTER_CENTER, s, font, color);
        return r;
    }
    let g = galley(ui, s, font, color, ui.available_width(), false);
    label(ui, s, g, color)
}

/// Like `text`, cut with "…" at the given width, full text on hover.
pub fn text_cut(ui: &mut Ui, s: &str, font: Font, color: Color32, width: f32) -> Response {
    let g = galley(ui, s, font, color, width, true);
    let elided = g.elided;
    let r = label(ui, s, g, color);
    if elided { tip(r, s) } else { r }
}

/// Tooltip in our own type.
pub fn tip(r: Response, s: &str) -> Response {
    show_tip(Tooltip::for_enabled(&r), s);
    r
}

pub fn show_tip(mut t: Tooltip, s: &str) {
    let c = colors(t.popup.ctx());
    // The line counts as one of the 10 by 6 around the text.
    let look = Frame::NONE.fill(c.raised).stroke(Stroke::new(1.0, c.line)).corner_radius(8.0).inner_margin(Margin::symmetric(9, 5));
    t.popup = t.popup.frame(look);
    t.show(|ui| {
        ui.set_max_width(360.0);
        text(ui, &one_space(s), Font::Caption, c.text);
    });
}

/// What a screen reader says after the name.
pub fn describe(r: &Response, s: &str) {
    r.ctx.accesskit_node_builder(r.id, |n| n.set_description(s));
}

/// Tells the controls below which surface they sit on; `tone` follows it.
pub fn surface(ui: &mut Ui, color: Color32) {
    ui.visuals_mut().panel_fill = color;
}

/// The fill that stands out from the surface: shell_tone, canvas_tone, or canvas inside a card.
pub fn tone(ui: &Ui) -> Color32 {
    let c = colors(ui.ctx());
    match ui.visuals().panel_fill {
        s if s == c.shell => c.shell_tone,
        s if s == c.canvas_tone => c.canvas,
        _ => c.canvas_tone,
    }
}

/// 0 to 1 while the pointer is on it, and back.
pub fn hovered(ui: &Ui, r: &Response) -> f32 {
    // A click that is caught, see `catch_clicks`, does not change the look.
    let on = r.hovered() || r.enabled() && r.contains_pointer() && is_quiet(ui.ctx());
    blend(ui.ctx(), r.id.with("hover"), on, motion::TOUCH)
}

/// `text_2` on a control whose fill follows the pointer, see `hover`. It gets stronger with it, or
/// small words would be too weak.
pub fn ink_2(ui: &Ui, r: &Response) -> Color32 {
    let c = colors(ui.ctx());
    c.text_2.lerp_to_gamma(c.text, INK * hovered(ui, r))
}

/// How far a fill goes to the text colour under the pointer, and how much further while it is held.
const HOVER: f32 = 0.06;
const HELD: f32 = 0.06;
/// The same for the small words on it.
const INK: f32 = 0.5;

/// `fill` a little closer to the text colour while the pointer is on it.
pub fn hover(ui: &Ui, r: &Response, fill: Color32) -> Color32 {
    let c = colors(ui.ctx());
    let mut t = HOVER + HELD * blend(ui.ctx(), r.id.with("held"), r.is_pointer_button_down_on(), motion::TOUCH);
    if fill == c.canvas && ui.visuals().panel_fill == c.canvas_tone {
        // 6% would be the colour of the card itself, and the button would vanish.
        t += 0.08;
    }
    t *= hovered(ui, r);
    match fill {
        _ if t == 0.0 => fill,
        Color32::TRANSPARENT => fill,
        f if f == c.text => f.lerp_to_gamma(c.canvas, t),
        f => f.lerp_to_gamma(c.text, t),
    }
}

// Clicks that were meant for something else

/// Seconds for which a control that has just appeared under the mouse, or means something else now, takes
/// no click. The second half of a double click, or a click that was on its way, was meant for what was there
/// before. A control that was there already, such as Pause that is now Resume, answers at once.
pub const SETTLE: f64 = 0.7;
/// The same for a question, which the person has just asked for.
pub const QUESTION: f64 = 0.4;

fn quiet_id(ctx: &Context) -> Id {
    Id::unique(("quiet", ctx.viewport_id()))
}

/// No click counts in `area` of this window for a moment.
pub fn quiet(ctx: &Context, area: Rect) {
    let (id, end) = (quiet_id(ctx), ctx.input(|i| i.time) + SETTLE);
    ctx.data_mut(|d| d.insert_temp(id, (area, end)));
}

/// For a control that goes away with its click, and something else comes to its place.
pub fn makes_way(r: &Response) {
    if r.clicked_by(egui::PointerButton::Primary)
        && let Some(p) = r.interact_pointer_pos()
    {
        quiet(&r.ctx, Rect::from_center_size(p, Vec2::splat(16.0)));
    }
}

/// The pointer is where no click counts.
fn is_quiet(ctx: &Context) -> bool {
    let (id, at) = (quiet_id(ctx), ctx.input(|i| i.pointer.latest_pos()));
    ctx.data(|d| d.get_temp::<(Rect, f64)>(id)).is_some_and(|q| at.is_some_and(|p| q.0.contains(p)))
}

/// The last thing to draw in every window: catches the clicks that `quiet` and `makes_way` keep out.
/// The keyboard and screen readers still reach everything.
pub fn catch_clicks(ui: &Ui) {
    let id = quiet_id(ui.ctx());
    if let Some((area, end)) = ui.data(|d| d.get_temp(id))
        && !catch(ui, id, area, end)
    {
        ui.data_mut(|d| d.remove::<(Rect, f64)>(id));
    }
}

/// False when the time is over.
fn catch(ui: &Ui, id: Id, area: Rect, end: f64) -> bool {
    let left = end - ui.input(|i| i.time);
    if left > 0.0 {
        ui.interact(area, id, Sense::CLICK | Sense::DRAG);
        // The next click must not find it still there.
        ui.ctx().request_repaint_after_secs(left as f32);
    }
    left > 0.0
}

/// Keeps clicks out of `area` for some seconds after `what` it shows has changed. Draw it after the controls there.
pub fn settle<T: Clone + PartialEq + Send + Sync + 'static>(ui: &Ui, id: Id, what: T, area: Rect, time: f64) {
    let (now, frame) = (ui.input(|i| i.time), ui.ctx().cumulative_frame_nr());
    let end = ui.data_mut(|d| {
        let (last, end, seen) = d.get_temp_mut_or_insert_with(id, || (what.clone(), f64::NEG_INFINITY, frame));
        // Nobody has seen what was there before.
        if frame > *seen + 1 {
            (*last, *end) = (what.clone(), f64::NEG_INFINITY);
        }
        if *last != what {
            (*last, *end) = (what, now + time);
        }
        *seen = frame;
        *end
    });
    catch(ui, id.with("catch"), area, end);
}

fn steps_id() -> Id {
    Id::unique("steps while held")
}

/// Call it before anything is drawn. Enter, Space, Delete and Backspace do their work once while they are held down,
/// except in a text and on a control that steps.
pub fn no_repeats(ctx: &Context) {
    let focus = ctx.memory(|m| m.focused());
    if ctx.text_edit_focused() || focus.is_some() && focus == ctx.data(|d| d.get_temp(steps_id())) {
        return;
    }
    let again = |e: &Event| matches!(e, Event::Key { key: Key::Enter | Key::Space | Key::Delete | Key::Backspace, repeat: true, pressed: true, .. });
    ctx.input_mut(|i| i.events.retain(|e| !again(e)));
}

/// Ring around the control that has the keyboard.
pub fn focus_ring(ui: &Ui, r: &Response, rect: Rect, radius: f32) {
    if r.has_focus() {
        let stroke = Stroke::new(2.0, colors(ui.ctx()).text);
        ui.painter().rect_stroke(rect.expand(3.0), radius + 3.0, stroke, StrokeKind::Inside);
    }
}

/// 36 high; `small` is 28 high.
pub fn button(ui: &mut Ui, label: &str, kind: Kind, small: bool) -> Response {
    let (font, pad, h) = if small { (Font::CaptionStrong, 12.0, 28.0) } else { (Font::BodyStrong, 16.0, 36.0) };
    let w = galley(ui, label, font, Color32::PLACEHOLDER, f32::INFINITY, false).size().x;
    button_sized(ui, label, kind, font, vec2(w.ceil() + 2.0 * pad, h))
}

pub fn button_sized(ui: &mut Ui, label: &str, kind: Kind, font: Font, size: Vec2) -> Response {
    button_with(ui, "", label, kind, font, size)
}

/// With a symbol before the text, unless `glyph` is empty.
pub fn button_with(ui: &mut Ui, glyph: &str, label: &str, kind: Kind, font: Font, size: Vec2) -> Response {
    let c = colors(ui.ctx());
    let (rect, r) = ui.allocate_exact_size(size, Sense::click());
    r.widget_info(|| WidgetInfo::labeled(Role::Button, ui.is_enabled(), label));
    let from = first_shape(ui);
    let (fill, ink) = match kind {
        Kind::Main => (hover(ui, &r, c.text), c.canvas),
        Kind::Tone => (hover(ui, &r, tone(ui)), c.text),
        Kind::Quiet => (hover(ui, &r, tone(ui)).gamma_multiply(hovered(ui, &r)), c.text),
    };
    ui.painter().rect_filled(rect, 8.0, fill);
    let text = galley(ui, label, font, ink, f32::INFINITY, false);
    let before = if glyph.is_empty() { 0.0 } else { 24.0 };
    let left = rect.center().x - (before + text.size().x) / 2.0;
    if before > 0.0 {
        symbol(ui, r.id.with("symbol"), pos2(left + 8.0, rect.center().y), glyph, Font::Icon, ink);
    }
    ui.painter().galley(pos2(left + before, rect.center().y - text.size().y / 2.0), text, ink);
    focus_ring(ui, &r, rect, 8.0);
    press(ui, &r, from);
    r
}

/// 32×32 with a tooltip and accessible name.
pub fn icon_button(ui: &mut Ui, glyph: &str, name: &str) -> Response {
    icon_button_with(ui, glyph, name, name)
}

/// `hint` says more than the name.
pub fn icon_button_with(ui: &mut Ui, glyph: &str, name: &str, hint: &str) -> Response {
    let c = colors(ui.ctx());
    let font = match glyph {
        icon::CLOSE | icon::MINIMISE => Font::IconSmall,
        icon::TO_TRAY => Font::IconMiddle,
        _ => Font::Icon,
    };
    let (rect, r) = ui.allocate_exact_size(Vec2::splat(32.0), Sense::click());
    r.widget_info(|| WidgetInfo::labeled(Role::Button, ui.is_enabled(), name));
    let from = first_shape(ui);
    ui.painter().rect_filled(rect, 8.0, hover(ui, &r, tone(ui)).gamma_multiply(hovered(ui, &r)));
    symbol(ui, r.id.with("symbol"), rect.center(), glyph, font, c.text);
    focus_ring(ui, &r, rect, 8.0);
    press(ui, &r, from);
    if hint != name {
        describe(&r, hint);
    }
    tip(r, hint)
}

pub fn toggle(ui: &mut Ui, on: &mut bool, name: &str) -> Response {
    let (rect, r) = ui.allocate_exact_size(vec2(40.0, 22.0), Sense::click());
    switch(ui, r, rect, on, name)
}

/// The switch at `rect`, 40 by 22, of a control that may be larger.
pub fn switch(ui: &Ui, mut r: Response, rect: Rect, on: &mut bool, name: &str) -> Response {
    let c = colors(ui.ctx());
    if r.clicked() {
        *on = !*on;
        r.mark_changed();
    }
    r.widget_info(|| WidgetInfo::selected(Role::Switch, ui.is_enabled(), *on, name));
    let from = first_shape(ui);
    let t = glide(ui.ctx(), r.id.with("on"), if *on { 1.0 } else { 0.0 }, motion::SLIDE);
    let line = Stroke::new(1.0, c.outline.lerp_to_gamma(c.text, t));
    ui.painter().rect(rect, 11.0, hover(ui, &r, c.text).gamma_multiply(t), line, StrokeKind::Inside);
    // While held the knob is 4 px wider, towards the side it will go to.
    let more = 4.0 * blend(ui.ctx(), r.id.with("held"), r.is_pointer_button_down_on(), motion::TOUCH);
    let x = lerp(rect.left() + 12.0..=rect.right() - 11.0, t) + more * (0.5 - t);
    let knob = Rect::from_center_size(pos2(x, rect.center().y), vec2(14.0 + more, 14.0));
    ui.painter().rect_filled(knob, 7.0, c.outline.lerp_to_gamma(c.canvas, t));
    focus_ring(ui, &r, rect, 11.0);
    press(ui, &r, from);
    r
}

pub fn checkbox(ui: &mut Ui, on: &mut bool, label: &str) -> Response {
    let c = colors(ui.ctx());
    let g = galley(ui, label, Font::Body, c.text, ui.available_width() - 26.0, false);
    let (rect, mut r) = ui.allocate_exact_size(vec2(26.0 + g.size().x, g.size().y), Sense::click());
    if r.clicked() {
        *on = !*on;
        r.mark_changed();
    }
    r.widget_info(|| WidgetInfo::selected(Role::CheckBox, ui.is_enabled(), *on, label));
    let square = Rect::from_min_size(rect.min + vec2(0.0, 2.0), Vec2::splat(16.0));
    let t = glide(ui.ctx(), r.id.with("on"), if *on { 1.0 } else { 0.0 }, motion::SYMBOL);
    let line = c.outline.lerp_to_gamma(c.text, t.max(hovered(ui, &r)));
    ui.painter().rect(square, 4.0, hover(ui, &r, c.text).gamma_multiply(t), Stroke::new(1.0, line), StrokeKind::Inside);
    if t > 0.0 {
        let [a, b, e] = [vec2(4.0, 8.2), vec2(6.8, 11.0), vec2(12.0, 5.4)].map(|p| square.min + p);
        ui.painter().line(drawn(&[a, b, e], t), Stroke::new(1.5, c.canvas));
    }
    ui.painter().galley(rect.min + vec2(26.0, 0.0), g, c.text);
    focus_ring(ui, &r, rect, 4.0);
    r
}

/// The first part of a line through `points`; the whole of it at `t` 1.
pub fn drawn(points: &[Pos2], t: f32) -> Vec<Pos2> {
    let long = |w: &[Pos2]| w[0].distance(w[1]);
    let mut left = t.clamp(0.0, 1.0) * points.windows(2).map(long).sum::<f32>();
    let mut out = vec![points[0]];
    for w in points.windows(2) {
        let part = (left / long(w).max(f32::EPSILON)).min(1.0);
        out.push(w[0].lerp(w[1], part));
        left -= long(w);
        if left <= 0.0 {
            break;
        }
    }
    out
}

/// The ring of a radio button, 16 wide; its dot grows from the middle.
pub fn radio(ui: &Ui, r: &Response, at: Pos2, on: bool) {
    let c = colors(ui.ctx());
    let t = glide(ui.ctx(), r.id.with("on"), if on { 1.0 } else { 0.0 }, motion::SYMBOL);
    ui.painter().circle_stroke(at, 7.5, Stroke::new(1.0, c.outline.lerp_to_gamma(c.text, t.max(hovered(ui, r)))));
    ui.painter().circle_filled(at, 4.0 * t, c.text);
}

/// The closed drop-down, 32 high: shows `value`; give the response to `menu`.
pub fn choice(ui: &mut Ui, name: &str, value: &str) -> Response {
    let c = colors(ui.ctx());
    let g = galley(ui, value, Font::Body, c.text, (ui.available_width() - 44.0).max(20.0), true);
    let (rect, r) = ui.allocate_exact_size(vec2(g.size().x.ceil() + 44.0, 32.0), Sense::click());
    r.widget_info(|| WidgetInfo {
        current_text_value: Some(value.into()),
        ..WidgetInfo::labeled(Role::ComboBox, ui.is_enabled(), name)
    });
    let from = first_shape(ui);
    ui.painter().rect_filled(rect, 8.0, hover(ui, &r, tone(ui)));
    ui.painter().galley(rect.min + vec2(12.0, 6.0), g, c.text);
    put(ui, rect.right_center() - vec2(17.0, 0.0), Align2::CENTER_CENTER, icon::DOWN, Font::IconSmall, c.text_2);
    focus_ring(ui, &r, rect, 8.0);
    press(ui, &r, from);
    r
}

/// Menu below a button or drop-down, `width` wide inside. Arrow keys and Esc work.
pub fn menu<R>(r: &Response, width: f32, add: impl FnOnce(&mut Ui) -> R) -> Option<R> {
    let right = r.rect.center().x > r.ctx.content_rect().center().x;
    let align = if right { RectAlign::BOTTOM_END } else { RectAlign::BOTTOM_START };
    let popup = Popup::menu(r).align(align).gap(4.0).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside);
    unfold(&r.ctx, r.id.with("menu"), r.rect, popup.show(|ui| menu_body(ui, width, add)))
}

/// Sets up the inside of a menu; for popups that are not opened by `menu`.
/// While it is open, a click anywhere else only closes it and reaches nothing underneath.
pub fn menu_body<R>(ui: &mut Ui, width: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    // As large as the window, in the menu's own layer: above everything but the menu's controls.
    let all = ui.ctx().content_rect();
    let mut shield = ui.new_child(UiBuilder::new().id_salt("shield").max_rect(all));
    shield.set_clip_rect(all);
    shield.interact(all, shield.scope_id().with("shield"), Sense::CLICK | Sense::DRAG);
    submenu_body(ui, width, add)
}

/// The same for a menu beside a menu line. No shield, because the first menu stays in use.
pub fn submenu_body<R>(ui: &mut Ui, width: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    let canvas = colors(ui.ctx()).canvas;
    surface(ui, canvas);
    ui.spacing_mut().item_spacing = Vec2::ZERO;
    ui.set_width(width);
    add(ui)
}

/// One line of a menu, 34 high. `hint` is a shortcut, or `icon::RIGHT` for a menu that goes on.
pub fn menu_row(ui: &mut Ui, glyph: &str, label: &str, hint: &str, color: Color32) -> Response {
    menu_item(ui, glyph, label, hint, None, color)
}

/// A line that is on or off, with a check mark while it is on.
pub fn menu_check(ui: &mut Ui, glyph: &str, label: &str, on: bool) -> Response {
    let color = colors(ui.ctx()).text;
    menu_item(ui, glyph, label, if on { icon::DONE } else { "" }, Some(on), color)
}

fn menu_item(ui: &mut Ui, glyph: &str, label: &str, hint: &str, checked: Option<bool>, color: Color32) -> Response {
    let c = colors(ui.ctx());
    let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), 34.0), Sense::click());
    r.widget_info(|| match checked {
        Some(on) => WidgetInfo::selected(Role::MenuItemCheckBox, ui.is_enabled(), on, label),
        None => WidgetInfo::labeled(Role::MenuItem, ui.is_enabled(), label),
    });
    makes_way(&r);
    let on = blend(ui.ctx(), r.id.with("on"), r.hovered() || r.has_focus(), motion::TOUCH);
    ui.painter().rect_filled(rect, 8.0, c.canvas_tone.gamma_multiply(on));
    if r.has_focus() {
        ui.painter().rect_stroke(rect, 8.0, Stroke::new(2.0, c.text), StrokeKind::Inside);
    }
    let tint = if color == c.text { c.text_2 } else { color };
    put(ui, rect.left_center() + vec2(18.0, 0.0), Align2::CENTER_CENTER, glyph, Font::Icon, tint);
    let font = if [icon::RIGHT, icon::DONE].contains(&hint) { Font::IconSmall } else { Font::Caption };
    let end = put(ui, rect.right_center() - vec2(10.0, 0.0), Align2::RIGHT_CENTER, hint, font, c.text_2).left();
    let g = galley(ui, label, Font::Body, color, (end - rect.left() - 46.0).max(20.0), true);
    ui.painter().galley(rect.min + vec2(36.0, 7.0), g, color);
    r
}

pub fn menu_line(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 13.0), Sense::hover());
    ui.painter().hline(rect.x_range().shrink(10.0), rect.center().y, Stroke::new(1.0, colors(ui.ctx()).line));
}

/// Drop-down, 32 high. True when the value changed.
pub fn select<T: PartialEq + Clone>(ui: &mut Ui, name: &str, value: &mut T, options: &[(T, String)]) -> bool {
    let c = colors(ui.ctx());
    let shown = options.iter().find(|o| o.0 == *value).map_or("", |o| &o.1);
    let r = choice(ui, name, shown);
    let longest = options.iter().map(|o| galley(ui, &o.1, Font::Body, c.text, f32::INFINITY, false).size().x).fold(0.0, f32::max);
    let mut picked = None;
    menu(&r, (longest + 56.0).max(r.rect.width() - 14.0), |ui| {
        for (v, label) in options {
            let row = menu_row(ui, if v == value { icon::DONE } else { "" }, label, "", c.text);
            if row.clicked() {
                picked = Some(v.clone());
                ui.close();
            }
        }
    });
    let changed = picked.as_ref().is_some_and(|p| p != value);
    if let Some(p) = picked {
        *value = p;
    }
    changed
}

/// "−  32  +". True when the value changed.
pub fn stepper(ui: &mut Ui, name: &str, value: &mut u32, range: RangeInclusive<u32>) -> bool {
    stepper_of(ui, name, value, range, 1, 32.0, |v| v.to_string())
}

/// `stepper` for values that move by more than one or need words. `middle` is the room for the value.
pub fn stepper_of(
    ui: &mut Ui,
    name: &str,
    value: &mut u32,
    range: RangeInclusive<u32>,
    step: u32,
    middle: f32,
    words: impl Fn(u32) -> String,
) -> bool {
    let before = *value;
    let c = colors(ui.ctx());
    let (rect, _) = ui.allocate_exact_size(vec2(64.0 + middle, 32.0), Sense::hover());
    ui.painter().rect_filled(rect, 8.0, tone(ui));
    let side = Vec2::splat(32.0);
    for (glyph, word, at, to) in [
        (icon::LESS, "less", rect.min, before.saturating_sub(step).max(*range.start())),
        (icon::ADD, "more", rect.right_top() - vec2(32.0, 0.0), (before + step).min(*range.end())),
    ] {
        let at = Rect::from_min_size(at, side);
        let r = ui.interact(at, ui.scope_id().with((name, word)), Sense::click());
        let can = to != before;
        r.widget_info(|| WidgetInfo::labeled(Role::Button, can, format!("{name}: {word}, now {}", words(before))));
        if r.has_focus() {
            ui.data_mut(|d| d.insert_temp(steps_id(), r.id));
        }
        let from = first_shape(ui);
        if can {
            ui.painter().rect_filled(at, 8.0, hover(ui, &r, tone(ui)));
        }
        put(ui, at.center(), Align2::CENTER_CENTER, glyph, Font::Icon, if can { c.text } else { c.outline });
        focus_ring(ui, &r, at.shrink(3.0), 5.0);
        press(ui, &r, from);
        if can && r.clicked() {
            *value = to;
        }
    }
    put(ui, rect.center(), Align2::CENTER_CENTER, &words(*value), Font::BodyStrong, c.text);
    *value != before
}

/// Thin line with a round handle. True while the value changes.
pub fn slider(ui: &mut Ui, name: &str, width: f32, value: &mut u32, range: RangeInclusive<u32>) -> bool {
    let before = *value;
    let c = colors(ui.ctx());
    let (lo, hi) = (*range.start(), *range.end());
    // Steps a person can hit: 5 on a 300 Mbps line.
    let step = (hi / 60).max(1);
    let (rect, r) = ui.allocate_exact_size(vec2(width, 20.0), Sense::click_and_drag());
    if let Some(p) = r.interact_pointer_pos() {
        let v = ((p.x - rect.left()) / width).clamp(0.0, 1.0) * hi as f32;
        *value = ((v / step as f32).round() as u32 * step).clamp(lo, hi);
    }
    if r.has_focus() {
        ui.memory_mut(|m| m.set_focus_lock_filter(r.id, EventFilter { horizontal_arrows: true, ..Default::default() }));
        if ui.input(|i| i.key_pressed(Key::ArrowLeft)) {
            *value = value.saturating_sub(step).max(lo);
        }
        if ui.input(|i| i.key_pressed(Key::ArrowRight)) {
            *value = (*value + step).min(hi);
        }
    }
    r.widget_info(|| WidgetInfo::slider(ui.is_enabled(), *value as f64, name));
    let x = rect.left() + width * (*value as f32 / hi.max(1) as f32).min(1.0);
    let line = Rect::from_center_size(rect.center(), vec2(width, 4.0));
    ui.painter().rect_filled(line, 2.0, c.track);
    ui.painter().rect_filled(line.with_max_x(x), 2.0, c.moss);
    let handle = pos2(x.clamp(rect.left() + 8.0, rect.right() - 8.0), rect.center().y);
    let near = blend(ui.ctx(), r.id.with("near"), r.hovered() || r.dragged(), motion::TOUCH);
    ui.painter().circle_filled(handle, 8.0 + near, c.text);
    focus_ring(ui, &r, Rect::from_center_size(handle, Vec2::splat(18.0)), 9.0);
    *value != before
}

/// The file as rounded parts with 4 px gaps. Each part: (share of the file, share received).
pub fn parts_bar(ui: &mut Ui, width: f32, height: f32, parts: &[(f32, f32)], color: Color32) -> Response {
    let c = colors(ui.ctx());
    let (rect, r) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    let done: f32 = parts.iter().map(|p| p.0 * p.1).sum();
    r.widget_info(|| WidgetInfo {
        value: Some((done * 100.0).round() as f64),
        ..WidgetInfo::labeled(Role::ProgressIndicator, true, "Received")
    });
    let track = if ui.visuals().panel_fill == c.shell { c.raised } else { c.track };
    let parts = run(ui.ctx(), r.id.with("run"), parts, 1.0 / width);
    for (part, received) in part_rects(rect, &parts) {
        ui.painter().rect_filled(part, height / 2.0, track);
        ui.painter().rect_filled(received, height / 2.0, color);
    }
    r
}

/// Every part gets at least a dot, the rest of the width goes by size.
pub fn part_rects(rect: Rect, parts: &[(f32, f32)]) -> Vec<(Rect, Rect)> {
    let n = parts.len().max(1) as f32;
    let gap = (rect.width() / n / 8.0).min(4.0);
    let room = rect.width() - gap * (n - 1.0);
    let dot = rect.height().min(room / n);
    let mut x = rect.left();
    parts
        .iter()
        .map(|(share, done)| {
            let part = Rect::from_min_size(pos2(x, rect.top()), vec2(dot + (room - dot * n) * share, rect.height()));
            x = part.right() + gap;
            let w = if *done > 0.0 { (part.width() * done.min(1.0)).max(dot.min(part.width() / 4.0)) } else { 0.0 };
            (part, part.with_max_x(part.left() + w))
        })
        .collect()
}

/// Rounded canvas_tone block for a group of settings.
pub fn card(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    let tone = colors(ui.ctx()).canvas_tone;
    Frame::NONE.fill(tone).corner_radius(10.0).inner_margin(Margin::symmetric(14, 4)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 0.0;
        surface(ui, tone);
        add(ui);
    });
}

/// One settings line: title, optional explanation, control at the right.
pub fn setting(ui: &mut Ui, title: &str, about: &str, control: impl FnOnce(&mut Ui)) {
    let ink = colors(ui.ctx()).text_2;
    setting_with(ui, title, about, ink, control);
}

/// The same with a colour for the small line.
pub fn setting_with(ui: &mut Ui, title: &str, about: &str, ink: Color32, control: impl FnOnce(&mut Ui)) {
    setting_in(ui, 0.0, title, about, ink, control);
}

/// The same with a sign in front, which `tile` draws into its square.
pub fn setting_after(ui: &mut Ui, title: &str, about: &str, tile: impl FnOnce(&Ui, Rect), control: impl FnOnce(&mut Ui)) {
    let ink = colors(ui.ctx()).text_2;
    let line = setting_in(ui, 48.0, title, about, ink, control);
    tile(ui, Rect::from_center_size(pos2(line.left() + 18.0, line.center().y), Vec2::splat(36.0)));
}

/// `inset`: room in front of the words. Returns the whole line.
fn setting_in(ui: &mut Ui, inset: f32, title: &str, about: &str, ink: Color32, control: impl FnOnce(&mut Ui)) -> Rect {
    let c = colors(ui.ctx());
    let id = ui.scope_id().with(("setting", title));
    // The control is drawn first, centred in the height the line had last time.
    let height: f32 = ui.data(|d| d.get_temp(id)).unwrap_or(22.0);
    let area = Rect::from_min_size(ui.cursor().min + vec2(0.0, 9.0), vec2(ui.available_width(), height));
    let mut inner = ui.new_child(UiBuilder::new().id_salt(title).max_rect(area).layout(Layout::right_to_left(Align::Center)));
    inner.spacing_mut().item_spacing.x = 16.0;
    control(&mut inner);
    let used = inner.min_rect();
    let width = used.left() - 16.0 - area.left() - inset;
    let g = galley(ui, title, Font::Body, c.text, width, false);
    let small = (!about.is_empty()).then(|| galley(ui, about, Font::Caption, ink, width, false));
    let words = g.size().y + small.as_ref().map_or(0.0, |s| s.size().y + 2.0);
    let needed = words.max(used.height()).max(if inset > 0.0 { 36.0 } else { 0.0 }).round();
    if needed != height {
        ui.data_mut(|d| d.insert_temp(id, needed));
        ui.ctx().request_discard("settings line got its height");
    }
    let line = Rect::from_min_size(area.min - vec2(0.0, 9.0), vec2(area.width(), needed + 18.0));
    let r = ui.allocate_rect(line, Sense::hover());
    r.widget_info(|| WidgetInfo::labeled(Role::Label, true, format!("{title}. {about}")));
    let at = pos2(area.left() + inset, line.center().y - words / 2.0);
    let below = at + vec2(0.0, g.size().y + 2.0);
    ui.painter().galley(at, g, c.text);
    // New words fade in.
    let t = change(ui.ctx(), id.with("about"), about.to_owned(), motion::SYMBOL).1;
    if let Some(s) = small {
        ui.painter().galley_with_override_text_color(below, s, ink.gamma_multiply(t));
    }
    line
}

/// Text field. `glyph` may be empty. Focus shows as a dark border that takes no room.
pub fn field(ui: &mut Ui, name: &str, value: &mut String, hint: &str, glyph: &str, size: Vec2) -> Response {
    let c = colors(ui.ctx());
    let (rect, back) = ui.allocate_exact_size(size, Sense::CLICK);
    let id = back.id.with("text");
    if back.on_hover_cursor(CursorIcon::Text).clicked() {
        ui.memory_mut(|m| m.request_focus(id));
    }
    ui.painter().rect_filled(rect, 8.0, tone(ui));
    let mut inner = rect.shrink2(vec2(12.0, 0.0));
    if !glyph.is_empty() {
        put(ui, inner.left_center() + vec2(8.0, 0.0), Align2::CENTER_CENTER, glyph, Font::Icon, c.text_2);
        inner.min.x += 26.0;
    }
    let edit = TextEdit::singleline(value)
        .id(id)
        .frame(Frame::NONE)
        .font(Font::Body.id())
        .text_color(c.text)
        .hint_text(egui::RichText::new(hint).font(Font::Body.id()).color(c.text_2))
        .align(Align2::LEFT_CENTER)
        .desired_width(inner.width());
    let r = ui.place(Rect::from_center_size(inner.center(), vec2(inner.width(), 20.0)), edit).accessible_name(name);
    if r.has_focus() {
        ui.painter().rect_stroke(rect, 8.0, Stroke::new(2.0, c.text), StrokeKind::Inside);
    }
    r
}

/// The three bars of the app, `size` high.
pub fn mark(ui: &Ui, at: Pos2, size: f32) {
    let ink = colors(ui.ctx()).text;
    for (x, top, h) in [(0.0, 0.45, 0.55), (0.37, 0.0, 1.0), (0.74, 0.65, 0.35)] {
        let bar = Rect::from_min_size(at + vec2(x, top) * size, vec2(0.26, h) * size);
        ui.painter().rect_filled(bar, size * 0.13, ink);
    }
}

/// Moves the window while the person drags `rect`. Draw it before the controls that lie on it.
pub fn drag_area(ui: &Ui, rect: Rect, name: &str) -> Response {
    let r = ui.interact(rect, ui.scope_id().with(name), Sense::CLICK | Sense::DRAG);
    if r.drag_started_by(egui::PointerButton::Primary) {
        ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
    }
    r
}

/// Windows gets no frame from the system, because ours is drawn. On the Mac the window keeps its real one below our
/// content, with its buttons on top, see `lights`.
pub fn frame(b: ViewportBuilder) -> ViewportBuilder {
    match cfg!(target_os = "macos") {
        true => b.with_fullsize_content_view(true).with_titlebar_shown(false).with_title_shown(false),
        false => b.with_decorations(false),
    }
}

/// The red, yellow and green button of a Mac window: where the first one begins, their middle, and whether the other
/// two can be pressed.
#[derive(Clone, Copy)]
pub struct Lights {
    pub left: f32,
    pub middle: f32,
    pub minimise: bool,
    pub zoom: bool,
}

fn lights_id(window: ViewportId) -> Id {
    Id::unique(("lights", window))
}

/// What this window has said about its buttons.
#[cfg(target_os = "macos")]
pub fn lights_of(ctx: &Context, window: ViewportId) -> Option<Lights> {
    ctx.data(|d| d.get_temp(lights_id(window)))
}

/// Says where the real buttons go. Elsewhere it draws them, for pictures of the demo.
pub fn lights(ui: &Ui, l: Lights) {
    let id = lights_id(ui.ctx().viewport_id());
    ui.data_mut(|d| d.insert_temp(id, l));
    if !cfg!(target_os = "macos") {
        let off = colors(ui.ctx()).line;
        for (i, (on, color)) in [(true, c(0xFF5F57)), (l.minimise, c(0xFEBC2E)), (l.zoom, c(0x28C840))].into_iter().enumerate() {
            ui.painter().circle_filled(pos2(l.left + 6.0 + 20.0 * i as f32, l.middle), 6.0, if on { color } else { off });
        }
    }
}

/// Frame of the small windows (420 wide): shell, title line "Swath  <from>", close button, canvas.
/// `tools` are more buttons before the close button, each a symbol and a name. `close`: the hint on that one.
/// The Mac closes and minimises with its own buttons, so only the rest of the tools is drawn there.
/// Tab comes to them after what `add` draws, and to the close button last: it may delete a download.
/// Some(0): the person closed it. Some(1): the first of the tools was pressed.
pub fn small_window(ui: &mut Ui, from: &str, tools: &[(&str, &str)], close: &str, add: impl FnOnce(&mut Ui)) -> Option<usize> {
    let c = colors(ui.ctx());
    let all = ui.max_rect();
    ui.painter().rect_filled(all, 0.0, c.shell);
    let bar = Rect::from_min_size(all.min + vec2(9.0, 5.0), vec2(all.width() - 18.0, 32.0));
    drag_area(ui, Rect::from_min_max(all.min, pos2(all.right(), bar.bottom())), "title bar");
    let mac = is_mac();
    if mac {
        let minimise = tools.iter().any(|t| t.0 == icon::MINIMISE);
        lights(ui, Lights { left: all.left() + 15.0, middle: bar.center().y, minimise, zoom: false });
    }
    let drawn = |glyph: &str| !(mac && [icon::MINIMISE, icon::CLOSE].contains(&glyph));
    let wide = 40.0 * (tools.iter().filter(|t| drawn(t.0)).count() + usize::from(drawn(icon::CLOSE))) as f32;
    ui.scope_builder(UiBuilder::new().max_rect(bar).layout(Layout::left_to_right(Align::Center)), |ui| {
        surface(ui, c.shell);
        let left = either(8.0, 76.0);
        mark(ui, bar.min + vec2(left, 10.0), 12.0);
        ui.add_space(left + 20.0);
        text(ui, "Swath", Font::CaptionStrong, c.text);
        text_cut(ui, from, Font::Caption, c.text_2, ui.available_width() - wide);
    });
    let canvas = Rect::from_min_max(pos2(bar.left(), bar.bottom() + 4.0), all.max - vec2(9.0, 9.0));
    ui.painter().rect_filled(canvas, 10.0, c.canvas);
    ui.scope_builder(UiBuilder::new().max_rect(canvas.shrink(16.0)), |ui| {
        surface(ui, c.canvas);
        add(ui);
    });
    let end = Rect::from_min_max(pos2(bar.right() - wide + 8.0, bar.top()), bar.max);
    let mut pressed = None;
    ui.scope_builder(UiBuilder::new().max_rect(end).layout(Layout::left_to_right(Align::Center)), |ui| {
        surface(ui, c.shell);
        ui.spacing_mut().item_spacing.x = 8.0;
        // By name, or one button would turn into another when the tools come and go.
        let mut button = |glyph, name, hint| drawn(glyph) && ui.push_id(name, |ui| icon_button_with(ui, glyph, name, hint)).inner.clicked();
        for (i, (glyph, name)) in tools.iter().enumerate() {
            if button(glyph, name, name) {
                pressed = Some(i + 1);
            }
        }
        if button(icon::CLOSE, "Close", close) {
            pressed = Some(0);
        }
    });
    catch_clicks(ui);
    pressed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_words_stay_readable_under_the_pointer() {
        let light = |c: Color32| {
            let part = |v: u8| {
                let v = f32::from(v) / 255.0;
                if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
            };
            0.2126 * part(c.r()) + 0.7152 * part(c.g()) + 0.0722 * part(c.b())
        };
        let contrast = |a, b| {
            let (a, b) = (light(a), light(b));
            (a.max(b) + 0.05) / (a.min(b) + 0.05)
        };
        for c in [LIGHT, DARK] {
            for fill in [c.shell_tone, c.canvas_tone, c.canvas] {
                // As in `hover` and `ink_2`: at rest, on the way, under the pointer, held.
                for (on, held) in [(0.0, 0.0), (0.5, 0.0), (1.0, 0.0), (1.0, 1.0)] {
                    let fill = fill.lerp_to_gamma(c.text, on * (HOVER + HELD * held));
                    let got = contrast(c.text_2.lerp_to_gamma(c.text, INK * on), fill);
                    assert!(got >= 4.5, "{got} on {fill:?}, {on} {held}");
                }
            }
        }
    }

    #[test]
    fn a_value_eases_to_its_target() {
        for (x, y) in [(0.0, 0.0), (0.1, 0.3882), (0.25, 0.6982), (0.5, 0.9146), (0.75, 0.9853), (1.0, 1.0)] {
            assert!((curve(x) - y).abs() < 0.001, "{x}: {}", curve(x));
        }

        let mut w = Way::rest(3.0, 0);
        assert_eq!((w.at(5.0, 0.2), w.moves(5.0, 0.2)), (3.0, false));
        w.aim(7.0, 10.0, 0.2);
        assert_eq!((w.at(10.0, 0.2), w.moves(10.0, 0.2)), (3.0, true));
        assert!(w.at(10.05, 0.2) > 5.0, "quick at first");
        assert_eq!((w.at(10.21, 0.2), w.moves(10.21, 0.2)), (7.0, false));

        // Turned round half way: goes on from where it is.
        let half = w.at(10.05, 0.2);
        w.aim(3.0, 10.05, 0.2);
        assert_eq!(w.at(10.05, 0.2), half);
        assert!(w.at(10.06, 0.2) < half);
        assert_eq!(w.at(10.26, 0.2), 3.0);

        // Switched off, also in the middle.
        w.aim(9.0, 20.0, 0.0);
        assert_eq!((w.at(20.0, 0.0), w.moves(20.0, 0.0)), (9.0, false));
    }

    #[test]
    fn a_bar_runs_from_one_update_to_the_next() {
        let mut r = Run { from: vec![], to: vec![(1.0, 0.2)], at: 0.0, time: 0.0, frame: 0 };
        assert_eq!(r.now(0.0), [(1.0, 0.2)]);
        r.aim(&[(1.0, 0.4)], 0.2, 0.01);
        assert_eq!(r.now(0.2), [(1.0, 0.2)]);
        assert!((r.now(0.3)[0].1 - 0.3).abs() < 1e-4, "evenly");
        // The next ones come early: on from where it is.
        r.aim(&[(1.0, 0.5)], 0.3, 0.01);
        assert!((r.now(0.3)[0].1 - 0.3).abs() < 1e-4);
        assert_eq!(r.now(1.0), [(1.0, 0.5)]);
        // Less than a pixel, or other parts than before: at once.
        r.aim(&[(1.0, 0.505)], 1.0, 0.01);
        assert_eq!(r.now(1.0), [(1.0, 0.505)]);
        r.aim(&[(0.5, 1.0), (0.5, 0.1)], 1.1, 0.01);
        assert_eq!(r.now(1.1).len(), 2);
    }

    #[test]
    fn a_line_is_drawn_by_length() {
        let p = [pos2(0.0, 0.0), pos2(4.0, 0.0), pos2(4.0, 6.0)];
        assert_eq!(drawn(&p, 1.0), p);
        assert_eq!(drawn(&p, 0.2), [pos2(0.0, 0.0), pos2(2.0, 0.0)]);
        assert_eq!(drawn(&p, 0.7), [pos2(0.0, 0.0), pos2(4.0, 0.0), pos2(4.0, 3.0)]);
    }

    /// On the Mac both weights come out of one file.
    #[test]
    fn strong_words_are_wider() {
        let ctx = Context::default();
        install(&ctx);
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let wide = |font| galley(ui, "Downloads carry on", font, Color32::BLACK, f32::INFINITY, false).size();
            for (font, strong) in [(Font::Body, Font::BodyStrong), (Font::Caption, Font::CaptionStrong)] {
                assert!(wide(strong).x > wide(font).x, "{:?} {:?}", wide(strong), wide(font));
                assert_eq!(wide(strong).y, wide(font).y);
            }
        });
        out.textures_delta.clear();
    }

    #[test]
    fn apple_has_a_picture_for_every_symbol() {
        let pages = crate::settings_pages::Page::ALL.map(|p| p.2);
        let folders = swath_core::Settings::default().folders;
        let used = [icon::TO_TRAY, icon::MORE, icon::PAUSE, icon::PLAY, icon::DONE, icon::RIGHT, icon::DOWN, icon::DELETE, icon::GRIP, icon::PIECE];
        for glyph in pages.into_iter().chain(folders.iter().map(crate::words::symbol)).chain(used) {
            assert!(icon::apple(glyph).is_some(), "{glyph:?}");
        }
        assert_eq!(icon::apple(icon::MINIMISE), None, "the window has its own button");
    }

    /// Frames of one switch at 60 per second. `at` gets the value of the knob.
    #[test]
    fn a_switch_slides_and_then_rests() {
        for on in [true, false] {
            let ctx = Context::default();
            install(&ctx);
            if !on {
                ctx.all_styles_mut(|s| s.animation_time = 0.0);
            }
            let mut value = false;
            let mut knob = vec![];
            for i in 0..40 {
                if i == 5 {
                    value = true;
                }
                let input = egui::RawInput { time: Some(i as f64 / 60.0), ..Default::default() };
                let mut t = 0.0;
                let mut out = ctx.run_ui(input, |ui| {
                    let r = toggle(ui, &mut value, "Test");
                    t = ctx.data(|d| d.get_temp::<Way>(r.id.with("on"))).unwrap().at(i as f64 / 60.0, seconds(&ctx, motion::SLIDE));
                });
                out.textures_delta.clear();
                let wait = out.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
                knob.push((t, wait));
            }
            let moving = knob.iter().filter(|k| k.0 > 0.0 && k.0 < 1.0).count();
            assert_eq!(moving, if on { 10 } else { 0 }, "{knob:?}");
            assert!(knob[20..].iter().all(|k| k.0 == 1.0 && k.1 > std::time::Duration::from_secs(60)), "{knob:?}");
        }
    }

    #[test]
    fn names_keep_their_extension() {
        let trick = format!("Invoice.pdf{}.exe", " ".repeat(200));
        assert_eq!(one_space(&trick), "Invoice.pdf .exe");
        assert_eq!(one_space("a b.pdf"), "a b.pdf");
        assert_eq!(extension("a.b.exe"), Some(3));
        for none in ["no extension", "Version 1.5 of the file", "ends with a dot.", r"\\192.0.2.1\Downloads"] {
            assert_eq!(extension(none), None, "{none}");
        }

        let long = |mid: &str| format!("Invoice.pdf{mid}{}.exe", "x".repeat(300));
        let ctx = egui::Context::default();
        install(&ctx);
        let mut out = ctx.run_ui(Default::default(), |ui| {
            for name in [long(""), long(&trick), long("\u{2800}\u{2800}"), "\u{62A}\u{642} ".repeat(90) + ".exe", trick.clone()] {
                for width in [60.0, 130.0, 322.0] {
                    let g = galley(ui, &name, Font::BodyStrong, Color32::BLACK, width, true);
                    assert!(g.text().ends_with(".exe") && g.size().x <= width, "{} at {width}", g.text());
                    assert_eq!(g.elided, g.text().contains('…'));
                }
            }
            assert!(galley(ui, "Server asked us to wait. Trying again", Font::Caption, Color32::BLACK, 90.0, true).elided);
        });
        // egui insists that somebody takes the pictures of the letters.
        out.textures_delta.clear();
    }

    #[test]
    fn right_to_left_names() {
        assert_eq!(visual_order("plain name.pdf"), ["plain name.pdf"]);
        // Report, 2025: the words stay one piece, the year stands left of them, ".pdf" stays at the end.
        let words = "\u{62A}\u{642}\u{631}\u{64A}\u{631} \u{633}\u{646}\u{648}\u{64A} ";
        assert_eq!(visual_order(&format!("{words}2025.pdf")), ["", "2", "0", "2", "5", words, ".pdf"]);
        assert_eq!(visual_order(&format!("my {}", words.trim())), ["my ", words.trim(), ""]);
    }

    #[test]
    fn parts_fill_the_bar() {
        let bar = Rect::from_min_size(pos2(0.0, 0.0), vec2(680.0, 8.0));
        let eight = part_rects(bar, &[(0.125, 0.5); 8]);
        assert_eq!(eight[0].0.width(), 81.5);
        assert_eq!(eight[7].0.right(), 680.0);
        // A thousand parts, or one tiny one, still stay inside and in order.
        for parts in [vec![(0.001, 1.0); 1000], vec![(0.0, 0.01), (1.0, 0.0)]] {
            let r = part_rects(bar, &parts);
            assert!((r.last().unwrap().0.right() - 680.0).abs() < 0.5);
            assert!(r.iter().all(|(p, d)| d.width() <= p.width() + 0.01 && p.width() > 0.0));
        }
    }
}
