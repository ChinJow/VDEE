//! The status in the corner of the screen (time, microphone, replay) and short notices next to it.
//! Both let every click through and stay out of recordings.

use crate::app::{Run, Status};
use crate::config::{Config, Corner, Theme};
use crate::gfx::*;
use crate::win::{Input, Layer, Window, screen};
use std::rc::Rc;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint};
use crate::ring::SEC;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, Result};

/// Distance to the edges of the screen; things slide in through it.
const EDGE: f32 = 16.0;
/// Room for the shadow on the other two sides.
const PAD: f32 = 14.0;
const PILL_W: f32 = 200.0;
const PILL_H: f32 = 32.0;
const CARD_W: f32 = 340.0;
const CARD_H: f32 = 91.0;
/// What a card needs beside its text.
const CARD_SIDES: f32 = 74.0;

const TIME: Style = style(13.5, 600).clock();
const TITLE: Style = style(13.5, 600);
const DETAIL: Style = style(12.0, 400).wrap();

pub enum Note {
    Good,
    Info,
    Bad,
}

pub struct Hud {
    gfx: Rc<Gfx>,
    pal: &'static Palette,
    look: (Theme, Corner),
    calm: bool,
    moving: bool,
    last: Instant,
    pill: Option<Pill>,
    card: Option<Card>,
    next: Option<(Note, String, String)>,
}

impl Hud {
    pub fn new(gfx: Rc<Gfx>) -> Hud {
        let look = (Theme::Dark, Corner::BottomRight);
        Hud { gfx, pal: Palette::of(look.0), look, calm: false, moving: false, last: Instant::now(), pill: None, card: None, next: None }
    }

    /// Shown by the next `tick`; takes the place of an older one.
    pub fn notify(&mut self, kind: Note, title: &str, detail: &str) {
        self.next = Some((kind, title.into(), detail.into()));
    }

    /// True while something still moves.
    pub fn tick(&mut self, cfg: &Config, status: &Status) -> bool {
        for pane in self.pill.iter().map(|p| &p.pane).chain(self.card.iter().map(|c| &c.pane)) {
            pane.window.hide_from_capture(status.filmed);
        }
        let now = Instant::now();
        if self.moving && now - self.last < PACE {
            return true;
        }
        let dt = if self.calm { 10.0 } else { (now - self.last).as_secs_f32().min(0.034) };
        self.last = now;

        let wanted = cfg.status && (status.recording.is_some() || status.replay);
        let note = self.next.take().filter(|n| cfg.notices || matches!(n.0, Note::Bad));
        if (wanted && self.pill.is_none()) || (note.is_some() && self.card.is_none()) {
            self.calm = !animations(cfg);
            self.pal = Palette::of(cfg.theme);
        }
        let mut dirty = std::mem::replace(&mut self.look, (cfg.theme, cfg.status_corner)) != self.look;
        if dirty {
            self.pal = Palette::of(cfg.theme);
        }

        if wanted && self.pill.is_none() {
            self.pill = Pill::new(&self.gfx, status).ok();
        }
        let mut moving = false;
        if let Some(p) = &mut self.pill {
            while let Some(i) = p.pane.window.next() {
                match i {
                    Input::Theme => self.pal = Palette::of(cfg.theme),
                    Input::Timer | Input::Paint => {}
                    _ => continue,
                }
                dirty = true;
            }
            p.show.to = wanted as i32 as f32;
            if wanted {
                dirty |= p.follow(&self.gfx, status, dirty);
            }
            let moves = p.step(dt);
            if moves || dirty {
                p.draw(&self.gfx, self.pal, self.look.1);
            }
            moving |= moves;
            if !wanted && p.show.now == 0.0 {
                self.pill = None;
            }
        }

        if let Some((kind, title, detail)) = note {
            let text = Text::new(&self.gfx, kind, title, detail);
            match &mut self.card {
                Some(c) => c.replace(text),
                None => self.card = Card::new(&self.gfx, text).ok(),
            }
        }
        if let Some(c) = &mut self.card {
            while let Some(i) = c.pane.window.next() {
                match i {
                    Input::Timer => c.show.to = 0.0,
                    Input::Theme => self.pal = Palette::of(cfg.theme),
                    Input::Paint => {}
                    _ => continue,
                }
                dirty = true;
            }
            let lift = self.pill.as_ref().filter(|p| p.show.to > 0.0).map_or(0.0, |p| pill_height(p.recording.to) + 9.0);
            if c.show.now == 0.0 {
                c.lift.now = lift;
            }
            c.lift.to = lift;
            let moves = c.step(dt);
            if moves || dirty {
                c.draw(&self.gfx, self.pal, self.look.1);
            }
            moving |= moves;
            if c.show.to == 0.0 && c.show.now == 0.0 {
                self.card = None;
            }
        }
        self.moving = moving;
        moving
    }
}

