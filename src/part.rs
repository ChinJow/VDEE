//! Choosing a part of the screen to record: the screen gets darker, and a box is pulled up with the mouse. The box of
//! the last time is there from the start.

use crate::app::{Action, Actions, Status, Target};
use crate::config::{Config, SHIFT};
use crate::gfx::*;
use crate::hud::plate;
use crate::win::{Input, Layer, Window, held_mods, screen};
use std::rc::Rc;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, Result};

/// Left, top, width and height in pixels of the screen.
type Area = [i32; 4];

/// Smaller than this it was a click or a slip of the hand.
const LEAST: i32 = 32;
/// The bar that belongs to the box, in units.
const BAR: (f32, f32) = (262.0, 44.0);
const SIZE: Style = style(13.5, 600).clock();

pub struct Part {
    gfx: Rc<Gfx>,
    out: Actions,
    window: Window,
    layer: Layer,
    pal: &'static Palette,
    monitor: isize,
    screen: RECT,
    /// The window the user was working in.
    before: HWND,
    area: Option<Area>,
    /// What the mouse holds, and where it and the box were at that moment.
    drag: Option<(Spot, (i32, i32), Option<Area>)>,
    hot: Spot,
    closed: bool,
}

/// What the mouse is over.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Spot {
    Outside,
    Inside,
    /// An edge or a corner: -1 is left or top, 1 is right or bottom, 0 is neither.
    Edge(i32, i32),
    Record,
    Cancel,
}

impl Part {
    pub fn open(gfx: Rc<Gfx>, cfg: &Config, status: &Status, monitor: isize, before: HWND, out: Actions) -> Result<Part> {
        let (all, _, k) = screen(HMONITOR(monitor as _));
        let (w, h) = (all.right - all.left, all.bottom - all.top);
        let ex = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW;
        let window = Window::new("VDEE part of the screen", WS_POPUP, ex, all.left, all.top, w, h)?;
        window.hide_from_capture(status.filmed);
        window.set_scale(k);
        window.set_pull(Some(IDC_CROSS));
        let layer = Layer::new(&gfx, w, h)?;
        let [x, y, pw, ph] = cfg.part;
        let last = pw >= LEAST && ph >= LEAST;
        let part = Part {
            gfx,
            out,
            layer,
            pal: Palette::of(cfg.theme),
            monitor,
            screen: all,
            before,
            // The screen may be another one than the last time.
            area: last.then(|| pull([x, y, pw.min(w), ph.min(h)], (0, 0), (0, 0), false, (w, h))),
            drag: None,
            hot: Spot::Outside,
            closed: false,
            window,
        };
        part.draw()?;
        part.window.show(true);
        Ok(part)
    }

    /// True if it was drawn anew. A mouse speaks up to a thousand times a second: until the next picture of the screen it
    /// can wait.
    pub fn tick(&mut self, status: &Status) -> bool {
        self.window.hide_from_capture(status.filmed);
        let mut changed = false;
        while let Some(i) = self.window.next() {
            changed |= self.input(i);
        }
        if changed && !self.closed {
            let _ = self.draw();
        }
        changed
    }

    /// The owner drops it then.
    pub fn closed(&self) -> bool {
        self.closed
    }

    pub fn before(&self) -> HWND {
        self.before
    }

    fn close(&mut self) {
        self.closed = true;
        // The dark is gone before anything is recorded, and the keyboard is where it was.
        unsafe {
            let front = GetForegroundWindow() == self.window.hwnd;
            let _ = ShowWindow(self.window.hwnd, SW_HIDE);
            if front {
                let _ = SetForegroundWindow(self.before);
            }
        }
    }

    fn record(&mut self) {
        if let Some(area) = self.area {
            self.close();
            self.out.borrow_mut().push_back(Action::Record(Target::Part(self.monitor, area)));
        }
    }

