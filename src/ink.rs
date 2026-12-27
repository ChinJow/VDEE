//! Drawing on the screen while a recording runs: pen, highlighter, arrow and the like, and a small bar to pick them.
//! Three windows: the sheet with the drawing, which lets clicks through and is in the video; above it the hand, which
//! shows nothing and only takes mouse and keyboard; and the bar, which stays out of the video like the menu does.

use crate::app::Status;
use crate::config::{ALT, CTRL, Config, SHIFT, Theme};
use crate::gfx::*;
use crate::hud::{PACE, animations, plate};
use crate::win::{Input, Layer, Window, held_mods, screen};
use std::cell::Cell;
use std::f32::consts::FRAC_PI_4;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::Result;
use windows_numerics::Vector2;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Tool {
    Pen,
    Marker,
    Arrow,
    Square,
    Oval,
    Line,
}

/// In the order of their keys, 1 to 6.
const TOOLS: [(Tool, Icon, &str); 6] = [
    (Tool::Pen, Icon::Pen, "Pen  ·  1"),
    (Tool::Marker, Icon::Marker, "Highlighter  ·  2"),
    (Tool::Arrow, Icon::Arrow, "Arrow  ·  3"),
    (Tool::Square, Icon::Square, "Box  ·  4"),
    (Tool::Oval, Icon::Oval, "Ellipse  ·  5"),
    (Tool::Line, Icon::Line, "Line  ·  6"),
];
const COLORS: [(Color, &str); 6] = [
    (RED, "Red"),
    (rgb(0xFFC83D), "Yellow"),
    (rgb(0x2FBF71), "Green"),
    (rgb(0x3D8BFF), "Blue"),
    (rgb(0xFFFFFF), "White"),
    (rgb(0x14161C), "Black"),
];
/// In units, and how big the dot on the bar is.
const WIDTHS: [(f32, f32, &str); 3] = [(3.0, 2.0, "Thin"), (6.0, 3.5, "Medium"), (11.0, 5.5, "Thick")];

/// What is drawn with: places in the three lists above.
#[derive(Clone, Copy)]
struct Kit {
    tool: usize,
    color: usize,
    width: usize,
}

thread_local! {
    /// Of the last time, as long as the program runs.
    static KIT: Cell<Kit> = const { Cell::new(Kit { tool: 0, color: 0, width: 1 }) };
}

/// Shortest time between two pictures of the drawing. The hand may move 1000 times a second.
const STEP: Duration = Duration::from_millis(6);

// ---- what is drawn ----

type Point = (f32, f32);

struct Shape {
    tool: Tool,
    color: Color,
    width: f32,
    /// Where the hand went. What is not drawn by hand only needs the first and the last.
    points: Vec<Point>,
    /// Shift is held: straight, or as wide as high.
    even: bool,
}

impl Shape {
    fn new(kit: Kit, p: Point) -> Shape {
        let (tool, color, width) = (TOOLS[kit.tool].0, COLORS[kit.color].0, WIDTHS[kit.width].0);
        let (color, width) = if tool == Tool::Marker { (alpha(color, 0.4), width * 4.0) } else { (color, width) };
        Shape { tool, color, width, points: vec![p], even: false }
    }

    fn by_hand(&self) -> bool {
        matches!(self.tool, Tool::Pen | Tool::Marker)
    }

    fn go(&mut self, p: Point) {
        let n = self.points.len();
        // The last point goes with the hand until it is some way from the one before. More points would only show how
        // a hand trembles.
        let loose = n > 1 && (!self.by_hand() || far(self.points[n - 2], self.points[n - 1]) < 2.5);
        if loose {
            self.points[n - 1] = p;
        } else if self.points[n - 1] != p {
            self.points.push(p);
        }
    }

    /// The points as they are drawn; of a line drawn by hand only the `last` ones.
    fn line(&self, last: usize) -> Vec<Point> {
        let n = self.points.len();
        if self.by_hand() && !self.even {
            return self.points[n.saturating_sub(last)..].to_vec();
        }
        let (a, b) = (self.points[0], self.points[n - 1]);
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let d = match self.tool {
            _ if !self.even => (dx, dy),
            Tool::Square | Tool::Oval => {
                let side = dx.abs().max(dy.abs());
                (side.copysign(dx), side.copysign(dy))
            }
            // Steps of 45 degrees.
            _ => {
                let (sin, cos) = ((dy.atan2(dx) / FRAC_PI_4).round() * FRAC_PI_4).sin_cos();
                let long = dx * cos + dy * sin;
                (long * cos, long * sin)
            }
        };
        vec![a, (a.0 + d.0, a.1 + d.1)]
    }

    /// What it covers, or only what the `last` points of a line drawn by hand cover.
    fn area(&self, last: usize) -> Rect {
        let out = if self.tool == Tool::Arrow { head(self.width) } else { self.width } / 2.0 + 1.5; // with the soft edge
        self.line(last).into_iter().map(|(x, y)| rect(x, y, 0.0, 0.0)).reduce(join).unwrap_or_default().inset(-out)
    }

