//! The window, drawn by hand. Plain on purpose: flat panels, quiet text, and colour only where it says which
//! channel something belongs to. The one gradient is in the things that show sound: meters and the EQ curve.
use crate::update;
use std::sync::atomic::Ordering::Relaxed;

use eframe::egui::{self, Ui as Eui, emath::GuiRounding, epaint::{PathShape, PathStroke}, *};
use egui_phosphor::{fill, regular as ico};

use crate::check::{self, State};
use crate::dsp::{Coef, Kind};
use crate::engine::{App as Running, Ctl, Engine, MIX, Output};
use crate::model::*;

// ---------------------------------------------------------------- colours
// Dark green, grey, wheat, pink and white. Every colour on screen comes from here, the tray icon's too.

const fn c(h: u32) -> Color32 {
    Color32::from_rgb((h >> 16) as u8, (h >> 8) as u8, h as u8)
}
/// The window itself, and the tile behind the mark in the tray.
const GROUND: Color32 = c(0x10241b);
pub const GLOW: Color32 = c(0x1d4231);
/// Grey panels, and panels for things that are only drawn.
const CARD: Color32 = c(0x262b29);
const DEAD: Color32 = c(0x182821);
/// Holes cut into panels: tubes, boxes, the EQ plot.
const WELL: Color32 = c(0x171c19);
const HOVER: Color32 = c(0x343b37);
const LINE: Color32 = c(0x4a544e);
/// Text, from loud to quiet. Even FAINT keeps 4.5:1 on a panel, so use it on panels and darker only.
pub const WHITE: Color32 = c(0xf8faf7);
const TEXT: Color32 = c(0xdde3dd);
const MUTED: Color32 = c(0xaab4ad);
const FAINT: Color32 = c(0x8d9790);
/// Text and marks on top of a bright colour.
const INK: Color32 = c(0x0d1a14);
/// Muted, too loud, or no output.
const ALERT: Color32 = c(0xff7f8c);
/// The bright ones. Wheat to pink is also the mark.
const LEAF: Color32 = c(0x46b07a);
pub const WHEAT: Color32 = c(0xf0d597);
pub const PINK: Color32 = c(0xfcb5ca);
const GREY: Color32 = c(0xa0aaa4);
const ROSE: Color32 = c(0xe2668f);
/// Game, Chat, Media, Aux, Mic. They differ in lightness too, not only in hue.
const COLOR: [Color32; CHANS] = [LEAF, WHEAT, PINK, GREY, ROSE];
const MASTER: Color32 = WHITE;
/// Works, or is playing.
const GOOD: Color32 = LEAF;

const ICON: [&str; CHANS] = [ico::GAME_CONTROLLER, ico::CHAT_TEXT, ico::MONITOR_PLAY, ico::SHAPES, ico::MICROPHONE];
const OUT: [(&str, &str); SLOTS] = [("Earphone", ico::HEADPHONES), ("Speaker", ico::SPEAKER_HIFI), ("This device", ico::MONITOR)];
/// Everything is drawn at this scale; the rest of the window is breathing room.
const ZOOM: f32 = 0.86;
const PAD: f32 = 48.0;
const GAP: f32 = 8.0;
/// Corners of a panel, and of the boxes inside one.
const ROUND: f32 = 8.0;
const INNER: f32 = 6.0;
/// Heights: top bar, the free space at the bottom, and ChatMix above the columns.
const BAR: f32 = 84.0;
const FOOT: f32 = 10.0;
const CHATMIX: f32 = 40.0;
/// Ends of the gate's threshold slider, in dB. The level under it uses the same scale.
const GATE_LO: f32 = -70.0;
const GATE_HI: f32 = -10.0;
const NO_MIX: &str = "Pick a stream mix device first: Master, gear.";
const TODO: &str = "Not wired yet. Only drawn.";

#[derive(Clone, Copy, PartialEq)]
pub enum Page {
    Mixer,
    Chan(usize),
}

pub struct Window {
    engine: Engine,
    cfg: Config,
    lib: Library,
    outputs: Vec<Output>,
    inputs: Vec<Output>,
    virtual_mics: Vec<Output>,
    /// Master column shows its settings side.
    flipped: bool,
    page: Page,
    band: usize,
    search: Option<String>,
    /// The self check: open or not, what it found, and when it looked.
    checklist: bool,
    found: Vec<check::Group>,
    looked: std::time::Instant,
    update: update::Progress,
    /// When the window opened. `None` once the new version has said that it runs.
    fresh: Option<std::time::Instant>,
    /// The last app he dropped and where, for how long that is ago, and what we have to say about it.
    dropped: Option<(String, usize, std::time::Instant, Option<String>)>,
    levels: [[f32; 2]; MIX + 1],
    /// What the gate hears, in dB, falling slowly enough to read.
    gate_level: f32,
    shot: Option<(String, u32)>,
    dirty: bool,
    /// Games whose preset was already applied since they started.
    seen_games: Vec<String>,
    tray: std::sync::mpsc::Receiver<crate::tray::Cmd>,
    tray_state: std::sync::Arc<std::sync::Mutex<crate::tray::State>>,
    quitting: bool,
    /// Screenshot with made-up apps and levels.
    demo: bool,
    /// The size on screen now, and since when.
    resized: Option<(crate::model::WindowCfg, std::time::Instant)>,
    /// Frames left in which to hide the window again. eframe shows it after the first frame.
    hide_frames: u32,
    /// Dev only: where things were drawn, and the fake mouse script for `shot`.
    spots: std::collections::HashMap<String, Pos2>,
    script: Option<Vec<&'static str>>,
}

// ---------------------------------------------------------------- drawing helpers

fn font(size: f32, weight: &str) -> FontId {
    FontId::new(size, FontFamily::Name(weight.into()))
}

fn txt(p: &Painter, pos: Pos2, a: Align2, s: impl ToString, size: f32, w: &str, col: Color32) -> Rect {
    p.text(pos, a, s, font(size, w), col)
}

fn text_width(p: &Painter, s: &str, f: FontId) -> f32 {
    p.layout_no_wrap(s.to_string(), f, WHITE).size().x
}

/// Cuts text with an ellipsis when it would not fit.
fn fit(p: &Painter, s: &str, f: FontId, width: f32) -> String {
    if text_width(p, s, f.clone()) <= width {
        return s.to_string();
    }
    let mut t = s.to_string();
    while !t.is_empty() && text_width(p, &format!("{t}..."), f.clone()) > width {
        t.pop();
    }
    format!("{}...", t.trim_end())
}

/// The same colour, darker and stronger. Fading a pale colour into grey instead turns it to mud.
fn deep(col: Color32) -> Color32 {
    (col * col).lerp_to_gamma(col, 0.4)
}

/// Rounded box (`round` is top, bottom) that runs from one colour at one point to another at the next.
/// egui only fills with one colour, so this is a fan of triangles. A straight blend is exact inside a triangle,
/// so no seams show. The thin outer ring fades to nothing, the way egui smooths its own edges.
fn blend(p: &Painter, r: Rect, round: [f32; 2], from: (Pos2, Color32), to: (Pos2, Color32)) {
    let r = r.round_to_pixels(p.pixels_per_point());
    if !r.is_positive() {
        return;
    }
    let (edge, along) = (0.5 / p.pixels_per_point(), to.0 - from.0);
    let color = |q: Pos2| from.1.lerp_to_gamma(to.1, ((q - from.0).dot(along) / along.length_sq()).clamp(0.0, 1.0));
    let mut m = Mesh::default();
    m.colored_vertex(r.center(), color(r.center()));
    let half = r.size() / 2.0;
    for (quarter, side) in [vec2(1.0, 1.0), vec2(-1.0, 1.0), vec2(-1.0, -1.0), vec2(1.0, -1.0)].into_iter().enumerate() {
        let round = round[usize::from(side.y > 0.0)].min(half.x).min(half.y);
        let corner = r.center() + side * (half - Vec2::splat(round));
        for step in 0..=8 {
            let out = Vec2::angled((quarter as f32 + step as f32 / 8.0) * std::f32::consts::FRAC_PI_2);
            let (inner, outer) = (corner + out * (round - edge), corner + out * (round + edge));
            m.colored_vertex(inner, color(inner));
            m.colored_vertex(outer, Color32::TRANSPARENT);
        }
    }
    let n = (m.vertices.len() as u32 - 1) / 2;
    for i in 0..n {
        let (a, b) = (1 + 2 * i, 1 + 2 * ((i + 1) % n));
        m.add_triangle(0, a, b);
        m.add_triangle(a, a + 1, b);
        m.add_triangle(a + 1, b + 1, b);
    }
    p.add(m);
}

/// The space between the EQ curve and the 0 dB line: the channel's colour where sound is added, grey where it is
/// taken away. Stronger the further it is from 0.
fn curve_fill(p: &Painter, pts: &[Pos2], plot: Rect, col: Color32) {
    let (zero, rich) = (plot.center().y, deep(col));
    let mut m = Mesh::default();
    for q in pts {
        let y = q.y.clamp(plot.top(), plot.bottom());
        let far = (zero - y) / (plot.height() / 2.0);
        let tint = if far > 0.0 { rich.gamma_multiply(far.sqrt() * 0.65) } else { MUTED.gamma_multiply((-far).sqrt() * 0.28) };
        m.colored_vertex(pos2(q.x, zero), Color32::TRANSPARENT);
        m.colored_vertex(pos2(q.x, y), tint);
        if let Some(i) = (m.vertices.len() as u32).checked_sub(4) {
            m.add_triangle(i, i + 1, i + 2);
            m.add_triangle(i + 1, i + 2, i + 3);
        }
    }
    p.add(m);
}

/// The mark: a siphon lifting a drop over. Same shape as the tray and taskbar icon.
fn mark(p: &Painter, r: Rect) {
    let at = |q: [f32; 2]| r.min + vec2(q[0], q[1]) * r.width();
    let tube: Vec<Pos2> = crate::tray::tube().into_iter().map(at).collect();
    let (w, ends) = (crate::tray::TUBE * r.width(), [tube[0], tube[tube.len() - 1]]);
    p.add(PathShape::line(tube, PathStroke::new_uv(w, |b, q| WHEAT.lerp_to_gamma(PINK, egui::remap_clamp(q.x, b.x_range(), 0.0..=1.0)))));
    p.circle_filled(ends[0], w / 2.0, WHEAT);
    p.circle_filled(ends[1], w / 2.0, PINK);
    p.circle_filled(at(crate::tray::DROP), w * 0.6, WHITE);
}

fn sense(live: bool, s: Sense) -> Sense {
    if live { s } else { Sense::hover() }
}

fn toggle(ui: &Eui, r: Rect, id: &str, on: &mut bool, col: Color32, live: bool) {
    let resp = ui.interact(r, ui.id().with(id), sense(live, Sense::click()));
    if resp.clicked() {
        *on = !*on;
    }
    let t = ui.ctx().animate_bool_with_time(resp.id, *on, 0.12);
    let half = r.height() / 2.0;
    ui.painter().rect(r, half, WELL.lerp_to_gamma(col, t), Stroke::new(1.2, LINE.lerp_to_gamma(col, t)), StrokeKind::Inside);
    let x = egui::lerp(r.left() + half..=r.right() - half, t);
    ui.painter().circle_filled(pos2(x, r.center().y), half - 4.0, if live { MUTED.lerp_to_gamma(INK, t) } else { LINE });
    if !live {
        resp.on_hover_text(TODO);
    }
}

/// The handle of every slider and fader, with a rim of panel colour so it stands off its track.
fn knob(p: &Painter, at: Pos2, size: Vec2, bright: bool) {
    let round = size.min_elem() / 2.0;
    p.rect_filled(Rect::from_center_size(at, size + Vec2::splat(4.0)), round + 2.0, CARD);
    p.rect_filled(Rect::from_center_size(at, size), round, if bright { WHITE } else { FAINT });
}

struct Slide {
    lo: f32,
    hi: f32,
    /// Where it snaps to, and where a double-click puts it.
    rest: f32,
    /// Where the coloured part starts.
    from: f32,
    col: Color32,
    live: bool,
}

