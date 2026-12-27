//! The menu at the top of the screen: the logo, the buttons that grow out of it, and the list of what
//! can be recorded. It only reports what was pressed; what it shows follows the `Status` it is given.

use crate::app::{Action, Actions, Page, Status, Target};
use crate::config::{ALT, Config, SHIFT, Theme};
use crate::gfx::*;
use crate::hud::{PACE, animations, elapsed, mic, plate};
use crate::logo;
use crate::win::{Input, Layer, Window};
use std::cell::{Cell, OnceCell, RefCell};
use std::f32::consts::TAU;
use std::rc::Rc;
use std::time::Instant;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, HSTRING, Interface, PWSTR, Result, w};
use windows_numerics::{Matrix3x2, Vector2};

// Positions: x from the middle of the screen, y from its top.
const LOGO: (f32, f32, f32) = (0.0, 61.0, 50.0);
/// Centre and radius of every button, in the order they appear. The last two grow out of Replay.
const SPOTS: [(f32, f32, f32); 7] = [
    (-149.0, 62.0, 31.0),
    (-100.5, 155.0, 31.0),
    (0.0, 199.0, 31.0),
    (100.5, 155.0, 31.0),
    (149.0, 62.0, 31.0),
    (228.5, 34.5, 24.0),
    (217.0, 111.5, 24.0),
];
const RECORD: usize = 0;
const MIC: usize = 1;
const VIDEOS: usize = 2;
const SETTINGS: usize = 3;
const REPLAY: usize = 4;
const SAVE_REPLAY: usize = 5;
const POWER: usize = 6;

/// What the window covers: the longest names must fit on both sides.
const LEFT: f32 = 330.0;
const RIGHT: f32 = 440.0;
const HEIGHT: f32 = 278.0;

/// Seconds until everything has arrived.
const OPENING: f32 = 0.66;
const CLOSING: f32 = 0.17;

/// Everything that changes when only the aura moves: the Record button, its light and the time below.
const AURA: Rect = rect(-216.5, -5.5, 135.0, 135.0);
/// Everything but names, the replay buttons and the picker.
const CORE: Rect = rect(-217.0, 0.0, 422.0, 256.0);

const NAME: Style = style(12.5, 600);

pub struct Menu {
    gfx: Rc<Gfx>,
    pal: &'static Palette,
    theme: Theme,
    out: Actions,
    status: Status,
    window: Window,
    layer: Layer,
    tools: OnceCell<Tools>,
    /// The Record button and the time it was drawn with, kept while only the light behind it moves.
    still: RefCell<Option<(String, ID2D1Bitmap)>>,
    /// Something was drawn outside `CORE`.
    wide: Cell<bool>,
    screen: RECT,
    /// The program that had the keyboard.
    before: HWND,
    /// No animations: everything jumps to where it belongs.
    calm: bool,
    /// Runs 0..OPENING, and back again while closing.
    clock: f32,
    closing: bool,
    closed: bool,
    moving: bool,
    last: Instant,
    /// The aura moves with the time since then.
    born: Instant,

    hover: Option<usize>,
    pressed: Option<usize>,
    focus: Option<usize>,
    /// Enter or space is being held down.
    held: bool,
    hot: [Glide; 7],
    down: [Glide; 7],
    ring: [Glide; 4],

    recording: Glide,
    muted: Glide,
    replay: Glide,
    sub_open: bool,
    /// 0..1, how far the two replay buttons have come out.
    sub: f32,
    picker: Option<Picker>,
}

/// Made once per picture, because making them costs more than using them.
struct Tools {
    mark: ID2D1Bitmap,
    shadow: ID2D1RadialGradientBrush,
    sweep: ID2D1LinearGradientBrush,
}

/// Where a button is right now.
#[derive(Clone, Copy)]
struct Place {
    x: f32,
    y: f32,
    r: f32,
    /// How solid.
    a: f32,
}

impl Menu {
    pub fn open(gfx: Rc<Gfx>, cfg: &Config, status: Status, out: Actions) -> Result<Menu> {
        let mut at = POINT::default();
        let _ = unsafe { GetCursorPos(&mut at) };
        let (screen, _, k) = crate::win::screen(unsafe { MonitorFromPoint(at, MONITOR_DEFAULTTONEAREST) });
        let ex = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW;
        let window = Window::new("VDEE menu", WS_POPUP, ex, (screen.left + screen.right) / 2, screen.top, 1, 1)?;
        window.hide_from_capture(status.filmed);
        window.set_scale(k);
        window.set_all_keys(true);
        let layer = layer(&gfx, window.scale(), HEIGHT)?;
        let on = |b: bool| Glide::at(b as i32 as f32);
        let calm = !animations(cfg);
        let menu = Menu {
            pal: Palette::of(cfg.theme),
            theme: cfg.theme,
            gfx,
            out,
            status,
            window,
            layer,
            tools: OnceCell::new(),
            still: RefCell::default(),
            wide: Cell::new(true),
            screen,
            before: unsafe { GetForegroundWindow() },
            calm,
            // The first picture already shows something.
            clock: if calm { OPENING } else { 0.04 },
            closing: false,
            closed: false,
            moving: false,
            last: Instant::now(),
            born: Instant::now(),
            hover: None,
            pressed: None,
            focus: None,
            held: false,
            hot: [Glide::at(0.0); 7],
            down: [Glide::at(0.0); 7],
            ring: [Glide::at(0.0); 4],
            recording: on(status.recording.is_some()),
            muted: on(!status.mic),
            replay: on(status.replay),
            sub_open: false,
            sub: 0.0,
            picker: None,
        };
        menu.draw();
        // On the screen first: becoming the active window can take longer than all the rest.
        menu.window.show(false);
        menu.window.show(true);
        menu.start_timer();
        Ok(menu)
    }

    /// Handles queued input, moves animations on, draws if needed. True while it still needs frames.
    pub fn tick(&mut self, status: &Status) -> bool {
        self.window.hide_from_capture(status.filmed);
        let now = Instant::now();
        if self.moving && now - self.last < PACE {
            return true;
        }
        let dt = if self.calm { 10.0 } else { (now - self.last).as_secs_f32().min(0.034) };
        self.last = now;
        let (mut all, mut aura) = (false, false);
        if self.status != *status {
            self.follow(*status);
            all = true;
        }
        while let Some(i) = self.window.next() {
            match i {
                Input::Paint => all = true,
                Input::Timer => aura = self.recording.now > 0.0,
                Input::Theme => {
                    self.pal = Palette::of(self.theme);
                    self.tools = OnceCell::new();
                    all = true;
                }
                // Whatever this changes starts to move, and is drawn because of that.
                i => self.input(i),
            }
        }
        if self.closed {
            return false;
        }
        let (menu, card) = self.step(dt);
        self.moving = menu || card;
        if self.closing && self.clock <= 0.0 {
            self.closed = true;
            return false;
        }
        if menu || all {
            self.draw();
        } else {
            if aura {
                self.draw_part(self.aura_box(), |c| self.paint_record(c));
            }
            if let Some(p) = self.picker.as_ref().filter(|_| card) {
                self.draw_part(p.card(), |c| p.draw(c, self.pal, 1.0));
            }
        }
        self.moving
    }