    /// True if it looks different now.
    fn input(&mut self, i: Input) -> bool {
        let k = self.window.scale();
        let pixels = |x: f32, y: f32| ((x * k).round() as i32, (y * k).round() as i32);
        let all = (self.layer.width, self.layer.height);
        match i {
            Input::Move(x, y) => {
                let Some((held, from, area)) = self.drag else {
                    let spot = self.spot(x, y);
                    self.window.set_pull(spot.pointer());
                    self.window.set_hand(matches!(spot, Spot::Record | Spot::Cancel));
                    return std::mem::replace(&mut self.hot, spot) != spot;
                };
                let (px, py) = pixels(x, y);
                let way = (px - from.0, py - from.1);
                let even = held_mods() & SHIFT != 0;
                self.area = match (held, area) {
                    (Spot::Outside, _) => Some(pull([from.0, from.1, 0, 0], (1, 1), way, even, all)),
                    (Spot::Inside, Some(a)) => Some(pull(a, (0, 0), way, even, all)),
                    (Spot::Edge(gx, gy), Some(a)) => Some(pull(a, (gx, gy), way, even, all)),
                    _ => return false,
                };
            }
            Input::Down(x, y) => {
                self.hot = self.spot(x, y);
                self.drag = Some((self.hot, pixels(x, y), self.area));
            }
            Input::Up(x, y) => {
                let Some((held, _, area)) = self.drag.take() else { return false };
                match (held, self.spot(x, y)) {
                    (Spot::Record, Spot::Record) => self.record(),
                    (Spot::Cancel, Spot::Cancel) => self.close(),
                    _ => {}
                }
                if self.area.is_some_and(|[_, _, w, h]| w < LEAST || h < LEAST) {
                    self.area = area;
                }
            }
            Input::RightDown(..) | Input::Blur | Input::Close => self.close(),
            Input::Key(key, mods) => {
                let step = if mods & SHIFT != 0 { 10 } else { 1 };
                let way = match VIRTUAL_KEY(key as u16) {
                    VK_ESCAPE => {
                        self.close();
                        return false;
                    }
                    VK_RETURN => {
                        self.record();
                        return false;
                    }
                    VK_LEFT => (-step, 0),
                    VK_RIGHT => (step, 0),
                    VK_UP => (0, -step),
                    VK_DOWN => (0, step),
                    _ => return false,
                };
                self.area = self.area.map(|a| pull(a, (0, 0), way, false, all));
            }
            Input::Paint => {}
            _ => return false,
        }
        true
    }

    /// The box in units.
    fn shown(&self) -> Option<Rect> {
        let k = self.window.scale();
        self.area.map(|a| a.map(|v| v as f32 / k)).map(|[x, y, w, h]| rect(x, y, w, h))
    }

    /// The bar below the box, or where there is room for it.
    fn bar(&self, r: Rect, w: f32) -> Rect {
        let k = self.window.scale();
        let (sw, sh) = (self.layer.width as f32 / k, self.layer.height as f32 / k);
        let gap = 12.0;
        let below = r.y + r.h + gap;
        let above = r.y - gap - BAR.1;
        let y = if below + BAR.1 + gap < sh { below } else if above > gap { above } else { sh - BAR.1 - gap * 2.0 };
        rect((r.x + (r.w - w) / 2.0).clamp(gap, sw - w - gap), y, w, BAR.1)
    }

    /// Where the two buttons are.
    fn buttons(bar: Rect) -> (Rect, Rect) {
        (rect(bar.x + 120.0, bar.y + 6.0, 98.0, 32.0), rect(bar.x + 224.0, bar.y + 6.0, 32.0, 32.0))
    }