/// The mouse part of a horizontal slider. True when the value moved.
fn slide(ui: &Eui, r: Rect, id: &str, v: &mut f32, s: &Slide) -> bool {
    let resp = ui.interact(r.expand2(vec2(6.0, 8.0)), ui.id().with(id), sense(s.live, Sense::click_and_drag()));
    let before = *v;
    if let Some(p) = resp.interact_pointer_pos().filter(|_| resp.dragged() || resp.clicked()) {
        *v = egui::remap_clamp(p.x, r.left()..=r.right(), s.lo..=s.hi);
        if (*v - s.rest).abs() < (s.hi - s.lo) * 0.015 {
            *v = s.rest;
        }
    }
    if resp.double_clicked() {
        *v = s.rest;
    }
    if !s.live {
        resp.on_hover_text(TODO);
    }
    *v != before
}

fn hslider(ui: &Eui, r: Rect, id: &str, v: &mut f32, s: Slide) -> bool {
    let moved = slide(ui, r, id, v, &s);
    let at = |v: f32| egui::remap(v, s.lo..=s.hi, r.left()..=r.right());
    let (x, y, p) = (at(*v), r.center().y, ui.painter());
    if !s.live {
        // Hollow, so it can't be mistaken for one that works.
        p.hline(r.x_range(), y, Stroke::new(1.0, LINE));
        p.circle(pos2(x, y), 5.0, DEAD, Stroke::new(1.0, LINE));
        return moved;
    }
    p.rect_filled(Rect::from_center_size(r.center(), vec2(r.width(), 4.0)), 2.0, WELL);
    p.rect_filled(Rect::from_two_pos(pos2(at(s.from), y - 2.0), pos2(x, y + 2.0)), 2.0, s.col);
    knob(p, pos2(x, y), Vec2::splat(12.0), true);
    moved
}

/// What a mixer fader shows besides its own position.
struct Meter {
    col: Color32,
    level: f32,
    live: bool,
    /// Sound gets through: not muted and not switched off.
    open: bool,
}

/// Vertical mixer fader. Its track is the level meter.
fn fader(ui: &Eui, x: f32, y: Rangef, id: &str, v: &mut f32, t: Meter) -> bool {
    let r = Rect::from_x_y_ranges(x - 14.0..=x + 14.0, y);
    let (top, bot) = (y.min + 10.0, y.max - 10.0);
    let resp = ui.interact(r, ui.id().with(id), sense(t.live, Sense::click_and_drag()));
    let before = *v;
    if let Some(p) = resp.interact_pointer_pos().filter(|_| resp.dragged()) {
        *v = egui::remap_clamp(p.y, bot..=top, 0.0..=1.0);
    }
    if resp.hovered() && t.live {
        *v = (*v + ui.input(|i| i.smooth_scroll_delta().y) * 0.001).clamp(0.0, 1.0);
    }
    if resp.double_clicked() {
        *v = 1.0;
    }
    let p = ui.painter();
    // Ends under the middle of the handle, so nothing sticks out past it at 0 or 100%.
    let full = Rect::from_x_y_ranges(x - 3.0..=x + 3.0, top..=bot);
    p.rect_filled(full, 3.0, WELL);
    if t.level > 0.0005 {
        let h = egui::remap_clamp(20.0 * t.level.log10(), -60.0..=0.0, 0.0..=1.0) * full.height();
        // Measured against the whole track, not the filled part: a bright top always means loud.
        let loud = if t.level > 0.97 { ALERT } else { t.col.lerp_to_gamma(WHITE, 0.2) };
        blend(p, full.with_min_y(full.bottom() - h), [3.0; 2], (full.center_bottom(), WELL.lerp_to_gamma(deep(t.col), 0.4)), (full.center_top(), loud));
    }
    knob(p, pos2(x, egui::lerp(bot..=top, *v)), vec2(22.0, 10.0), t.live && t.open);
    if t.live {
        resp.on_hover_text_at_pointer(format!("{:.0}%", *v * 100.0));
    } else {
        resp.on_hover_text(NO_MIX);
    }
    *v != before
}

/// A bare icon that can be clicked. `alert` colours it, for a state that must not be missed.
fn icon_button(ui: &Eui, r: Rect, id: &str, icon: &str, col: Color32, alert: bool, tip: &str) -> Response {
    let resp = ui.interact(r, ui.id().with(id), Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(r, INNER, HOVER);
    }
    txt(ui.painter(), r.center(), Align2::CENTER_CENTER, icon, r.height() * 0.58, "ico", if alert { ALERT } else { col });
    resp.on_hover_text(tip)
}

/// Device box: what it is for on top, the device under it.
fn select(ui: &Eui, r: Rect, name: &str, now: &OutCfg, options: &[Output]) -> Option<Output> {
    let resp = ui.interact(r, ui.id().with(("select", name)), Sense::click());
    let open = Popup::is_id_open(ui.ctx(), Popup::default_response_id(&resp));
    let p = ui.painter();
    p.rect(r, INNER, WELL, Stroke::new(1.0, if open || resp.hovered() { MUTED } else { LINE }), StrokeKind::Inside);
    txt(p, pos2(r.left() + 12.0, r.top() + 13.0), Align2::LEFT_CENTER, name, 10.5, "med", MUTED);
    let shown = if now.name.is_empty() { "None found" } else { &now.name };
    let shown = fit(p, shown, font(12.5, "med"), r.width() - 42.0);
    txt(p, pos2(r.left() + 12.0, r.top() + 29.0), Align2::LEFT_CENTER, shown, 12.5, "med", TEXT);
    let caret = if open { fill::CARET_UP } else { fill::CARET_DOWN };
    txt(p, pos2(r.right() - 16.0, r.center().y), Align2::CENTER_CENTER, caret, 12.0, "icof", MUTED);
    let frame = Frame::new().fill(WELL).stroke(Stroke::new(1.0, LINE)).corner_radius(INNER).inner_margin(6.0).shadow(Shadow { offset: [0, 6], blur: 18, spread: 0, color: Color32::from_black_alpha(110) });
    let list = |ui: &mut Eui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        let mut pick = None;
        let width = options.iter().map(|o| text_width(ui.painter(), &o.name, font(12.5, "med"))).fold(r.width() - 12.0, |m, w| m.max(w + 32.0));
        for o in options {
            let (b, resp) = ui.allocate_exact_size(vec2(width, 36.0), Sense::click());
            let on = o.id == now.id;
            if on || resp.hovered() {
                ui.painter().rect_filled(b, 6.0, if on { HOVER } else { CARD });
            }
            txt(ui.painter(), pos2(b.left() + 14.0, b.center().y), Align2::LEFT_CENTER, &o.name, 12.5, "med", if on { WHITE } else { MUTED });
            if resp.clicked() {
                pick = Some(o.clone());
            }
        }
        pick
    };
    Popup::menu(&resp).frame(frame).gap(4.0).show(list).and_then(|r| r.inner)
}

/// Exe names come in any case. One capital is enough to make them sit next to real names.
fn capital(name: &str) -> String {
    let mut c = name.chars();
    c.next().map_or_else(String::new, |first| first.to_uppercase().chain(c).collect())
}

fn chip_width(p: &Painter, name: &str) -> f32 {
    text_width(p, &capital(name), font(11.0, "semi")) + 30.0
}

/// An app. The dot has the colour of its channel, and is hollow while the app is quiet.
fn chip(p: &Painter, at: Pos2, name: &str, col: Option<Color32>, playing: bool, max: f32) {
    let w = chip_width(p, name).min(max);
    let r = Rect::from_min_size(at, vec2(w, 20.0));
    let (dot, fg) = (col.unwrap_or(MUTED), if playing { TEXT } else { FAINT });
    p.rect_filled(r, INNER, CARD);
    let at = pos2(r.left() + 11.5, r.center().y);
    if playing { p.circle_filled(at, 3.0, dot) } else { p.circle_stroke(at, 2.5, Stroke::new(1.2, fg)) };
    let t = fit(p, &capital(name), font(11.0, "semi"), w - 28.0);
    txt(p, pos2(r.left() + 20.0, r.center().y), Align2::LEFT_CENTER, t, 11.0, "semi", fg);
}

fn value(p: &Painter, at: Pos2, t: &str, live: bool) {
    txt(p, at, Align2::CENTER_CENTER, t, 12.0, "med", if live { TEXT } else { FAINT });
}

/// `dead` cards are drawn but do nothing yet, and say so.
fn card(ui: &Eui, r: Rect, title: &str, dead: bool) {
    let p = ui.painter();
    p.rect_filled(r, ROUND, if dead { DEAD } else { CARD });
    let (mut x, y) = (r.left() + 24.0, r.top() + 29.0);
    if dead {
        toggle(ui, Rect::from_min_size(pos2(x, y - 10.5), vec2(39.0, 21.0)), title, &mut false, LINE, false);
        x += 51.0;
    }
    let l = txt(p, pos2(x, y), Align2::LEFT_CENTER, title, 14.5, "semi", if dead { MUTED } else { WHITE });
    if dead {
        txt(p, pos2(l.right() + 12.0, y), Align2::LEFT_CENTER, "Not wired yet", 11.5, "med", FAINT);
    }
}

/// A card with a switch in front of its title. Returns where the title ends.
fn switch_card(ui: &Eui, r: Rect, title: &str, on: &mut bool, col: Color32) -> Rect {
    ui.painter().rect_filled(r, ROUND, CARD);
    toggle(ui, Rect::from_min_size(r.min + vec2(24.0, 18.5), vec2(39.0, 21.0)), title, on, col, true);
    txt(ui.painter(), r.min + vec2(75.0, 29.0), Align2::LEFT_CENTER, title, 14.5, "semi", WHITE)
}

/// A second switch in a card, on the right, with its name before it.
fn side_switch(ui: &Eui, r: Rect, name: &str, on: &mut bool, col: Color32) -> Response {
    let s = Rect::from_min_size(pos2(r.right() - 63.0, r.top() + 18.5), vec2(39.0, 21.0));
    let t = txt(ui.painter(), s.left_center() - vec2(12.0, 0.0), Align2::RIGHT_CENTER, name, 12.0, "med", MUTED);
    toggle(ui, s, name, on, col, true);
    ui.interact(s.union(t), ui.id().with((name, "tip")), Sense::hover())
}

/// A slider with its name on the left. The value is drawn by the caller. Grey while it does nothing.
fn named_slider(ui: &Eui, r: Rect, dy: f32, name: &str, v: &mut f32, s: Slide) -> bool {
    let y = r.top() + dy;
    txt(ui.painter(), pos2(r.left() + 24.0, y), Align2::LEFT_CENTER, name, 12.0, "med", MUTED);
    hslider(ui, track(r, y), name, v, s)
}

/// Where the track of a slider goes in a card: name on the left, value on the right.
fn track(r: Rect, y: f32) -> Rect {
    Rect::from_min_max(pos2(r.left() + 116.0, y - 8.0), pos2(r.right() - 116.0, y + 8.0))
}

fn kind_name(k: Kind) -> &'static str {
    match k {
        Kind::Peak => "Peak",
        Kind::LowShelf => "Low shelf",
        Kind::HighShelf => "High shelf",
        Kind::HighPass => "High pass",
        Kind::LowPass => "Low pass",
        Kind::Notch => "Notch",
    }
}

/// Icon of a preset. His own get the channel's colour, the library's are grey.
fn badge(ch: usize, p: &Preset) -> (&'static str, Color32) {
    if p.own { (ICON[ch], COLOR[ch]) } else { (ico::WAVEFORM, MUTED) }
}

/// An EQ band with its number, in the colour of the channel. Hollow when it does nothing.
fn band_dot(p: &Painter, at: Pos2, i: usize, col: Color32, on: bool) {
    let (bg, edge, fg) = if on { (col, INK, INK) } else { (WELL, col.gamma_multiply(0.5), MUTED) };
    p.circle(at, 8.0, bg, Stroke::new(1.5, edge));
    txt(p, at, Align2::CENTER_CENTER, i + 1, 10.0, "bold", fg);
}

/// The box with apps at the bottom of a column. More room for it when the window is tall.
fn apps_height(column: Rect) -> f32 {
    (column.height() * 0.25).clamp(128.0, 178.0)
}

fn fonts(ctx: &Context) {
    let mut f = FontDefinitions::default();
    let mut add = |name: &str, data: FontData| {
        f.font_data.insert(name.into(), data.into());
        f.families.insert(FontFamily::Name(name.into()), vec![name.into(), "Hack".into()]);
    };
    add("med", FontData::from_static(include_bytes!("../assets/Inter-Medium.ttf")));
    add("semi", FontData::from_static(include_bytes!("../assets/Inter-SemiBold.ttf")));
    add("bold", FontData::from_static(include_bytes!("../assets/Inter-Bold.ttf")));
    add("ico", egui_phosphor::Variant::Regular.font_data());
    add("icof", egui_phosphor::Variant::Fill.font_data());
    // Game names can be Japanese. Read from Windows, not shipped.
    if let Ok(b) = std::fs::read(r"C:\Windows\Fonts\YuGothM.ttc") {
        f.font_data.insert("jp".into(), FontData::from_owned(b).into());
        for fam in ["med", "semi", "bold"] {
            f.families.entry(FontFamily::Name(fam.into())).or_default().push("jp".into());
        }
    }
    f.families.insert(FontFamily::Proportional, vec!["med".into(), "ico".into()]);
    ctx.set_fonts(f);
}