/// A click-through window in a corner of the main screen.
struct Pane {
    window: Window,
    layer: Layer,
    /// Room in units, and the scale `layer` was made for.
    room: (f32, f32),
    scale: f32,
}

impl Pane {
    /// Room for something of `w` x `h` units.
    fn new(gfx: &Gfx, title: &str, w: f32, h: f32) -> Result<Pane> {
        let ex = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_TOOLWINDOW;
        let window = Window::new(title, WS_POPUP, ex, 0, 0, 1, 1)?;
        window.hide_from_capture(true); // until the first `tick` knows better
        window.set_scale(screen(unsafe { MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY) }).2);
        let (room, scale) = ((w + EDGE + PAD, h + EDGE + PAD), window.scale());
        let layer = Self::layer(gfx, room, scale)?;
        // Stays invisible until the first picture.
        window.show(false);
        Ok(Pane { window, layer, room, scale })
    }

    fn layer(gfx: &Gfx, (w, h): (f32, f32), k: f32) -> Result<Layer> {
        Layer::new(gfx, (w * k).ceil() as i32, (h * k).ceil() as i32)
    }

    /// `paint` gets the box of something of `w` x `h` units in the corner, `away` units pushed out to the side.
    fn draw(&mut self, gfx: &Gfx, corner: Corner, lift: f32, (w, h): (f32, f32), away: f32, paint: impl FnOnce(&Canvas, Rect)) {
        let (left, top) = (matches!(corner, Corner::TopLeft | Corner::BottomLeft), matches!(corner, Corner::TopLeft | Corner::TopRight));
        let mut area = RECT::default();
        unsafe {
            let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(&mut area as *mut _ as _), Default::default());
        }
        let k = self.window.scale();
        if k != self.scale
            && let Ok(layer) = Self::layer(gfx, self.room, k)
        {
            (self.layer, self.scale) = (layer, k);
        }
        let (lw, lh, up) = (self.layer.width, self.layer.height, (lift * k).round() as i32);
        let x = if left { area.left } else { area.right - lw };
        let y = if top { area.top + up } else { area.bottom - lh - up };
        let r = rect(
            if left { EDGE - away } else { lw as f32 / k - EDGE - w + away },
            if top { EDGE } else { lh as f32 / k - EDGE - h },
            w,
            h,
        );
        let _ = self.layer.draw(gfx, &self.window, x, y, |c| paint(c, r));
    }
}

// ---- status ----

/// A little lower while only the replay runs.
fn pill_height(recording: f32) -> f32 {
    PILL_H - 4.0 * (1.0 - recording)
}

struct Pill {
    pane: Pane,
    status: Status,
    time: String,
    show: Glide,
    /// How much of each part is there, 0..1.
    recording: Glide,
    paused: Glide,
    replay: Glide,
    muted: Glide,
    time_width: Glide,
}

impl Pill {
    fn new(gfx: &Gfx, s: &Status) -> Result<Pill> {
        let on = |b: bool| Glide::at(b as i32 as f32);
        Ok(Pill {
            pane: Pane::new(gfx, "VDEE status", PILL_W, PILL_H)?,
            status: Status::default(),
            time: String::new(),
            show: Glide::at(0.0),
            recording: on(s.recording.is_some()),
            paused: on(s.paused()),
            replay: on(s.replay),
            muted: on(!s.mic),
            time_width: Glide::at(0.0),
        })
    }

    /// Takes over what changed. True when it must be drawn again.
    fn follow(&mut self, gfx: &Gfx, s: &Status, tick: bool) -> bool {
        let changed = self.status != *s;
        if !changed && !tick {
            return false;
        }
        self.status = *s;
        self.recording.to = s.recording.is_some() as i32 as f32;
        self.paused.to = s.paused() as i32 as f32;
        self.replay.to = s.replay as i32 as f32;
        self.muted.to = !s.mic as i32 as f32;
        let window = Some(self.pane.window.hwnd);
        let mut next = None;
        if let Some(run) = s.recording {
            let (time, rest) = elapsed(run);
            self.time = time;
            self.time_width.to = gfx.measure(&self.time, TIME, 200.0).0;
            if self.time_width.now == 0.0 {
                self.time_width.now = self.time_width.to;
            }
            next = run.paused.is_none().then_some(rest + 4);
        }
        if let Some(ms) = next {
            // Wakes up right after the next full second, not somewhere in between.
            unsafe { SetTimer(window, 1, ms, None) };
        } else if changed {
            unsafe {
                let _ = KillTimer(window, 1);
            }
        }
        true
    }