    fn draw(&self, c: &Canvas) {
        let line = self.line(usize::MAX);
        let ((ax, ay), (bx, by)) = (line[0], line[line.len() - 1]);
        let (w, ink) = (self.width, self.color);
        let r = rect(ax.min(bx), ay.min(by), (bx - ax).abs(), (by - ay).abs());
        match self.tool {
            // One stroke however often it crosses itself, so a see-through one has no darker spots.
            Tool::Pen | Tool::Marker | Tool::Line => {
                if let Ok(g) = path(c.gfx, &line, false) {
                    unsafe { c.rt.DrawGeometry(&g, c.ink(ink), w, &c.gfx.round) };
                }
            }
            Tool::Arrow => {
                let d = far((ax, ay), (bx, by)).max(0.1);
                // A short one is smaller as a whole, so that it is always an arrow.
                let w = w.min(d / 6.0);
                let (long, soft) = (head(w).min(d / 2.0), w * 0.3);
                let (ux, uy) = ((bx - ax) / d, (by - ay) / d);
                let at = |back: f32, side: f32| (bx - ux * back - uy * side, by - uy * back + ux * side);
                let ((x, y), side) = (at(long / 2.0, 0.0), long / 2.0 - soft);
                c.line(ax, ay, x, y, w, ink);
                if let Ok(g) = path(c.gfx, &[at(soft, 0.0), at(long - soft, side), at(long - soft, -side)], true) {
                    unsafe {
                        c.rt.FillGeometry(&g, c.ink(ink), None);
                        // Rounds the corners.
                        c.rt.DrawGeometry(&g, c.ink(ink), soft * 2.0, &c.gfx.round);
                    }
                }
            }
            Tool::Square => c.outline(r.inset(-w / 2.0), 3.0 + w, w, ink),
            Tool::Oval => {
                let middle = Vector2 { X: r.x + r.w / 2.0, Y: r.y + r.h / 2.0 };
                let e = D2D1_ELLIPSE { point: middle, radiusX: r.w / 2.0, radiusY: r.h / 2.0 };
                unsafe { c.rt.DrawEllipse(&e, c.ink(ink), w, None) };
            }
        }
    }
}

/// How long the head of an arrow is that is `w` thick. It is as wide as it is long.
fn head(w: f32) -> f32 {
    3.0 * w + 10.0
}

fn far(a: Point, b: Point) -> f32 {
    (a.0 - b.0).hypot(a.1 - b.1)
}

/// A closed shape with these corners, or a smooth line. That one passes in the middle between its points, which takes
/// out corners and trembling; a new last point only changes what lies between the last three.
pub fn path(gfx: &Gfx, p: &[Point], closed: bool) -> Result<ID2D1PathGeometry> {
    let at = |p: Point| Vector2 { X: p.0, Y: p.1 };
    unsafe {
        let g = gfx.d2d.CreatePathGeometry()?;
        let sink = g.Open()?;
        sink.BeginFigure(at(p[0]), if closed { D2D1_FIGURE_BEGIN_FILLED } else { D2D1_FIGURE_BEGIN_HOLLOW });
        for w in p[1..].windows(2) {
            if closed {
                sink.AddLine(at(w[0]));
            } else {
                let middle = at(((w[0].0 + w[1].0) / 2.0, (w[0].1 + w[1].1) / 2.0));
                sink.AddQuadraticBezier(&D2D1_QUADRATIC_BEZIER_SEGMENT { point1: at(w[0]), point2: middle });
            }
        }
        sink.AddLine(at(p[p.len() - 1]));
        sink.EndFigure(if closed { D2D1_FIGURE_END_CLOSED } else { D2D1_FIGURE_END_OPEN });
        sink.Close()?;
        Ok(g)
    }
}

/// The smallest box around both.
fn join(a: Rect, b: Rect) -> Rect {
    let (x, y) = (a.x.min(b.x), a.y.min(b.y));
    rect(x, y, (a.x + a.w).max(b.x + b.w) - x, (a.y + a.h).max(b.y + b.h) - y)
}

fn meet(a: Rect, b: Rect) -> bool {
    a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
}

/// Everything that was drawn. It knows nothing about windows.
#[derive(Default)]
struct Drawing {
    shapes: Vec<Shape>,
    /// How many shapes there were whenever everything was cleared, so that this can be taken back too.
    cuts: Vec<usize>,
    /// The last shape still goes with the hand.
    held: bool,
    /// What has to be painted again.
    dirty: Option<Rect>,
}

impl Drawing {
    fn seen(&self) -> &[Shape] {
        &self.shapes[self.cuts.last().map_or(0, |&n| n)..]
    }

    /// Where something can be seen.
    fn covered(&self) -> Option<Rect> {
        self.seen().iter().map(|s| s.area(usize::MAX)).reduce(join)
    }

    fn spoil(&mut self, r: Rect) {
        self.dirty = Some(self.dirty.map_or(r, |d| join(d, r)));
    }

    fn begin(&mut self, s: Shape) {
        self.spoil(s.area(1));
        self.shapes.push(s);
        self.held = true;
    }

    fn go(&mut self, p: Point, even: bool) {
        let Some(s) = self.shapes.last_mut().filter(|_| self.held) else { return };
        // ponytail: a box or an ellipse is painted again as a whole, 10 ms for one as big as a 4K screen. Paint only
        // its four sides if that is ever too slow.
        let last = if s.even == even { 3 } else { usize::MAX };
        let before = s.area(last);
        s.even = even;
        s.go(p);
        let after = s.area(last);
        self.spoil(join(before, after));
    }