// ---------------------------------------------------------------- the window

impl Window {
    pub fn new(cc: &eframe::CreationContext, shot: Option<(String, String)>, hidden: bool, demo: bool) -> Self {
        fonts(&cc.egui_ctx);
        cc.egui_ctx.set_zoom_factor(ZOOM);
        cc.egui_ctx.all_styles_mut(|s| {
            s.visuals = Visuals::dark();
            s.visuals.window_fill = WELL;
            s.visuals.panel_fill = GROUND;
            s.visuals.window_stroke = Stroke::new(1.0, LINE);
            s.visuals.override_text_color = Some(TEXT);
            s.visuals.selection.bg_fill = GLOW;
            s.visuals.selection.stroke.color = MUTED;
            s.visuals.text_cursor.stroke.color = WHITE;
            s.visuals.extreme_bg_color = CARD;
            let w = &mut s.visuals.widgets;
            for w in [&mut w.noninteractive, &mut w.inactive, &mut w.hovered, &mut w.active, &mut w.open] {
                w.corner_radius = CornerRadius::same(6);
            }
            s.text_styles.iter_mut().for_each(|(_, f)| *f = font(12.5, "med"));
            s.interaction.tooltip_delay = 0.25;
        });
        let outputs = crate::engine::outputs();
        let (mut cfg, lib) = Config::load(&outputs);
        let (inputs, virtual_mics) = (crate::engine::inputs(), crate::engine::virtual_mics());
        let first = |now: &OutCfg, list: &[Output], new: Option<&Output>| match crate::engine::same_device(list, &now.id, &now.name).or(new) {
            Some(o) => OutCfg { id: o.id.clone(), name: o.name.clone() },
            None => now.clone(),
        };
        (cfg.mic, cfg.stream) = (first(&cfg.mic, &inputs, crate::engine::first_input(&inputs)), first(&cfg.stream, &virtual_mics, virtual_mics.first()));
        let engine = if demo { Engine::demo() } else { Engine::start() };
        let (tray_tx, tray) = std::sync::mpsc::channel();
        let tray_state = std::sync::Arc::new(std::sync::Mutex::new(crate::tray::State::default()));
        if shot.is_none() {
            let ctx = cc.egui_ctx.clone();
            crate::tray::start(tray_tx, Box::new(move || ctx.request_repaint()), tray_state.clone());
        }
        let ctx = cc.egui_ctx.clone();
        *engine.shared.repaint.lock().unwrap() = Some(Box::new(move || ctx.request_repaint()));
        let page = match &shot {
            Some((p, _)) => NAMES.iter().position(|n| n.eq_ignore_ascii_case(p)).map_or(Page::Mixer, Page::Chan),
            None => Page::Mixer,
        };
        let checklist = shot.as_ref().is_some_and(|s| s.0 == "list" || s.0 == "broken");
        if demo {
            *engine.shared.playing_to.lock().unwrap() = cfg.outs[cfg.active].name.clone();
        }
        if shot.as_ref().is_some_and(|s| s.0 == "broken") {
            engine.demo_broken();
        }
        if shot.as_ref().is_some_and(|s| s.0 == "stuck") {
            engine.demo_stuck();
        }
        let script = shot.as_ref().and_then(|s| match s.0.as_str() {
            "drag" => Some(vec!["chip:tone-child", "col:2"]),
            "stuck" => Some(vec!["chip:Discord", "col:1"]),
            "dot" => Some(vec!["dot:2", "goal"]),
            "save" => Some(vec!["save", "save"]),
            "speaker" => Some(vec!["out:1", "out:1"]),
            "flip" => Some(vec!["gear", "gear"]),
            "pick" => Some(vec!["sel:output", "sel:output"]),
            "lowlat" => Some(vec!["direct", "direct"]),
            // Opens the list, then clicks the 4th row.
            "choose" => Some(vec!["sel:output", "sel:output", "163"]),
            "gate" => Some(vec!["gate", "gate"]),
            "smart" => Some(vec!["smart", "smart"]),
            "thresh" => Some(vec!["thresh", "thresh:goal"]),
            _ => None,
        });
        let page = if shot.as_ref().is_some_and(|s| s.0 == "gate" || s.0 == "thresh") { Page::Chan(MIC) } else { page };
        let page = if shot.as_ref().is_some_and(|s| s.0 == "smart") { Page::Chan(MEDIA) } else { page };
        let page = if shot.as_ref().is_some_and(|s| s.0 == "dot" || s.0 == "save") { Page::Chan(GAME) } else { page };
        let page = if shot.as_ref().is_some_and(|s| s.0 == "speaker") { Page::Chan(MEDIA) } else { page };
        let flipped = shot.as_ref().is_some_and(|s| s.0 == "pick" || s.0 == "choose" || s.0 == "lowlat");
        let shot = shot.map(|s| (s.1, 0));
        let w = Self { engine, cfg, lib, outputs, inputs, virtual_mics, flipped, page, band: 2, search: None, checklist, found: Vec::new(), looked: std::time::Instant::now(), update: Default::default(), fresh: Some(std::time::Instant::now()), dropped: None, levels: [[0.0; 2]; MIX + 1], gate_level: GATE_LO, shot, dirty: false, seen_games: Vec::new(), tray, tray_state, quitting: false, demo, resized: None, hide_frames: if hidden { 4 } else { 0 }, spots: Default::default(), script };
        w.push();
        w.engine.send(Ctl::Output { id: w.cfg.outs[w.cfg.active].id.clone(), direct: w.cfg.direct });
        w.send_mix();
        w.sync_tray();
        if w.shot.is_none() {
            // Not at creation: given a size too, the window shrinks but still counts as maximised.
            if w.cfg.window.maximized {
                cc.egui_ctx.send_viewport_cmd(ViewportCommand::Maximized(true));
            }
            for (exe, ch) in &w.cfg.apps {
                w.engine.send(Ctl::Assign { exe: exe.clone(), ch: Some(*ch) });
            }
            w.engine.send(Ctl::Auto(w.cfg.direct));
        }
        w
    }

    fn send_mix(&self) {
        let (s, m) = (&self.cfg.stream, &self.cfg.mic);
        if !s.id.is_empty() {
            self.engine.send(Ctl::Stream(Output { id: s.id.clone(), name: s.name.clone() }));
        }
        if !m.id.is_empty() {
            self.engine.send(Ctl::Mic(m.id.clone()));
        }
    }

    /// Only takes a size that held still for half a second. A drag is then one save, and the first
    /// frame, measured before our zoom applies, never counts.
    fn remember_size(&mut self, ctx: &Context) {
        // Started hidden, the window is not laid out yet.
        if self.shot.is_some() || self.hide_frames > 0 {
            return;
        }
        let (size, max, min) = ctx.input(|i| {
            let v = i.viewport();
            (v.inner_rect.map_or([0.0; 2], |r| r.size().into()), v.maximized.unwrap_or(false), v.minimized.unwrap_or(false))
        });
        let now = self.cfg.window.seen(size, ctx.zoom_factor(), max, min);
        match self.resized {
            Some((seen, since)) if seen == now => {
                if now != self.cfg.window && since.elapsed().as_millis() >= 500 {
                    self.cfg.window = now;
                    self.dirty = true;
                }
            }
            _ => self.resized = Some((now, std::time::Instant::now())),
        }
    }

    fn sync_tray(&self) {
        let mut s = self.tray_state.lock().unwrap();
        s.names = [0, 1].map(|i| self.cfg.outs[i].name.clone());
        s.active = self.cfg.active;
    }

    /// Hands the current settings to the sound thread.
    fn push(&self) {
        *self.engine.shared.params.lock().unwrap() = self.cfg.params();
        *self.engine.shared.mic.lock().unwrap() = self.cfg.mic_knobs();
    }

    fn changed(&mut self) {
        self.dirty = true;
        self.push();
    }

    fn set_output(&mut self, i: usize) {
        self.cfg.active = i;
        self.sync_tray();
        self.changed();
        self.engine.send(Ctl::Output { id: self.cfg.outs[i].id.clone(), direct: self.cfg.direct });
    }

    /// One output at a time: plays to this device and to nothing else.
    fn play_to(&mut self, o: Output) {
        let slot = (0..OTHER).find(|i| self.cfg.outs[*i].id == o.id).unwrap_or(OTHER);
        self.cfg.outs[slot] = OutCfg { id: o.id, name: o.name };
        self.set_output(slot);
    }

    fn set_device(&mut self, i: usize, o: Output) {
        self.cfg.outs[i] = OutCfg { id: o.id, name: o.name };
        self.dirty = true;
        self.sync_tray();
        if self.cfg.active == i {
            self.set_output(i);
        }
    }

    fn device_list(&self, ui: &mut Eui, i: usize) -> Option<Output> {
        let mut picked = None;
        for o in &self.outputs {
            if ui.selectable_label(self.cfg.outs[i].id == o.id, &o.name).clicked() {
                picked = Some(o.clone());
            }
        }
        picked
    }

    // ------------------------------------------------------------ top bar

    fn nav(&mut self, ui: &Eui, r: Rect) {
        let p = ui.painter().clone();
        let y = r.top() + BAR / 2.0;
        let logo = Rect::from_min_size(pos2(r.left() + PAD, y - 12.0), Vec2::splat(24.0));
        mark(&p, logo);
        let name = txt(&p, pos2(logo.right() + 9.0, y), Align2::LEFT_CENTER, crate::tray::TITLE, 17.0, "bold", WHITE);
        let mut x = name.right() + 26.0;
        let tabs = std::iter::once((Page::Mixer, "Mixer", MASTER)).chain((0..CHANS).map(|i| (Page::Chan(i), NAMES[i], COLOR[i])));
        for (page, name, col) in tabs {
            let w = text_width(&p, name, font(15.0, "semi"));
            let t = Rect::from_min_size(pos2(x, y - 17.0), vec2(w + 26.0, 34.0));
            let resp = ui.interact(t, ui.id().with(("tab", name)), Sense::click());
            let on = self.page == page;
            if on {
                p.hline(t.center().x - w / 2.0..=t.center().x + w / 2.0, t.bottom() - 2.0, Stroke::new(2.0, col));
            }
            let fg = if on || resp.hovered() { WHITE } else { MUTED };
            txt(&p, t.center(), Align2::CENTER_CENTER, name, 15.0, "semi", fg);
            if resp.clicked() {
                self.page = page;
                self.search = None;
            }
            x = t.right();
        }
        let menu = Rect::from_center_size(pos2(r.right() - PAD - 17.0, y), vec2(34.0, 34.0));
        let (worst, faults) = check::sum(&self.found);
        let tip = match faults { 0 => "Self check: everything works".into(), 1 => "Self check: 1 thing to look at".into(), n => format!("Self check: {n} things to look at") };
        let newer = matches!(*self.update.lock().unwrap(), update::Step::Found(_));
        let tip = if newer { format!("{tip}\nA new version is ready") } else { tip };
        if icon_button(ui, menu, "menu", ico::PULSE, MUTED, false, &tip).clicked() {
            self.checklist = !self.checklist;
        }
        if newer && worst < State::Warn {
            p.circle(menu.right_top() + vec2(-6.0, 6.0), 4.5, GOOD, Stroke::new(2.0, GROUND));
        }
        if worst >= State::Warn {
            p.circle(menu.right_top() + vec2(-6.0, 6.0), 4.5, if worst == State::Bad { ALERT } else { WHEAT }, Stroke::new(2.0, GROUND));
        }
        // The big switch: where he listens.
        let w = 112.0;
        let seg = Rect::from_min_size(pos2(menu.left() - 12.0 - w * 2.0 - 6.0, y - 18.0), vec2(w * 2.0 + 6.0, 36.0));
        p.rect_filled(seg, ROUND, WELL);
        for (i, (name, icon)) in OUT[..OTHER].iter().enumerate() {
            let b = Rect::from_min_size(seg.min + vec2(3.0 + w * i as f32, 3.0), vec2(w, 30.0));
            let resp = ui.interact(b, ui.id().with(("out", i)), Sense::click());
            self.spots.insert(format!("out:{i}"), b.center());
            let t = ui.ctx().animate_bool_with_time(resp.id, self.cfg.active == i, 0.12);
            if t > 0.0 {
                p.rect_filled(b, INNER, HOVER.gamma_multiply(t));
            }
            let fg = if resp.hovered() { WHITE } else { MUTED }.lerp_to_gamma(WHITE, t);
            let left = b.center().x - (text_width(&p, name, font(13.0, "semi")) + 23.0) / 2.0;
            txt(&p, pos2(left + 8.0, b.center().y), Align2::CENTER_CENTER, icon, 16.0, "ico", fg);
            txt(&p, pos2(left + 23.0, b.center().y), Align2::LEFT_CENTER, name, 13.0, "semi", fg);
            let resp = resp.on_hover_text(format!("{}\nRight-click to pick another device", self.cfg.outs[i].name));
            if resp.clicked() && self.cfg.active != i {
                self.set_output(i);
            }
            if let Some(o) = Popup::context_menu(&resp).show(|ui| self.device_list(ui, i)).and_then(|r| r.inner) {
                self.set_device(i, o);
            }
        }
    }