    fn step(&mut self, dt: f32) -> bool {
        self.show.step(dt, 11.0)
            | self.recording.step(dt, 11.0)
            | self.paused.step(dt, 11.0)
            | self.replay.step(dt, 11.0)
            | self.muted.step(dt, 11.0)
            | self.time_width.step(dt, 11.0)
    }

    fn draw(&mut self, gfx: &Gfx, pal: &Palette, corner: Corner) {
        let (a, rec, rep) = (self.show.now, self.recording.now, self.replay.now);
        let time = 13.0 + self.time_width.now + 21.0;
        let size = (11.0 + rec * time + 17.0 + rep * 26.0 + 11.0, pill_height(rec));
        self.pane.draw(gfx, corner, 0.0, size, (1.0 - a) * (EDGE + 12.0), |c, r| {
            // Quieter while only the replay runs.
            let ink = alpha(mix(pal.muted, pal.text, 0.35 + 0.65 * rec), a);
            let mid = r.y + r.h / 2.0;
            plate(c, pal, r, r.h / 2.0, a);
            let mut x = r.x + 11.0;
            if rec > 0.0 {
                c.clipped(rect(x - 4.0, r.y, rec * time, r.h), || {
                    let runs = rec * (1.0 - self.paused.now);
                    c.glow(x + 4.5, mid, 9.0, alpha(RED, 0.35 * a * runs));
                    c.circle(x + 4.5, mid, 4.0, alpha(RED, a * runs));
                    c.icon(Icon::Pause, x + 4.5, mid, 13.0, 2.0, alpha(ink, rec * self.paused.now));
                    c.text(&self.time, rect(x + 14.0, r.y - 0.5, 90.0, r.h), TIME, alpha(ink, rec));
                    c.line(x + time - 10.5, mid - 6.5, x + time - 10.5, mid + 6.5, 1.0, alpha(pal.text, 0.16 * a * rec));
                });
                x += rec * time;
            }
            mic(c, x + 8.5, mid, 17.0, 1.5, self.muted.now, ink, alpha(pal.muted, a), pal.surface);
            c.icon(Icon::Replay, x + 34.5, mid, 17.0, 1.5, alpha(ink, rep * rep));
        });
    }
}

// ---- notices ----

struct Text {
    icon: Icon,
    kind: Note,
    title: String,
    detail: String,
    size: (f32, f32),
}

impl Text {
    fn new(gfx: &Gfx, kind: Note, title: String, detail: String) -> Text {
        let icon = match kind {
            Note::Good => Icon::Check,
            Note::Info => Icon::Info,
            Note::Bad => Icon::Warning,
        };
        let room = CARD_W - CARD_SIDES;
        let mut size = (gfx.measure(&title, TITLE, room).0, 44.0);
        if !detail.is_empty() {
            let (w, h) = gfx.measure(&detail, DETAIL, room);
            size = (size.0.max(w), (40.0 + h).min(CARD_H));
        }
        Text { icon, kind, title, detail, size: (size.0.min(room) + CARD_SIDES, size.1) }
    }
}

struct Card {
    pane: Pane,
    text: Text,
    /// The notice before this one, on its way out.
    old: Option<Text>,
    swap: Glide,
    show: Glide,
    width: Glide,
    height: Glide,
    /// Room left for the status.
    lift: Glide,
}

impl Card {
    fn new(gfx: &Gfx, text: Text) -> Result<Card> {
        let c = Card {
            pane: Pane::new(gfx, "VDEE notice", CARD_W, CARD_H)?,
            old: None,
            swap: Glide::at(1.0),
            show: Glide { now: 0.0, to: 1.0 },
            width: Glide::at(text.size.0),
            height: Glide::at(text.size.1),
            lift: Glide::at(0.0),
            text,
        };
        c.start_timer();
        Ok(c)
    }

    fn start_timer(&self) {
        let ms = if matches!(self.text.kind, Note::Bad) { 6000 } else { 3500 };
        unsafe { SetTimer(Some(self.pane.window.hwnd), 1, ms, None) };
    }