    /// Closes and gives the keyboard back at once to the program that had it.
    pub fn close(&mut self) {
        self.closing = true;
        unsafe {
            if GetForegroundWindow() == self.window.hwnd {
                let _ = SetForegroundWindow(self.before);
            }
        }
    }

    /// Takes back a `close`.
    pub fn stay(&mut self) {
        self.closing = false;
        let _ = unsafe { SetForegroundWindow(self.window.hwnd) };
    }

    /// The window the user was working in when the menu came up.
    pub fn before(&self) -> HWND {
        self.before
    }

    /// The closing animation is over; the owner drops the menu.
    pub fn closed(&self) -> bool {
        self.closed
    }

    fn follow(&mut self, s: Status) {
        self.status = s;
        self.recording.to = s.recording.is_some() as i32 as f32;
        self.muted.to = !s.mic as i32 as f32;
        self.replay.to = s.replay as i32 as f32;
        if s.recording.is_some() {
            self.fold_picker();
        }
        self.start_timer();
    }

    /// The aura gets about 30 pictures a second from a timer; between them the program sleeps.
    /// Without animations the timer only keeps the running time up to date.
    fn start_timer(&self) {
        let window = Some(self.window.hwnd);
        unsafe {
            if self.status.recording.is_some() {
                SetTimer(window, 1, if self.calm { 500 } else { 30 }, None);
            } else {
                let _ = KillTimer(window, 1);
            }
        }
    }

    // ---- input ----

    fn input(&mut self, i: Input) {
        let middle = self.middle() as f32 / self.window.scale();
        match i {
            Input::Move(x, y) => {
                self.focus = None;
                self.point(x - middle, y);
            }
            Input::Leave => {
                self.hover = None;
                if let Some(p) = &mut self.picker {
                    p.chosen = None;
                }
            }
            Input::Down(x, y) => {
                self.point(x - middle, y);
                self.pressed = self.hover;
                let on_card = self.picker.as_ref().is_some_and(|p| p.open && p.card().has(x - middle, y));
                let (lx, ly) = (x - middle - LOGO.0, y - LOGO.1);
                if self.hover.is_none() && !on_card && lx.hypot(ly) > LOGO.2 {
                    self.close();
                }
            }
            Input::Up(x, y) => {
                self.point(x - middle, y);
                let pressed = self.pressed.take();
                if pressed.is_some() && pressed == self.hover {
                    self.press(pressed.unwrap_or_default());
                } else if pressed.is_none() {
                    self.pick();
                }
            }
            Input::Wheel(n) => {
                if let Some(p) = &mut self.picker {
                    p.scroll_to(p.scroll.to - n * ROW * 2.0);
                }
            }
            Input::Key(key, mods) => self.key(VIRTUAL_KEY(key as u16), mods),
            Input::KeyUp(_) => self.held = false,
            Input::Blur | Input::Close => self.closing = true,
            _ => {}
        }
    }

    fn point(&mut self, x: f32, y: f32) {
        self.hover = (0..SPOTS.len()).rev().find(|&i| {
            let p = self.place(i);
            (i <= REPLAY || self.sub_open) && p.a > 0.4 && (x - p.x).hypot(y - p.y) <= p.r + 1.0
        });
        let mut hand = self.hover.is_some_and(|i| i != SAVE_REPLAY || self.status.replay);
        if let Some(p) = self.picker.as_mut().filter(|p| p.open) {
            let list = p.list();
            let row = ((y - list.y + p.scroll.now) / ROW) as usize;
            p.choose((self.hover.is_none() && list.has(x, y) && row < p.rows.len()).then_some(row), false);
            hand |= p.chosen.is_some();
        }
        self.window.set_hand(hand);
    }

    fn key(&mut self, key: VIRTUAL_KEY, mods: u32) {
        let back = matches!(key, VK_LEFT | VK_UP) || (key == VK_TAB && mods & SHIFT != 0);
        let on = matches!(key, VK_RIGHT | VK_DOWN | VK_TAB);
        let enter = matches!(key, VK_RETURN | VK_SPACE);
        if enter && std::mem::replace(&mut self.held, true) {
            return;
        }
        if key == VK_F4 && mods & ALT != 0 {
            return self.close();
        }
        if let Some(p) = self.picker.as_mut().filter(|p| p.open) {
            let last = p.rows.len() - 1;
            match key {
                VK_ESCAPE => {
                    self.fold_picker();
                    self.focus_on(RECORD);
                }
                VK_HOME => p.choose(Some(0), true),
                VK_END => p.choose(Some(last), true),
                _ if enter => self.pick(),
                _ if back => p.choose(Some(p.chosen.map_or(last, |i| i.saturating_sub(1))), true),
                _ if on => p.choose(Some(p.chosen.map_or(0, |i| (i + 1).min(last))), true),
                _ => {}
            }
            return;
        }
        let count = if self.sub_open { SPOTS.len() } else { REPLAY + 1 };
        match (key, self.focus) {
            (VK_ESCAPE, _) if self.sub_open => {
                self.sub_open = false;
                self.focus_on(REPLAY);
            }
            (VK_ESCAPE, _) => self.close(),
            (_, Some(i)) if enter => {
                self.press(i);
                if let Some(p) = &mut self.picker {
                    p.choose(Some(0), true);
                }
            }
            (_, i) if back => self.focus_on(i.map_or(count - 1, |i| (i + count - 1) % count)),
            (_, i) if on => self.focus_on(i.map_or(0, |i| (i + 1) % count)),
            _ => {}
        }
    }

    fn focus_on(&mut self, i: usize) {
        let (x, y, r) = SPOTS[i];
        for (g, to) in self.ring.iter_mut().zip([x, y, r]) {
            g.to = to;
            // The ring glides between buttons, but appears right where it is needed.
            if self.focus.is_none() {
                g.now = to;
            }
        }
        self.hover = None;
        self.focus = Some(i);
    }

    fn press(&mut self, i: usize) {
        let action = match i {
            RECORD if self.status.recording.is_some() => Action::SaveRecording,
            RECORD => {
                if self.picker.as_ref().is_some_and(|p| p.open) {
                    self.fold_picker();
                } else {
                    self.sub_open = false;
                    self.open_picker();
                }
                return;
            }
            MIC => Action::MicOnOff,
            VIDEOS => {
                self.closing = true;
                Action::OpenVideos
            }
            SETTINGS => {
                self.closing = true;
                Action::OpenSettings(Page::Video)
            }
            REPLAY => {
                self.sub_open = !self.sub_open;
                self.fold_picker();
                return;
            }
            SAVE_REPLAY if self.status.replay => Action::SaveReplay,
            SAVE_REPLAY => return,
            _ => Action::ReplayOnOff,
        };
        self.out.borrow_mut().push_back(action);
    }