    /// Says where sound is really going, straight from the render thread.
    /// Looks at everything once or twice a second.
    fn look(&mut self) {
        // Nothing is open yet in the first seconds, and that is no fault.
        let wait = if !self.found.is_empty() { 500 } else if self.demo { 0 } else { 4000 };
        if self.looked.elapsed().as_millis() < wait {
            return;
        }
        self.looked = std::time::Instant::now();
        let (sh, cfg) = (&self.engine.shared, &self.cfg);
        // Windows alone would take about 20 ms of this. Checked with an earbud on a mic, 2026-12-17.
        let adds = |v: &std::sync::atomic::AtomicU32| (v.load(Relaxed) as f32 / 10.0 - 20.0).max(1.0);
        let apps = sh.apps.lock().unwrap();
        let on = |game: bool| apps.iter().any(|a| a.playing && a.ch.is_some_and(|c| (c == GAME) == game));
        let lately = sh.error_at.lock().unwrap().is_some_and(|t| t.elapsed().as_secs() < 120);
        let facts = check::Facts {
            wanted: cfg.outs[cfg.active].name.clone(),
            playing: sh.playing_to.lock().unwrap().clone(),
            low: [cfg.direct, sh.direct.load(Relaxed)],
            used: [on(true), on(false)],
            delay: [adds(&sh.delay_game), adds(&sh.delay)],
            default: sh.keys.ours(),
            muted: sh.keys.muted(),
            mic: cfg.mic.name.clone(),
            cable: [cfg.stream.name.clone(), sh.stream_to.lock().unwrap().clone()],
            theirs: sh.stream_mic.lock().unwrap().clone(),
            default_mic: sh.mic_ours.load(Relaxed),
            ai: [cfg.denoise_on, sh.ai_ready.load(Relaxed)],
            echo: cfg.mic_fx.echo,
            left: f32::from_bits(sh.echo_left.load(Relaxed)),
            echo_did: *sh.echo.lock().unwrap(),
            loud: self.levels[MIX][0] > 0.03,
            autostart: crate::policy::starts_with_windows(),
            trouble: sh.error.lock().unwrap().clone().filter(|_| lately),
            health: sh.health.lock().unwrap().clone(),
        };
        self.found = check::run(&facts).into();
    }

    // ------------------------------------------------------------ mixer

    fn mixer(&mut self, ui: &mut Eui, r: Rect) {
        let apps = self.engine.shared.apps.lock().unwrap().clone();
        // Master is a bit wider than a channel: its back side holds device names.
        let unit = (r.width() - 2.0 * PAD - 5.0 * GAP - 6.0) / (194.0 + 163.5 * 5.0);
        let (mw, cw) = (194.0 * unit, 163.5 * unit);
        let (top, bottom) = (r.top() + CHATMIX + GAP, r.bottom() - 10.0);
        let mut x = r.left() + PAD;
        self.master(ui, Rect::from_min_max(pos2(x, top), pos2(x + mw, bottom)), &apps);
        x += mw + GAP;
        let first = x;
        for ch in 0..CHANS {
            if ch == MIC {
                x += 6.0;
            }
            self.strip(ui, Rect::from_min_max(pos2(x, top), pos2(x + cw, bottom)), ch, &apps);
            x += cw + GAP;
        }
        self.chatmix(ui, Rect::from_min_size(pos2(first, r.top()), vec2(cw * 2.0 + GAP, CHATMIX)));
        // The chip that follows the mouse while dragging.
        if let (Some(exe), Some(pos)) = (DragAndDrop::payload::<String>(ui.ctx()), ui.ctx().pointer_interact_pos()) {
            let p = ui.ctx().layer_painter(LayerId::new(Order::Tooltip, Id::new("drag")));
            chip(&p, pos - vec2(30.0, 10.0), &crate::engine::pretty(&exe), Some(WHITE), true, 200.0);
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
        }
        self.say_why(ui, r, &apps);
    }

    /// For a few seconds after a drop that can not work. Without it the chip just jumps back.
    fn say_why(&mut self, ui: &Eui, r: Rect, apps: &[Running]) {
        self.dropped.take_if(|d| d.2.elapsed().as_secs() >= 12);
        let Some((exe, ch, _, why)) = self.dropped.as_mut() else { return };
        // Kept once found: the engine forgets it for a second while it tries again.
        *why = why.take().or_else(|| apps.iter().find(|a| a.exe == *exe).and_then(|a| a.stuck(*ch)));
        let Some(why) = why else { return };
        let p = ui.ctx().layer_painter(LayerId::new(Order::Tooltip, Id::new("why")));
        let f = font(13.0, "semi");
        let text = fit(&p, why, f.clone(), r.width() - 90.0);
        let b = Rect::from_center_size(pos2(r.center().x, r.bottom() - 34.0), vec2(text_width(&p, &text, f) + 50.0, 40.0));
        p.rect_filled(b, INNER, LINE);
        p.circle_filled(pos2(b.left() + 18.0, b.center().y), 4.0, COLOR[1]);
        txt(&p, pos2(b.left() + 32.0, b.center().y), Align2::LEFT_CENTER, text, 13.0, "semi", WHITE);
    }

    /// One slider over the two columns it balances. Says how far a side is turned down only when one is.
    fn chatmix(&mut self, ui: &Eui, r: Rect) {
        let p = ui.painter().clone();
        p.rect_filled(r, ROUND, CARD);
        let (x0, x1, y) = (r.left() + 25.0, r.right() - 25.0, r.center().y);
        let s = Rect::from_min_max(pos2(x0 + 26.0, y - 8.0), pos2(x1 - 26.0, y + 8.0));
        let toward = COLOR[if self.cfg.chatmix < 0.0 { GAME } else { CHAT }];
        if hslider(ui, s, "chatmix", &mut self.cfg.chatmix, Slide { lo: -1.0, hi: 1.0, rest: 0.0, from: 0.0, col: toward, live: true }) {
            self.changed();
        }
        for (ch, x) in [(GAME, x0), (CHAT, x1)] {
            txt(&p, pos2(x, y), Align2::CENTER_CENTER, ICON[ch], 17.0, "ico", COLOR[ch]);
        }
        // Same sum as `Config::params`.
        let v = self.cfg.chatmix;
        let t = if v == 0.0 { "ChatMix".into() } else { format!("ChatMix: {} at {:.0}%", NAMES[if v < 0.0 { CHAT } else { GAME }], (1.0 - v.abs()) * 100.0) };
        txt(&p, pos2(r.left() - 14.0, y), Align2::RIGHT_CENTER, t, 12.5, "med", MUTED);
    }

    /// Column title. Returns the gear button, drawn as an X when `open`.
    fn head(&self, ui: &Eui, r: Rect, icon: &str, name: &str, col: Color32, open: bool) -> Response {
        let p = ui.painter();
        let y = r.center().y;
        txt(p, pos2(r.left() + 25.0, y), Align2::CENTER_CENTER, icon, 20.0, "ico", col);
        txt(p, pos2(r.left() + 44.0, y), Align2::LEFT_CENTER, name, 15.0, "semi", WHITE);
        let gear = pos2(r.right() - 25.0, y);
        let resp = ui.interact(Rect::from_center_size(gear, Vec2::splat(26.0)), ui.id().with(("gear", name)), Sense::click());
        if open || resp.hovered() {
            p.circle_filled(gear, 13.0, HOVER);
        }
        let (icon, fam) = if open { (ico::X, "ico") } else { (fill::GEAR, "icof") };
        txt(p, gear, Align2::CENTER_CENTER, icon, 15.0, fam, if open || resp.hovered() { WHITE } else { FAINT });
        resp
    }

    /// The gear turns this column over: mixer on the front, devices on the back.
    fn master(&mut self, ui: &mut Eui, r: Rect, apps: &[Running]) {
        let h = Rect::from_min_size(r.min, vec2(r.width(), 50.0));
        let t = ui.ctx().animate_bool_with_time(ui.id().with("flip"), self.flipped, 0.26);
        let back = t > 0.5;
        // Squeeze to nothing at half way, then open up with the other side.
        let squeeze = (1.0 - 2.0 * t).abs().powf(0.6);
        let seen = Rect::from_center_size(r.center(), vec2(r.width() * squeeze, r.height()));
        let mut side = ui.new_child(UiBuilder::new().max_rect(r).id_salt(("master", back)));
        side.set_clip_rect(seen.intersect(ui.clip_rect()));
        side.painter().rect_filled(seen, ROUND, CARD);
        if back {
            self.devices(&side, r, h.bottom());
        } else {
            self.faders(&side, r, CHANS, None);
            self.apps_box(&side, r, "Apps to be routed", None, apps);
        }
        let gear = self.head(ui, h, ico::SLIDERS, "Master", MASTER, self.flipped);
        self.spots.insert("gear".into(), gear.rect.center());
        if gear.on_hover_text(if self.flipped { "Back to the mixer" } else { "Devices" }).clicked() {
            self.flipped = !self.flipped;
            if self.flipped {
                // Something may have been plugged in since the window opened.
                self.outputs = crate::engine::outputs();
                self.inputs = crate::engine::inputs();
                self.virtual_mics = crate::engine::virtual_mics();
            }
        }
    }

    /// Back of the master column: output, mix, input.
    fn devices(&mut self, ui: &Eui, r: Rect, top: f32) {
        let p = ui.painter().clone();
        let (x0, x1) = (r.left() + 14.0, r.right() - 14.0);
        let mut y = top + 18.0;
        let section = |y: &mut f32, icon: &str, name: &str, note: &str| {
            txt(&p, pos2(x0 + 10.0, *y), Align2::CENTER_CENTER, icon, 15.0, "ico", MUTED);
            let l = txt(&p, pos2(x0 + 24.0, *y), Align2::LEFT_CENTER, name, 13.0, "semi", TEXT);
            txt(&p, pos2(l.right() + 8.0, *y), Align2::LEFT_CENTER, note, 11.5, "med", FAINT);
            *y += 18.0;
        };
        let boxed = |y: &mut f32| {
            let b = Rect::from_min_max(pos2(x0, *y), pos2(x1, *y + 42.0));
            *y += 58.0;
            b
        };
        section(&mut y, ico::SPEAKER_HIGH, "Output", "what you hear");
        let b = boxed(&mut y);
        self.spots.insert("sel:output".into(), b.center());
        if let Some(o) = select(ui, b, "Personal mix", &self.cfg.outs[self.cfg.active], &self.outputs) {
            self.play_to(o);
        }
        let mut on = self.cfg.direct;
        toggle(ui, Rect::from_min_size(pos2(x0 + 2.0, y - 4.5), vec2(39.0, 21.0)), "direct", &mut on, MASTER, true);
        self.spots.insert("direct".into(), pos2(x0 + 18.0, y + 6.0));
        let really = self.engine.shared.direct.load(Relaxed);
        txt(&p, pos2(x0 + 51.0, y + 6.0), Align2::LEFT_CENTER, "Low latency", 12.5, "semi", if really { GOOD } else { TEXT });
        let note = if on { "Every app is placed for you." } else { "Skips Windows' mixer." };
        txt(&p, pos2(x0 + 2.0, y + 29.0), Align2::LEFT_CENTER, note, 11.5, "med", FAINT);
        y += 64.0;
        if on != self.cfg.direct {
            self.cfg.direct = on;
            self.set_output(self.cfg.active);
            self.engine.send(Ctl::Auto(on));
        }
        section(&mut y, ico::BROADCAST, "Mix", "what others hear");
        if let Some(o) = select(ui, boxed(&mut y), "Stream mix", &self.cfg.stream, &self.virtual_mics) {
            self.cfg.stream = OutCfg { id: o.id, name: o.name };
            self.dirty = true;
            self.send_mix();
        }
        let mic = self.engine.shared.stream_mic.lock().unwrap().clone();
        if !mic.is_empty() {
            txt(&p, pos2(x0 + 2.0, y - 4.0), Align2::LEFT_CENTER, if self.engine.shared.mic_ours.load(Relaxed) { "Apps on Default get this mic:" } else { "In Discord, set your mic to:" }, 11.5, "med", FAINT);
            let f = font(11.5, "semi");
            txt(&p, pos2(x0 + 2.0, y + 12.0), Align2::LEFT_CENTER, fit(&p, &mic, f, x1 - x0), 11.5, "semi", TEXT);
            y += 30.0;
        }
        y += 12.0;
        section(&mut y, ico::MICROPHONE, "Input", "your real mic");
        if let Some(o) = select(ui, boxed(&mut y), "Microphone", &self.cfg.mic, &self.inputs) {
            self.cfg.mic = OutCfg { id: o.id, name: o.name };
            self.dirty = true;
            self.send_mix();
        }
    }