    fn spot(&self, x: f32, y: f32) -> Spot {
        let Some(r) = self.shown() else { return Spot::Outside };
        let bar = self.bar(r, BAR.0);
        if bar.has(x, y) {
            let (record, cancel) = Part::buttons(bar);
            return if record.has(x, y) { Spot::Record } else if cancel.has(x, y) { Spot::Cancel } else { Spot::Inside };
        }
        if !r.inset(-8.0).has(x, y) {
            return Spot::Outside;
        }
        let side = |v: f32, from: f32, long: f32| {
            let near = 8.0f32.min(long / 3.0);
            if v < from + near { -1 } else if v > from + long - near { 1 } else { 0 }
        };
        match (side(x, r.x, r.w), side(y, r.y, r.h)) {
            (0, 0) => Spot::Inside,
            (gx, gy) => Spot::Edge(gx, gy),
        }
    }

    // ponytail: draws all of the screen for every step of the mouse, 3 ms at 1080p; send only the changed strip if 4K stutters.
    fn draw(&self) -> Result<()> {
        self.layer.draw(&self.gfx, &self.window, self.screen.left, self.screen.top, |c| self.paint(c))
    }

    fn paint(&self, c: &Canvas) {
        let (pal, k) = (self.pal, self.window.scale());
        let (w, h) = (self.layer.width as f32 / k, self.layer.height as f32 / k);
        let dark = Color { r: 0.0, g: 0.0, b: 0.0, a: 0.5 };
        let Some(r) = self.shown() else {
            c.fill(rect(0.0, 0.0, w, h), 0.0, dark);
            let card = rect((w - 400.0) / 2.0, (h - 84.0) / 2.0, 400.0, 84.0);
            plate(c, pal, card, 20.0, 1.0);
            let line = |y: f32, h: f32| rect(card.x, card.y + y, card.w, h);
            c.text("Drag a box around what you want to record", line(18.0, 24.0), style(15.0, 600).center(), pal.text);
            c.text("Shift keeps it 16:9  ·  Esc goes back", line(44.0, 20.0), style(12.5, 400).center(), pal.muted);
            return;
        };
        for side in [
            rect(0.0, 0.0, w, r.y),
            rect(0.0, r.y + r.h, w, h - r.y - r.h),
            rect(0.0, r.y, r.x, r.h),
            rect(r.x + r.w, r.y, w - r.x - r.w, r.h),
        ] {
            c.fill(side, 0.0, dark);
        }
        // Not quite see-through, or the mouse would go to whatever lies below.
        c.fill(r, 0.0, Color { a: 0.01, ..dark });
        c.outline(r.inset(-1.0), 0.0, 2.0, pal.accent);
        let held = self.drag.is_some();
        if !held {
            for (gx, gy) in (0..9).filter(|&n| n != 4).map(|n| (n % 3, n / 3)) {
                let (x, y) = (r.x + r.w * gx as f32 / 2.0, r.y + r.h * gy as f32 / 2.0);
                c.circle(x, y, 5.5, pal.accent);
                c.circle(x, y, 3.5, rgb(0xFFFFFF));
            }
        }
        let [_, _, pw, ph] = self.area.unwrap_or_default();
        let bar = self.bar(r, if held { 126.0 } else { BAR.0 });
        plate(c, pal, bar, 22.0, 1.0);
        c.text(&format!("{pw} × {ph}"), rect(bar.x + 6.0, bar.y, 114.0, bar.h), SIZE.center(), pal.text);
        if held {
            return;
        }
        let (record, cancel) = Part::buttons(bar);
        c.fill(record, 16.0, if self.hot == Spot::Record { mix(RED, rgb(0xFFFFFF), 0.12) } else { RED });
        c.circle(record.x + 17.0, record.y + 16.0, 4.5, rgb(0xFFFFFF));
        c.text("Record", rect(record.x + 28.0, record.y, record.w - 34.0, record.h), style(13.0, 600), rgb(0xFFFFFF));
        if self.hot == Spot::Cancel {
            c.fill(cancel, 16.0, pal.raised);
        }
        c.icon(Icon::Close, cancel.x + 16.0, cancel.y + 16.0, 18.0, 1.7, pal.muted);
    }
}