    fn pick(&mut self) {
        let Some(p) = self.picker.as_ref().filter(|p| p.open) else { return };
        if let Some(i) = p.chosen {
            self.out.borrow_mut().push_back(match p.rows[i].target {
                Target::Part(..) => Action::PickPart,
                target => Action::Record(target),
            });
            self.close();
        }
    }

    fn open_picker(&mut self) {
        let height = (self.screen.bottom - self.screen.top) as f32 / self.window.scale();
        let picker = Picker::new(height, self.calm);
        let bottom = picker.card();
        self.picker = Some(picker);
        self.resize(bottom.y + bottom.h + 16.0);
    }

    fn fold_picker(&mut self) {
        if let Some(p) = &mut self.picker {
            p.open = false;
        }
    }

    fn resize(&mut self, height: f32) {
        if let Ok(l) = layer(&self.gfx, self.window.scale(), height) {
            self.layer = l;
            self.tools = OnceCell::new();
        }
    }

    // ---- movement ----

    /// Moves everything on by `dt` seconds. Tells whether the menu moves, and whether only its card does.
    fn step(&mut self, dt: f32) -> (bool, bool) {
        let clock = self.clock;
        self.clock = if self.closing { clock - dt * OPENING / CLOSING } else { (clock + dt).min(OPENING) };
        let sub = self.sub;
        self.sub = (sub + if self.sub_open { dt / 0.3 } else { -dt / 0.18 }).clamp(0.0, 1.0);
        let mut moving = self.clock != clock || self.sub != sub;
        for i in 0..SPOTS.len() {
            let is = |b: Option<usize>| b == Some(i);
            self.hot[i].to = (is(self.hover) || is(self.focus)) as i32 as f32;
            self.down[i].to = (is(self.pressed) && is(self.hover)) as i32 as f32;
            moving |= self.hot[i].step(dt, 16.0) | self.down[i].step(dt, 26.0);
        }
        self.ring[3].to = self.focus.is_some() as i32 as f32;
        for g in &mut self.ring[..3] {
            moving |= slide(g, dt, 20.0);
        }
        moving |= self.ring[3].step(dt, 20.0);
        moving |= self.recording.step(dt, 7.0) | self.muted.step(dt, 11.0) | self.replay.step(dt, 11.0);
        let mut card = false;
        if let Some(p) = &mut self.picker {
            card = p.step(dt, self.window.scale());
            moving |= p.clock < 0.3 || !p.open;
            if !p.open && p.clock <= 0.0 {
                self.picker = None;
                self.resize(HEIGHT);
            }
        }
        (moving, card)
    }

    /// Current position of a button on its way from the logo (or from Replay).
    fn place(&self, i: usize) -> Place {
        let (x, y, r) = SPOTS[i];
        let (from, p, a) = if i <= REPLAY {
            ((LOGO.0, LOGO.1), (self.clock - 0.13 - 0.045 * i as f32) / 0.35, 1.0)
        } else {
            let p = self.place(REPLAY);
            let (hx, hy, _) = SPOTS[REPLAY];
            // Moves along when Replay goes back into the logo.
            let near = ((p.x - LOGO.0) / (hx - LOGO.0)).clamp(0.0, 1.0);
            let at = self.sub * 1.3 - 0.3 * (i - SAVE_REPLAY) as f32;
            let e = spring(at) * near;
            let a = (at * 4.0).clamp(0.0, 1.0) * p.a * near;
            let grow = 1.0 + 0.08 * self.hot[i].now - 0.07 * self.down[i].now;
            return Place { x: p.x + (x - hx) * e, y: p.y + (y - hy) * e, r: r * (0.4 + 0.6 * ease_out(at)) * grow, a };
        };
        let e = spring(p);
        let grow = 1.0 + 0.07 * self.hot[i].now - 0.06 * self.down[i].now;
        Place {
            x: from.0 + (x - from.0) * e,
            y: from.1 + (y - from.1) * e,
            r: r * (0.4 + 0.6 * ease_out(p)) * grow,
            a: a * (p * 5.0).clamp(0.0, 1.0),
        }
    }

    // ---- drawing ----

    /// Pixels from the left edge of the window to the middle of the screen.
    fn middle(&self) -> i32 {
        (LEFT * self.window.scale()).round() as i32
    }

    fn draw(&self) {
        let wide = self.picker.is_some() || self.sub > 0.0 || self.hot.iter().any(|g| g.now > 0.0);
        let all = self.wide.replace(wide) || wide;
        self.still.take();
        self.draw_part(if all { rect(-LEFT, 0.0, LEFT + RIGHT, 1e4) } else { CORE }, |c| self.paint(c));
    }

    fn draw_part(&self, part: Rect, paint: impl FnOnce(&Canvas)) {
        let x = (self.screen.left + self.screen.right) / 2 - self.middle();
        let middle = self.middle() as f32 / self.window.scale();
        let part = rect(part.x + middle, part.y, part.w, part.h);
        let _ = self.layer.draw_part(&self.gfx, &self.window, x, self.screen.top, part, |c| c.shifted(middle, 0.0, 1.0, || paint(c)));
    }

    /// `AURA` widened to whole pixels.
    fn aura_box(&self) -> Rect {
        let k = self.window.scale();
        let middle = self.middle() as f32;
        let (x, y) = ((AURA.x * k + middle).floor(), (AURA.y * k).floor().max(0.0));
        rect((x - middle) / k, y / k, (AURA.w * k).ceil() / k, (AURA.h * k).ceil() / k)
    }

    /// Only what reaches into `AURA`.
    fn paint_record(&self, c: &Canvas) {
        let (Some(t), Some(start)) = (self.tools(c), self.status.recording) else { return };
        let (p, r, time) = (self.place(RECORD), self.aura_box(), elapsed(start).0);
        let mut still = self.still.borrow_mut();
        if still.as_ref().is_none_or(|s| s.0 != time) {
            let picture = picture(c, r.w, r.h, |c| {
                c.shifted(-r.x, -r.y, 1.0, || {
                    self.connector(c, RECORD, p);
                    spot(c, &t.shadow, LOGO.0, LOGO.1 + LOGO.2 * 0.08, LOGO.2 * 1.5, 0.9);
                    self.disc(c, t, self.place(MIC), self.hot[MIC].now, 1.0);
                    self.button(c, t, RECORD, p);
                    self.time(c, p);
                    self.focus_ring(c);
                    self.name(c, RECORD, p);
                })
            });
            *still = picture.ok().map(|p| (time, p));
        }
        self.aura(c, p);
        if let Some((_, picture)) = &*still {
            unsafe { c.rt.DrawBitmap(picture, Some(&edges(r)), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR, None) };
        }
    }