    fn strip(&mut self, ui: &Eui, r: Rect, ch: usize, apps: &[Running]) {
        ui.painter().rect_filled(r, ROUND, CARD);
        let h = Rect::from_min_size(r.min, vec2(r.width(), 50.0));
        let gear = self.head(ui, h, ICON[ch], NAMES[ch], COLOR[ch], false).on_hover_text("Open its equalizer");
        let pr = Rect::from_min_size(pos2(r.left() + 14.0, h.bottom()), vec2(r.width() - 28.0, 30.0));
        let row = ui.interact(pr, ui.id().with(("preset", ch)), Sense::click());
        let p = ui.painter();
        if row.hovered() {
            p.rect_filled(pr, INNER, HOVER);
        }
        // Lined up with the channel's own icon and name above it.
        let e = &self.cfg.eq[ch][self.cfg.slot(ch)];
        txt(p, pos2(pr.left() + 11.0, pr.center().y), Align2::CENTER_CENTER, ico::WAVEFORM, 15.0, "ico", MUTED);
        let name = fit(p, &e.name, font(12.5, "med"), pr.width() - 38.0);
        txt(p, pos2(pr.left() + 30.0, pr.center().y), Align2::LEFT_CENTER, name, 12.5, "med", TEXT);
        let row = row.on_hover_text(format!("Preset for {}", OUT[self.cfg.active].0.to_lowercase()));
        if gear.clicked() || row.clicked() {
            self.page = Page::Chan(ch);
        }
        self.faders(ui, r, ch, Some(ch));
        self.apps_box(ui, r, "Apps", Some(ch), apps);
    }

    /// Left: what he hears. Right: what others hear through the virtual mic.
    fn faders(&mut self, ui: &Eui, r: Rect, s: usize, ch: Option<usize>) {
        let (top, box_top) = (r.top() + 86.0, r.bottom() - apps_height(r));
        let col = ch.map_or(MASTER, |ch| COLOR[ch]);
        let streaming = !self.engine.shared.stream_to.lock().unwrap().is_empty();
        let mut changed = false;
        for side in 0..2 {
            let x = r.left() + r.width() * if side == 0 { 0.325 } else { 0.675 };
            let live = side == 0 || streaming;
            let st = &mut self.cfg.strips[s];
            let dim = |col: Color32| if live { col } else { CARD.lerp_to_gamma(col, 0.75) };
            let iy = top + 30.0;
            let hit = Rect::from_center_size(pos2(x, iy), Vec2::splat(32.0));
            let b = ui.interact(hit, ui.id().with(("on", s, side)), sense(live && ch.is_some(), Sense::click()));
            if b.clicked() {
                st.on[side] = !st.on[side];
                changed = true;
            }
            let on = st.on[side];
            let p = ui.painter();
            let icon = if side == 0 { ico::HEADPHONES } else { ico::BROADCAST };
            txt(p, pos2(x, iy), Align2::CENTER_CENTER, icon, 19.0, "ico", dim(if on { TEXT } else { FAINT }));
            if !on {
                let l = [pos2(x - 9.0, iy - 9.0), pos2(x + 9.0, iy + 9.0)];
                p.line_segment(l, Stroke::new(4.0, CARD));
                p.line_segment(l, Stroke::new(1.5, dim(FAINT)));
            }
            b.on_hover_text(match (live, side, s == MIC) {
                (false, ..) => NO_MIX,
                (_, 0, false) => "What you hear",
                (_, 0, true) => "Hear your own voice",
                (_, _, false) => "What others hear, through the virtual mic",
                _ => "Your voice, to others",
            });
            let y = Rangef::new(iy + 26.0, box_top - 48.0);
            let m = st.mute[side];
            let meter = Meter { col, level: self.levels[s][side], live, open: on && !m };
            changed |= fader(ui, x, y, &format!("f{s}{side}"), &mut st.vol[side], meter);
            let btn = Rect::from_center_size(pos2(x, box_top - 24.0), Vec2::splat(26.0));
            let icon = if m { ico::SPEAKER_X } else { ico::SPEAKER_HIGH };
            let tip = match (live, m) {
                (false, _) => NO_MIX,
                (_, true) => "Unmute",
                _ => "Mute",
            };
            if icon_button(ui, btn, &format!("m{s}{side}"), icon, dim(MUTED), m, tip).clicked() && live {
                st.mute[side] = !m;
                changed = true;
            }
        }
        if changed {
            self.changed();
        }
    }

    fn apps_box(&mut self, ui: &Eui, r: Rect, title: &str, ch: Option<usize>, apps: &[Running]) {
        let b = Rect::from_min_max(pos2(r.left() + 14.0, r.bottom() - apps_height(r) + 28.0), pos2(r.right() - 14.0, r.bottom() - 14.0));
        txt(ui.painter(), pos2(b.left() + 2.0, b.top() - 13.0), Align2::LEFT_CENTER, title, 12.0, "med", MUTED);
        ui.painter().rect_filled(b, INNER, WELL);
        let hint = |t: &str| txt(ui.painter(), b.center(), Align2::CENTER_CENTER, t, 11.5, "med", FAINT);
        if ch == Some(MIC) {
            hint("Not wired yet");
            ui.interact(b, ui.id().with("micbox"), Sense::hover()).on_hover_text(TODO);
            return;
        }
        let col = ch.map(|ch| COLOR[ch]);
        self.spots.insert(format!("col:{}", ch.unwrap_or(9)), r.center());
        // The whole column accepts a drop, so aiming is easy.
        let over = ui.ctx().pointer_interact_pos().is_some_and(|p| r.contains(p));
        if let Some(exe) = DragAndDrop::payload::<String>(ui.ctx()).filter(|_| over) {
            ui.painter().rect_stroke(b, INNER, Stroke::new(1.5, col.unwrap_or(MASTER)), StrokeKind::Inside);
            if ui.input(|i| i.pointer.any_released()) {
                DragAndDrop::clear_payload(ui.ctx());
                // Shown at once; the engine confirms on its next scan.
                if let Some(a) = self.engine.shared.apps.lock().unwrap().iter_mut().find(|a| a.exe == *exe) {
                    a.ch = ch;
                }
                match ch {
                    Some(ch) => _ = self.cfg.apps.insert(exe.to_string(), ch),
                    None => _ = self.cfg.apps.remove(&*exe),
                }
                self.dropped = ch.map(|ch| (exe.to_string(), ch, std::time::Instant::now(), None));
                self.dirty = true;
                self.engine.send(Ctl::Assign { exe: exe.to_string(), ch });
            }
        }
        let here: Vec<&Running> = apps.iter().filter(|a| a.shown() == ch && (a.playing || ch.is_some())).collect();
        if here.is_empty() {
            hint(if ch.is_some() { "Drag an app here" } else { "Nothing waiting" });
        }
        let (mut x, mut y, mut hidden) = (b.left() + 10.0, b.top() + 10.0, 0);
        for a in here {
            let w = chip_width(ui.painter(), &a.name).min(b.width() - 20.0);
            if x + w > b.right() - 8.0 && x > b.left() + 11.0 {
                (x, y) = (b.left() + 10.0, y + 25.0);
            }
            if y + 20.0 > b.bottom() {
                hidden += 1;
                continue;
            }
            let cr = Rect::from_min_size(pos2(x, y), vec2(w, 20.0));
            let resp = ui.interact(cr, ui.id().with(("chip", &a.exe)), Sense::click_and_drag());
            self.spots.insert(format!("chip:{}", a.name), cr.center());
            resp.dnd_set_drag_payload(a.exe.clone());
            chip(ui.painter(), cr.min, &a.name, col, a.playing, b.width() - 20.0);
            let own = a.astray.as_ref().filter(|_| ch.is_some());
            if own.is_some() && !a.held() {
                ui.painter().circle_filled(cr.left_center() + vec2(11.5, 0.0), 3.5, FAINT);
            }
            let tip = if a.held() && ch.is_some() {
                "It picked its speaker itself, so it stays in Game. To move it, set its speaker to Default or restart it.".into()
            } else if let Some(d) = own {
                format!("It plays straight to {d}, by its own settings. To run it through this channel, set its speaker to Default or restart it.")
            } else if ch.is_some() { "Playing through us. Drag to another channel, or double-click to give it back.".into() } else { "Still on its own output. Drag it into a channel.".into() };
            let resp = resp.on_hover_text(format!("{tip}\n{}", a.exe)).on_hover_cursor(CursorIcon::Grab);
            if resp.double_clicked() && ch.is_some() {
                self.cfg.apps.remove(&a.exe);
                self.dirty = true;
                self.engine.send(Ctl::Assign { exe: a.exe.clone(), ch: None });
            }
            x += w + 5.0;
        }
        if hidden > 0 {
            txt(ui.painter(), b.max - vec2(6.0, 4.0), Align2::RIGHT_BOTTOM, format!("+{hidden}"), 10.5, "semi", MUTED);
        }
    }

    // ------------------------------------------------------------ channel page

    fn channel(&mut self, ui: &mut Eui, r: Rect, ch: usize) {
        let mic = ch == MIC;
        // Everything but the plot has a fixed height. The plot takes what is left, so a bigger window is a bigger EQ,
        // and the page only scrolls when the window is small.
        let fixed = if mic { 500.0 } else { 484.0 };
        let height = r.height().clamp(fixed + 240.0, fixed + 620.0);
        let mut child = ui.new_child(UiBuilder::new().max_rect(r).id_salt(("page", ch)));
        ScrollArea::vertical().auto_shrink(false).show(&mut child, |ui| {
            let (rect, _) = ui.allocate_exact_size(vec2(r.width(), height), Sense::hover());
            let (x0, x1, top) = (rect.left() + PAD, rect.right() - PAD, rect.top());
            self.preset_bar(ui, Rect::from_min_max(pos2(x0, top), pos2(x1, top + 94.0)), ch);
            let eq = Rect::from_min_max(pos2(x0, top + 108.0), pos2(x1, rect.bottom() - if mic { 264.0 } else { 198.0 }));
            self.eq_card(ui, eq, ch);
            if mic {
                self.mic_cards(ui, x0, x1, eq.bottom() + 14.0);
            } else {
                self.extras(ui, x0, x1, eq.bottom() + 14.0, ch);
            }
        });
    }