    fn replace(&mut self, text: Text) {
        self.old = Some(std::mem::replace(&mut self.text, text));
        (self.width.to, self.height.to) = self.text.size;
        self.swap.now = 0.0;
        self.show.to = 1.0;
        self.start_timer();
    }

    fn step(&mut self, dt: f32) -> bool {
        self.swap.step(dt, 12.0)
            | self.show.step(dt, 10.0)
            | self.width.step(dt, 12.0)
            | self.height.step(dt, 12.0)
            | self.lift.step(dt, 12.0)
    }

    fn draw(&mut self, gfx: &Gfx, pal: &Palette, corner: Corner) {
        let a = self.show.now;
        self.pane.draw(gfx, corner, self.lift.now, (self.width.now, self.height.now), (1.0 - a) * (EDGE + 40.0), |c, r| {
            plate(c, pal, r, 16.0, a);
            c.clipped(r, || {
                let s = self.swap.now;
                if let Some(old) = &self.old {
                    old.draw(c, pal, rect(r.x, r.y - 10.0 * s, r.w, old.size.1), a * (1.0 - 2.0 * s).max(0.0));
                }
                self.text.draw(c, pal, rect(r.x, r.y + 10.0 * (1.0 - s), r.w, self.text.size.1), a * s);
            });
        });
    }
}

impl Text {
    fn draw(&self, c: &Canvas, pal: &Palette, r: Rect, a: f32) {
        let color = match self.kind {
            Note::Good => pal.good,
            Note::Info => pal.accent,
            Note::Bad => pal.bad,
        };
        let (x, y) = (r.x + 29.0, r.y + (r.h / 2.0).min(28.5));
        c.circle(x, y, 16.0, alpha(color, 0.15 * a));
        c.icon(self.icon, x, y, 19.0, 1.9, alpha(color, a));
        // As wide as it will be in the end, so that no line breaks while the card still grows.
        let (x, w) = (r.x + 56.0, self.size.0 - CARD_SIDES + 2.0);
        if self.detail.is_empty() {
            c.text(&self.title, rect(x, r.y - 0.5, w, r.h), TITLE, alpha(pal.text, a));
        } else {
            c.text(&self.title, rect(x, r.y + 10.0, w, 19.0), TITLE, alpha(pal.text, a));
            c.text(&self.detail, rect(x, r.y + 30.0, w, r.h - 36.0), DETAIL, alpha(pal.muted, a));
        }
    }
}

// ---- shared with the menu ----

/// Shortest time between two pictures. Faster screens would only cost more.
pub const PACE: Duration = Duration::from_millis(10);

/// Background of everything that floats on the screen.
pub fn plate(c: &Canvas, pal: &Palette, r: Rect, radius: f32, a: f32) {
    c.shadow(rect(r.x, r.y + 2.0, r.w, r.h), radius, 11.0, alpha(pal.shadow, 0.55 * a));
    c.fill(r, radius, alpha(pal.surface, 0.96 * a));
    c.outline(r, radius, 1.0, alpha(pal.line, a));
}

/// The microphone; `off` 0..1 draws the slash and takes the colour out.
#[allow(clippy::too_many_arguments)]
pub fn mic(c: &Canvas, x: f32, y: f32, size: f32, width: f32, off: f32, on: Color, muted: Color, back: Color) {
    let ink = mix(on, muted, off);
    c.icon(Icon::Mic, x, y, size, width, ink);
    if off > 0.0 {
        let k = size / 24.0;
        let (x0, y0) = (x - 8.0 * k, y - 8.5 * k);
        let (x1, y1) = (x0 + 16.0 * k * off, y0 + 17.0 * k * off);
        // A gap beside the slash keeps it apart from the lines it crosses.
        let gap = width * 1.5;
        c.line(x0 + gap * 0.7, y0 - gap * 0.7, x1 + gap * 0.7, y1 - gap * 0.7, gap, alpha(back, ink.a));
        c.line(x0, y0, x1, y1, width, ink);
    }
}

/// How long the recording is by now ("0:07", "1:02:03") and the milliseconds left of this second.
pub fn elapsed(run: Run) -> (String, u32) {
    let ms = (run.paused.unwrap_or_else(crate::video::now) - run.since).max(0) / 10_000;
    (crate::engine::clock(ms / 1000 * SEC), 1000 - (ms % 1000) as u32)
}

/// Neither our own setting nor Windows' asks for calm windows.
pub fn animations(cfg: &Config) -> bool {
    let mut on = BOOL(1);
    unsafe {
        let _ = SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some(&mut on as *mut _ as _), Default::default());
    }
    cfg.animate && on.as_bool()
}