    fn paint(&self, c: &Canvas) {
        let Some(t) = self.tools(c) else { return };
        let spots: [Place; 7] = std::array::from_fn(|i| self.place(i));
        if let Some(p) = &self.picker {
            p.draw(c, self.pal, (self.clock / OPENING).max(0.0));
        }
        self.aura(c, spots[RECORD]);
        for (i, &p) in spots.iter().enumerate() {
            self.connector(c, i, p);
        }
        // Those further from the logo lie lower, so everything comes out from under its parent.
        for i in [SAVE_REPLAY, POWER, RECORD, MIC, VIDEOS, SETTINGS, REPLAY] {
            if spots[i].a > 0.0 {
                self.button(c, t, i, spots[i]);
            }
        }
        self.logo(c, t);
        self.time(c, spots[RECORD]);
        self.focus_ring(c);
        for (i, &p) in spots.iter().enumerate() {
            self.name(c, i, p);
        }
    }

    /// Shows which button the keyboard is on.
    fn focus_ring(&self, c: &Canvas) {
        let [x, y, r, a] = self.ring.map(|g| g.now);
        if a > 0.0 {
            c.ring(x, y, r * 1.07 + 4.5, 2.0, alpha(self.pal.accent, a));
        }
    }

    fn tools(&self, c: &Canvas) -> Option<&Tools> {
        if self.tools.get().is_none() {
            let make = || unsafe {
                let soft = |stops: &[(f32, f32)], color: Color| {
                    let s: Vec<_> = stops.iter().map(|&(position, a)| D2D1_GRADIENT_STOP { position, color: alpha(color, a) }).collect();
                    let stops = c.rt.CreateGradientStopCollection(&s, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
                    c.rt.CreateRadialGradientBrush(&Default::default(), None, &stops)
                };
                Ok::<_, windows::core::Error>(Tools {
                    mark: picture(c, 68.0, 46.0, |c| logo::draw(c, 34.0, 23.0, 60.0))?,
                    // The edge of the disc is at 2/3.
                    shadow: soft(&[(0.0, 1.0), (0.62, 1.0), (0.74, 0.42), (0.87, 0.11), (1.0, 0.0)], self.pal.shadow)?,
                    sweep: c.blend((LOGO.0 - 53.0, LOGO.1 - 53.0), (LOGO.0 + 53.0, LOGO.1 + 53.0), &[(0.1, BLUE), (0.5, LILAC), (0.9, MINT)])?,
                })
            };
            if let Ok(t) = make() {
                let _ = self.tools.set(t);
            }
        }
        self.tools.get()
    }

    /// The black or white disc everything sits on.
    fn disc(&self, c: &Canvas, t: &Tools, p: Place, hot: f32, shade: f32) {
        spot(c, &t.shadow, p.x, p.y + p.r * 0.08, p.r * 1.5, p.a * 0.9 * shade);
        c.circle(p.x, p.y, p.r, alpha(self.pal.surface, 0.96 * p.a));
        c.ring(p.x, p.y, p.r - 0.5, 1.0, alpha(mix(self.pal.line, alpha(self.pal.accent, 0.75), hot), p.a));
    }

    fn logo(&self, c: &Canvas, t: &Tools) {
        let (x, y, r) = LOGO;
        let grow = 0.55 + 0.45 * spring(self.clock / 0.42);
        let a = (self.clock / 0.09).clamp(0.0, 1.0);
        self.disc(c, t, Place { x, y, r: r * grow, a }, 0.0, 1.0);

        // The mark was drawn once into a picture; at rest it lies exactly on the pixels.
        let k = self.window.scale();
        let grow = 0.8 + 0.2 * ease_out((self.clock - 0.08) / 0.34);
        let (w, h) = (68.0 * grow, 46.0 * grow);
        let snap = |v: f32| if grow == 1.0 { (v * k).round() / k } else { v };
        let (left, top) = (snap(x - w / 2.0), snap(y - h / 2.0));
        let a = ((self.clock - 0.08) / 0.22).clamp(0.0, 1.0);
        unsafe { c.rt.DrawBitmap(&t.mark, Some(&edges(rect(left, top, w, h))), a, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None) };

        // One line of light runs around the disc while the buttons come out.
        let turn = |t: f32| {
            let t = t.clamp(0.0, 1.0);
            t * t * (3.0 - 2.0 * t) * 360.0
        };
        let (head, tail) = (turn((self.clock - 0.03) / 0.5), turn((self.clock - 0.16) / 0.5));
        if !self.closing && head - tail > 0.5 {
            let rim = r * (0.55 + 0.45 * spring(self.clock / 0.42)) + 3.0;
            if let Ok(line) = arc(c.gfx, x, y, rim, tail - 90.0, head - tail) {
                unsafe { c.rt.DrawGeometry(&line, &t.sweep, 2.2, None) };
            }
        }
    }

    fn connector(&self, c: &Canvas, i: usize, p: Place) {
        let (from, gap, share) = if i <= REPLAY { (LOGO, 19.0, 0.62) } else { (SPOTS[REPLAY], 9.0, 0.38) };
        let (hx, hy, hr) = SPOTS[i];
        // Record and Replay are one unit lower than the logo; their lines stay level.
        let (dx, dy) = (hx - from.0, if (hy - from.1).abs() < 2.0 { 0.0 } else { hy - from.1 });
        let way = dx.hypot(dy);
        let end = from.2 + gap + (way - from.2 - gap - hr) * share;
        // The line is pulled out by the button as it leaves.
        let now = end.min((p.x - from.0).hypot(p.y - from.1) - p.r - (way - hr - end));
        if now > from.2 + gap {
            let at = |d: f32| (from.0 + dx / way * d, from.1 + 0.5 + dy / way * d);
            let ((x0, y0), (x1, y1)) = (at(from.2 + gap), at(now));
            // The pale line below keeps the grey one visible on any background.
            c.line(x0, y0 + 1.1, x1, y1 + 1.1, 1.3, alpha(rgb(0xFFFFFF), 0.22 * p.a));
            c.line(x0, y0, x1, y1, 1.5, alpha(mix(rgb(0x7E8796), self.pal.accent, self.hot[i].now * 0.8), 0.95 * p.a));
        }
    }

    fn button(&self, c: &Canvas, t: &Tools, i: usize, p: Place) {
        let hot = self.hot[i].now;
        // 24 units of an icon, as big in the disc as in the design.
        let size = p.r * 1.33;
        let pen = 2.1 * size / 41.2;
        // What glows throws hardly any shadow.
        let shade = if i == RECORD { 1.0 - 0.7 * self.recording.now } else { 1.0 };
        self.disc(c, t, p, if i == SAVE_REPLAY { hot * self.replay.now } else { hot }, shade);
        let ink = |plain: Color| alpha(mix(plain, self.pal.accent, hot), p.a);
        let text = self.pal.text;
        match i {
            RECORD => self.record_icon(c, p, size, pen),
            MIC => mic(c, p.x, p.y, size, pen, self.muted.now, ink(text), alpha(mix(self.pal.muted, self.pal.accent, hot * 0.6), p.a), self.pal.surface),
            VIDEOS => c.icon(Icon::Folder, p.x, p.y, size, pen, ink(text)),
            // Eight teeth: after an eighth of a turn it looks the same again.
            SETTINGS => turned(c, p.x, p.y, hot * 45.0, || c.icon(Icon::Gear, p.x, p.y, size, pen, ink(text))),
            REPLAY => c.icon(Icon::Replay, p.x, p.y, size, pen, ink(text)),
            SAVE_REPLAY => {
                let on = self.replay.now;
                let ink = mix(alpha(self.pal.muted, 0.55 * p.a), ink(text), on);
                c.icon(Icon::Save, p.x, p.y, size, pen * 1.1, ink);
            }
            _ => {
                let on = self.replay.now;
                c.glow(p.x, p.y, p.r * 0.95, alpha(self.pal.good, 0.28 * on * p.a));
                c.icon(Icon::Power, p.x, p.y, size, pen * 1.1, ink(mix(self.pal.muted, self.pal.good, on)));
            }
        }
        // A lit dot on the rim: this one is on. It comes last, once the button is nearly full-grown.
        let on = if i == REPLAY { ((p.r / SPOTS[i].2 - 0.75) * 4.0).clamp(0.0, 1.0) * self.replay.now } else { 0.0 };
        if on > 0.0 {
            let (x, y) = (p.x + p.r * 0.707, p.y - p.r * 0.707);
            c.circle(x, y, 7.0 * on, alpha(self.pal.surface, p.a));
            c.circle(x, y, 4.2 * on, alpha(self.pal.good, p.a));
        }
    }

    /// The red ring and dot; while recording they have turned into `Icon::Save`: the ring grows corners,
    /// and the dot parts into the shutter and the label of the disk.
    fn record_icon(&self, c: &Canvas, p: Place, size: f32, pen: f32) {
        let m = self.recording.now;
        let m = m * m * (3.0 - 2.0 * m);
        let hot = self.hot[RECORD].now;
        let bright = rgb(if self.pal.dark { 0xFF6F66 } else { 0xD0211C });
        let ink = mix(mix(RED, bright, hot), mix(self.pal.text, self.pal.accent, hot), m);
        let ink = alpha(ink, p.a);
        let k = size / 24.0;
        if m <= 0.0 {
            c.ring(p.x, p.y, 8.5 * k, pen, ink);
            return c.circle(p.x, p.y, 3.4 * k, ink);
        }
        if m > 0.995 {
            return c.icon(Icon::Save, p.x, p.y, size, pen, ink);
        }
        let at = |x: f32, y: f32| (p.x + (x - 12.0) * k, p.y + (y - 12.0) * k);
        let line = |(x0, y0): (f32, f32), (x1, y1): (f32, f32), w: f32| c.line(x0, y0, x1, y1, w, ink);
        let edge = |i: i32| {
            let (y, x) = (i as f32 / 72.0 * TAU).sin_cos();
            let far = 8.5 + (disk(x, y) - 8.5) * m;
            at(12.0 + far * x, 12.0 + far * y)
        };
        for i in 0..72 {
            line(edge(i), edge(i + 1), pen);
        }
        let fold = (2.0 * m - 1.0).max(0.0);
        for (x, y, half, end) in [(11.5, 8.0, 3.5, 3.8), (12.0, 13.5, 4.5, 20.2)] {
            let (x, now, half) = (12.0 + (x - 12.0) * m, 12.0 + (y - 12.0) * m, half * m);
            line(at(x - half, now), at(x + half, now), 6.8 * k + (pen - 6.8 * k) * m);
            line(at(x - half, now), at(x - half, now + (end - y) * fold), pen);
            line(at(x + half, now), at(x + half, now + (end - y) * fold), pen);
        }
    }

    /// Soft red lights that drift and breathe, each at its own speed, so it never repeats. Light this
    /// soft needs few points: they are worked out here, and Direct2D blurs them together.
    fn aura(&self, c: &Canvas, p: Place) {
        let on = self.recording.now * p.a;
        if on <= 0.0 {
            return;
        }
        const SIDE: usize = 19;
        let cell = AURA.w / SIDE as f32;
        let age = if self.calm { 0.0 } else { self.born.elapsed().as_secs_f32() };
        let lights: [[f32; 4]; 8] = std::array::from_fn(|i| {
            if i == 7 {
                return [0.0, 0.0, 57.0 + 2.5 * (age * 1.1).sin(), 0.5 + 0.09 * (age * 0.83).sin()];
            }
            let f = i as f32;
            let side = if i % 2 == 0 { 1.0 } else { -1.0 };
            let angle = f * TAU / 7.0 + side * age * (0.21 + 0.057 * f) + 0.6 * (age * (0.37 + 0.09 * f) + f * 2.1).sin();
            let far = 21.0 + 6.0 * (age * (0.71 + 0.13 * f) + f * 1.7).sin();
            let wide = 27.0 + 7.0 * (age * (0.53 + 0.19 * f) + f * 2.9).sin();
            [far * angle.cos(), far * angle.sin(), wide, 0.36 + 0.2 * (age * (0.97 + 0.23 * f) + f * 1.3).sin()]
        });
        let mut bgra = Vec::with_capacity(SIDE * SIDE * 4);
        for i in 0..SIDE * SIDE {
            let at = |n: usize| (n as f32 + 0.5) * cell - AURA.w / 2.0;
            let (x, y) = (at(i % SIDE), at(i / SIDE));
            let mut dark = 1.0;
            for [lx, ly, wide, glow] in lights {
                let near = 1.0 - ((x - lx) * (x - lx) + (y - ly) * (y - ly)) / (wide * wide);
                if near > 0.0 {
                    dark *= 1.0 - glow * near * near;
                }
            }
            let a = (1.0 - dark) * on * 255.0;
            // Warmer where the lights meet.
            let warm = 0.13 + 0.12 * (1.0 - dark);
            bgra.extend([(a * warm) as u8, (a * warm * 1.15) as u8, a as u8, a as u8]);
        }
        if let Some(b) = (Pixels { side: SIDE as u32, bgra }).picture(c) {
            let r = rect(p.x - AURA.w / 2.0, p.y - AURA.h / 2.0, AURA.w, AURA.h);
            unsafe { c.rt.DrawBitmap(&b, Some(&edges(r)), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None) };
        }
    }

    /// Running time under the Record button.
    fn time(&self, c: &Canvas, p: Place) {
        let (Some(start), a) = (self.status.recording, self.recording.now * p.a) else { return };
        let text = elapsed(start).0;
        let style = NAME.center().clock();
        let w = c.gfx.measure(&text, style, 200.0).0 + 20.0;
        let r = rect(p.x - w / 2.0, p.y + 40.0 - 6.0 * (1.0 - a), w, 22.0);
        plate(c, self.pal, r, 11.0, a);
        c.text(&text, rect(r.x, r.y - 0.5, r.w, r.h), style, alpha(self.pal.text, a));
    }

    fn name(&self, c: &Canvas, i: usize, p: Place) {
        let s = &self.status;
        // Its buttons lie where the name would be.
        let hidden = if i == REPLAY { (self.sub * 4.0).min(1.0) } else { 0.0 };
        let hot = self.hot[i].now;
        let a = hot * p.a * (1.0 - hidden);
        if a <= 0.01 {
            return;
        }
        let text = match i {
            RECORD if s.recording.is_some() => "Stop and save",
            RECORD => "Record",
            MIC if s.mic => "Microphone on",
            MIC => "Microphone off",
            VIDEOS => "Videos",
            SETTINGS => "Settings",
            REPLAY => "Replay",
            SAVE_REPLAY if s.replay => "Save replay",
            SAVE_REPLAY => "Turn replay on first",
            _ if s.replay => "Replay: on",
            _ => "Replay: off",
        };
        let w = c.gfx.measure(text, NAME, 300.0).0 + 24.0;
        let off = p.r + 5.0 + 6.0 * hot;
        let r = match i {
            RECORD | MIC => rect(p.x - off - w, p.y - 13.0, w, 26.0),
            VIDEOS => rect(p.x - w / 2.0, p.y + off - 4.0, w, 26.0),
            _ => rect(p.x + off, p.y - 13.0, w, 26.0),
        };
        plate(c, self.pal, r, 13.0, a);
        c.text(text, rect(r.x, r.y - 0.5, r.w, r.h), NAME.center(), alpha(self.pal.text, a));
    }
}

/// A picture from the left to the right edge of the menu, `height` units high.
fn layer(gfx: &Gfx, scale: f32, height: f32) -> Result<Layer> {
    Layer::new(gfx, ((LEFT + RIGHT) * scale).ceil() as i32, (height * scale).ceil() as i32)
}

/// `Glide::step` for positions: nobody sees the last tenth of a unit.
fn slide(g: &mut Glide, dt: f32, speed: f32) -> bool {
    if (g.to - g.now).abs() < 0.1 && g.to != g.now {
        g.now = g.to;
        return true;
    }
    g.step(dt, speed)
}

/// Something drawn once, to be used many times. `w` x `h` units.
fn picture(c: &Canvas, w: f32, h: f32, paint: impl FnOnce(&Canvas)) -> Result<ID2D1Bitmap> {
    unsafe {
        let size = D2D_SIZE_F { width: w, height: h };
        let rt = c.rt.CreateCompatibleRenderTarget(Some(&size), None, None, D2D1_COMPATIBLE_RENDER_TARGET_OPTIONS_NONE)?;
        rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        rt.BeginDraw();
        rt.Clear(None);
        paint(&Canvas::new(c.gfx, rt.cast()?)?);
        rt.EndDraw(None, None)?;
        rt.GetBitmap()
    }
}

fn edges(r: Rect) -> D2D_RECT_F {
    D2D_RECT_F { left: r.x, top: r.y, right: r.x + r.w, bottom: r.y + r.h }
}

/// A soft round shadow.
fn spot(c: &Canvas, brush: &ID2D1RadialGradientBrush, x: f32, y: f32, r: f32, a: f32) {
    let at = Vector2 { X: x, Y: y };
    unsafe {
        brush.SetCenter(at);
        brush.SetRadiusX(r);
        brush.SetRadiusY(r);
        brush.SetOpacity(a);
        c.rt.FillEllipse(&D2D1_ELLIPSE { point: at, radiusX: r, radiusY: r }, brush);
    }
}

/// Part of a circle, clockwise; degrees, 0 = right.
fn arc(gfx: &Gfx, x: f32, y: f32, r: f32, from: f32, sweep: f32) -> Result<ID2D1PathGeometry> {
    let at = |deg: f32| Vector2 { X: x + r * deg.to_radians().cos(), Y: y + r * deg.to_radians().sin() };
    let sweep = sweep.min(359.5);
    unsafe {
        let g = gfx.d2d.CreatePathGeometry()?;
        let sink = g.Open()?;
        sink.BeginFigure(at(from), D2D1_FIGURE_BEGIN_HOLLOW);
        sink.AddArc(&D2D1_ARC_SEGMENT {
            point: at(from + sweep),
            size: D2D_SIZE_F { width: r, height: r },
            rotationAngle: 0.0,
            sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
            arcSize: if sweep > 180.0 { D2D1_ARC_SIZE_LARGE } else { D2D1_ARC_SIZE_SMALL },
        });
        sink.EndFigure(D2D1_FIGURE_END_OPEN);
        sink.Close()?;
        Ok(g)
    }
}

/// How far the edge of the Save icon is from its middle in the direction `x, y` (of length 1).
fn disk(x: f32, y: f32) -> f32 {
    let side = 8.5 / x.abs().max(y.abs());
    if x > 0.0 && y < 0.0 {
        // The corner that is cut off.
        side.min(12.5 / (x - y))
    } else if x.abs().min(y.abs()) * side > 6.5 {
        // A round corner with radius 2.
        let along = 6.5 * (x.abs() + y.abs());
        along + (along * along - 80.5).sqrt()
    } else {
        side
    }
}

/// Draws turned by `deg` around `x, y`.
fn turned(c: &Canvas, x: f32, y: f32, deg: f32, draw: impl FnOnce()) {
    unsafe {
        let mut old = Matrix3x2::default();
        c.rt.GetTransform(&mut old);
        let (sin, cos) = deg.to_radians().sin_cos();
        let turn = Matrix3x2 { M11: cos, M12: sin, M21: -sin, M22: cos, M31: x - x * cos + y * sin, M32: y - x * sin - y * cos };
        c.rt.SetTransform(&(turn * old));
        draw();
        c.rt.SetTransform(&old);
    }
}

// ---- what to record ----

const ROW: f32 = 50.0;
const CARD: f32 = 440.0;
/// Below the Webhook button.
const CARD_TOP: f32 = 250.0;
const HEAD: f32 = 48.0;

struct Picker {
    open: bool,
    calm: bool,
    clock: f32,
    rows: Vec<Row>,
    /// Rows that fit.
    fit: usize,
    scroll: Glide,
    chosen: Option<usize>,
    /// The highlight glides from row to row: position and strength.
    mark: Glide,
    glow: Glide,
}

struct Row {
    target: Target,
    name: String,
    detail: String,
    /// Name and icon have been looked up.
    ready: bool,
    icon: Option<Pixels>,
    picture: OnceCell<Option<ID2D1Bitmap>>,
}

/// Square picture, premultiplied BGRA.
pub struct Pixels {
    side: u32,
    pub bgra: Vec<u8>,
}

impl Picker {
    fn new(screen: f32, calm: bool) -> Picker {
        let mut rows = screens();
        rows.push(Row::new(Target::Part(0, [0; 4]), "Part of the screen".into(), "Draw a box around it".into()));
        rows.extend(windows_in_front().into_iter().map(|w| Row::new(Target::Program(w.0 as isize), String::new(), title(w))));
        let room = ((screen - CARD_TOP - HEAD - 30.0) / ROW) as usize;
        Picker {
            open: true,
            calm,
            clock: 0.0,
            fit: rows.len().min(room.clamp(2, 7)),
            rows,
            scroll: Glide::at(0.0),
            chosen: None,
            mark: Glide::at(0.0),
            glow: Glide::at(0.0),
        }
    }