    fn end(&mut self) {
        let held = std::mem::take(&mut self.held);
        // A click with something that has two ends leaves nothing behind.
        if held && self.shapes.last().is_some_and(|s| !s.by_hand() && far(s.points[0], s.points[s.points.len() - 1]) < 4.0) {
            self.undo();
        }
    }

    /// Something is there to be taken back.
    fn undoable(&self) -> bool {
        !self.shapes.is_empty()
    }

    fn undo(&mut self) {
        self.held = false;
        let r = if self.cuts.last() == Some(&self.shapes.len()) {
            self.cuts.pop();
            self.covered()
        } else {
            self.shapes.pop().map(|s| s.area(usize::MAX))
        };
        if let Some(r) = r {
            self.spoil(r);
        }
    }

    fn clear(&mut self) {
        self.held = false;
        if let Some(r) = self.covered() {
            self.cuts.push(self.shapes.len());
            self.spoil(r);
        }
    }

    /// ponytail: paints everything again that touches this part. Hundreds of long lines on the same spot would be felt;
    /// then keep a picture of the finished ones, for as much memory again.
    fn paint(&self, c: &Canvas, part: Rect) {
        for s in self.seen().iter().filter(|s| meet(s.area(usize::MAX), part)) {
            s.draw(c);
        }
    }
}

// ---- the windows ----

pub struct Ink {
    gfx: Rc<Gfx>,
    theme: Theme,
    /// The screen it is on, with what `win::screen` says about it.
    pub screen: isize,
    place: (RECT, RECT, f32),
    sheet: Window,
    /// The picture on it. `None` when all is over and only the bar still fades away.
    layer: Option<Layer>,
    hand: Window,
    /// The window that had the keyboard.
    before: HWND,
    /// The mouse belongs to the programs below; what is drawn stays.
    away: bool,
    drawing: Drawing,
    kit: Kit,
    /// Where the hand is.
    at: Point,
    painted: Instant,
    /// Number of the picture on the sheet, and what changed in it, in pixels.
    version: u64,
    part: RECT,
    bar: Bar,
}

/// The drawing as pixels, to lay it over the picture of a single program, where the capture does not see it.
pub struct Drawn<'a> {
    /// Premultiplied BGRA, not a copy. From one line to the next it is `stride` bytes.
    pub pixels: &'a [u8],
    pub stride: usize,
    pub width: i32,
    pub height: i32,
    /// Left upper corner on the desktop.
    pub x: i32,
    pub y: i32,
    /// Counts up with every change, over all drawings.
    pub version: u64,
    /// The only pixels that differ from the version before, `version - 1`.
    pub part: RECT,
}

impl Ink {
    /// `screen` is an HMONITOR, `front` the window the user is working in.
    pub fn open(gfx: Rc<Gfx>, screen: isize, front: HWND, cfg: &Config, status: &Status) -> Result<Ink> {
        let place = crate::win::screen(HMONITOR(screen as _));
        let (r, _, k) = place;
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        let through = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_TOOLWINDOW;
        let sheet = Window::new("VDEE drawing", WS_POPUP, through, r.left, r.top, 1, 1)?;
        // Without any picture of its own it costs nothing, and still gets the mouse everywhere.
        let empty = WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOPMOST | WS_EX_TOOLWINDOW;
        let hand = Window::new("VDEE drawing hand", WS_POPUP, empty, r.left, r.top, w, h)?;
        hand.set_pull(Some(IDC_CROSS));
        hand.set_all_keys(true);
        hand.set_calm_keys();
        for window in [&sheet, &hand] {
            window.set_scale(k);
        }
        let mut ink = Ink {
            bar: Bar::new(&gfx, &place, !animations(cfg), hand.hwnd)?,
            layer: Some(Layer::new(&gfx, w, h)?),
            gfx,
            theme: cfg.theme,
            screen,
            place,
            sheet,
            hand,
            before: front,
            away: false,
            drawing: Drawing::default(),
            kit: KIT.get(),
            at: (0.0, 0.0),
            painted: Instant::now() - STEP,
            version: 0,
            part: RECT::default(),
        };
        ink.drawing.dirty = Some(rect(0.0, 0.0, w as f32, h as f32));
        ink.paint();
        ink.bar.window.hide_from_capture(status.filmed);
        ink.bar.look(ink.away, ink.kit, &ink.drawing);
        ink.bar.arrive();
        ink.sheet.show(false);
        ink.hand.show(true);
        // The hand owns it, so it always stays above.
        ink.bar.window.show(false);
        Ok(ink)
    }

    /// True while the bar moves. The drawing itself never waits for a screen refresh: that would lose movements.
    pub fn tick(&mut self, status: &Status) -> bool {
        self.bar.window.hide_from_capture(status.filmed);
        if status.recording.is_none() {
            self.finish();
        }
        while let Some(i) = self.hand.next() {
            self.input(i);
        }
        while let Some(i) = self.bar.window.next() {
            if i == Input::Theme {
                self.look_at_screen();
            }
            if let Some(what) = self.bar.input(i, &self.place) {
                self.press(what);
            }
        }
        while self.sheet.next().is_some() {} // nothing it has to do
        self.paint();
        self.bar.look(self.away, self.kit, &self.drawing);
        self.bar.tick(&self.gfx, Palette::of(self.theme))
    }