impl Spot {
    fn pointer(self) -> Option<PCWSTR> {
        match self {
            Spot::Outside => Some(IDC_CROSS),
            Spot::Inside => Some(IDC_SIZEALL),
            Spot::Edge(0, _) => Some(IDC_SIZENS),
            Spot::Edge(_, 0) => Some(IDC_SIZEWE),
            Spot::Edge(x, y) => Some(if x == y { IDC_SIZENWSE } else { IDC_SIZENESW }),
            Spot::Record | Spot::Cancel => None,
        }
    }
}

/// The box `from` after the edge or corner `grip` of it was pulled by `way`; `(0, 0)` moves all of it. `even` keeps it
/// 16:9. The screen has the size `all`.
fn pull([x, y, w, h]: Area, grip: (i32, i32), way: (i32, i32), even: bool, all: (i32, i32)) -> Area {
    if grip == (0, 0) {
        return [(x + way.0).clamp(0, all.0 - w), (y + way.1).clamp(0, all.1 - h), w, h];
    }
    // The side that stays, and the one that moves.
    let sides = |g: i32, at: i32, long: i32, way: i32, all: i32| match g {
        -1 => (at + long, (at + way).clamp(0, all)),
        1 => (at, (at + long + way).clamp(0, all)),
        _ => (at, at + long),
    };
    let ((ax, bx), (ay, by)) = (sides(grip.0, x, w, way.0, all.0), sides(grip.1, y, h, way.1, all.1));
    let (mut w, mut h) = ((bx - ax).abs(), (by - ay).abs());
    if even && grip.0 != 0 && grip.1 != 0 {
        let room = |a: i32, b: i32, all: i32| if b < a { a } else { all - a };
        w = w.max(h * 16 / 9).min(room(ax, bx, all.0)).min(room(ay, by, all.1) * 16 / 9);
        h = w * 9 / 16;
    }
    // Videos have even sizes. Anything else would have to be scaled by a hair, and be blurred by that.
    (w, h) = (w & !1, h & !1);
    [if bx < ax { ax - w } else { ax }, if by < ay { ay - h } else { ay }, w, h]
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: (i32, i32) = (1920, 1080);

    #[test]
    fn boxes_follow_the_mouse_and_stay_on_the_screen() {
        let from = [100, 100, 400, 300];
        assert_eq!(pull(from, (0, 0), (50, -500), false, ALL), [150, 0, 400, 300]);
        assert_eq!(pull(from, (1, 1), (100, 50), false, ALL), [100, 100, 500, 350]);
        assert_eq!(pull(from, (-1, 0), (-30, 77), false, ALL), [70, 100, 430, 300]);
        // Beyond the edge that stays: turned over.
        assert_eq!(pull(from, (1, 0), (-450, 0), false, ALL), [50, 100, 50, 300]);
        assert_eq!(pull(from, (1, 1), (9000, 9000), false, ALL), [100, 100, 1820, 980]);
    }

    #[test]
    fn boxes_have_even_sizes_and_keep_the_side_that_stays() {
        assert_eq!(pull([100, 100, 400, 300], (1, 1), (1, 1), false, ALL), [100, 100, 400, 300]);
        assert_eq!(pull([100, 100, 400, 300], (-1, -1), (-1, -1), false, ALL), [100, 100, 400, 300]);
    }

    #[test]
    fn shift_makes_boxes_wide() {
        for way in [(640, 10), (10, 360), (-90, -50), (4000, 4000), (-4000, 3000)] {
            let [x, y, w, h] = pull([200, 200, 0, 0], (1, 1), way, true, ALL);
            assert!((w * 9 - h * 16).abs() <= 32, "{way:?}: {w} x {h}");
            assert!(x >= 0 && y >= 0 && x + w <= ALL.0 && y + h <= ALL.1, "{way:?}: {x} {y} {w} {h}");
            assert!(if way.0 < 0 { x + w == 200 } else { x == 200 });
        }
    }
}