    fn card(&self) -> Rect {
        rect(-CARD / 2.0, CARD_TOP, CARD, HEAD + self.fit as f32 * ROW + 8.0)
    }

    fn list(&self) -> Rect {
        rect(-CARD / 2.0 + 8.0, CARD_TOP + HEAD, CARD - 16.0, self.fit as f32 * ROW)
    }

    fn scroll_to(&mut self, y: f32) {
        self.scroll.to = y.clamp(0.0, (self.rows.len() - self.fit) as f32 * ROW);
    }

    fn choose(&mut self, row: Option<usize>, follow: bool) {
        if let Some(i) = row {
            let y = i as f32 * ROW;
            if follow {
                self.scroll_to(self.scroll.to.clamp(y - (self.fit - 1) as f32 * ROW, y));
            }
            self.mark.to = y;
            if self.chosen.is_none() && self.glow.now < 0.05 {
                self.mark.now = y;
            }
        }
        self.chosen = row;
    }

    fn step(&mut self, dt: f32, scale: f32) -> bool {
        let before = self.clock;
        self.clock = (before + if self.open { dt } else { -dt * 4.0 }).clamp(0.0, 0.7);
        self.glow.to = self.chosen.is_some() as i32 as f32;
        // One per frame, so that a slow program cannot hold up the animation.
        let mut looked = false;
        for r in self.rows.iter_mut().filter(|r| !r.ready).take(if self.calm { usize::MAX } else { 1 }) {
            r.look_up(scale);
            looked = true;
        }
        slide(&mut self.scroll, dt, 16.0) | slide(&mut self.mark, dt, 24.0) | self.glow.step(dt, 16.0) | looked | (before != self.clock)
    }