    fn mic_cards(&mut self, ui: &Eui, x0: f32, x1: f32, y: f32) {
        let was = (self.cfg.denoise_on, self.cfg.denoise, self.cfg.mic_fx);
        let (mut on, mut strength, mut fx) = was;
        let tint = |on: bool| if on { COLOR[MIC] } else { LINE };
        let p = ui.painter().clone();
        let right = |r: Rect, dy: f32| pos2(r.right() - 58.0, r.top() + dy);

        let half = (x1 - x0 - 14.0) / 2.0;
        let a = Rect::from_min_size(pos2(x0, y), vec2(half, 92.0));
        switch_card(ui, a, "AI noise cancellation", &mut on, COLOR[MIC]);
        named_slider(ui, a, 64.0, "Strength", &mut strength, Slide { lo: 0.05, hi: 1.0, rest: 0.5, from: 0.05, col: tint(on), live: true });
        value(&p, right(a, 64.0), &format!("{:.0}%", strength * 100.0), true);
        side_switch(ui, a, "Remove speaker sound", &mut fx.echo, COLOR[MIC]).on_hover_text("Takes what your speaker plays out of your mic: friends, videos, games. Works with noise cancellation off too.");

        let c = a.translate(vec2(half + 14.0, 0.0));
        switch_card(ui, c, "Compressor", &mut fx.even_on, COLOR[MIC]);
        named_slider(ui, c, 64.0, "Level", &mut fx.even, Slide { lo: 0.05, hi: 1.0, rest: 0.5, from: 0.05, col: tint(fx.even_on), live: true });
        value(&p, right(c, 64.0), &format!("{:.0}%", fx.even * 100.0), true);

        let size = vec2(half, 130.0);
        let b = Rect::from_min_size(pos2(x0, a.bottom() + 14.0), size);
        card(ui, b, "Noise reduction", false);
        if on {
            txt(&p, pos2(b.right() - 24.0, b.top() + 29.0), Align2::RIGHT_CENTER, "Rests while AI noise cancellation is on", 11.5, "med", FAINT);
        }
        for (dy, name, v) in [(66.0, "Background", &mut fx.background), (98.0, "Impact", &mut fx.impact)] {
            named_slider(ui, b, dy, name, v, Slide { lo: 0.0, hi: 1.0, rest: 0.0, from: 0.0, col: tint(!on), live: true });
            value(&p, right(b, dy), &if *v > 0.0 { format!("{:.0}%", *v * 100.0) } else { "Off".into() }, !on);
        }

        let g = Rect::from_min_size(pos2(b.right() + 14.0, b.top()), size);
        switch_card(ui, g, "Noise gate", &mut fx.gate, COLOR[MIC]);
        side_switch(ui, g, "Automatic", &mut fx.gate_auto, tint(fx.gate));
        let [heard, opens_at] = self.engine.shared.take_gate();
        self.gate_level = heard.unwrap_or(GATE_LO).max(self.gate_level - 1.5).max(GATE_LO);
        // In automatic mode the slider shows what the gate really uses. Moving it takes over by hand.
        let mut db = if fx.gate_auto { opens_at.unwrap_or(fx.gate_db) } else { fx.gate_db };
        if named_slider(ui, g, 66.0, "Threshold", &mut db, Slide { lo: GATE_LO, hi: GATE_HI, rest: -60.0, from: GATE_LO, col: tint(fx.gate), live: true }) {
            (fx.gate_auto, fx.gate_db) = (false, db);
        }
        value(&p, right(g, 66.0), &format!("{db:.0} dB"), true);
        let open = fx.gate && self.engine.shared.gate_open.load(Relaxed);
        txt(&p, pos2(g.left() + 24.0, g.top() + 98.0), Align2::LEFT_CENTER, "Your mic", 12.0, "med", MUTED);
        let t = Rect::from_center_size(track(g, g.top() + 98.0).center(), vec2(track(g, 0.0).width(), 4.0));
        p.rect_filled(t, 2.0, WELL);
        p.rect_filled(t.with_max_x(egui::remap_clamp(self.gate_level, GATE_LO..=GATE_HI, t.x_range())), 2.0, tint(open));
        value(&p, right(g, 98.0), if !fx.gate { "" } else if open { "Open" } else { "Muted" }, fx.gate);
        for (name, at) in [("gate", g.min + vec2(43.5, 29.0)), ("thresh", track(g, g.top() + 66.0).center()), ("thresh:goal", track(g, g.top() + 66.0).right_center())] {
            self.spots.insert(name.into(), at);
        }

        if (on, strength, fx) != was {
            (self.cfg.denoise_on, self.cfg.denoise, self.cfg.mic_fx) = (on, strength, fx);
            self.changed();
        }
    }

    fn preset_bar(&mut self, ui: &Eui, r: Rect, ch: usize) {
        let (out, mic) = (self.cfg.slot(ch), ch == MIC);
        let twin = usize::from(out == 0);
        let cur = self.cfg.eq[ch][out].clone();
        let p = ui.painter().clone();
        let title = if mic { "Preset".into() } else { format!("Preset for {}", OUT[out].0.to_lowercase()) };
        txt(&p, pos2(r.left() + 2.0, r.top() + 8.0), Align2::LEFT_CENTER, title, 12.5, "semi", TEXT);
        let (top, h) = (r.top() + 22.0, 72.0);

        let a = Rect::from_min_size(pos2(r.left(), top), vec2(304.0, h));
        p.rect_filled(a, ROUND, CARD);
        let t = Rect::from_min_size(a.min + vec2(8.0, 8.0), Vec2::splat(56.0));
        let (icon, col) = badge(ch, &cur);
        txt(&p, t.center(), Align2::CENTER_CENTER, icon, 26.0, "ico", col);
        let name = fit(&p, &cur.name, font(14.5, "semi"), 180.0);
        txt(&p, pos2(t.right() + 6.0, a.center().y), Align2::LEFT_CENTER, name, 14.5, "semi", WHITE);
        let key = (ch, cur.name.clone());
        let faved = self.cfg.favs.contains(&key);
        let corner = |y: f32| Rect::from_min_size(pos2(a.right() - 34.0, y), Vec2::splat(26.0));
        let s = corner(t.top());
        let star = icon_button(ui, s, "star", if faved { "" } else { ico::STAR }, TEXT, false, "Favourite");
        if faved {
            txt(&p, s.center(), Align2::CENTER_CENTER, fill::STAR, 14.5, "icof", WHEAT);
        }
        if star.clicked() {
            if faved { self.cfg.favs.retain(|f| *f != key) } else { self.cfg.favs.push(key) }
            self.dirty = true;
        }
        if !mic && icon_button(ui, corner(t.bottom() - 26.0), "copy", OUT[twin].1, TEXT, false, &format!("Use this on {} too", OUT[twin].0.to_lowercase())).clicked() {
            self.cfg.eq[ch][twin] = cur.clone();
            self.dirty = true;
        }

        let b = Rect::from_min_size(pos2(a.right() + GAP, top), vec2(h, h));
        let resp = ui.interact(b, ui.id().with("search"), Sense::click());
        p.rect_filled(b, ROUND, if resp.hovered() || self.search.is_some() { HOVER } else { CARD });
        txt(&p, b.center(), Align2::CENTER_CENTER, ico::MAGNIFYING_GLASS, 24.0, "ico", TEXT);
        // Not while the list is open: the tip would cover the field.
        let resp = if self.search.is_none() { resp.on_hover_text("Search presets") } else { resp };
        if resp.clicked() {
            self.search = if self.search.is_some() { None } else { Some(String::new()) };
        }

        let f = Rect::from_min_max(pos2(b.right() + GAP, top), pos2(r.right(), top + h));
        p.rect_filled(f, ROUND, CARD);
        let favs: Vec<String> = self.cfg.favs.iter().filter(|f| f.0 == ch).map(|f| f.1.clone()).collect();
        let l = txt(&p, pos2(f.left() + 2.0, r.top() + 8.0), Align2::LEFT_CENTER, "Favourites", 12.5, "semi", TEXT);
        txt(&p, pos2(l.right() + 8.0, l.center().y), Align2::LEFT_CENTER, format!("{} of 9", favs.len()), 12.0, "med", MUTED);
        for i in 0..9 {
            let s = Rect::from_min_size(pos2(f.left() + 8.0 + 64.0 * i as f32, top + 8.0), Vec2::splat(56.0));
            if s.right() > f.right() - 8.0 {
                break;
            }
            let Some(pr) = favs.get(i).and_then(|n| self.lib.presets.iter().find(|l| l.0 == ch && l.1.name == *n)).map(|l| l.1.clone()) else { continue };
            let resp = ui.interact(s, ui.id().with(("fav", i)), Sense::click()).on_hover_text(&pr.name);
            let (icon, col) = badge(ch, &pr);
            p.rect_filled(s, INNER, if resp.hovered() { HOVER } else { WELL });
            txt(&p, s.right_top() + vec2(-13.0, 13.0), Align2::CENTER_CENTER, icon, 15.0, "ico", col);
            let mut job = text::LayoutJob::simple(pr.name.clone(), font(9.5, "semi"), TEXT, 48.0);
            job.wrap.max_rows = 2;
            let name = p.layout_job(job);
            p.galley(s.left_bottom() + vec2(5.0, -5.0 - name.size().y), name, TEXT);
            if cur.name == pr.name {
                p.rect_stroke(s, INNER, Stroke::new(1.5, COLOR[ch]), StrokeKind::Inside);
            }
            if resp.clicked() {
                self.use_preset(ch, pr);
            }
        }
        if favs.is_empty() {
            txt(&p, pos2(f.left() + 20.0, f.center().y), Align2::LEFT_CENTER, "Star a preset to keep it here", 11.5, "med", FAINT);
        }
        if self.search.is_some() {
            self.search_popup(ui, pos2(b.left(), top + h + 6.0), ch);
        }
    }

    fn use_preset(&mut self, ch: usize, p: Preset) {
        let slot = self.cfg.slot(ch);
        self.cfg.load_preset(ch, slot, &p);
        if ch == GAME {
            // Picked while a game runs: that is the one he wants for it from now on.
            for a in self.engine.shared.apps.lock().unwrap().iter().filter(|a| a.ch == Some(GAME) && a.playing) {
                self.cfg.game_presets.insert(a.exe.clone(), p.name.clone());
            }
        }
        self.search = None;
        self.changed();
    }

    /// A game showed up in the Game channel: give it its own preset, once per start.
    fn follow_games(&mut self) {
        let running: Vec<String> = self.engine.shared.apps.lock().unwrap().iter().filter(|a| a.ch == Some(GAME)).map(|a| a.exe.clone()).collect();
        self.seen_games.retain(|g| running.contains(g));
        for exe in running {
            if self.seen_games.contains(&exe) {
                continue;
            }
            self.seen_games.push(exe.clone());
            let names: Vec<String> = self.lib.presets.iter().filter(|p| p.0 == GAME).map(|p| p.1.name.clone()).collect();
            let want = self.cfg.game_presets.get(&exe).cloned().or_else(|| crate::games::preset_for(&exe, &self.lib.games, &names));
            let Some(p) = want.and_then(|w| self.lib.presets.iter().find(|p| p.0 == GAME && p.1.name == w)).map(|p| p.1.clone()) else { continue };
            for slot in 0..SLOTS {
                if self.cfg.eq[GAME][slot].name != p.name {
                    self.cfg.load_preset(GAME, slot, &p);
                }
            }
            self.changed();
        }
    }