    /// The bar is gone too; the owner drops all of it.
    pub fn closed(&self) -> bool {
        self.layer.is_none() && self.bar.show.now == 0.0
    }

    /// The shortcut again: takes the drawing up again or finishes it. False if that has happened already.
    pub fn switch(&mut self, front: HWND) -> bool {
        let there = self.layer.is_some();
        if there && self.away {
            self.take(front);
        } else {
            self.finish();
        }
        there
    }

    /// The window the user is working in, if Windows says that it is `front`: not the one that only takes the mouse.
    pub fn front(&self, front: HWND) -> HWND {
        if front == self.hand.hwnd { self.before } else { front }
    }

    /// `None` when nothing is drawn.
    pub fn picture(&self) -> Option<Drawn<'_>> {
        let l = self.layer.as_ref().filter(|_| !self.drawing.seen().is_empty())?;
        let (at, (pixels, stride)) = (self.place.0, l.pixels()?);
        Some(Drawn { pixels, stride, width: l.width, height: l.height, x: at.left, y: at.top, version: self.version, part: self.part })
    }

    fn input(&mut self, i: Input) {
        let shift = || held_mods() & SHIFT != 0;
        match i {
            Input::Down(x, y) => {
                self.at = (x, y);
                self.drawing.begin(Shape::new(self.kit, self.at));
                self.drawing.go(self.at, shift());
            }
            Input::Move(x, y) => {
                self.at = (x, y);
                self.drawing.go(self.at, shift());
            }
            Input::Up(x, y) => {
                self.drawing.go((x, y), shift());
                self.drawing.end();
            }
            Input::Key(16, _) | Input::KeyUp(16) => self.drawing.go(self.at, shift()),
            Input::Key(key, mods) => {
                let what = match (key, VIRTUAL_KEY(key as u16)) {
                    (0x31..=0x36, _) => Do::Tool(key as usize - 0x31),
                    (0x61..=0x66, _) => Do::Tool(key as usize - 0x61), // on the number pad
                    (_, VK_C) if mods == 0 => Do::Color((self.kit.color + 1) % COLORS.len()),
                    (_, VK_Z) if mods == CTRL => Do::Undo,
                    (_, VK_DELETE) => Do::Clear,
                    (_, VK_ESCAPE) => Do::Finish,
                    (_, VK_F4) if mods & ALT != 0 => Do::Finish,
                    _ => return,
                };
                self.press(what);
            }
            Input::Blur => self.drawing.end(),
            Input::Close => self.finish(),
            Input::Timer => unsafe {
                let _ = KillTimer(Some(self.hand.hwnd), 1);
            },
            Input::Paint | Input::Theme => self.look_at_screen(),
            _ => {}
        }
    }

    fn press(&mut self, what: Do) {
        match what {
            Do::Tool(i) => self.kit.tool = i,
            Do::Color(i) => self.kit.color = i,
            Do::Width(i) => self.kit.width = i,
            Do::Undo => return self.drawing.undo(),
            Do::Clear => return self.drawing.clear(),
            Do::Finish => return self.finish(),
            Do::Mouse if self.away => {}
            Do::Mouse => return self.let_go(),
        }
        KIT.set(self.kit);
        // Whoever picks a tool or a colour wants to draw.
        if self.away {
            self.take(unsafe { GetForegroundWindow() });
        }
    }

    /// Takes mouse and keyboard.
    fn take(&mut self, front: HWND) {
        (self.before, self.away) = (front, false);
        self.hand.show(true);
    }

    /// Gives mouse and keyboard back to the programs below.
    fn let_go(&mut self) {
        self.away = true;
        self.drawing.end();
        unsafe {
            if GetForegroundWindow() == self.hand.hwnd {
                let _ = SetForegroundWindow(self.before);
            }
            let _ = ShowWindow(self.hand.hwnd, SW_HIDE);
        }
    }

    /// Everything disappears, the bar a moment later than the rest.
    fn finish(&mut self) {
        if self.layer.take().is_some() {
            self.let_go();
            self.bar.show.to = 0.0;
            let _ = unsafe { ShowWindow(self.sheet.hwnd, SW_HIDE) };
        }
    }

    /// A drawing for a screen of another size or scale would be in the wrong place.
    fn look_at_screen(&mut self) {
        if screen(HMONITOR(self.screen as _)) != self.place {
            self.finish();
        }
    }

    /// Brings the sheet up to date.
    fn paint(&mut self) {
        let (Some(part), Some(l)) = (self.drawing.dirty, &self.layer) else { return };
        if self.painted.elapsed() < STEP {
            // The next movement brings it, or the timer if none comes.
            unsafe { SetTimer(Some(self.hand.hwnd), 1, 1, None) };
            return;
        }
        let (r, _, k) = self.place;
        if l.draw_part(&self.gfx, &self.sheet, r.left, r.top, part, |c| self.drawing.paint(c, part)).is_err() {
            return self.finish(); // the screen is locked, or there is no memory for it
        }
        let px = |v: f32, max: i32| (v as i32).clamp(0, max);
        self.part = RECT {
            left: px((part.x * k).floor(), l.width),
            top: px((part.y * k).floor(), l.height),
            right: px(((part.x + part.w) * k).ceil(), l.width),
            bottom: px(((part.y + part.h) * k).ceil(), l.height),
        };
        static PICTURES: AtomicU64 = AtomicU64::new(0);
        self.version = PICTURES.fetch_add(1, Relaxed) + 1;
        (self.drawing.dirty, self.painted) = (None, Instant::now());
    }
}