    fn draw(&self, c: &Canvas, pal: &Palette, a: f32) {
        let e = ease_out(self.clock / 0.3);
        let a = a * (self.clock / 0.14).clamp(0.0, 1.0);
        let (card, list) = (self.card(), self.list());
        c.scaled(0.0, card.y, 0.96 + 0.04 * e, || {
            plate(c, pal, card, 20.0, a);
            let head = rect(card.x + 22.0, card.y + 5.0, card.w - 44.0, HEAD - 6.0);
            c.text("What do you want to record?", head, style(14.0, 600), alpha(pal.text, a));
            c.clipped(list, || {
                let top = list.y - self.scroll.now;
                let mark = rect(list.x, top + self.mark.now, list.w, ROW);
                c.fill(mark.inset(1.0), 12.0, alpha(pal.raised, a * self.glow.now));
                for (i, row) in self.rows.iter().enumerate() {
                    let y = top + i as f32 * ROW;
                    // Rows fade as they leave the list.
                    let seen = ((y + ROW - list.y).min(list.y + list.h - y) / ROW).min(1.0);
                    if seen <= 0.0 {
                        continue;
                    }
                    let e = ease_out((self.clock - 0.06 - 0.032 * i.min(self.fit) as f32) / 0.3);
                    let near = (1.0 - (self.mark.now - i as f32 * ROW).abs() / ROW).max(0.0) * self.glow.now;
                    row.draw(c, pal, rect(list.x, y + 16.0 * (1.0 - e), list.w, ROW), a * e * seen * seen, near);
                }
            });
            let hidden = (self.rows.len() - self.fit) as f32;
            if hidden > 0.0 {
                let h = list.h * self.fit as f32 / self.rows.len() as f32;
                let y = list.y + (list.h - h) * self.scroll.now / (hidden * ROW);
                c.fill(rect(card.x + card.w - 6.0, y + 4.0, 3.0, h - 8.0), 1.5, alpha(pal.muted, 0.5 * a));
            }
        });
    }
}

impl Row {
    fn new(target: Target, name: String, detail: String) -> Row {
        Row { target, ready: !name.is_empty(), name, detail, icon: None, picture: OnceCell::new() }
    }