    fn search_popup(&mut self, ui: &Eui, at: Pos2, ch: usize) {
        let Some(q) = self.search.as_mut() else { return };
        let mut pick = None;
        let frame = Frame::new().fill(WELL).stroke(Stroke::new(1.0, LINE)).corner_radius(ROUND).inner_margin(12.0);
        let area = Area::new(Id::new("search-pop")).fade_in(false).order(Order::Foreground).fixed_pos(at).show(ui.ctx(), |ui| {
            frame.show(ui, |ui| {
                ui.set_width(330.0);
                let t = ui.add(TextEdit::singleline(q).hint_text("Search presets").desired_width(f32::INFINITY).margin(vec2(9.0, 7.0)));
                t.request_focus();
                ui.add_space(6.0);
                let low = q.to_lowercase();
                let hits: Vec<_> = self.lib.presets.iter().filter(|p| p.0 == ch && p.1.name.to_lowercase().contains(&low)).collect();
                ui.label(RichText::new(format!("{} presets", hits.len())).color(FAINT));
                ScrollArea::vertical().max_height(300.0).auto_shrink(false).show_rows(ui, 24.0, hits.len(), |ui, rows| {
                    for (_, p) in &hits[rows] {
                        let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::click());
                        if resp.hovered() {
                            ui.painter().rect_filled(r, 6.0, HOVER);
                        }
                        ui.painter().circle_filled(pos2(r.left() + 12.0, r.center().y), 3.0, badge(ch, p).1);
                        txt(ui.painter(), pos2(r.left() + 25.0, r.center().y), Align2::LEFT_CENTER, &p.name, 12.5, "med", TEXT);
                        if resp.clicked() {
                            pick = Some(p.clone());
                        }
                    }
                });
            });
        });
        let esc = ui.input(|i| i.key_pressed(Key::Escape));
        let pressed = ui.input(|i| i.pointer.any_pressed());
        let away = pressed && ui.ctx().pointer_interact_pos().is_some_and(|p| !area.response.rect.contains(p) && p.y > at.y);
        if let Some(p) = pick {
            self.use_preset(ch, p);
        } else if esc || away {
            self.search = None;
        }
    }

    fn eq_card(&mut self, ui: &Eui, r: Rect, ch: usize) {
        let (out, mic) = (self.cfg.slot(ch), ch == MIC);
        let mut e = self.cfg.eq[ch][out].clone();
        let before = e.clone();
        let p = ui.painter().clone();
        p.rect_filled(r, ROUND, CARD);
        let y = r.top() + 29.0;
        toggle(ui, Rect::from_min_size(pos2(r.left() + 24.0, y - 10.5), vec2(39.0, 21.0)), "eqon", &mut e.eq_on, COLOR[ch], true);
        txt(&p, pos2(r.left() + 75.0, y), Align2::LEFT_CENTER, "Equalizer", 14.5, "semi", WHITE);
        let reset = Rect::from_center_size(pos2(r.right() - 39.0, y), Vec2::splat(30.0));
        // Moving things only tries them out. The preset itself changes with Save.
        let edited = self.cfg.edited(&self.lib, ch, out);
        let tip = if edited { "Undo, back to what you saved" } else { "Back to the original preset" };
        if icon_button(ui, reset, "reset", ico::ARROW_COUNTER_CLOCKWISE, TEXT, false, tip).clicked() {
            e = if edited { self.cfg.saved(&self.lib, ch, out) } else { self.lib.original(ch, &e.name) };
        }
        let mut save = false;
        if edited {
            let b = Rect::from_min_size(pos2(r.left() + 164.0, y - 13.0), vec2(56.0, 26.0));
            let resp = ui.interact(b, ui.id().with("save"), Sense::click());
            p.rect_filled(b, INNER, if resp.hovered() { WHITE } else { COLOR[ch] });
            txt(&p, b.center(), Align2::CENTER_CENTER, "Save", 12.5, "semi", INK);
            txt(&p, pos2(b.right() + 10.0, y), Align2::LEFT_CENTER, "Not saved", 11.5, "med", FAINT);
            self.spots.insert("save".into(), b.center());
            let to = if mic { String::new() } else { format!(" for {}", OUT[out].0.to_lowercase()) };
            save = resp.on_hover_text(format!("Save as {}{to}", e.name)).clicked();
        }

        // 16.7 Hz to 24 kHz, +-13.75 dB.
        let plot = Rect::from_min_max(pos2(r.left() + 74.0, r.top() + 94.0), pos2(r.right() - 24.0, r.bottom() - if mic { 34.0 } else { 84.0 }));
        let (f0, f1) = (16.7f32.log10(), 24060f32.log10());
        let fx = |f: f32| egui::remap(f.log10(), f0..=f1, plot.left()..=plot.right());
        let gy = |g: f32| egui::remap(g, -13.75..=13.75, plot.bottom()..=plot.top());
        let names = [("Sub bass", 16.7, 60.0), ("Bass", 60.0, 250.0), ("Low mids", 250.0, 500.0), ("Mid range", 500.0, 2000.0), ("Upper mids", 2000.0, 6000.0), ("Highs", 6000.0, 24060.0)];
        for (n, a, b) in names {
            txt(&p, pos2((fx(a) + fx(b)) / 2.0, plot.top() - 14.0), Align2::CENTER_CENTER, n, 11.0, "med", FAINT);
        }
        p.rect_filled(plot, INNER, WELL);
        let ticks = [(20.0, "20Hz"), (50.0, "50Hz"), (100.0, "100Hz"), (200.0, "200Hz"), (500.0, "500Hz"), (1000.0, "1kHz"), (2000.0, "2kHz"), (5000.0, "5kHz"), (10000.0, "10kHz"), (20000.0, "20kHz")];
        for (f, t) in ticks {
            p.vline(fx(f), plot.y_range(), Stroke::new(1.0, LINE.gamma_multiply(0.25)));
            txt(&p, pos2(fx(f), plot.bottom() + 14.0), Align2::CENTER_CENTER, t, 11.0, "med", MUTED);
        }
        for g in [12, 6, 0, -6, -12] {
            p.hline(plot.x_range(), gy(g as f32), Stroke::new(1.0, LINE.gamma_multiply(if g == 0 { 0.8 } else { 0.25 })));
            let t = if g > 0 { format!("+{g} dB") } else { format!("{g} dB") };
            txt(&p, pos2(plot.left() - 8.0, gy(g as f32)), Align2::RIGHT_CENTER, t, 11.0, "med", MUTED);
        }

        let clip = p.with_clip_rect(plot.intersect(p.clip_rect()));
        let curve = |coefs: &[Coef]| -> Vec<Pos2> {
            let n = (plot.width() / 1.5) as usize;
            let point = |i: usize| {
                let t = i as f32 / n as f32;
                let f = 10f64.powf(egui::lerp(f0..=f1, t) as f64);
                let db = coefs.iter().map(|c| c.db_at(f, rate(ch))).sum::<f64>().clamp(-40.0, 40.0);
                pos2(plot.left() + plot.width() * t, gy(db as f32))
            };
            (0..=n).map(point).collect()
        };
        let main = curve(&e.coefs(ch));
        if e.eq_on {
            curve_fill(&clip, &main, plot, COLOR[ch]);
        }
        // The other output's curve, faint, so the difference is visible.
        let twin = usize::from(out == 0);
        let other = self.cfg.eq[ch][twin].coefs(ch);
        if !mic && other != e.coefs(ch) {
            let pts = curve(&other);
            clip.extend(Shape::dashed_line(&pts, Stroke::new(1.2, FAINT), 4.0, 4.0));
            let name = OUT[twin].0.to_lowercase();
            let w = text_width(&clip, &name, font(11.0, "med")) + 12.0;
            // Named where the two are furthest apart, on the side away from the main curve.
            let seen = |q: Pos2| q.y.clamp(plot.top(), plot.bottom());
            let gap = |i: &usize| seen(pts[*i]) - seen(main[*i]);
            let i = (0..pts.len()).max_by(|a, b| gap(a).abs().total_cmp(&gap(b).abs())).unwrap_or(0);
            let at = pos2(pts[i].x, seen(pts[i]) + 18.0 * gap(&i).signum());
            let inside = plot.shrink2(vec2(w / 2.0 + 6.0, 15.0));
            let tag = Rect::from_center_size(pos2(at.x.clamp(inside.left(), inside.right()), at.y.clamp(inside.top(), inside.bottom())), vec2(w, 18.0));
            clip.rect_filled(tag, 5.0, WELL);
            txt(&clip, tag.center(), Align2::CENTER_CENTER, name, 11.0, "med", MUTED);
        }
        clip.add(Shape::line(main, Stroke::new(2.0, if e.eq_on { WHITE } else { FAINT })));
        // Clipping is square. This puts the round corners back.
        p.rect_stroke(plot, INNER, Stroke::new(4.0, CARD), StrokeKind::Outside);

        self.dots(ui, &p, &mut e, plot, (f0, f1), COLOR[ch]);
        let b = &e.bands[self.band];
        let f = if b.freq >= 1000.0 { format!("{:.2} kHz", b.freq / 1000.0) } else { format!("{:.0} Hz", b.freq) };
        // Fixed places, so the numbers don't jump around while a dot is dragged.
        for (dx, t) in [(304.0, kind_name(b.kind).to_string()), (224.0, f), (146.0, format!("{:+.1} dB", b.gain)), (72.0, format!("Q {:.2}", b.q))] {
            txt(&p, pos2(reset.left() - dx, y), Align2::LEFT_CENTER, t, 12.5, "med", TEXT);
        }
        band_dot(&p, pos2(reset.left() - 322.0, y), self.band, COLOR[ch], b.on && e.eq_on);
        if !mic {
            let y = r.bottom() - 30.0;
            let w = (r.width() - 48.0) / 3.0;
            // Switching the EQ off switches these off too.
            let col = if e.eq_on { COLOR[ch] } else { LINE };
            for (i, (n, v)) in [("Bass", &mut e.bass), ("Voice", &mut e.voice), ("Treble", &mut e.treble)].into_iter().enumerate() {
                let x = r.left() + 24.0 + w * i as f32;
                txt(&p, pos2(x, y), Align2::LEFT_CENTER, n, 12.0, "med", MUTED);
                let end = x + w - if i < 2 { 28.0 } else { 0.0 };
                let s = Rect::from_min_max(pos2(x + 54.0, y - 8.0), pos2(end - 84.0, y + 8.0));
                hslider(ui, s, n, v, Slide { lo: -12.0, hi: 12.0, rest: 0.0, from: 0.0, col, live: true });
                value(&p, pos2(end - 34.0, y), &format!("{:.1} dB", *v), true);
            }
        }
        if e != before {
            self.cfg.eq[ch][out] = e;
            self.changed();
        }
        if save {
            self.cfg.save_preset(ch, out);
            self.dirty = true;
        }
    }

    /// Band dots: drag to move, hold and scroll for width, right-click for type.
    fn dots(&mut self, ui: &Eui, p: &Painter, e: &mut Preset, plot: Rect, (f0, f1): (f32, f32), col: Color32) {
        let eq_on = e.eq_on;
        for i in (0..10).rev() {
            let b = &mut e.bands[i];
            let gainless = matches!(b.kind, Kind::HighPass | Kind::LowPass | Kind::Notch);
            let x = egui::remap(b.freq.log10(), f0..=f1, plot.left()..=plot.right());
            let y = egui::remap(if gainless { 0.0 } else { b.gain }, -13.75..=13.75, plot.bottom()..=plot.top());
            let at = pos2(x, y);
            if self.script.is_some() {
                self.spots.insert(format!("dot:{i}"), at);
                self.spots.insert("goal".into(), plot.center());
            }
            let resp = ui.interact(Rect::from_center_size(at, Vec2::splat(18.0)), ui.id().with(("dot", i)), Sense::click_and_drag());
            if resp.dragged() || resp.clicked() {
                self.band = i;
            }
            if let Some(q) = resp.interact_pointer_pos().filter(|_| resp.dragged_by(PointerButton::Primary)) {
                b.freq = 10f32.powf(egui::remap_clamp(q.x, plot.left()..=plot.right(), f0..=f1)).clamp(20.0, 20000.0);
                if !gainless {
                    b.gain = egui::remap_clamp(q.y, plot.bottom()..=plot.top(), -13.75..=13.75).clamp(-12.0, 12.0);
                    if b.gain.abs() < 0.25 {
                        b.gain = 0.0;
                    }
                }
            }
            if resp.double_clicked() {
                b.gain = 0.0;
            }
            // Only while the dot is held: a plain scroll over it must never edit his EQ.
            let scroll = ui.input(|i| i.smooth_scroll_delta().y);
            if resp.is_pointer_button_down_on() && scroll != 0.0 {
                b.q = (b.q * (scroll * 0.004).exp()).clamp(0.5, 10.0);
                self.band = i;
            }
            Popup::context_menu(&resp).show(|ui| {
                for k in [Kind::Peak, Kind::LowShelf, Kind::HighShelf, Kind::HighPass, Kind::LowPass, Kind::Notch] {
                    if ui.selectable_label(b.kind == k, kind_name(k)).clicked() {
                        b.kind = k;
                    }
                }
                ui.separator();
                if ui.selectable_label(!b.on, "Off").clicked() {
                    b.on = !b.on;
                }
            });
            let hot = resp.hovered() || resp.dragged();
            if hot || self.band == i {
                p.circle_filled(at, if hot { 14.0 } else { 12.5 }, col.gamma_multiply(0.3));
            }
            band_dot(p, at, i, col, b.on && eq_on);
            resp.on_hover_cursor(CursorIcon::Grab);
        }
    }

    fn extras(&mut self, ui: &Eui, x0: f32, x1: f32, y: f32, ch: usize) {
        let s = Rect::from_min_max(pos2(x0, y), pos2(x1, y + 56.0));
        card(ui, s, "Spatial audio", true);
        let size = vec2((x1 - x0 - 14.0) / 2.0, 100.0);
        let b = Rect::from_min_size(pos2(x0, s.bottom() + 14.0), size);
        card(ui, b, "Volume boost", false);
        let sy = b.top() + 68.0;
        txt(ui.painter(), pos2(b.left() + 24.0, sy), Align2::LEFT_CENTER, "Gain", 12.0, "med", MUTED);
        let out = self.cfg.active;
        let mut v = self.cfg.eq[ch][out].boost;
        if hslider(ui, track(b, sy), "boost", &mut v, Slide { lo: 0.0, hi: 12.0, rest: 0.0, from: 0.0, col: COLOR[ch], live: true }) {
            self.cfg.eq[ch][out].boost = v;
            self.changed();
        }
        value(ui.painter(), pos2(b.right() - 58.0, sy), &format!("{v:.1} dB"), true);
        let m = Rect::from_min_size(pos2(b.right() + 14.0, b.top()), size);
        let e = &mut self.cfg.eq[ch][out];
        let was = (e.smart_on, e.smart);
        switch_card(ui, m, "Smart volume", &mut e.smart_on, COLOR[ch]);
        let col = if e.smart_on { COLOR[ch] } else { LINE };
        named_slider(ui, m, 68.0, "Level", &mut e.smart, Slide { lo: 0.05, hi: 1.0, rest: 0.5, from: 0.05, col, live: true });
        value(ui.painter(), pos2(m.right() - 58.0, sy), &format!("{:.0}%", e.smart * 100.0), true);
        self.spots.insert("smart".into(), m.min + vec2(43.5, 29.0));
        if (e.smart_on, e.smart) != was {
            self.changed();
        }
    }

    /// The self check, opened with the pulse button.
    fn checklist(&mut self, ui: &Eui, r: Rect) {
        let look = |s: State| match s {
            State::Good => (fill::CHECK_CIRCLE, "icof", GOOD),
            State::Warn => (fill::WARNING_CIRCLE, "icof", WHEAT),
            State::Bad => (fill::X_CIRCLE, "icof", ALERT),
            State::Off => (ico::CIRCLE, "ico", LINE),
        };
        const WIDE: f32 = 340.0;
        let frame = Frame::new().fill(WELL).stroke(Stroke::new(1.0, LINE)).corner_radius(ROUND).inner_margin(20.0);
        Area::new(Id::new("checklist")).fade_in(false).order(Order::Foreground).fixed_pos(pos2(r.right() - PAD - WIDE - 42.0, r.top() + BAR - 14.0)).show(ui.ctx(), |ui| {
            frame.show(ui, |ui| {
                ui.set_width(WIDE);
                ui.spacing_mut().item_spacing.y = 0.0;
                for (title, rows) in &self.found {
                    let (t, _) = ui.allocate_exact_size(vec2(WIDE, 26.0), Sense::hover());
                    txt(ui.painter(), t.left_center(), Align2::LEFT_CENTER, title, 13.0, "semi", WHITE);
                    for c in rows {
                        let (line, resp) = ui.allocate_exact_size(vec2(WIDE, 24.0), Sense::hover());
                        let (p, (icon, family, col)) = (ui.painter(), look(c.state));
                        txt(p, line.left_center() + vec2(8.0, 0.0), Align2::CENTER_CENTER, icon, 15.0, family, col);
                        let name = txt(p, line.left_center() + vec2(24.0, 0.0), Align2::LEFT_CENTER, c.name, 12.5, "med", if c.state == State::Off { MUTED } else { TEXT });
                        let says = fit(p, &c.says, font(12.0, "med"), line.right() - name.right() - 16.0);
                        let whole = says == c.says;
                        txt(p, line.right_center(), Align2::RIGHT_CENTER, says, 12.0, "med", match c.state { State::Warn | State::Bad => col, State::Good => MUTED, State::Off => FAINT });
                        if !whole {
                            resp.on_hover_text(&c.says);
                        }
                    }
                    ui.add_space(10.0);
                }
                self.updates(ui, WIDE);
            });
        });
        if ui.input(|i| i.key_pressed(Key::Escape)) {
            self.checklist = false;
        }
    }

    /// The last part of the self check: which version this is, and a newer one.
    fn updates(&mut self, ui: &mut Eui, wide: f32) {
        use update::Step;
        let step = self.update.lock().unwrap().clone();
        let (line, _) = ui.allocate_exact_size(vec2(wide, 34.0), Sense::hover());
        let p = ui.painter().clone();
        txt(&p, line.left_center(), Align2::LEFT_CENTER, format!("Version {}", update::VERSION), 13.0, "semi", WHITE);
        let button = match &step {
            Step::Found(n) => Some(format!("Update to {}", n.version)),
            Step::Looking | Step::Loading(_) | Step::Swapped => None,
            _ => Some("Check for updates".into()),
        };
        if let Some(name) = button {
            let w = text_width(&p, &name, font(12.5, "semi")) + 24.0;
            let b = Rect::from_min_size(pos2(line.right() - w, line.center().y - 13.0), vec2(w, 26.0));
            let resp = ui.interact(b, ui.id().with("update"), Sense::click());
            let found = matches!(step, Step::Found(_));
            p.rect_filled(b, INNER, match (found, resp.hovered()) { (true, true) => WHITE, (true, false) => GOOD, (false, true) => HOVER, _ => CARD });
            txt(&p, b.center(), Align2::CENTER_CENTER, &name, 12.5, "semi", if found { INK } else { TEXT });
            let ctx = ui.ctx().clone();
            let repaint = move || ctx.request_repaint();
            if resp.clicked() && !self.demo {
                match &step {
                    Step::Found(n) => update::start_load(&self.update, n.clone(), repaint),
                    _ => update::start_look(&self.update, repaint),
                }
            }
        }
        let (says, col) = match &step {
            Step::Idle => (String::new(), FAINT),
            Step::Looking => ("Looking on GitHub...".into(), MUTED),
            Step::Newest => ("You have the newest version.".into(), GOOD),
            Step::Found(_) => ("Your sound stops for a few seconds.".into(), MUTED),
            Step::Loading(x) => (format!("Downloading, {:.0}%", x * 100.0), MUTED),
            Step::Swapped => ("Restarting...".into(), MUTED),
            Step::Failed(e) => (e.clone(), WHEAT),
        };
        if !says.is_empty() {
            let (l, resp) = ui.allocate_exact_size(vec2(wide, 22.0), Sense::hover());
            txt(&p, l.left_center(), Align2::LEFT_CENTER, fit(&p, &says, font(12.0, "med"), wide), 12.0, "med", col);
            resp.on_hover_text(says);
        }
        let (l, _) = ui.allocate_exact_size(vec2(wide, 30.0), Sense::hover());
        txt(&p, l.left_center(), Align2::LEFT_CENTER, "Look for updates once a day", 12.5, "med", TEXT);
        let mut on = self.cfg.daily;
        toggle(ui, Rect::from_min_size(pos2(l.right() - 39.0, l.center().y - 10.5), vec2(39.0, 21.0)), "daily", &mut on, MASTER, true);
        if on != self.cfg.daily {
            (self.cfg.daily, self.dirty) = (on, true);
        }
    }

    /// Works while the window is hidden too.
    fn keep_updated(&mut self, ctx: &Context) {
        if self.shot.is_some() {
            return;
        }
        if self.fresh.is_some_and(|t| t.elapsed().as_secs() >= 5) {
            self.fresh = None;
            update::runs_well();
        }
        let step = self.update.lock().unwrap().clone();
        if step == update::Step::Swapped && !self.quitting {
            self.quitting = true;
            crate::tray::show_window();
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |t| t.as_secs());
        let idle = matches!(step, update::Step::Idle | update::Step::Newest | update::Step::Failed(_));
        if self.cfg.daily && self.fresh.is_none() && idle && now.abs_diff(self.cfg.looked) > 86400 {
            (self.cfg.looked, self.dirty) = (now, true);
            let ctx = ctx.clone();
            update::start_look(&self.update, move || ctx.request_repaint());
        }
    }

    /// Dev only: `siphon shot <page> <file>` saves one frame as raw RGBA and quits.
    fn screenshot(&mut self, ui: &Eui) {
        let Some((path, n)) = self.shot.as_mut() else { return };
        *n += 1;
        ui.ctx().request_repaint();
        if *n == if self.script.is_some() { 420 } else { 90 } {
            ui.ctx().send_viewport_cmd(ViewportCommand::Screenshot(Default::default()));
        }
        let img = ui.input(|i| i.raw.events.iter().find_map(|e| if let Event::Screenshot { image, .. } = e { Some(image.clone()) } else { None }));
        if let Some(img) = img {
            let mut b = Vec::with_capacity(img.pixels.len() * 4 + 8);
            b.extend((img.size[0] as u32).to_le_bytes());
            b.extend((img.size[1] as u32).to_le_bytes());
            b.extend(img.pixels.iter().flat_map(|p| p.to_array()));
            let _ = std::fs::write(path, b);
            ui.ctx().send_viewport_cmd(ViewportCommand::Close);
        }
    }
}