// ---- the bar ----

const HIGH: f32 = 44.0;
/// Room for its shadow, and above it for the name of a button.
const PAD: f32 = 14.0;
const NAMES: f32 = 34.0;
/// The left end, for dragging it.
const GRIP: f32 = 25.0;

const NAME: Style = style(12.5, 600);

/// What a button does.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Do {
    Tool(usize),
    Color(usize),
    Width(usize),
    Undo,
    Clear,
    /// Give the mouse to the programs below, or take it again.
    Mouse,
    Finish,
}

struct Button {
    does: Do,
    /// Its middle, and how far to both sides it can be hit.
    x: f32,
    half: f32,
    /// 0..1: the mouse is on it; it is what is being used (Undo and Clear: they would do something).
    hot: Glide,
    on: Glide,
}

struct Bar {
    window: Window,
    layer: Layer,
    /// Left upper corner of the picture on the desktop, in pixels.
    at: (i32, i32),
    buttons: Vec<Button>,
    /// Thin lines between the groups.
    gaps: Vec<f32>,
    wide: f32,
    hover: Option<usize>,
    pressed: Option<usize>,
    /// Where it is held while it is dragged.
    grab: Option<Point>,
    show: Glide,
    calm: bool,
    /// Must be drawn although nothing moves.
    stale: bool,
    moving: bool,
    last: Instant,
}

/// The buttons from left to right, the lines between the groups, and how wide all of it is.
fn buttons() -> (Vec<Button>, Vec<f32>, f32) {
    let groups: [(f32, Vec<Do>); 5] = [
        (34.0, (0..TOOLS.len()).map(Do::Tool).collect()),
        (26.0, (0..COLORS.len()).map(Do::Color).collect()),
        (28.0, (0..WIDTHS.len()).map(Do::Width).collect()),
        (34.0, vec![Do::Undo, Do::Clear]),
        (34.0, vec![Do::Mouse, Do::Finish]),
    ];
    let (mut all, mut gaps, mut x) = (vec![], vec![], GRIP);
    for (wide, group) in groups {
        if !all.is_empty() {
            gaps.push(x + 6.5);
            x += 13.0;
        }
        for does in group {
            all.push(Button { does, x: x + wide / 2.0, half: wide / 2.0, hot: Glide::at(0.0), on: Glide::at(0.0) });
            x += wide;
        }
    }
    (all, gaps, x + 5.0)
}

impl Bar {
    /// In the middle of the lower edge of the screen. `owner` stays below it.
    fn new(gfx: &Gfx, &(all, work, k): &(RECT, RECT, f32), calm: bool, owner: HWND) -> Result<Bar> {
        let (buttons, gaps, wide) = buttons();
        let (w, h) = (wide + 2.0 * PAD, NAMES + HIGH + 2.0 * PAD);
        // A very narrow screen gets a smaller one.
        let k = k.min((all.right - all.left) as f32 / w);
        let layer = Layer::new(gfx, (w * k).ceil() as i32, (h * k).ceil() as i32)?;
        let at = ((work.left + work.right - layer.width) / 2, work.bottom - layer.height - (6.0 * k) as i32);
        let ex = WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_TOOLWINDOW;
        let window = Window::new("VDEE drawing tools", WS_POPUP, ex, at.0, at.1, 1, 1)?;
        window.set_scale(k);
        unsafe { SetWindowLongPtrW(window.hwnd, GWLP_HWNDPARENT, owner.0 as isize) };
        Ok(Bar {
            window,
            layer,
            at,
            buttons,
            gaps,
            wide,
            hover: None,
            pressed: None,
            grab: None,
            show: Glide { now: 0.0, to: 1.0 },
            calm,
            stale: true,
            moving: false,
            last: Instant::now(),
        })
    }

    /// Takes over what the buttons have to show.
    fn look(&mut self, away: bool, kit: Kit, drawing: &Drawing) {
        for b in &mut self.buttons {
            b.on.to = match b.does {
                Do::Tool(i) => !away && i == kit.tool,
                Do::Color(i) => i == kit.color,
                Do::Width(i) => i == kit.width,
                Do::Undo => drawing.undoable(),
                Do::Clear => !drawing.seen().is_empty(),
                Do::Mouse => away,
                Do::Finish => false,
            } as i32 as f32;
        }
    }

    /// At the start nothing has to glide to its place.
    fn arrive(&mut self) {
        self.buttons.iter_mut().for_each(|b| b.on.now = b.on.to);
    }