    fn draw(&self, c: &Canvas, pal: &Palette, r: Rect, a: f32, near: f32) {
        let (x, mid) = (r.x + 28.0, r.y + r.h / 2.0);
        let picture = self.icon.as_ref().and_then(|i| self.picture.get_or_init(|| i.picture(c)).as_ref());
        match picture {
            Some(p) => {
                unsafe { c.rt.DrawBitmap(p, Some(&edges(rect(x - 12.0, mid - 12.0, 24.0, 24.0))), a, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None) };
            }
            None if self.ready => {
                let icon = match self.target {
                    Target::Screen(_) => Icon::Screen,
                    Target::Part(..) => Icon::Crop,
                    Target::Program(_) => Icon::Window,
                };
                c.icon(icon, x, mid, 25.0, 1.6, alpha(pal.accent, a));
            }
            None => {}
        }
        let text = rect(r.x + 54.0, r.y + 7.0, r.w - 54.0 - 40.0, 19.0);
        c.text(&self.name, text, style(13.5, 600), alpha(pal.text, a));
        c.text(&self.detail, rect(text.x, r.y + 26.0, text.w, 16.0), style(12.0, 400), alpha(pal.muted, a));
        // A small record sign: pressing starts at once.
        let (x, a) = (r.x + r.w - 22.0, a * near);
        c.ring(x, mid, 7.0, 1.5, alpha(RED, a));
        c.circle(x, mid, 3.0, alpha(RED, a));
    }

    fn look_up(&mut self, scale: f32) {
        self.ready = true;
        let Target::Program(h) = self.target else { return };
        let window = HWND(h as _);
        self.name = program_name(window).unwrap_or_else(|| self.detail.clone());
        self.icon = window_icon(window).and_then(|i| Pixels::of(i, (24.0 * scale) as i32));
    }
}

fn screens() -> Vec<Row> {
    extern "system" fn add(m: HMONITOR, _: HDC, _: *mut RECT, list: LPARAM) -> BOOL {
        unsafe { (*(list.0 as *mut Vec<HMONITOR>)).push(m) };
        true.into()
    }
    let mut list = Vec::<HMONITOR>::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(add), LPARAM(&mut list as *mut _ as isize));
    }
    let alone = list.len() == 1;
    let rows = list.iter().enumerate().map(|(i, m)| {
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        unsafe {
            let _ = GetMonitorInfoW(*m, &mut info);
        }
        let r = info.rcMonitor;
        let name = if alone { "Whole screen".into() } else { format!("Screen {}", i + 1) };
        let main = if !alone && info.dwFlags & MONITORINFOF_PRIMARY != 0 { " · main screen" } else { "" };
        Row::new(Target::Screen(m.0 as isize), name, format!("{} × {}{main}", r.right - r.left, r.bottom - r.top))
    });
    rows.collect()
}