impl eframe::App for Window {
    fn ui(&mut self, ui: &mut Eui, _: &mut eframe::Frame) {
        if self.demo {
            self.engine.demo_levels();
        }
        for i in 0..=MIX {
            for side in 0..2 {
                self.levels[i][side] = self.engine.shared.take_peak(i, side).max(self.levels[i][side] * 0.86);
            }
        }
        let r = ui.max_rect();
        ui.painter().rect_filled(r, 0.0, GROUND);
        self.look();
        let body = Rect::from_min_max(pos2(r.left(), r.top() + BAR), pos2(r.right(), r.bottom() - FOOT));
        match self.page {
            Page::Mixer => self.mixer(ui, body),
            Page::Chan(ch) => self.channel(ui, body, ch),
        }
        self.nav(ui, r);
        if self.checklist {
            self.checklist(ui, r);
        }
        if self.hide_frames > 0 {
            self.hide_frames -= 1;
            crate::tray::hide_window();
        }
        // Closing the window only hides it. Quit is in the tray menu.
        if ui.input(|i| i.viewport().close_requested()) && !self.quitting && self.shot.is_none() {
            ui.ctx().send_viewport_cmd(ViewportCommand::CancelClose);
            crate::tray::hide_window();
        }
        // Meters only need frames while something is playing.
        let gate = self.page == Page::Chan(MIC) && !self.cfg.mic.id.is_empty();
        let moving = gate || self.levels.iter().flatten().any(|l| *l > 0.0005);
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(if moving { 33 } else { 400 }));
        self.screenshot(ui);
    }

    /// Runs even while the window is hidden, whenever the engine or the tray asks.
    fn logic(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        while let Ok(cmd) = self.tray.try_recv() {
            match cmd {
                crate::tray::Cmd::Show => {
                    // He wants to see it now, even when it was told to start hidden.
                    self.hide_frames = 0;
                    crate::tray::show_window();
                }
                crate::tray::Cmd::Output(i) => self.set_output(i),
                crate::tray::Cmd::Quit => {
                    self.quitting = true;
                    crate::tray::show_window();
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
            }
        }
        self.follow_games();
        self.keep_updated(ctx);
        self.remember_size(ctx);
        if self.dirty && self.shot.is_none() && !ctx.input(|i| i.pointer.any_down()) {
            self.cfg.save();
            self.dirty = false;
        }
    }

    /// Dev only: plays the fake mouse script. Press on the first spot, release on the last.
    fn raw_input_hook(&mut self, _: &Context, raw: &mut RawInput) {
        let (Some(s), Some((_, n))) = (&self.script, &self.shot) else { return };
        raw.events.retain(|e| !matches!(e, Event::PointerMoved(_) | Event::PointerButton { .. } | Event::PointerGone));
        let Some(a) = self.spots.get(s[0]).copied() else { return };
        let b = self.spots.get(s[1]).copied().unwrap_or(a);
        // Until the press, follow the target: the first frames are laid out before the zoom applies.
        if *n < 120 {
            self.spots.insert("from".into(), a);
        }
        let from = self.spots.get("from").copied().unwrap_or(a);
        let t = ((*n as f32 - 125.0) / 60.0).clamp(0.0, 1.0);
        let mut pos = from + (b - from) * t;
        let second = s.get(2).and_then(|v| v.parse::<f32>().ok());
        if let Some(dy) = second.filter(|_| *n > 150) {
            pos.y += dy;
        }
        if *n < 230 {
            raw.events.push(Event::PointerMoved(pos));
        }
        let mut press = |pressed| raw.events.push(Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
        let release = if s[0] == s[1] { 125 } else { 200 };
        if *n == 120 || (second.is_some() && *n == 190) {
            press(true);
        } else if *n == release || (second.is_some() && *n == 195) {
            press(false);
        }
    }

    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        if self.shot.is_none() {
            self.cfg.save();
        }
        self.engine.stop();
    }
}