    fn input(&mut self, i: Input, place: &(RECT, RECT, f32)) -> Option<Do> {
        match i {
            Input::Move(x, y) => match self.grab {
                Some(from) => self.drag(x - from.0, y - from.1, &place.0),
                None => self.point(x, y),
            },
            Input::Leave => self.hover = None,
            Input::Down(x, y) => {
                self.point(x, y);
                self.pressed = self.hover;
                self.grab = self.hover.is_none().then_some((x, y));
            }
            Input::Up(x, y) => {
                self.grab = None;
                self.point(x, y);
                return self.pressed.take().filter(|&i| self.hover == Some(i)).map(|i| self.buttons[i].does);
            }
            Input::Paint | Input::Theme => self.stale = true,
            _ => {}
        }
        None
    }

    fn point(&mut self, x: f32, y: f32) {
        let (x, y) = (x - PAD, y - PAD - NAMES);
        self.hover = self.buttons.iter().position(|b| (x - b.x).abs() < b.half && (0.0..HIGH).contains(&y));
        self.window.set_hand(self.hover.is_some());
        self.window.set_pull((x < GRIP).then_some(IDC_SIZEALL));
    }

    /// All of it stays on the screen.
    fn drag(&mut self, dx: f32, dy: f32, screen: &RECT) {
        let k = self.window.scale();
        let keep = |v: f32, low: i32, high: i32| (v as i32).min(high).max(low);
        self.at.0 = keep(self.at.0 as f32 + dx * k, screen.left, screen.right - self.layer.width);
        self.at.1 = keep(self.at.1 as f32 + dy * k, screen.top, screen.bottom - self.layer.height);
        unsafe {
            let _ = SetWindowPos(self.window.hwnd, None, self.at.0, self.at.1, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }

    /// True while something moves.
    fn tick(&mut self, gfx: &Gfx, pal: &Palette) -> bool {
        let now = Instant::now();
        if self.moving && now - self.last < PACE {
            return true;
        }
        let dt = if self.calm { 10.0 } else { (now - self.last).as_secs_f32().min(0.034) };
        self.last = now;
        self.moving = self.show.step(dt, 16.0);
        for (i, b) in self.buttons.iter_mut().enumerate() {
            b.hot.to = (self.hover == Some(i)) as i32 as f32;
            self.moving |= b.hot.step(dt, 18.0) | b.on.step(dt, 18.0);
        }
        if self.moving || std::mem::take(&mut self.stale) {
            let _ = self.layer.draw(gfx, &self.window, self.at.0, self.at.1, |c| self.draw(c, pal));
        }
        self.moving
    }

    fn draw(&self, c: &Canvas, pal: &Palette) {
        let a = self.show.now;
        let r = rect(PAD, PAD + NAMES + 10.0 * (1.0 - a), self.wide, HIGH);
        let mid = r.y + HIGH / 2.0;
        plate(c, pal, r, HIGH / 2.0, a);
        for i in 0..6 {
            c.circle(r.x + 13.0 + (i % 2) as f32 * 5.0, mid - 5.0 + (i / 2) as f32 * 5.0, 1.3, alpha(pal.muted, 0.6 * a));
        }
        for x in &self.gaps {
            c.line(r.x + x, mid - 9.0, r.x + x, mid + 9.0, 1.0, alpha(pal.text, 0.13 * a));
        }
        for b in &self.buttons {
            let (x, hot, on) = (r.x + b.x, b.hot.now, b.on.now);
            let back = |on: f32| {
                c.circle(x, mid, 16.0, alpha(pal.raised, hot * (1.0 - on) * a));
                c.circle(x, mid, 16.0, alpha(pal.accent, 0.18 * on * a));
                alpha(mix(mix(pal.muted, pal.text, 0.5 + 0.5 * hot), pal.accent, on), a)
            };
            let icon = |icon: Icon, ink: Color| c.icon(icon, x, mid, 20.0, 1.7, ink);
            match b.does {
                Do::Color(i) => {
                    c.circle(x, mid, 7.5 + hot, alpha(COLORS[i].0, a));
                    // Or white would not be seen on white, and black not on black.
                    c.ring(x, mid, 7.0 + hot, 1.0, alpha(mix(pal.line, pal.text, 0.15), a));
                    c.ring(x, mid, 11.0, 2.0, alpha(pal.accent, on * a));
                }
                Do::Width(i) => {
                    let ink = back(on);
                    c.circle(x, mid, WIDTHS[i].1, ink);
                }
                Do::Tool(i) => icon(TOOLS[i].1, back(on)),
                Do::Mouse => icon(Icon::Pointer, back(on)),
                Do::Undo => icon(Icon::Undo, alpha(back(0.0), 0.35 + 0.65 * on)),
                Do::Clear => icon(Icon::Trash, alpha(back(0.0), 0.35 + 0.65 * on)),
                Do::Finish => icon(Icon::Close, back(0.0)),
            }
        }
        for b in self.buttons.iter().filter(|b| b.hot.now > 0.01) {
            let (a, text) = (a * b.hot.now, b.does.name());
            let w = c.gfx.measure(text, NAME, 300.0).0 + 24.0;
            let left = (b.x - w / 2.0).clamp(0.0, r.w - w); // the last one would stick out
            let n = rect(r.x + left, r.y - 32.0 + 5.0 * (1.0 - b.hot.now), w, 26.0);
            plate(c, pal, n, 13.0, a);
            c.text(text, rect(n.x, n.y - 0.5, n.w, n.h), NAME.center(), alpha(pal.text, a));
        }
    }
}

impl Do {
    fn name(self) -> &'static str {
        match self {
            Do::Tool(i) => TOOLS[i].2,
            Do::Color(i) => COLORS[i].1,
            Do::Width(i) => WIDTHS[i].2,
            Do::Undo => "Undo  ·  Ctrl + Z",
            Do::Clear => "Clear all  ·  Del",
            Do::Mouse => "Use the mouse",
            Do::Finish => "Finish  ·  Esc",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Something to draw on that is never on the screen.
    struct Paper {
        gfx: Gfx,
        window: Window,
        layer: Layer,
    }

    impl Paper {
        fn new(w: i32, h: i32, scale: f32) -> Paper {
            let gfx = Gfx::new().unwrap();
            let window = Window::new("test", WS_POPUP, WS_EX_LAYERED, 0, 0, 1, 1).unwrap();
            window.set_scale(scale);
            let layer = Layer::new(&gfx, w, h).unwrap();
            let p = Paper { gfx, window, layer };
            p.whole(&Drawing::default());
            p
        }
        fn part(&self, d: &Drawing, part: Rect) {
            self.layer.draw_part(&self.gfx, &self.window, 0, 0, part, |c| d.paint(c, part)).unwrap();
        }
        fn whole(&self, d: &Drawing) {
            self.part(d, rect(0.0, 0.0, 1e4, 1e4));
        }
        /// How solid every pixel is.
        fn alpha(&self) -> Vec<u8> {
            let (all, stride) = self.layer.pixels().unwrap();
            all.chunks(stride).flat_map(|line| line[..self.layer.width as usize * 4].chunks(4).map(|p| p[3])).collect()
        }
    }

    fn drawn(tool: usize, width: usize, points: &[Point], even: bool) -> Drawing {
        let mut d = Drawing::default();
        d.begin(Shape::new(Kit { tool, color: 0, width }, points[0]));
        points[1..].iter().for_each(|&p| d.go(p, even));
        d.end();
        d
    }

    /// A lively hand: loops, corners, and now and then it hardly moves.
    fn scrawl(seed: f32) -> Vec<Point> {
        let x = |t: f32| 270.0 + 180.0 * (t * 0.9 + seed).sin() + 40.0 * (t * 5.0).cos();
        let y = |t: f32| 190.0 + 130.0 * (t * 1.3 + seed).cos() + 25.0 * (t * 7.0).sin();
        (0..70).map(|i| i as f32 * if i % 9 < 5 { 0.05 } else { 0.06 }).map(|t| (x(t), y(t))).collect()
    }

    #[test]
    fn painting_what_changed_is_enough() {
        let (parts, whole) = (Paper::new(700, 480, 1.25), Paper::new(700, 480, 1.25));
        let mut d = Drawing::default();
        let same = |d: &mut Drawing, what: &str| {
            if let Some(r) = d.dirty.take() {
                parts.part(d, r);
            }
            whole.whole(d);
            assert!(parts.layer.pixels() == whole.layer.pixels(), "{what}");
            assert!(parts.alpha().iter().any(|&a| a > 0) || d.seen().is_empty());
        };
        for i in 0..TOOLS.len() * 2 {
            let (hand, what) = (scrawl(i as f32), format!("{:?} {i}", TOOLS[i % 6].0));
            d.begin(Shape::new(Kit { tool: i % 6, color: i % 6, width: i % 3 }, hand[0]));
            for (n, &p) in hand.iter().enumerate() {
                // Shift for a moment on the way, and with every second one at the end.
                d.go(p, (30..40).contains(&n) || (n > 60 && i % 2 == 0));
                if n % 3 > 0 {
                    let r = d.dirty.take().unwrap();
                    parts.part(&d, r);
                }
            }
            same(&mut d, &what);
            d.end();
        }
        d.undo();
        same(&mut d, "undo");
        d.clear();
        same(&mut d, "clear");
        assert!(parts.alpha().iter().all(|&a| a == 0));
        d.undo();
        same(&mut d, "undo clear");
        assert_eq!(d.seen().len(), TOOLS.len() * 2 - 1);
    }

    #[test]
    fn undo_goes_back_step_by_step() {
        let mut d = Drawing::default();
        let line = |d: &mut Drawing| {
            d.begin(Shape::new(Kit { tool: 5, color: 0, width: 0 }, (0.0, 0.0)));
            d.go((50.0, 50.0), false);
            d.end();
        };
        line(&mut d);
        line(&mut d);
        d.clear();
        d.clear(); // nothing to clear any more
        line(&mut d);
        let left: Vec<usize> = (0..5).map(|_| (d.undo(), d.seen().len()).1).collect();
        assert_eq!((left, d.undoable()), (vec![0, 2, 1, 0, 0], false));
        // Taken back while it still goes with the hand: the rest of the movement is nothing any more.
        line(&mut d);
        d.begin(Shape::new(Kit { tool: 0, color: 0, width: 0 }, (9.0, 9.0)));
        d.undo();
        d.go((80.0, 9.0), false);
        d.end();
        assert_eq!(d.seen().len(), 1);
        // A click makes a dot with the pen and nothing with the box.
        assert_eq!([0, 1, 2, 3, 4, 5].map(|tool| drawn(tool, 0, &[(5.0, 5.0), (6.0, 5.0)], false).seen().len()), [1, 1, 0, 0, 0, 0]);
    }

    #[test]
    fn the_highlighter_has_no_darker_spots() {
        let p = Paper::new(700, 500, 1.0);
        let d = drawn(1, 2, &scrawl(0.0), false);
        assert!(d.shapes[0].points.len() > 40);
        p.whole(&d);
        let (most, solid) = (p.alpha().into_iter().max().unwrap(), 0.4 * 255.0);
        assert!((most as f32 - solid).abs() <= 1.0, "{most}");
        // A click with it is a dot, not two on top of each other.
        p.whole(&drawn(1, 0, &[(50.0, 50.0)], false));
        assert_eq!(p.alpha()[50 * 700 + 50], most);
    }

    #[test]
    fn arrows_end_at_the_pointer() {
        let p = Paper::new(500, 500, 1.0);
        for i in 0..24 {
            let (sin, cos) = (i as f32 * 0.27).sin_cos();
            for (long, width) in [(200.0, 0), (200.0, 1), (200.0, 2), (30.0, 2), (12.0, 1)] {
                let to = |d: f32| (250.0 + cos * d, 250.0 + sin * d);
                p.whole(&drawn(2, width, &[to(0.0), to(long)], false));
                let a = p.alpha();
                let at = |(x, y): Point| a[y as usize * 500 + x as usize];
                let (tip, beyond) = (at(to(long - 2.5)), at(to(long + 1.5)));
                assert!(tip > 100 && beyond == 0, "{long} {width}: {tip} {beyond}");
                assert!(at(to(long * 0.4)) > 100, "no shaft");
            }
        }
    }

    #[test]
    fn shapes_stay_inside_their_area() {
        let p = Paper::new(520, 420, 1.0);
        for i in 0..90 {
            let hand: Vec<Point> = scrawl(i as f32).into_iter().step_by(1 + i % 7).collect();
            let d = drawn(i % 6, i / 6 % 3, &hand[..hand.len() - i % 10], i % 4 == 0);
            p.whole(&d);
            let Some(r) = d.covered() else { continue }; // both ends in the same place
            for (n, a) in p.alpha().into_iter().enumerate() {
                let (x, y) = ((n % 520) as f32 + 0.5, (n / 520) as f32 + 0.5);
                assert!(a == 0 || r.has(x, y), "{:?} {x} {y} not in {r:?}", d.shapes[0].tool);
            }
        }
    }

    #[test]
    fn lines_have_no_corners() {
        // A hand that changes its direction by 90 degrees at every point.
        let zigzag: Vec<Point> = (0..20).map(|i| (i as f32 * 20.0, (i % 2) as f32 * 20.0)).collect();
        let gfx = Gfx::new().unwrap();
        let g = path(&gfx, &zigzag, false).unwrap();
        let along = |long: f32| unsafe {
            let (mut p, mut to) = Default::default();
            g.ComputePointAtLength(long, None, 0.01, Some(&mut p), Some(&mut to)).unwrap();
            (p, to)
        };
        let ends = (along(0.0).0, along(1e6).0);
        assert_eq!((ends.0.X, ends.0.Y, ends.1.X, ends.1.Y), (0.0, 0.0, 380.0, 20.0));
        let turns = (0..700).map(|i| (along(i as f32 * 0.5).1, along(i as f32 * 0.5 + 0.5).1)).map(|(a, b)| (a.X * b.Y - a.Y * b.X).abs());
        assert!(turns.fold(0.0, f32::max) < 0.2);
    }

    #[test]
    fn shift_makes_even_shapes() {
        let end = |tool: usize, to: Point| drawn(tool, 0, &[(100.0, 100.0), to], true).shapes[0].line(9)[1];
        assert_eq!(end(3, (150.0, 80.0)), (150.0, 50.0));
        assert_eq!(end(4, (90.0, 170.0)), (30.0, 170.0));
        let near = |a: Point, b: Point| assert!(far(a, b) < 0.01, "{a:?} {b:?}");
        near(end(5, (200.0, 108.0)), (200.0, 100.0));
        near(end(2, (97.0, 10.0)), (100.0, 10.0));
        near(end(0, (160.0, 140.0)), (150.0, 150.0));
        // Letting go of it brings the line back as it was drawn.
        let mut d = Drawing::default();
        d.begin(Shape::new(Kit { tool: 0, color: 0, width: 0 }, (0.0, 0.0)));
        for p in [(30.0, 40.0), (60.0, 0.0), (90.0, 40.0)] {
            d.go(p, false);
        }
        d.go((90.0, 41.0), true);
        assert_eq!(d.shapes[0].line(9).len(), 2);
        d.go((90.0, 42.0), false);
        assert_eq!(d.shapes[0].line(9).len(), 5);
    }
}