/// Programs a person would call open, the last used first.
fn windows_in_front() -> Vec<HWND> {
    extern "system" fn add(w: HWND, list: LPARAM) -> BOOL {
        let (mut cloaked, mut process, mut r) = (0u32, 0u32, RECT::default());
        unsafe {
            let ex = WINDOW_EX_STYLE(GetWindowLongPtrW(w, GWL_EXSTYLE) as u32);
            let _ = DwmGetWindowAttribute(w, DWMWA_CLOAKED, &mut cloaked as *mut _ as _, 4);
            let _ = GetWindowRect(w, &mut r);
            GetWindowThreadProcessId(w, Some(&mut process));
            let real = IsWindowVisible(w).as_bool()
                && !IsIconic(w).as_bool()
                && cloaked == 0
                && !ex.contains(WS_EX_TOOLWINDOW)
                && (!ex.contains(WS_EX_NOACTIVATE) || ex.contains(WS_EX_APPWINDOW))
                && GetWindow(w, GW_OWNER).is_err()
                && r.right - r.left > 60
                && r.bottom - r.top > 60
                && process != GetCurrentProcessId();
            if real && !title(w).is_empty() {
                (*(list.0 as *mut Vec<HWND>)).push(w);
            }
        }
        true.into()
    }
    let mut list = Vec::<HWND>::new();
    unsafe {
        let _ = EnumWindows(Some(add), LPARAM(&mut list as *mut _ as isize));
    }
    list
}

fn title(w: HWND) -> String {
    let mut s = [0u16; 256];
    let n = unsafe { GetWindowTextW(w, &mut s) };
    String::from_utf16_lossy(&s[..n as usize]).trim().into()
}

/// The program's own name for itself ("Visual Studio Code"), else the name of its file.
fn program_name(window: HWND) -> Option<String> {
    let (mut id, mut buf, mut n) = (0, [0u16; 1024], 1024);
    let path = unsafe {
        GetWindowThreadProcessId(window, Some(&mut id));
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, id).ok()?;
        let found = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n);
        let _ = CloseHandle(process);
        found.ok()?;
        String::from_utf16_lossy(&buf[..n as usize])
    };
    let file = std::path::Path::new(&path).file_stem()?.to_string_lossy().into_owned();
    // The frame around Store apps belongs to Windows; only the title tells which one it is.
    if file == "ApplicationFrameHost" {
        return None;
    }
    Some(description(&path).unwrap_or(file))
}

fn description(path: &str) -> Option<String> {
    let path = HSTRING::from(path);
    unsafe {
        let size = GetFileVersionInfoSizeW(&path, None);
        let mut data = vec![0u8; size as usize];
        GetFileVersionInfoW(&path, None, size, data.as_mut_ptr() as _).ok()?;
        let (mut p, mut n) = (std::ptr::null_mut(), 0);
        if !VerQueryValueW(data.as_ptr() as _, w!("\\VarFileInfo\\Translation"), &mut p, &mut n).as_bool() || n < 4 {
            return None;
        }
        let [lang, page] = *(p as *const [u16; 2]);
        let key = HSTRING::from(format!("\\StringFileInfo\\{lang:04x}{page:04x}\\FileDescription"));
        if !VerQueryValueW(data.as_ptr() as _, &key, &mut p, &mut n).as_bool() || n < 2 {
            return None;
        }
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(p as *const u16, n as usize));
        let s = s.trim_matches(|c: char| c == '\0' || c.is_whitespace());
        (!s.is_empty()).then(|| s.into())
    }
}

fn window_icon(window: HWND) -> Option<HICON> {
    let ask = |kind: u32| unsafe {
        let mut icon = 0usize;
        // A program that hangs must not hang the menu.
        SendMessageTimeoutW(window, WM_GETICON, WPARAM(kind as usize), LPARAM(0), SMTO_ABORTIFHUNG, 30, Some(&mut icon));
        icon
    };
    let class = |i| unsafe { GetClassLongPtrW(window, i) };
    [ask(ICON_BIG), class(GCLP_HICON), ask(ICON_SMALL2), class(GCLP_HICONSM)].into_iter().find(|&i| i != 0).map(|i| HICON(i as _))
}

impl Pixels {
    /// Old icons have a mask instead of see-through colours. Drawn once on black and once on white, both
    /// kinds give the same answer: what differs is what shines through.
    pub fn of(icon: HICON, side: i32) -> Option<Pixels> {
        let bytes = (side * side * 4) as usize;
        unsafe {
            let dc = CreateCompatibleDC(None);
            let info = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: side,
                    biHeight: -side,
                    biPlanes: 1,
                    biBitCount: 32,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let bitmap = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
            let old = SelectObject(dc, bitmap.into());
            let on = |back: u8| {
                std::ptr::write_bytes(bits as *mut u8, back, bytes);
                let _ = DrawIconEx(dc, 0, 0, icon, side, side, 0, None, DI_NORMAL);
                let _ = GdiFlush();
                std::slice::from_raw_parts(bits as *const u8, bytes).to_vec()
            };
            let (mut black, white) = (on(0), on(255));
            let mut turned = vec![];
            for (n, (b, w)) in black.chunks_exact_mut(4).zip(white.chunks_exact(4)).enumerate() {
                b[3] = 255 - w[1].saturating_sub(b[1]);
                if w[1] < b[1] {
                    turned.push(n as i32);
                    b[..3].fill(0);
                }
            }
            // Some pointers turn the colours behind them around. Black with a white rim can be seen everywhere, too.
            for n in turned {
                for (x, y) in (-1..2).flat_map(|y| (-1..2).map(move |x| (n % side + x, n / side + y))) {
                    if (0..side).contains(&x) && (0..side).contains(&y) {
                        let p = &mut black[((y * side + x) * 4) as usize..][..4];
                        if p[3] == 0 {
                            p.fill(255);
                        }
                    }
                }
            }
            SelectObject(dc, old);
            let _ = DeleteObject(bitmap.into());
            let _ = DeleteDC(dc);
            Some(Pixels { side: side as u32, bgra: black })
        }
    }

    fn picture(&self, c: &Canvas) -> Option<ID2D1Bitmap> {
        let size = D2D_SIZE_U { width: self.side, height: self.side };
        let format = D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED };
        let props = D2D1_BITMAP_PROPERTIES { pixelFormat: format, dpiX: 96.0, dpiY: 96.0 };
        unsafe { c.rt.CreateBitmap(size, Some(self.bgra.as_ptr() as _), self.side * 4, &props).ok() }
    }
}
