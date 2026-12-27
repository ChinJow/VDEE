//! The settings window: pages as a chain of nodes on the left, one calm surface with the rows on the right.
//!
//! Every pass walks through the page once, from top to bottom. Without a canvas it answers one input, with a
//! canvas it draws. So each row is written down in exactly one place.

use crate::app::{Action, Actions, Page};
use crate::config::*;
use crate::engine::{free_space, replay_bytes_per_second};
use crate::gfx::*;
use crate::studio::Studio;
use crate::win::{Input, Window, centre, copy, held_mods, screen};
use crate::{logo, share};
use board::Board;
pub use board::Steps;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::{D2D_RECT_F, D2D_SIZE_F, D2D_SIZE_U};
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Memory::*;
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, Interface, PCWSTR, Result};

mod board;

const WIDTH: f32 = 940.0;
const HEIGHT: f32 = 660.0;
/// The same for the Studio page, as far as the screen has room.
const STUDIO: (f32, f32) = (1360.0, 860.0);
/// The chain of pages: centre line of its nodes, and where the surface next to it begins.
const CHAIN: f32 = 44.0;
const SIDE: f32 = 208.0;
/// Space around the surface.
const EDGE: f32 = 8.0;
/// The title on top of a page stays; everything below this line scrolls.
const HEAD: f32 = 92.0;
const PAD: f32 = 32.0;
/// All controls stand in one column of this width.
const COLUMN: f32 = 320.0;
const TALL: f32 = 36.0;
const GAP: f32 = 20.0;
/// Where there is less room than this, controls take the whole width and stand closer together.
const SLIM: f32 = 400.0;

pub const TITLE: Style = style(24.0, 600);
const LABEL: Style = style(14.0, 600);
const HINT: Style = style(12.5, 400).wrap();
pub const PLAIN: Style = style(13.0, 400);
pub const STRONG: Style = style(13.0, 600);

/// Text and icons lying on the blue-lilac gradient.
pub const ON_BLEND: Color = rgb(0x12152A);
pub const WHITE: Color = rgb(0xFFFFFF);

/// In the order of `Page`.
const PAGES: [(Page, &str, Icon); 8] = [
    (Page::Video, "Video", Icon::Camera),
    (Page::Studio, "Studio", Icon::Layers),
    (Page::Replay, "Replay", Icon::Replay),
    (Page::Sound, "Sound", Icon::Speaker),
    (Page::Shortcuts, "Shortcuts", Icon::Keys),
    (Page::Folders, "Folders", Icon::Folder),
    (Page::Webhook, "Webhook", Icon::Send),
    (Page::General, "General", Icon::Gear),
];

/// What the sliders stop at.
const MBPS: [u32; 150] = steps(1, 1);
const PERCENT: [u32; 41] = steps(0, 5);
const LIMITS: [u32; 100] = steps(5, 5);
const LENGTHS: [u32; 14] = [15, 30, 45, 60, 90, 120, 180, 240, 300, 420, 600, 780, 900, 1200];
const ROOM: [u32; 13] = [1, 2, 3, 4, 5, 10, 15, 20, 30, 40, 50, 75, 100];

const fn steps<const N: usize>(from: u32, by: u32) -> [u32; N] {
    let (mut a, mut i) = ([0; N], 0);
    while i < N {
        a[i] = from + by * i as u32;
        i += 1;
    }
    a
}

/// An old page leaves in this many seconds, then the new one arrives.
const LEAVE: f32 = 0.07;
const ARRIVE: f32 = 0.24;

/// How close counts as arrived, for shares (0..1) and for positions. Nobody sees less than a third of a unit.
const NEAR: f32 = 0.004;
const CLOSE_BY: f32 = 0.3;

/// Typing and arrow keys count as finished after this long.
const PAUSE: Duration = Duration::from_millis(400);
const SHAPES: [(Shape, &str); 3] = [(Shape::Screen, "Like the screen"), (Shape::Upright, "9:16"), (Shape::Square, "1:1")];

pub struct Settings {
    gfx: Rc<Gfx>,
    cfg: Config,
    studio: Studio,
    /// What the rest of the program already knows.
    sent: Config,
    known: Studio,
    s: State,
    target: Option<ID2D1HwndRenderTarget>,
    closed: bool,
    last: Instant,
}

/// A folder and the free bytes on its drive.
type Room = (PathBuf, Option<u64>);

/// Everything the window remembers besides the settings themselves.
struct State {
    win: Window,
    out: Actions,
    mics: Vec<(String, String)>,
    page: Page,
    old: Page,
    /// Seconds since the page changed and since the window opened.
    turned: f32,
    age: f32,
    /// Moving values, by control and part.
    glides: HashMap<(&'static str, u8), Glide>,
    dark: Glide,
    scroll: Glide,
    /// Furthest scroll position.
    depth: f32,
    mouse: Option<(f32, f32)>,
    hand: bool,
    beam: bool,
    /// The control that holds the mouse button, and the one that gets the keys.
    down: Option<&'static str>,
    focus: Option<&'static str>,
    /// The focus came by keyboard: show it and bring it into view.
    ring: bool,
    reveal: bool,
    order: Vec<&'static str>,
    edit: Edit,
    /// The text field that had the focus last.
    writing: Option<&'static str>,
    /// Where the caret goes (pixels: x, y, height) and whether Windows shows one for us at the moment.
    caret: Option<(i32, i32, i32)>,
    has_caret: bool,
    /// The finished logo and the scale it was made for.
    logo: Option<(f32, ID2D1Bitmap)>,
    /// The webhook address is shown in full.
    unmasked: bool,
    /// The shortcut that is being recorded, the modifiers held so far and why the last try was refused.
    waiting: Option<&'static str>,
    held: u32,
    refused: Option<&'static str>,
    taken: Vec<&'static str>,
    menu: Option<Menu>,
    picked: Option<usize>,
    /// The slider for an own size limit was opened.
    own_limit: bool,
    test: Test,
    /// Free bytes on the drives of the videos and the temporary folder, once Windows has answered. `Some(None)`: no such drive.
    free: [Option<Option<u64>>; 2],
    /// Pixels of the screen this window is on.
    screen: (u32, u32),
    board: Board,
    /// Folders and files chosen in Windows' own dialog, which runs on its own thread so that nothing here waits for it.
    folders: (Sender<(&'static str, PathBuf)>, Receiver<(&'static str, PathBuf)>),
    /// Answers for `free`.
    rooms: (Sender<Room>, Receiver<Room>),
    /// A change is still being made; tell the others about it after this moment.
    pause: Option<Instant>,
    /// Movement is switched off, here or in Windows.
    still: bool,
    dirty: bool,
    closing: bool,
}

/// The text field that has the focus. Positions count UTF-16 units, as DirectWrite does.
struct Edit {
    caret: usize,
    from: usize,
    scroll: f32,
}

struct Menu {
    field: Rect,
    items: Vec<String>,
    chosen: usize,
    at: usize,
}

enum Test {
    Idle,
    Running,
    Done(std::result::Result<(), String>),
}

impl Settings {
    /// `mics`: (device id, name)
    pub fn open(gfx: Rc<Gfx>, cfg: &Config, studio: &Studio, page: Page, mics: Vec<(String, String)>, out: Actions, steps: Steps) -> Result<Settings> {
        let (x, y, w, h) = if page == Page::Studio { centre(STUDIO.0, STUDIO.1) } else { centre(WIDTH, HEIGHT) };
        let style = WS_POPUP | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
        let win = Window::new("VDEE settings", style, WS_EX_APPWINDOW, x, y, w, h)?;
        win.set_caption(56.0, 100.0);
        let s = State {
            win,
            out,
            mics,
            page,
            old: page,
            turned: LEAVE,
            age: 0.0,
            glides: HashMap::new(),
            dark: Glide::at(Palette::of(cfg.theme).dark as u8 as f32),
            scroll: Glide::at(0.0),
            depth: 0.0,
            mouse: None,
            hand: false,
            beam: false,
            down: None,
            focus: None,
            ring: false,
            reveal: false,
            order: Vec::new(),
            edit: Edit { caret: 0, from: 0, scroll: 0.0 },
            writing: None,
            caret: None,
            has_caret: false,
            logo: None,
            unmasked: false,
            waiting: None,
            held: 0,
            refused: None,
            taken: Vec::new(),
            menu: None,
            picked: None,
            own_limit: ![10, 50, 100].contains(&cfg.share_limit_mb),
            test: Test::Idle,
            free: [None; 2],
            screen: (1920, 1080),
            board: Board::new(steps),
            folders: channel(),
            rooms: channel(),
            pause: None,
            still: false,
            dirty: true,
            closing: false,
        };
        let (studio, known) = (studio.clone(), studio.clone());
        let mut me = Settings { gfx, cfg: cfg.clone(), studio, sent: cfg.clone(), known, s, target: None, closed: false, last: Instant::now() };
        me.s.look_around(cfg);
        me.restyle();
        let hwnd = me.s.win.hwnd;
        let attribute = |what, value: i32| unsafe {
            let _ = DwmSetWindowAttribute(hwnd, what, &value as *const i32 as _, 4);
        };
        attribute(DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND.0);
        // Windows only gives a shadow to windows with a frame; one pixel of it is enough.
        unsafe {
            let _ = DwmExtendFrameIntoClientArea(hwnd, &MARGINS { cyBottomHeight: 1, ..Default::default() });
        }
        me.arrange();
        // Shown only once the first picture is in it, so it never flashes empty.
        cloak(hwnd, true);
        me.s.win.show(true);
        me.draw();
        cloak(hwnd, false);
        Ok(me)
    }

    /// Handles queued input, moves animations on, draws if needed. True while it still needs frames.
    pub fn tick(&mut self) -> bool {
        let away = unsafe { IsIconic(self.s.win.hwnd) }.as_bool();
        self.s.dirty |= self.s.board.look(away);
        let mut moved = false;
        while let Some(i) = self.s.win.next() {
            moved |= matches!(i, Input::Move(..));
            self.input(i);
            if self.closed {
                return false;
            }
        }
        while let Ok((id, path)) = self.s.folders.1.try_recv() {
            match id {
                "videos" => self.cfg.videos = path,
                "temp" => self.cfg.temp = path,
                _ => self.s.board.chose(id, path, &mut self.studio),
            }
            self.s.dirty = true;
        }
        while let Ok(room) = self.s.rooms.1.try_recv() {
            self.s.learn(room, &self.cfg);
        }
        // Minimised, the drawing waits until the window comes back.
        if self.s.dirty && !away {
            self.draw();
        }
        self.tell();
        // A mouse speaks up to a thousand times a second: until the next picture of the screen it can wait.
        (self.s.dirty || moved) && !away
    }

    /// Already open: bring to front and switch page.
    pub fn go(&mut self, page: Page) {
        self.s.turn_to(page);
        self.s.look_around(&self.cfg);
        unsafe {
            if IsIconic(self.s.win.hwnd).as_bool() {
                let _ = ShowWindow(self.s.win.hwnd, SW_RESTORE);
            }
        }
        self.arrange();
        self.s.win.show(true);
    }

    pub fn closed(&self) -> bool {
        self.closed
    }

    /// What can be taken back on the Studio page, for the next time.
    pub fn steps(&mut self) -> Steps {
        std::mem::take(&mut self.s.board.steps)
    }

    /// Something outside changed the settings (e.g. mic toggled in the menu).
    pub fn sync(&mut self, cfg: &Config) {
        if *cfg == self.sent {
            return;
        }
        // What is being typed right now stays; everything else is taken over.
        let (mine, known, new) = (self.cfg.to_text(), self.sent.to_text(), cfg.to_text());
        let merged: Vec<_> =
            mine.lines().zip(known.lines()).zip(new.lines()).map(|((m, k), n)| if m == k { n } else { m }).collect();
        let scene = std::mem::replace(&mut self.cfg, Config::from_text(&merged.join("\n"))).scene;
        if self.cfg.scene != scene {
            self.turned();
        }
        self.sent = cfg.clone();
        self.restyle();
        self.s.dirty = true;
    }

    /// A shortcut has counted something. Whatever is being changed here at this moment stays.
    pub fn sync_studio(&mut self, studio: &Studio) {
        if self.studio == self.known {
            self.studio = studio.clone();
        } else {
            let (mine, new) = (self.studio.scenes.iter_mut(), &studio.scenes);
            let pairs = mine.zip(new).flat_map(|(m, n)| m.things.iter_mut().zip(&n.things));
            pairs.filter(|(m, n)| m.counts() && n.counts()).for_each(|(m, n)| m.item.amount = n.item.amount);
        }
        self.known = studio.clone();
        self.s.dirty = true;
    }

    /// Another scene is in use, and not by a click on this page. What is being typed belongs to the one before.
    fn turned(&mut self) {
        self.s.board.turned(self.studio.scene(self.cfg.scene));
        if self.s.focus == self.s.writing {
            (self.s.focus, self.s.pause) = (None, None);
        }
    }

    /// The preview shows something that reacts to keys.
    pub fn listens(&self) -> bool {
        self.s.board.shows() && self.studio.scene(self.cfg.scene).listens()
    }

    /// The address of a web page is being typed.
    fn addressing(&self) -> bool {
        self.s.focus.is_some() && self.s.focus == self.s.writing && self.s.board.page(self.studio.scene(self.cfg.scene))
    }

    /// Shortcuts another program already owns, as names of Config fields ("key_menu", ...).
    pub fn shortcuts_taken(&mut self, taken: &[&'static str]) {
        self.s.taken = taken.to_vec();
        self.s.dirty = true;
    }

    pub fn webhook_tested(&mut self, result: std::result::Result<(), String>) {
        self.s.test = Test::Done(result);
        self.s.dirty = true;
    }

    /// Passes finished changes on. A slider that is still held or a word being typed has to wait.
    fn tell(&mut self) {
        let same = self.cfg == self.sent;
        if self.s.down.is_some() || self.s.pause.is_some_and(|t| Instant::now() < t) || same && self.studio == self.known || self.addressing() {
            return;
        }
        self.s.pause = None;
        if self.studio != self.known {
            self.s.board.done(std::mem::replace(&mut self.known, self.studio.clone()), self.sent.scene);
            self.s.out.borrow_mut().push_back(Action::ChangedStudio(Box::new(self.studio.clone()), self.cfg.scene));
        }
        if same {
            return;
        }
        if (&self.cfg.videos, &self.cfg.temp) != (&self.sent.videos, &self.sent.temp) {
            self.s.look_around(&self.cfg);
        }
        self.sent = self.cfg.clone();
        self.s.out.borrow_mut().push_back(Action::Changed(Box::new(self.cfg.clone())));
        self.restyle();
    }

    /// Undo or redo, if the Studio page asked for it.
    fn step(&mut self) {
        let Some(back) = self.s.board.step.take() else { return };
        // What is not finished yet is a step of its own.
        (self.s.down, self.s.pause) = (None, None);
        self.tell();
        if let Some((there, scene)) = self.s.board.go(back, &self.studio, self.cfg.scene) {
            (self.studio, self.known) = (there.clone(), there.clone());
            self.s.out.borrow_mut().push_back(Action::ChangedStudio(Box::new(there), scene));
            if std::mem::replace(&mut self.cfg.scene, scene) != scene {
                self.turned();
            }
        }
    }

    /// The Studio page has a bigger window and the preview, the others have neither.
    fn arrange(&mut self) {
        let (hwnd, studio) = (self.s.win.hwnd, self.s.page == Page::Studio);
        if studio == self.s.board.open {
            return;
        }
        let shown = unsafe { IsWindowVisible(hwnd) }.as_bool();
        if studio {
            if shown {
                // The preview needs to know what is behind the window.
                cloak(hwnd, true);
                unsafe { DwmFlush().and_then(|()| DwmFlush()) }.unwrap_or_default();
            }
            self.s.board.enter(&self.s.win, &self.cfg, &self.studio);
        } else {
            self.s.board.leave();
        }
        if shown {
            self.s.fit(if studio { STUDIO } else { (WIDTH, HEIGHT) });
            self.s.turned = LEAVE;
            self.draw();
            cloak(hwnd, false);
        }
        self.s.win.set_caption(56.0, if studio { 400.0 } else { 100.0 });
    }

    /// Theme and movement, after anything that may have changed them.
    fn restyle(&mut self) {
        let s = &mut self.s;
        let dark = Palette::of(self.cfg.theme).dark;
        let mut moves = windows::core::BOOL(1);
        unsafe {
            let _ = SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some(&mut moves as *mut _ as _), Default::default());
            let on = dark as i32;
            let _ = DwmSetWindowAttribute(s.win.hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &on as *const i32 as _, 4);
        }
        s.still = !self.cfg.animate || !moves.as_bool();
        s.dark.to = dark as u8 as f32;
        s.dirty = true;
    }

    fn close(&mut self) {
        self.finish();
        self.closed = true;
        unsafe {
            let _ = ShowWindow(self.s.win.hwnd, SW_HIDE);
        }
    }

    fn finish(&mut self) {
        (self.s.down, self.s.pause, self.s.focus) = (None, None, None);
        self.tell();
        self.s.wait_for(None);
    }

    fn input(&mut self, i: Input) {
        let s = &mut self.s;
        match i {
            Input::Move(x, y) | Input::Down(x, y) | Input::Up(x, y) => s.mouse = Some((x, y)),
            Input::Leave if s.down.is_none() => s.mouse = None,
            Input::Close => return self.close(),
            Input::Theme => self.restyle(),
            Input::Blur => {
                s.wait_for(None);
                (s.menu, s.down, s.pause) = (None, None, None);
            }
            Input::Timer => {
                if s.pause.is_some_and(|t| Instant::now() >= t) {
                    s.pause = None;
                    unsafe {
                        let _ = KillTimer(Some(s.win.hwnd), 1);
                    }
                }
                return;
            }
            Input::Wheel(n) if s.menu.is_none() && !s.board.wheel(n, s.mouse) => s.scroll_to(s.scroll.to - n * 80.0),
            Input::Key(k, m) if s.menu.is_none() && s.waiting.is_none() => match VIRTUAL_KEY(k as u16) {
                VK_TAB => s.next_stop(m & SHIFT != 0),
                VK_PRIOR => s.scroll_to(s.scroll.to - 400.0),
                VK_NEXT => s.scroll_to(s.scroll.to + 400.0),
                _ => {}
            },
            _ => {}
        }
        let page = self.s.page;
        self.pass(Some(i), None, 0.0);
        self.step();
        if self.s.page != page || i == Input::Paint {
            self.s.look_around(&self.cfg);
            self.arrange();
        }
        let s = &mut self.s;
        // Pointing around only costs a frame when something lights up, and what is pulled moves in the preview alone.
        let quiet = matches!(i, Input::Move(..) | Input::Leave) && (s.down.is_none() || s.board.pulls()) && s.menu.is_none();
        s.dirty |= !quiet;
        s.win.set_hand(s.hand);
        s.win.set_beam(s.beam);
        s.win.set_pull(s.board.cursor);
        if s.closing {
            self.close();
        }
    }

    fn draw(&mut self) {
        let now = Instant::now();
        // After a rest the clock starts again instead of jumping ahead.
        let dt = if now - self.last < Duration::from_millis(100) { (now - self.last).as_secs_f32() } else { 0.016 };
        self.last = now;
        self.s.dirty = false;
        let Ok(rt) = self.target() else { return };
        let gfx = self.gfx.clone();
        unsafe {
            // Windows' own caret: it blinks without us drawing anything, and input methods know where to appear.
            // It inverts what is below it, so it must be gone while that changes.
            if std::mem::take(&mut self.s.has_caret) {
                let _ = DestroyCaret();
            }
            self.s.caret = None;
            rt.BeginDraw();
            if let Ok(c) = rt.cast().and_then(|rt| Canvas::new(&gfx, rt)) {
                self.pass(None, Some(&c), if self.s.still { 1e3 } else { dt });
            }
            if rt.EndDraw(None, None).is_err_and(|e| e.code() == D2DERR_RECREATE_TARGET) {
                (self.target, self.s.logo) = (None, None);
                self.s.dirty = true;
            }
            let hwnd = self.s.win.hwnd;
            if let Some((x, y, h)) = self.s.caret
                && GetFocus() == hwnd
            {
                let wide = self.s.win.scale().round().max(1.0) as i32;
                self.s.has_caret = CreateCaret(hwnd, None, wide, h).is_ok() && SetCaretPos(x, y).is_ok() && ShowCaret(Some(hwnd)).is_ok();
            }
        }
    }

    /// The drawing surface, in the window's current size and scale.
    fn target(&mut self) -> Result<ID2D1HwndRenderTarget> {
        let hwnd = self.s.win.hwnd;
        let mut r = RECT::default();
        unsafe {
            GetClientRect(hwnd, &mut r)?;
            let size = D2D_SIZE_U { width: r.right as u32, height: r.bottom as u32 };
            if self.target.is_none() {
                // Drawn by the processor: loading the graphics driver would take 200 ms and 45 MB more.
                let kind = D2D1_RENDER_TARGET_PROPERTIES { r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE, ..Default::default() };
                let to = D2D1_HWND_RENDER_TARGET_PROPERTIES { hwnd, pixelSize: size, presentOptions: D2D1_PRESENT_OPTIONS_NONE };
                let t = self.gfx.d2d.CreateHwndRenderTarget(&kind, &to)?;
                t.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
                self.target = Some(t);
            }
            let t = self.target.clone().unwrap();
            if t.GetPixelSize() != size {
                t.Resize(&size)?;
            }
            let dpi = self.s.win.scale() * 96.0;
            t.SetDpi(dpi, dpi);
            Ok(t)
        }
    }

    fn pass(&mut self, ev: Option<Input>, c: Option<&Canvas>, dt: f32) {
        let mut r = RECT::default();
        unsafe {
            let _ = GetClientRect(self.s.win.hwnd, &mut r);
        }
        let k = self.s.win.scale();
        let s = &mut self.s;
        // An open list takes all input until it is closed.
        let listed = s.menu.is_some();
        s.order.clear();
        (s.hand, s.beam) = (false, false);
        if c.is_some() {
            s.age += dt;
            s.turned += dt;
            s.dirty |= s.age < 0.7 || s.turned < LEAVE + ARRIVE;
            s.dirty |= glide(&mut s.dark, dt, 14.0, NEAR) | glide(&mut s.scroll, dt, 18.0, CLOSE_BY);
        }
        let mut u = Ui {
            gfx: &self.gfx,
            c,
            p: between(s.dark.now),
            at: s.mouse.filter(|_| !listed),
            ev: ev.filter(|_| !listed),
            s,
            k,
            dt,
            wide: r.right as f32 / k,
            high: r.bottom as f32 / k,
            view: Rect::default(),
            x: 0.0,
            y: 0.0,
            w: 0.0,
            show: 1.0,
            live: true,
            label: 0.0,
            socket: 0.0,
        };
        if let Some(c) = c {
            c.clear(u.p.back);
        }
        u.chain();
        u.surface(&mut self.cfg, &mut self.studio);
        u.window_buttons();
        // A click beside everything ends typing.
        if matches!(u.ev, Some(Input::Down(..))) {
            u.s.focus = None;
        }
        u.menu(ev.filter(|_| listed));
        let half = self.addressing();
        self.s.board.show(&self.cfg, &self.studio, half);
    }
}

impl Drop for Settings {
    fn drop(&mut self) {
        // Closed from outside while a shortcut was being recorded or text typed.
        self.finish();
    }
}

impl State {
    fn turn_to(&mut self, page: Page) {
        if page != self.page {
            (self.old, self.page) = (self.page, page);
            self.turned = 0.0;
            self.scroll = Glide::at(0.0);
            self.menu = None;
            self.unmasked = false;
            self.wait_for(None);
        }
        self.dirty = true;
    }

    fn scroll_to(&mut self, y: f32) {
        self.scroll.to = y.clamp(0.0, self.depth);
    }

    fn next_stop(&mut self, back: bool) {
        let n = self.order.len();
        let now = self.order.iter().position(|&id| Some(id) == self.focus);
        let next = match (now, back) {
            (Some(i), false) => (i + 1) % n,
            (Some(i), true) => (i + n - 1) % n,
            (None, false) => 0,
            (None, true) => n - 1,
        };
        self.focus_on(self.order[next]);
        (self.ring, self.reveal) = (true, true);
        // As everywhere in Windows: arriving by keyboard selects the whole text.
        self.edit.caret = usize::MAX;
    }

    fn focus_on(&mut self, id: &'static str) {
        if self.focus != Some(id) {
            self.focus = Some(id);
            self.edit = Edit { caret: 0, from: 0, scroll: 0.0 };
            // Leaving a field finishes it.
            self.pause = None;
        }
        self.ring = false;
    }

    /// Gives the window this size in units, or as much as the screen has. The upper left corner stays if possible.
    fn fit(&self, (w, h): (f32, f32)) {
        unsafe {
            let (_, room, k) = screen(MonitorFromWindow(self.win.hwnd, MONITOR_DEFAULTTONEAREST));
            let (w, h) = (((w * k) as i32).min(room.right - room.left), ((h * k) as i32).min(room.bottom - room.top));
            let mut r = RECT::default();
            let _ = GetWindowRect(self.win.hwnd, &mut r);
            let (x, y) = (r.left.min(room.right - w).max(room.left), r.top.min(room.bottom - h).max(room.top));
            let _ = SetWindowPos(self.win.hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }

    /// Starts or stops recording a shortcut. The working ones rest meanwhile, always in pairs.
    fn wait_for(&mut self, id: Option<&'static str>) {
        if self.waiting.is_some() != id.is_some() {
            self.out.borrow_mut().push_back(Action::PauseShortcuts(id.is_some()));
            self.win.set_all_keys(id.is_some());
        }
        (self.waiting, self.held, self.refused) = (id, 0, None);
    }

    fn pause(&mut self) {
        self.pause = Some(Instant::now() + PAUSE);
        unsafe { SetTimer(Some(self.win.hwnd), 1, PAUSE.as_millis() as u32 + 10, None) };
    }

    /// Asks Windows about drives and screen, when a page opens or a folder changed. Never while drawing.
    fn look_around(&mut self, cfg: &Config) {
        self.free = [None; 2];
        for folder in [&cfg.videos, &cfg.temp] {
            // On its own thread: a network folder that is gone takes Windows 20 seconds to give up on.
            let (folder, answer, window) = (folder.clone(), self.rooms.0.clone(), self.win.hwnd.0 as isize);
            std::thread::spawn(move || {
                let free = free_space(&folder);
                let _ = answer.send((folder, free));
                // Wakes the main loop.
                let _ = unsafe { PostMessageW(Some(HWND(window as _)), WM_NULL, WPARAM(0), LPARAM(0)) };
            });
        }
        // Nearly always there at once, and then the next picture is already right.
        for _ in 0..2 {
            if let Ok(room) = self.rooms.1.recv_timeout(Duration::from_millis(30)) {
                self.learn(room, cfg);
            }
        }
        let r = screen(unsafe { MonitorFromWindow(self.win.hwnd, MONITOR_DEFAULTTOPRIMARY) }).0;
        self.screen = ((r.right - r.left).max(1) as u32, (r.bottom - r.top).max(1) as u32);
    }

    fn learn(&mut self, (folder, free): Room, cfg: &Config) {
        for (known, of) in self.free.iter_mut().zip([&cfg.videos, &cfg.temp]) {
            if *of == folder && *known != Some(free) {
                *known = Some(free);
                self.dirty = true;
            }
        }
    }
}

/// One walk through the window, see the top of this file.
struct Ui<'a> {
    gfx: &'a Gfx,
    c: Option<&'a Canvas<'a>>,
    s: &'a mut State,
    p: Palette,
    /// The input, until somebody used it.
    ev: Option<Input>,
    /// The mouse, if it can reach what is being walked through.
    at: Option<(f32, f32)>,
    /// Pixels per unit.
    k: f32,
    dt: f32,
    wide: f32,
    high: f32,
    /// The part of the surface that scrolls.
    view: Rect,
    /// Where the next row goes.
    x: f32,
    y: f32,
    w: f32,
    /// How visible things are here, and whether they can be used.
    show: f32,
    live: bool,
    /// Where the label of the latest row is.
    label: f32,
    /// Height at which the open page is plugged into the surface.
    socket: f32,
}

// ---- building blocks ----

impl<'a> Ui<'a> {
    fn draw(&self, f: impl FnOnce(&Canvas)) {
        if let Some(c) = self.c {
            f(c);
        }
    }

    /// The surface is one flat colour, so blending towards it looks like transparency and costs nothing.
    fn ink(&self, c: Color) -> Color {
        if c.a < 1.0 { alpha(c, self.show) } else { mix(self.p.surface, c, self.show) }
    }

    fn text(&self, s: &str, r: Rect, st: Style, c: Color) {
        self.draw(|d| d.text(s, r, st, self.ink(c)));
    }

    /// A line exactly as thin as the screen can show.
    fn hairline(&self, x: f32, y: f32, w: f32) {
        let px = self.k.floor().max(1.0) / self.k;
        self.draw(|c| c.fill(rect(x, (y * self.k).round() / self.k, w, px), 0.0, self.ink(self.p.line)));
    }

    /// The current value of something that glides to `to`, a share of 0..1.
    fn glide(&mut self, id: &'static str, part: u8, to: f32, speed: f32) -> f32 {
        self.glide_near(id, part, to, speed, NEAR)
    }

    fn glide_near(&mut self, id: &'static str, part: u8, to: f32, speed: f32, near: f32) -> f32 {
        let g = self.s.glides.entry((id, part)).or_insert(Glide::at(to));
        g.to = to;
        self.s.dirty |= if self.c.is_some() { glide(g, self.dt, speed, near) } else { g.now != g.to };
        g.now
    }

    fn over(&self, r: Rect) -> bool {
        self.live && self.at.is_some_and(|(x, y)| r.has(x, y))
    }

    /// 0..1 while the mouse is on it.
    fn hover(&mut self, id: &'static str, part: u8, r: Rect) -> f32 {
        let over = self.over(r) && self.s.down.is_none_or(|d| d == id);
        self.s.hand |= over;
        // Only a shade lighter, so it may end early and save frames.
        self.glide_near(id, part, over as u8 as f32, 22.0, 0.04)
    }

    /// The mouse went down and up on it.
    fn clicked(&mut self, id: &'static str, r: Rect) -> bool {
        match self.ev {
            Some(Input::Down(..)) if self.over(r) => {
                self.s.focus_on(id);
                self.s.down = Some(id);
                self.ev = None;
            }
            Some(Input::Up(..)) if self.s.down == Some(id) => {
                self.s.down = None;
                self.ev = None;
                return self.over(r);
            }
            _ => {}
        }
        false
    }

    /// A stop for the Tab key. True while it has the focus; `r` is what the focus ring goes around.
    fn stop(&mut self, id: &'static str, r: Rect, radius: f32) -> bool {
        if self.live {
            self.s.order.push(id);
        }
        if self.s.focus != Some(id) {
            return false;
        }
        if self.c.is_some() && std::mem::take(&mut self.s.reveal) && r.x > self.view.x && r.y + r.h > HEAD {
            let (above, below) = (self.view.y + 32.0 - r.y, r.y + r.h + 32.0 - self.view.y - self.view.h);
            if above > 0.0 || below > 0.0 {
                self.s.scroll_to(self.s.scroll.now + if above > 0.0 { -above } else { below });
                self.s.dirty = true;
            }
        }
        if self.s.ring && self.s.waiting.is_none() {
            self.draw(|c| c.outline(r.inset(-4.0), radius + 4.0, 2.0, self.ink(self.p.accent)));
        }
        true
    }

    /// Clicked, or Space or Enter pressed while it has the focus.
    fn press(&mut self, id: &'static str, area: Rect, ring: Rect, radius: f32) -> bool {
        let focused = self.stop(id, ring, radius);
        if focused && matches!(self.ev, Some(Input::Key(0x20 | 0x0D, _))) {
            self.ev = None;
            return true;
        }
        self.clicked(id, area)
    }

    /// Arrow keys as steps, for the control that has the focus.
    fn arrows(&mut self, id: &'static str) -> i32 {
        let step = match self.ev {
            Some(Input::Key(0x25 | 0x26, _)) if self.live && self.s.focus == Some(id) => -1,
            Some(Input::Key(0x27 | 0x28, _)) if self.live && self.s.focus == Some(id) => 1,
            _ => return 0,
        };
        self.ev = None;
        self.s.ring = true;
        step
    }

    /// Label and explanation on the left. Gives back the row's part of the control column.
    fn row(&mut self, label: &str, hint: &str, tall: f32) -> Rect {
        self.row_with(label, hint, self.p.muted, tall)
    }

    fn row_with(&mut self, label: &str, hint: &str, ink: Color, tall: f32) -> Rect {
        // Where there is little room wide controls go below their text.
        let stacked = self.w < 560.0 && tall > 24.0;
        let column = if self.w < 560.0 && !stacked { 64.0 } else { COLUMN.min(self.w) };
        let w = if stacked { self.w } else { self.w - column - if self.slim() { 8.0 } else { 24.0 } };
        let below = if hint.is_empty() { 0.0 } else { 2.0 + self.gfx.measure(hint, HINT, w).1 };
        let r = match stacked {
            true => rect(self.x, self.y + if self.slim() { 24.0 } else { 28.0 } + below, column, tall),
            false => rect(self.x + self.w - column, self.y, column, tall.max(20.0 + below)),
        };
        let y = if stacked { self.y } else { r.y + ((r.h - 20.0 - below) / 2.0).round() };
        self.label = y;
        self.text(label, rect(self.x, y, w, 20.0), LABEL, self.p.text);
        self.text(hint, rect(self.x, y + 22.0, w, below), HINT, ink);
        self.y = r.y + r.h + self.gap();
        r
    }

    fn slim(&self) -> bool {
        self.w < SLIM
    }

    fn gap(&self) -> f32 {
        if self.slim() { 14.0 } else { GAP }
    }

    /// The space between two groups of rows.
    fn rule(&mut self) {
        self.hairline(self.x, self.y + 4.0, self.w);
        self.y += 8.0 + self.gap();
    }

    /// Rows that only matter while `on`: dimmed and out of reach otherwise.
    fn only_if(&mut self, id: &'static str, on: bool, inside: impl FnOnce(&mut Self)) {
        let t = self.glide(id, 8, on as u8 as f32, 14.0);
        let (show, live) = (self.show, self.live);
        self.show *= 0.4 + 0.6 * t;
        self.live &= on;
        inside(self);
        (self.show, self.live) = (show, live);
    }

    /// Rows that unfold when `open`.
    fn fold(&mut self, id: &'static str, open: bool, inside: impl FnOnce(&mut Self)) {
        let t = self.glide(id, 7, open as u8 as f32, 14.0);
        if t == 0.0 {
            return;
        }
        let (top, show, live) = (self.y, self.show, self.live);
        let full = self.s.glides.get(&(id, 6)).map_or(0.0, |g| g.now);
        self.show *= t;
        self.live &= open;
        // Folded all the way out, nothing is cut off: focus rings may reach a little outside.
        let cut = if t < 1.0 { rect(self.x - 8.0, top, self.w + 16.0, full * t) } else { self.view };
        match self.c {
            Some(c) => c.clipped(cut, || inside(self)),
            None => inside(self),
        }
        self.s.glides.insert((id, 6), Glide::at(self.y - top));
        self.y = top + (self.y - top) * t;
        (self.show, self.live) = (show, live);
    }
}

// ---- controls ----

impl Ui<'_> {
    fn switch(&mut self, id: &'static str, label: &str, hint: &str, on: &mut bool) {
        let col = self.row(label, hint, 24.0);
        let r = rect(col.x + col.w - 44.0, middle(col, 24.0), 44.0, 24.0);
        // The whole row is the button: nobody has to aim.
        self.toggle(id, r, rect(self.x, col.y, self.w, col.h), on);
    }

    /// Only the switch itself. `area`: what can be clicked.
    fn toggle(&mut self, id: &'static str, r: Rect, area: Rect, on: &mut bool) {
        *on ^= self.press(id, area, r, 12.0);
        let h = self.hover(id, 1, area);
        let t = self.glide(id, 0, *on as u8 as f32, 18.0);
        self.draw(|c| {
            c.fill(r, 12.0, self.ink(mix(self.p.raised, self.p.text, 0.08 * h)));
            if t > 0.0 {
                let (a, b) = (mix(self.p.raised, BLUE, t), mix(self.p.raised, LILAC, t));
                c.fill_blend(r, 12.0, self.ink(a), self.ink(b));
            }
            c.outline(r, 12.0, 1.0, self.ink(alpha(self.p.muted, 0.55 * (1.0 - t))));
            let knob = mix(self.p.muted, WHITE, t);
            c.circle(r.x + 12.0 + 20.0 * t, r.y + 12.0, 7.0 + h + t, self.ink(knob));
        });
    }

    /// Pick one of a few; the highlight slides over.
    fn choice<T: Copy + PartialEq>(&mut self, id: &'static str, label: &str, hint: &str, options: &[(T, &str)], v: &mut T) {
        let col = self.row(label, hint, TALL);
        let r = rect(col.x, middle(col, TALL), col.w, TALL);
        let inner = r.inset(4.0);
        let texts: Vec<f32> = options.iter().map(|o| self.gfx.measure(o.1, STRONG, 400.0).0).collect();
        let even = inner.w / options.len() as f32;
        let spare = (inner.w - texts.iter().sum::<f32>()) / options.len() as f32;
        // Equal parts if every text fits in one, equal space around the texts otherwise.
        let fits = texts.iter().all(|w| w + 16.0 <= even);
        let mut x = inner.x;
        let cells: Vec<Rect> = texts
            .iter()
            .map(|w| {
                let cell = rect(x, inner.y, if fits { even } else { w + spare }, inner.h);
                x += cell.w;
                cell
            })
            .collect();

        let last = options.len() - 1;
        let now = options.iter().position(|o| o.0 == *v);
        let keyed = matches!(self.ev, Some(Input::Key(..)));
        if self.press(id, r, r, 10.0) {
            let next = if keyed { now.map(|i| (i + 1) % options.len()) } else { cells.iter().position(|&c| self.over(c)) };
            *v = options[next.unwrap_or(0)].0;
        }
        match self.arrows(id) {
            0 => {}
            step => *v = options[now.map_or(0, |i| (i as i32 + step).clamp(0, last as i32) as usize)].0,
        }

        let now = options.iter().position(|o| o.0 == *v);
        let there = self.glide(id, 0, now.is_some() as u8 as f32, 18.0);
        let cell = cells[now.unwrap_or(0)];
        // Shares of the whole, so nothing slides when only the window changes.
        let (from, wide) = (self.glide(id, 1, (cell.x - inner.x) / inner.w, 18.0), self.glide(id, 2, cell.w / inner.w, 18.0));
        let mark = rect(inner.x + from * inner.w, cell.y, wide * inner.w, cell.h);
        self.draw(|c| c.fill(r, 10.0, self.ink(self.p.raised)));
        if there > 0.0 {
            // Only a tint of the blend: with several choices on a page the full colours would shout.
            let (a, b) = (mix(self.p.raised, BLUE, 0.34 * there), mix(self.p.raised, LILAC, 0.34 * there));
            self.draw(|c| c.fill_blend(mark, 7.0, self.ink(a), self.ink(b)));
        }
        for (i, cell) in cells.iter().enumerate() {
            let h = self.hover(id, 10 + i as u8, *cell);
            let on = self.glide(id, 20 + i as u8, (now == Some(i)) as u8 as f32, 18.0);
            let ink = mix(self.p.muted, self.p.text, h.max(on));
            self.text(options[i].1, *cell, if now == Some(i) { STRONG.center() } else { PLAIN.center() }, ink);
        }
    }

    /// Moves between fixed `steps`, so every stop is a sensible value.
    fn slider(&mut self, id: &'static str, label: &str, hint: &str, steps: &[u32], show: impl Fn(u32) -> String, v: &mut u32) {
        let slim = self.slim();
        let col = self.row(label, hint, if slim { 26.0 } else { TALL });
        let cy = middle(col, 0.0);
        let track = rect(col.x + 9.0, cy - 2.0, col.w - if slim { 18.0 } else { 90.0 }, 4.0);
        let area = rect(col.x, cy - 13.0, track.w + 18.0, 26.0);
        let last = steps.len() - 1;
        let was = (0..=last).min_by_key(|&i| steps[i].abs_diff(*v)).unwrap_or(0);
        let mut i = was;
        self.press(id, area, area, 10.0);
        let held = self.s.down == Some(id);
        if held && let Some((x, _)) = self.s.mouse {
            i = ((x - track.x) / track.w * last as f32).round().clamp(0.0, last as f32) as usize;
        }
        i = (i as i32 + self.arrows(id)).clamp(0, last as i32) as usize;
        if let Some(Input::Key(k @ (0x23 | 0x24), _)) = self.ev
            && self.s.focus == Some(id)
        {
            i = if k == 0x23 { last } else { 0 };
        }
        if i != was {
            *v = steps[i];
            if !held {
                self.s.pause();
            }
        }
        let h = self.hover(id, 1, area);
        let t = self.glide(id, 0, i as f32 / last as f32, if held { 40.0 } else { 18.0 });
        let x = track.x + track.w * t;
        self.draw(|c| {
            c.fill(track, 2.0, self.ink(self.p.raised));
            c.fill_blend(rect(track.x, track.y, (x - track.x).max(4.0), 4.0), 2.0, self.ink(BLUE), self.ink(LILAC));
            // A node on its line. The eye opens a little when touched.
            c.fill_blend(rect(x - 9.0, cy - 9.0, 18.0, 18.0), 9.0, self.ink(BLUE), self.ink(LILAC));
            c.circle(x, cy, 4.0 + 1.5 * h, self.ink(self.p.surface));
        });
        // The number stands next to the line, or above its end.
        let y = if slim { self.label } else { cy - 10.0 };
        self.text(&show(*v), rect(col.x + col.w - 72.0, y, 72.0, 20.0), STRONG.right(), self.p.text);
    }

    fn button(&mut self, id: &'static str, r: Rect, text: &str) -> bool {
        let hit = self.press(id, r, r, 10.0);
        let h = self.hover(id, 1, r);
        let sunk = self.glide(id, 0, (self.s.down == Some(id)) as u8 as f32, 30.0);
        self.draw(|c| {
            c.fill(r.inset(sunk), 10.0, self.ink(mix(self.p.raised, self.p.text, 0.08 * h)));
            c.text(text, r, STRONG.center(), self.ink(self.p.text));
        });
        hit
    }

    fn round_button(&mut self, id: &'static str, x: f32, y: f32, icon: Icon, size: f32, hot: Color) -> bool {
        let r = rect(x - 16.0, y - 16.0, 32.0, 32.0);
        let hit = self.press(id, r, r, 16.0);
        let h = self.hover(id, 1, r);
        self.draw(|c| {
            c.circle(x, y, 13.0 + 3.0 * h, self.ink(alpha(hot, h)));
            let ink = if hot == RED { WHITE } else { self.p.text };
            c.icon(icon, x, y, size, 1.6, self.ink(mix(self.p.muted, ink, h)));
        });
        hit
    }

    /// A list that drops down. `items` are only made when it opens.
    fn picker(&mut self, id: &'static str, label: &str, hint: &str, now: &str, chosen: usize, items: impl FnOnce() -> Vec<String>) -> Option<usize> {
        let col = self.row(label, hint, TALL);
        let r = rect(col.x, middle(col, TALL), col.w, TALL);
        let picked = self.s.picked.take();
        let opens = self.s.focus == Some(id) && matches!(self.ev, Some(Input::Key(0x28, _)));
        if self.press(id, r, r, 10.0) || opens {
            self.ev = None;
            self.s.menu = Some(Menu { field: r, items: items(), chosen, at: chosen });
            self.s.glides.insert(("menu", 0), Glide { now: 0.0, to: 1.0 });
        }
        let h = self.hover(id, 1, r);
        self.draw(|c| {
            c.fill(r, 10.0, self.ink(mix(self.p.raised, self.p.text, 0.08 * h)));
            c.text(now, rect(r.x + 12.0, r.y, r.w - 48.0, r.h), PLAIN, self.ink(self.p.text));
            c.icon(Icon::Down, r.x + r.w - 20.0, r.y + r.h / 2.0, 16.0, 1.6, self.ink(self.p.muted));
        });
        picked
    }

    /// The open list, above everything else.
    fn menu(&mut self, ev: Option<Input>) {
        let Some(m) = self.s.menu.take() else { return };
        // ponytail: more than about 14 entries would not fit; nobody has that many microphones.
        const ITEM: f32 = 36.0;
        let (f, tall) = (m.field, m.items.len() as f32 * ITEM + 8.0);
        let y = if f.y + f.h + 6.0 + tall < self.high - EDGE { f.y + f.h + 6.0 } else { (f.y - 6.0 - tall).max(EDGE) };
        let r = rect(f.x, y, f.w, tall);
        let cell = |i: usize| rect(r.x + 4.0, r.y + 4.0 + i as f32 * ITEM, r.w - 8.0, ITEM);
        let under = self.s.mouse.and_then(|(x, y)| (0..m.items.len()).find(|&i| cell(i).has(x, y)));
        self.s.hand |= under.is_some();
        let last = m.items.len() - 1;
        let mut m = m;
        match ev {
            // The click that opened the list ends on its own field.
            Some(Input::Down(x, y)) if !r.has(x, y) => return,
            Some(Input::Up(..)) if under.is_some() => return self.s.picked = under,
            Some(Input::Move(..)) => m.at = under.unwrap_or(m.at),
            Some(Input::Key(0x26, _)) => m.at = m.at.saturating_sub(1),
            Some(Input::Key(0x28, _)) => m.at = (m.at + 1).min(last),
            Some(Input::Key(0x0D | 0x20, _)) => return self.s.picked = Some(m.at),
            Some(Input::Key(0x1B | 0x09, _) | Input::Wheel(_)) => return,
            _ => {}
        }
        let t = self.glide("menu", 0, 1.0, 22.0);
        let p = &self.p;
        self.draw(|c| {
            c.faded(t, || {
                let r = rect(r.x, r.y - 6.0 * (1.0 - t), r.w, r.h);
                for i in 0..6 {
                    let d = i as f32 * 3.0;
                    c.fill(rect(r.x - d, r.y - d + 6.0, r.w + 2.0 * d, r.h + 2.0 * d), 12.0 + d, alpha(p.shadow, 0.10));
                }
                c.fill(r, 12.0, mix(p.surface, p.raised, 0.5));
                c.outline(r, 12.0, 1.0, p.line);
                for (i, text) in m.items.iter().enumerate() {
                    let q = rect(r.x + 4.0, r.y + 4.0 + i as f32 * ITEM, r.w - 8.0, ITEM);
                    if i == m.at {
                        c.fill(q, 8.0, alpha(p.accent, 0.16));
                    }
                    let st = if i == m.chosen { STRONG } else { PLAIN };
                    c.text(text, rect(q.x + 12.0, q.y, q.w - 48.0, q.h), st, p.text);
                    if i == m.chosen {
                        c.icon(Icon::Check, q.x + q.w - 20.0, q.y + q.h / 2.0, 16.0, 1.8, p.accent);
                    }
                }
            });
        });
        self.s.menu = Some(m);
    }

    /// Text, shown on one line. `hidden` shows dots instead of the secret part and refuses to copy it.
    fn field(&mut self, id: &'static str, r: Rect, text: &mut String, hidden: bool, empty: &str) {
        let shown = |t: &str| if hidden { masked(t) } else { t.replace('\n', "\u{23CE}") };
        let Ok(mut line) = self.gfx.layout(&shown(text), PLAIN, 1e5, r.h) else { return };
        let left = r.x + 12.0;
        let room = r.w - 24.0;

        let pressed = matches!(self.ev, Some(Input::Down(..)));
        self.clicked(id, r);
        let focused = self.s.focus == Some(id);
        if self.live {
            self.s.order.push(id);
        }
        let mut t: Vec<u16> = text.encode_utf16().collect();
        if focused {
            self.s.writing = Some(id);
            let e = &mut self.s.edit;
            (e.caret, e.from) = (e.caret.min(t.len()), e.from.min(t.len()));
            if self.s.down == Some(id) && let Some((x, _)) = self.s.mouse {
                e.caret = index_at(&line, x - left + e.scroll);
                if pressed && held_mods() & SHIFT == 0 {
                    e.from = e.caret;
                }
            }
            let mut left_field = false;
            let before = t.clone();
            match self.ev {
                Some(Input::Char(ch)) if ch >= ' ' && ch != '\x7f' => e.put(&mut t, ch.encode_utf16(&mut [0; 2])),
                Some(Input::Key(k, m)) => {
                    let (shift, ctrl) = (m & SHIFT != 0, m & (CTRL | ALT) == CTRL);
                    let (a, b) = e.selected();
                    let stops = stops(&line);
                    let to = match VIRTUAL_KEY(k as u16) {
                        VK_LEFT if a != b && !shift => Some(a),
                        VK_RIGHT if a != b && !shift => Some(b),
                        VK_LEFT => Some(stops.iter().rev().copied().find(|&i| i < e.caret).unwrap_or(0)),
                        VK_RIGHT => Some(stops.iter().copied().find(|&i| i > e.caret).unwrap_or(t.len())),
                        VK_HOME | VK_UP => Some(0),
                        VK_END | VK_DOWN => Some(t.len()),
                        _ => None,
                    };
                    if let Some(to) = to {
                        e.caret = to;
                        if !shift {
                            e.from = to;
                        }
                    }
                    match VIRTUAL_KEY(k as u16) {
                        VK_BACK | VK_DELETE if a != b => e.put(&mut t, &[]),
                        // Backspace takes back the last thing typed (a Thai vowel or tone mark alone),
                        // Delete the whole letter that follows.
                        VK_BACK if a > 0 => {
                            e.from = a - if a > 1 && (0xDC00..0xE000).contains(&t[a - 1]) { 2 } else { 1 };
                            e.put(&mut t, &[]);
                        }
                        VK_DELETE => {
                            e.from = stops.iter().copied().find(|&i| i > a).unwrap_or(a);
                            e.put(&mut t, &[]);
                        }
                        VK_A if ctrl => (e.from, e.caret) = (0, t.len()),
                        VK_C | VK_X if ctrl && a != b && !hidden => {
                            copy(self.s.win.hwnd, &String::from_utf16_lossy(&t[a..b]));
                            if k == VK_X.0 as u32 {
                                e.put(&mut t, &[]);
                            }
                        }
                        VK_V if ctrl => {
                            if let Some(new) = pasted(self.s.win.hwnd) {
                                let new = new.trim().replace("\r\n", "\n").replace(['\r', '\t'], " ");
                                e.put(&mut t, &new.encode_utf16().collect::<Vec<_>>());
                            }
                        }
                        VK_RETURN if shift => e.put(&mut t, &[b'\n' as u16]),
                        VK_RETURN | VK_ESCAPE => left_field = true,
                        _ => {}
                    }
                }
                _ => {}
            }
            if t != before {
                *text = String::from_utf16_lossy(&t);
                self.s.pause();
                line = self.gfx.layout(&shown(text), PLAIN, 1e5, r.h).unwrap_or(line);
            }
            if left_field {
                (self.s.focus, self.s.pause) = (None, None);
            }
            let e = &mut self.s.edit;
            let (x, end) = (x_of(&line, e.caret), x_of(&line, t.len()));
            e.scroll = e.scroll.clamp((x - room + 2.0).max(0.0), x.max(0.0)).min((end - room + 2.0).max(0.0));
        }

        let focused = self.s.focus == Some(id);
        if focused && self.c.is_some() && std::mem::take(&mut self.s.reveal) {
            let (above, below) = (self.view.y + 32.0 - r.y, r.y + r.h + 64.0 - self.view.y - self.view.h);
            self.s.scroll_to(self.s.scroll.now + if above > 0.0 { -above } else { below.max(0.0) });
        }
        let h = self.hover(id, 1, r);
        self.s.beam |= self.over(r);
        let f = self.glide(id, 0, focused as u8 as f32, 20.0);
        if focused && self.c.is_some() && self.view.has(r.x, r.y) && self.view.has(r.x, r.y + r.h) {
            let px = |v: f32| (v * self.k).round() as i32;
            let e = &self.s.edit;
            self.s.caret = Some((px(left - e.scroll + x_of(&line, e.caret)) + 1, px(r.y + r.h / 2.0 - 10.0), px(20.0)));
        }
        let e = &self.s.edit;
        self.draw(|c| {
            // Sunk in, where buttons are raised.
            c.fill(r, 10.0, self.ink(self.p.back));
            let edge = mix(alpha(self.p.muted, 0.35 + 0.3 * h), self.p.accent, f);
            c.outline(r, 10.0, 1.0 + 0.5 * f, self.ink(edge));
            c.clipped(rect(left - 1.0, r.y, room + 2.0, r.h), || {
                let start = left - if focused { e.scroll } else { 0.0 };
                if focused {
                    let (a, b) = e.selected();
                    let (a, b) = (start + x_of(&line, a), start + x_of(&line, b));
                    c.fill(rect(a, r.y + r.h / 2.0 - 11.0, b - a, 22.0), 3.0, alpha(self.p.accent, 0.32));
                }
                if text.is_empty() {
                    c.text(empty, rect(left, r.y, room, r.h), PLAIN, self.ink(self.p.muted));
                }
                c.text(&shown(text), rect(start, r.y, if focused { 1e5 } else { room }, r.h), PLAIN, self.ink(self.p.text));
            });
        });
    }

    /// Key caps joined by short lines. Gives back where they end.
    fn caps(&self, mut x: f32, cy: f32, parts: &[String]) -> f32 {
        for (i, part) in parts.iter().enumerate() {
            if i > 0 {
                self.draw(|c| c.line(x + 2.0, cy, x + 8.0, cy, 1.5, self.ink(alpha(self.p.muted, 0.6))));
                x += 10.0;
            }
            let r = rect(x, cy - 13.0, (self.gfx.measure(part, STRONG, 200.0).0 + 16.0).max(28.0), 26.0);
            self.draw(|c| {
                // The lower edge makes it a key.
                c.fill(rect(r.x, r.y + 1.0, r.w, r.h), 7.0, self.ink(mix(self.p.raised, self.p.muted, 0.45)));
                c.fill(rect(r.x, r.y, r.w, r.h - 1.0), 7.0, self.ink(mix(self.p.surface, self.p.raised, 0.25)));
                c.text(part, rect(r.x, r.y - 0.5, r.w, r.h), STRONG.center(), self.ink(self.p.text));
            });
            x += r.w;
        }
        x
    }

    fn shortcut(&mut self, id: &'static str, label: &str, hint: &str, key: &mut Hotkey, clash: Option<&str>) {
        let waiting = self.s.waiting == Some(id);
        let trouble = match clash {
            _ if waiting => self.s.refused.map(str::to_owned),
            Some(other) => Some(format!("Same keys as \u{201C}{other}\u{201D}.")),
            None if self.s.taken.contains(&id) => Some("Another program uses these keys. Pick others.".into()),
            None => None,
        };
        let hint = if waiting { "Esc keeps the old one." } else { hint };
        let ink = if trouble.is_some() { self.p.bad } else { self.p.muted };
        let col = self.row_with(label, trouble.as_deref().unwrap_or(hint), ink, 44.0);
        let r = rect(col.x, middle(col, 40.0), col.w - 40.0, 40.0);

        if waiting {
            match self.ev.take_if(|e| matches!(e, Input::Key(..) | Input::KeyUp(_))) {
                Some(Input::KeyUp(k)) if modifier(k) != 0 => self.s.held &= !modifier(k),
                Some(Input::Key(0x1B, _)) => self.s.wait_for(None),
                Some(Input::Key(k, m)) if modifier(k) != 0 => (self.s.held, self.s.refused) = (self.s.held | m | modifier(k), None),
                // Print Screen only ever reports being let go.
                Some(Input::Key(k, _) | Input::KeyUp(k @ 0x2C)) => {
                    let new = Hotkey { mods: self.s.held | held_mods(), key: k };
                    if new.usable() {
                        *key = new;
                        self.s.taken.retain(|&t| t != id);
                        self.s.wait_for(None);
                    } else if key_name(k).is_some() {
                        self.s.refused = Some("Add Ctrl, Alt or Win, or typing would set it off.");
                    } else {
                        self.s.refused = Some("Not this key. Try letters, numbers or F1 to F12.");
                    }
                }
                // A click anywhere else gives up.
                _ => {
                    if matches!(self.ev, Some(Input::Down(..))) && !self.over(r) {
                        self.s.wait_for(None);
                    }
                }
            }
        }
        let was = self.s.waiting;
        if self.press(id, r, r, 10.0) && was != Some(id) {
            self.s.wait_for(None);
            self.s.wait_for(Some(id));
            self.s.held = held_mods();
        }
        if *key != Hotkey::NONE && self.round_button(name(format_args!("clear {id}")), col.x + col.w - 16.0, r.y + 20.0, Icon::Close, 16.0, self.p.raised) {
            *key = Hotkey::NONE;
            self.s.taken.retain(|&t| t != id);
            self.s.wait_for(None);
        }

        let waiting = self.s.waiting == Some(id);
        let h = self.hover(id, 1, r);
        let t = self.glide(id, 0, waiting as u8 as f32, 18.0);
        let cy = r.y + r.h / 2.0;
        self.draw(|c| {
            if t > 0.0 {
                c.fill_blend(r.inset(-2.0 * t), 12.0, self.ink(mix(self.p.surface, BLUE, t)), self.ink(mix(self.p.surface, LILAC, t)));
            }
            c.fill(r, 10.0, self.ink(mix(self.p.raised, self.p.text, 0.06 * h * (1.0 - t))));
        });
        let parts = match waiting {
            true => Hotkey { mods: self.s.held, key: b'A' as u32 }.parts().split_last().map(|(_, m)| m.to_vec()).unwrap_or_default(),
            false => key.parts(),
        };
        let end = self.caps(r.x + 7.0, cy, &parts);
        let note = match (waiting, parts.is_empty()) {
            (true, true) => "Press the keys you want",
            (true, false) => "and one more key",
            (false, true) => "No shortcut. Click to set one.",
            _ => "",
        };
        let x = if parts.is_empty() { r.x + 12.0 } else { end + 10.0 };
        self.text(note, rect(x, r.y, r.x + r.w - x - 8.0, r.h), PLAIN, if waiting { self.p.text } else { self.p.muted });
    }

    fn folder(&mut self, id: &'static str, buttons: [&'static str; 2], label: &str, hint: &str, path: &Path) {
        // The path gets the first line under the label, so the explanation starts one line lower.
        let col = self.row(label, &format!("\n{hint}"), TALL);
        let line = rect(self.x, self.label + 21.0, if col.x > self.x { col.x - self.x - 24.0 } else { self.w }, 18.0);
        self.draw(|c| {
            if let Ok(l) = self.gfx.layout(&path.to_string_lossy(), PLAIN, line.w, line.h) {
                unsafe {
                    // Shorten in the middle: the last folder is the one that tells them apart.
                    let how = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, delimiter: '\\' as u32, delimiterCount: 1 };
                    let _ = self.gfx.dw.CreateEllipsisTrimmingSign(&l).and_then(|sign| l.SetTrimming(&how, &sign));
                    if let Ok(brush) = c.rt.CreateSolidColorBrush(&self.ink(self.p.text), None) {
                        c.rt.DrawTextLayout(windows_numerics::Vector2 { X: line.x, Y: line.y }, &l, &brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
                    }
                }
            }
        });
        let y = middle(col, TALL);
        if self.button(buttons[0], rect(col.x + col.w - 184.0, y, 96.0, TALL), "Change") {
            pick(self.s.win.hwnd, id, path.into(), None, self.s.folders.0.clone());
        }
        if self.button(buttons[1], rect(col.x + col.w - 80.0, y, 80.0, TALL), "Open") {
            crate::open_folder(path.into());
        }
    }

    /// A little picture of the screen with a spot in every corner.
    fn corners(&mut self, id: &'static str, label: &str, hint: &str, v: &mut Corner) {
        const ALL: [Corner; 4] = [Corner::TopLeft, Corner::TopRight, Corner::BottomLeft, Corner::BottomRight];
        let col = self.row(label, hint, 88.0);
        let r = rect(col.x + col.w - 148.0, middle(col, 88.0), 148.0, 88.0);
        let mut at = ALL.iter().position(|c| c == v).unwrap_or(3);
        let part = |i: usize| rect(r.x + (i % 2) as f32 * 74.0, r.y + (i / 2) as f32 * 44.0, 74.0, 44.0);
        let spot = |x: f32, y: f32| rect(r.x + 10.0 + x * 92.0, r.y + 10.0 + y * 56.0, 36.0, 12.0);
        if let Some(Input::Key(k @ 0x25..=0x28, _)) = self.ev
            && self.live
            && self.s.focus == Some(id)
        {
            at = match k {
                0x25 => at & 2,
                0x27 => at | 1,
                0x26 => at & 1,
                _ => at | 2,
            };
            self.ev = None;
        }
        let keyed = matches!(self.ev, Some(Input::Key(..)));
        if self.press(id, r, r, 12.0) {
            at = if keyed { (at + 1) % 4 } else { (0..4).find(|&i| self.over(part(i))).unwrap_or(at) };
        }
        *v = ALL[at];
        self.draw(|c| {
            c.fill(r, 12.0, self.ink(self.p.raised));
            c.outline(r, 12.0, 1.0, self.ink(alpha(self.p.muted, 0.35)));
        });
        for i in 0..4 {
            let h = self.hover(id, 10 + i as u8, part(i));
            self.draw(|c| c.fill(spot((i % 2) as f32, (i / 2) as f32), 6.0, self.ink(alpha(self.p.muted, 0.25 + 0.35 * h))));
        }
        let mark = spot(self.glide(id, 0, (at % 2) as f32, 16.0), self.glide(id, 1, (at / 2) as f32, 16.0));
        self.draw(|c| c.fill_blend(mark, 6.0, self.ink(BLUE), self.ink(LILAC)));
    }

    /// Facts on one line, joined like the nodes of the relay. Every second piece of a fact is stressed.
    fn facts(&mut self, facts: &[[String; 3]; 2]) {
        let (mut cy, mut x) = (self.y + 10.0, self.x);
        let look = |n: usize| if n == 1 { STRONG } else { PLAIN };
        let long = facts.each_ref().map(|f| 16.0 + (0..3).map(|n| self.gfx.measure(&f[n], look(n), 600.0).0).sum::<f32>());
        let one_line = long[0] + long[1] + 48.0 < self.w;
        for (i, fact) in facts.iter().enumerate() {
            if i > 0 && !one_line {
                (x, cy) = (self.x, cy + 24.0);
            } else if i > 0 {
                let from = x + 12.0;
                x = self.x + self.w - long[1];
                self.draw(|c| c.line(from, cy, x - 8.0, cy, 1.5, self.ink(alpha(self.p.muted, 0.35))));
            }
            self.draw(|c| c.fill_blend(rect(x, cy - 4.0, 8.0, 8.0), 4.0, self.ink(BLUE), self.ink(LILAC)));
            x += 16.0;
            for (n, piece) in fact.iter().enumerate() {
                let w = self.gfx.measure(piece, look(n), 600.0).0;
                self.text(piece, rect(x, cy - 10.0, w + 4.0, 20.0), look(n), if n == 1 { self.p.text } else { self.p.muted });
                x += w;
            }
        }
        self.y = cy + 10.0 + GAP;
    }
}

impl Ui<'_> {
    /// What a replay is, in one picture: of all the time that passed, this last part is kept.
    fn time_line(&mut self, secs: u32, key: Hotkey) {
        let place = LENGTHS.iter().position(|&s| s >= secs).unwrap_or(LENGTHS.len() - 1) as f32 / (LENGTHS.len() - 1) as f32;
        let t = self.glide("time line", 0, place, 14.0);
        let (cy, end) = (self.y + 12.0, self.x + self.w - 8.0);
        let from = self.x + self.w * (0.56 - 0.46 * t);
        let faint = alpha(self.p.muted, 0.35);
        self.draw(|c| {
            for i in 0..((from - 8.0 - self.x) / 12.0) as i32 {
                c.circle(self.x + 2.0 + i as f32 * 12.0, cy, 1.5, self.ink(faint));
            }
            c.fill_blend(rect(from, cy - 2.0, end - from, 4.0), 2.0, self.ink(BLUE), self.ink(LILAC));
            for (x, ink) in [(from, BLUE), (end, LILAC)] {
                c.circle(x, cy, 8.0, self.ink(ink));
                c.circle(x, cy, 4.0, self.ink(self.p.surface));
            }
        });
        let press = match key.parts() {
            p if p.is_empty() => "now".into(),
            p => format!("now, when you press {}", p.join(" + ")),
        };
        self.text(&format!("{} ago", span(secs)), rect(from - 60.0, cy + 16.0, 120.0, 20.0), STRONG.center(), self.p.text);
        self.text(&press, rect(end - 292.0, cy + 16.0, 300.0, 20.0), PLAIN.right(), self.p.muted);
        self.y += 48.0 + GAP;
    }
}

// ---- the window around the pages ----

impl Ui<'_> {
    /// The logo and the pages hanging from it. The light runs along the line to the page that is opened.
    fn chain(&mut self) {
        const TOP: f32 = 112.0;
        const LAST: f32 = PAGES.len() as f32 - 1.0;
        let step = ((self.high - TOP - 88.0) / LAST).min(68.0);
        // Nodes shrink on a very low screen instead of touching.
        let big = (step * 0.42).min(20.0);
        let y = |i: f32| TOP + i * step;
        let age = if self.s.still { 9.0 } else { self.s.age };
        let born = |i: f32| spring((age - 0.035 * i) / 0.45);

        let now = self.s.page as usize;
        let mut to = now as i32 + self.arrows("pages");
        let ring = rect(CHAIN - big, y(now as f32) - big, 2.0 * big, 2.0 * big);
        self.stop("pages", ring, big);
        for (i, (_, name, _)) in PAGES.iter().enumerate() {
            let area = rect(EDGE, y(i as f32) - step / 2.0, SIDE - 2.0 * EDGE, step);
            if self.clicked(name, area) {
                to = i as i32;
            }
            if self.s.focus == Some(name) {
                self.s.focus = Some("pages");
            }
        }
        let to = to.clamp(0, LAST as i32) as usize;
        if to != now {
            self.s.turn_to(PAGES[to].0);
        }

        let at = self.glide("pages", 0, to as f32, 14.0);
        // How much of node `i` is lit.
        let lit = |i: usize| ease_out(1.0 - (at - i as f32).abs() / 0.45);
        self.logo();
        self.text("VDEE", rect(76.0, 28.0, 120.0, 24.0), style(16.0, 600), self.p.text);

        let thread = alpha(self.p.muted, 0.38);
        for i in 0..PAGES.len() {
            let from = if i == 0 { 40.0 + 28.0 } else { y(i as f32 - 1.0) + big + 6.0 };
            let end = y(i as f32) - big - 6.0;
            if end > from {
                self.draw(|c| c.line(CHAIN, from, CHAIN, end, 1.5, alpha(thread, born(i as f32 + 0.5).clamp(0.0, 1.0))));
            }
        }
        // The light on its way.
        let way = to as f32 - at;
        if way.abs() > 0.03 {
            let tail = at - way.signum() * way.abs().min(0.5);
            self.draw(|c| {
                c.line(CHAIN, y(tail.clamp(0.0, LAST)), CHAIN, y(at), 2.5, alpha(BLUE, 0.7));
                c.circle(CHAIN, y(at), 4.5, LILAC);
            });
        }
        for (i, (_, name, icon)) in PAGES.iter().enumerate() {
            let cy = y(i as f32);
            let h = self.hover(name, 1, rect(EDGE, cy - step / 2.0, SIDE - 2.0 * EDGE, step));
            let on = lit(i);
            let p = &self.p;
            self.draw(|c| {
                c.scaled(CHAIN, cy, born(i as f32), || {
                    c.circle(CHAIN, cy, big, mix(p.surface, p.raised, h));
                    c.ring(CHAIN, cy, big - 0.5, 1.0, alpha(p.muted, 0.3 + 0.3 * h));
                    if on > 0.0 {
                        let r = big * on;
                        c.fill_blend(rect(CHAIN - r, cy - r, 2.0 * r, 2.0 * r), r, BLUE, LILAC);
                    }
                    c.icon(*icon, CHAIN, cy, big * 0.95, 1.6, mix(mix(p.muted, p.text, h), ON_BLEND, on));
                });
                let st = style(14.0, if i == to { 600 } else { 400 });
                let ink = mix(mix(p.muted, p.text, h), p.text, on);
                c.text(name, rect(76.0, cy - 12.0, 110.0, 24.0), st, alpha(ink, born(i as f32).clamp(0.0, 1.0)));
            });
        }
        // The open page is plugged into the surface.
        let near = at.round().clamp(0.0, LAST) as usize;
        let label = 76.0 + self.gfx.measure(PAGES[near].1, style(14.0, 600), 110.0).0 + 12.0;
        let (on, cy) = (lit(near), y(at));
        self.draw(|c| {
            let x = SIDE - 6.0 - (SIDE - 6.0 - label) * on;
            if let Ok(brush) = c.blend((label, 0.0), (SIDE, 0.0), &[(0.0, alpha(BLUE, 0.0)), (1.0, LILAC)]) {
                let p = |x| windows_numerics::Vector2 { X: x, Y: cy };
                unsafe { c.rt.DrawLine(p(x), p(SIDE), &brush, 1.5, None) };
            }
        });
        self.socket = cy;

        if y(LAST) + 20.0 + 56.0 < self.high - 8.0 {
            let cy = self.high - 36.0;
            self.draw(|c| c.icon(Icon::Check, CHAIN, cy, 16.0, 1.6, self.p.good));
            self.text("Every change is\nsaved right away.", rect(76.0, cy - 17.0, 124.0, 40.0), style(12.0, 400).wrap(), self.p.muted);
        }
    }

    /// The logo is made of many blends, a third of the work of a whole frame, so it is drawn once and kept.
    fn logo(&mut self) {
        let Some(c) = self.c else { return };
        if self.s.logo.as_ref().is_none_or(|l| l.0 != self.k) {
            let make = || unsafe {
                let size = D2D_SIZE_F { width: 48.0, height: 48.0 };
                let t = c.rt.CreateCompatibleRenderTarget(Some(&size), None, None, D2D1_COMPATIBLE_RENDER_TARGET_OPTIONS_NONE)?;
                t.BeginDraw();
                logo::draw(&Canvas::new(self.gfx, t.cast()?)?, 24.0, 24.0, 44.0);
                t.EndDraw(None, None)?;
                t.GetBitmap()
            };
            self.s.logo = make().ok().map(|b| (self.k, b));
        }
        if let Some((_, bitmap)) = &self.s.logo {
            let to = D2D_RECT_F { left: CHAIN - 24.0, top: 16.0, right: CHAIN + 24.0, bottom: 64.0 };
            unsafe { c.rt.DrawBitmap(bitmap, Some(&to), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None) };
        }
    }

    fn surface(&mut self, cfg: &mut Config, studio: &mut Studio) {
        let r = rect(SIDE, EDGE, self.wide - SIDE - EDGE, self.high - 2.0 * EDGE);
        self.draw(|c| {
            c.fill(r, 12.0, self.p.surface);
            c.circle(SIDE, self.socket, 4.0, LILAC);
        });
        let leaving = self.c.is_some() && self.s.turned < LEAVE;
        let page = if leaving { self.s.old } else { self.s.page };
        let mut shift = 0.0;
        if leaving {
            self.show = 1.0 - self.s.turned / LEAVE;
        } else if self.c.is_some() {
            let t = ease_out((self.s.turned - LEAVE) / ARRIVE);
            let down = self.s.page as i32 >= self.s.old as i32;
            (self.show, shift) = (t, (1.0 - t) * if down { 10.0 } else { -10.0 });
        }

        (self.x, self.w) = (r.x + PAD, r.w - 2.0 * PAD);
        let title = rect(self.x, 24.0 + shift, self.w - 88.0, 32.0);
        self.text(PAGES[page as usize].1, title, TITLE, self.p.text);
        self.text(&intro(page, cfg), rect(self.x, 58.0 + shift, self.w, 20.0), PLAIN, self.p.muted);

        self.view = rect(r.x, HEAD, r.w, r.y + r.h - HEAD);
        if page == Page::Studio {
            // Preview and lists stand still; only the settings next to them scroll.
            self.view = self.bench(cfg, studio);
            (self.x, self.w) = (self.view.x + 8.0, self.view.w - 32.0);
        }
        let at = self.at;
        self.at = at.filter(|&(x, y)| self.view.has(x, y));
        // Whole pixels, or text and shapes would tremble against each other.
        let scroll = (self.s.scroll.now * self.k).round() / self.k;
        let top = HEAD + 12.0 - scroll;
        self.y = top + shift;
        match self.c {
            Some(c) => c.clipped(self.view, || self.rows(page, cfg, studio)),
            None => self.rows(page, cfg, studio),
        }
        if !leaving {
            self.s.depth = (self.y - shift - top + 8.0 - self.view.h).max(0.0);
            if self.s.scroll.to > self.s.depth {
                self.s.scroll.to = self.s.depth;
            }
        }
        self.at = at;
        self.scroll_bar(scroll);
        (self.show, self.live) = (1.0, true);
    }

    /// Shows that there is more: a fading edge where rows are cut off, and a thin bar that can be dragged.
    fn scroll_bar(&mut self, scroll: f32) {
        let (v, depth) = (self.view, self.s.depth);
        if depth < 1.0 {
            return;
        }
        let (track, all) = (rect(v.x + v.w - 10.0, v.y + 8.0, 6.0, v.h - 20.0), v.h + depth);
        let long = track.h * v.h / all;
        let bar = rect(track.x, track.y + (track.h - long) * scroll / depth, 6.0, long);
        let area = bar.inset(-4.0);
        let grip = matches!(self.ev, Some(Input::Down(..))).then_some(self.at).flatten();
        self.clicked("scroll", area);
        if self.s.down == Some("scroll") && let Some((_, y)) = self.at {
            if let Some((_, g)) = grip {
                self.s.glides.insert(("scroll", 9), Glide::at(g - bar.y));
            }
            let g = self.s.glides.get(&("scroll", 9)).map_or(0.0, |g| g.now);
            self.s.scroll_to((y - g - track.y) / (track.h - long) * depth);
        }
        let h = self.hover("scroll", 1, area);
        self.draw(|c| {
            for (near, y, from, to) in [(scroll, v.y, 0.0, 28.0), (depth - scroll, v.y + v.h - 28.0, 28.0, 0.0)] {
                let a = (near / 24.0).clamp(0.0, 1.0);
                let (solid, clear) = (alpha(self.p.surface, a), alpha(self.p.surface, 0.0));
                if let Ok(b) = c.blend((0.0, y + from), (0.0, y + to), &[(0.0, solid), (1.0, clear)]) {
                    let r = D2D_RECT_F { left: v.x, top: y, right: v.x + v.w - 12.0, bottom: y + 28.0 };
                    unsafe { c.rt.FillRectangle(&r, &b) };
                }
            }
            c.fill(bar, 3.0, alpha(self.p.muted, 0.35 + 0.35 * h));
        });
    }

    fn window_buttons(&mut self) {
        let x = self.wide - EDGE - 28.0;
        if self.round_button("minimise", x - 40.0, 40.0, Icon::Minimize, 18.0, self.p.raised) {
            unsafe {
                let _ = ShowWindow(self.s.win.hwnd, SW_MINIMIZE);
            }
        }
        self.s.closing |= self.round_button("close", x, 40.0, Icon::Close, 18.0, RED);
    }
}

// ---- pages ----

/// One line under the title: what the page is for and which keys to press.
fn intro(page: Page, cfg: &Config) -> String {
    let keys = |k: Hotkey, does: &str| match k.parts() {
        p if p.is_empty() => String::new(),
        p => format!(" {} {does}", p.join(" + ")),
    };
    match page {
        Page::Video => format!("How recordings look.{}{}", keys(cfg.key_record, "starts one and saves it again."), keys(cfg.key_pause, "pauses it.")),
        Page::Studio if !cfg.studio => "\u{201c}In recordings\u{201d} is off: your recordings show only the screen.".into(),
        Page::Studio => "Only in your videos: while you record, your own screen stays as it is.".into(),
        Page::Replay => "Saves what just happened, even if you were not recording.".into(),
        Page::Sound => format!("What can be heard in your videos.{}", keys(cfg.key_mic, "turns your microphone on or off.")),
        Page::Shortcuts => "They work everywhere, also inside games. Click one to change it.".into(),
        Page::Folders => "Where your videos go.".into(),
        Page::Webhook => "Puts your clips into a Discord channel as soon as they are saved.".into(),
        Page::General => "How VDEE starts, how it looks and what it shows you.".into(),
    }
}

impl Ui<'_> {
    fn rows(&mut self, page: Page, cfg: &mut Config, studio: &mut Studio) {
        match page {
            Page::Video => self.video(cfg),
            Page::Studio => self.panel(cfg, studio),
            Page::Replay => self.replay(cfg),
            Page::Sound => self.sound(cfg),
            Page::Shortcuts => self.shortcuts(cfg),
            Page::Folders => self.folders(cfg),
            Page::Webhook => self.webhook(cfg),
            Page::General => self.general(cfg),
        }
    }

    /// Size of a whole-screen recording.
    fn picture(&self, cfg: &Config) -> (u32, u32) {
        let (w, h) = self.s.screen;
        crate::video::picture_size(cfg, (w as f32, h as f32))
    }

    fn video(&mut self, cfg: &mut Config) {
        let hint = match cfg.quality {
            Quality::Small => "Easy to send. Fast scenes get a little soft.",
            Quality::Balanced => "Looks good and stays small. Right for most people.",
            Quality::High => "Keeps fine detail. Files are about twice as big.",
            Quality::Custom => "You decide how much detail is kept.",
        };
        let options = [(Quality::Small, "Small file"), (Quality::Balanced, "Balanced"), (Quality::High, "High"), (Quality::Custom, "Custom")];
        self.choice("quality", "Picture quality", hint, &options, &mut cfg.quality);
        self.fold("quality", cfg.quality == Quality::Custom, |u| {
            u.slider("mbps", "Your own quality", "Further right: more detail, bigger files.", &MBPS, |v| format!("{v} Mbps"), &mut cfg.mbps);
        });
        let (w, h) = self.picture(cfg);
        let sound = cfg.sound_kbps as f64 * 125.0 * (1 + cfg.mic_own_track as u32) as f64;
        let minute = (cfg.video_mbps(w, h) as f64 * 125_000.0 + sound) * 60.0;
        let room = self.s.free[0].map(|f| f.unwrap_or(0).saturating_sub((cfg.min_free_gb as u64) << 30) as f64 / minute);
        self.facts(&[
            ["1 minute is about ".into(), bytes(minute), String::new()],
            ["Your videos drive has room for about ".into(), room.map_or("...".into(), minutes), String::new()],
        ]);
        self.rule();

        let (_, screen) = self.s.screen;
        let hint = match cfg.height {
            _ if cfg.shape != Shape::Screen => format!("The video is {w} x {h}."),
            0 => format!("As sharp as your screen ({w} x {h})."),
            v if v > screen && h > screen => format!("Enlarged to {w} x {h}: YouTube keeps more detail of big videos. Bigger files."),
            v if v > screen => format!("Your screen is smaller, so it stays at {w} x {h}."),
            _ => format!("Less sharp than your screen, but a smaller file ({w} x {h})."),
        };
        let options = [(0, "Same"), (2160, "4K"), (1440, "1440p"), (1080, "1080p"), (720, "720p"), (480, "480p")];
        self.choice("height", "Picture size", &hint, &options, &mut cfg.height);
        let hint = match cfg.shape {
            Shape::Screen => "Everything on the screen, for YouTube and Discord.",
            Shape::Upright => "For Shorts, TikTok and Reels. It follows your mouse, or shows all of the screen: see Studio.",
            Shape::Square => "For posts. It follows your mouse, or shows all of the screen: see Studio.",
        };
        self.choice("shape", "Shape", hint, &SHAPES, &mut cfg.shape);
        let hint = match cfg.fps {
            ..45 => "30 pictures a second. Small files, fine for calls and work.",
            45..90 => "60 pictures a second. Smooth, right for most games.",
            _ => "120 pictures a second. For very fast games. Bigger files.",
        };
        self.choice("fps", "Smoothness", hint, &[(30, "30"), (60, "60"), (120, "120")], &mut cfg.fps);
        let hint = match cfg.codec {
            Codec::H264 => "Discord, phones, browsers and editors (H.264).",
            Codec::Hevc => "A third smaller. Some apps cannot play it (H.265).",
        };
        self.choice("codec", "File type", hint, &[(Codec::H264, "Plays everywhere"), (Codec::Hevc, "Smaller files")], &mut cfg.codec);
        self.rule();
        self.switch("cursor", "Show mouse pointer", "Your pointer can be seen in the video.", &mut cfg.cursor);
        self.switch("steady", "Steady picture rate", "Turn on if your video editor has trouble with the files. Off makes them smaller.", &mut cfg.steady);
        let options = [(0, "Off"), (3, "3 s"), (5, "5 s"), (10, "10 s")];
        self.choice("countdown", "Count down first", "Time to get ready before a recording begins.", &options, &mut cfg.countdown);
    }

    fn replay(&mut self, cfg: &mut Config) {
        self.time_line(cfg.replay_secs, cfg.key_save_replay);
        let length = span(cfg.replay_secs);
        self.slider("replay_secs", "How far back", &format!("Saving a replay gives you the last {length}."), &LENGTHS, span, &mut cfg.replay_secs);
        self.switch("replay_auto", "Turn on when VDEE starts", "Always ready, you never have to think of it.", &mut cfg.replay_auto);
        self.switch("studio_replay", "Studio in replays", "Mouse highlight, cat, keys and blurred areas are in replays, too.", &mut cfg.studio_replay);
        self.rule();
        let (w, h) = self.picture(cfg);
        let size = bytes(replay_bytes_per_second(cfg, w, h) as f64 * (cfg.replay_secs + 3) as f64);
        let hint = match cfg.replay_disk {
            true => format!("Uses one file of {size} in the temporary files folder. It is removed when replay is off."),
            false => format!("Uses up to {size} of memory and never touches the drive."),
        };
        self.choice("replay_disk", "Keep it in", &hint, &[(false, "Memory"), (true, "Drive")], &mut cfg.replay_disk);
    }

    fn sound(&mut self, cfg: &mut Config) {
        self.switch("pc_sound", "Computer sound", "Games, music, calls: everything you hear.", &mut cfg.pc_sound);
        let percent = |v| format!("{v}%");
        self.only_if("pc_sound", cfg.pc_sound, |u| {
            u.slider("pc_volume", "Computer volume", "Only in the video, not what you hear yourself.", &PERCENT, percent, &mut cfg.pc_volume);
            let hint = "Leaves out all others when you record one program.";
            u.switch("app_sound_only", "Only the recorded program\u{2019}s sound", hint, &mut cfg.app_sound_only);
        });
        self.rule();
        self.switch("mic", "Microphone", "Your voice is in the video.", &mut cfg.mic);
        let at = self.s.mics.iter().position(|m| m.0 == cfg.mic_device);
        let usual = "The one Windows uses";
        let now = match at {
            Some(i) => self.s.mics[i].1.clone(),
            None if cfg.mic_device.is_empty() => usual.into(),
            None => "Not plugged in right now".into(),
        };
        let names: Vec<String> = std::iter::once(usual.into()).chain(self.s.mics.iter().map(|m| m.1.clone())).collect();
        if let Some(i) = self.picker("mic_device", "Which microphone", "", &now, at.map_or(0, |i| i + 1), || names) {
            cfg.mic_device = if i == 0 { String::new() } else { self.s.mics[i - 1].0.clone() };
        }
        self.slider("mic_volume", "Microphone volume", "How loud your voice is in the video.", &PERCENT, percent, &mut cfg.mic_volume);
        self.switch("mic_clean", "Take out noise", "Windows\u{2019} own filter makes fans, hum and typing much quieter.", &mut cfg.mic_clean);
        let hint = "For editing your voice later. Discord and most players only play the first track, so your voice is not heard there.";
        self.switch("mic_own_track", "Microphone on its own track", hint, &mut cfg.mic_own_track);
        self.rule();
        let hint = format!("Takes about {} for each minute.", bytes(cfg.sound_kbps as f64 * 7500.0));
        let options = [(96, "Low"), (128, "Good"), (160, "High"), (192, "Best")];
        self.choice("sound_kbps", "Sound quality", &hint, &options, &mut cfg.sound_kbps);
    }

    fn shortcuts(&mut self, cfg: &mut Config) {
        // In the order of `Config::keys`.
        const ROWS: [(&str, &str); 11] = [
            ("Open the menu", "Record, replay, microphone, videos and settings."),
            ("Start or save a recording", "Press once to start, once more to save."),
            ("Save the replay", "Keeps what just happened."),
            ("Turn replay on or off", "It has to be on before you can save one."),
            ("Microphone on or off", "Also while recording."),
            ("Pause or go on", "Both parts end up in the same video."),
            ("Add a marker", "Shows on the time line in Videos, and as a chapter."),
            ("Draw on the screen", "Pen, arrow and box, for you and the video. Esc ends it."),
            ("Zoom in on the mouse", "First choose \u{201c}Shortcut\u{201d} or \u{201c}Held\u{201d} on the Studio page."),
            ("Next scene", "Needs two scenes on the Studio page."),
            ("Count one more", "Needs a counter on the Studio page."),
        ];
        let all = cfg.keys().map(|k| *k.1);
        for (i, ((label, hint), (id, key))) in ROWS.into_iter().zip(cfg.keys()).enumerate() {
            if i == 5 {
                self.rule();
                let about = "These work while you record. The rest of the time other programs can use them.";
                self.text(about, rect(self.x, self.y, self.w, 20.0), HINT, self.p.muted);
                self.y += 20.0 + GAP;
            }
            let clash = (0..ROWS.len()).find(|&n| n != i && all[n] == all[i] && all[i] != Hotkey::NONE).map(|n| ROWS[n].0);
            self.shortcut(id, label, hint, key, clash);
        }
        self.rule();
        let mut first = Config::default();
        let old = first.keys().map(|k| *k.1);
        let col = self.row("Start over", "Puts all of them back to how they were at first.", TALL);
        self.only_if("reset", all != old, |u| {
            if u.button("reset", rect(col.x + col.w - 184.0, middle(col, TALL), 184.0, TALL), "Reset all shortcuts") {
                u.s.wait_for(None);
                u.s.taken.clear();
                cfg.keys().into_iter().zip(old).for_each(|((_, key), old)| *key = old);
            }
        });
    }

    fn folders(&mut self, cfg: &mut Config) {
        let free = self.s.free.map(|f| match f {
            None => "Looking at the drive...".into(),
            Some(None) => "This drive cannot be found right now.".into(),
            Some(Some(f)) => format!("{} free.", room(f)),
        });
        self.folder("videos", ["change videos", "open videos"], "Videos", &free[0], &cfg.videos);
        self.switch("app_folders", "A folder for each program", "Sorts videos by the program that was recorded.", &mut cfg.app_folders);
        let hint = "With less than this, recording stops and is saved.";
        self.slider("min_free_gb", "Always leave free", hint, &ROOM, |v| format!("{v} GB"), &mut cfg.min_free_gb);
        self.rule();
        let hint = format!("{} Holds replays kept on the drive and smaller copies for the webhook, only while they are needed.", free[1]);
        self.folder("temp", ["change temp", "open temp"], "Temporary files", &hint, &cfg.temp);
    }

    fn webhook(&mut self, cfg: &mut Config) {
        self.switch("share", "Send saved clips to a webhook", "When this is off, nothing ever leaves this PC.", &mut cfg.share);

        // The address can be filled in first, whether sending is on or not.
        let y = self.y;
        self.text("Webhook address", rect(self.x, y, self.w, 20.0), LABEL, self.p.text);
        let r = rect(self.x, y + 28.0, self.w - 88.0, 40.0);
        let tried = cfg.webhook.clone();
        self.field("webhook", r, &mut cfg.webhook, !self.s.unmasked, "Paste it here");
        if cfg.webhook != tried && matches!(self.s.test, Test::Done(_)) {
            self.s.test = Test::Idle;
        }
        let show = if self.s.unmasked { "Hide" } else { "Show" };
        self.s.unmasked ^= self.button("show address", rect(self.x + self.w - 80.0, y + 28.0, 80.0, 40.0), show);
        let ok = share::looks_valid(&cfg.webhook);
        let (icon, note, ink) = match (cfg.webhook.is_empty(), ok) {
            (true, _) => (None, "In Discord: Server settings > Integrations > Webhooks > New webhook > Copy webhook URL.", self.p.muted),
            (_, true) => (Some(Icon::Check), "Looks right. Keep it to yourself: whoever has it can post in your channel.", self.p.good),
            _ => (Some(Icon::Warning), "Not a webhook address. Discord\u{2019}s start with https://discord.com/api/webhooks/", self.p.bad),
        };
        let line = y + 76.0;
        if let Some(icon) = icon {
            self.draw(|c| c.icon(icon, self.x + 7.0, line + 10.0, 15.0, 1.6, self.ink(ink)));
        }
        let x = self.x + if icon.is_some() { 22.0 } else { 0.0 };
        self.text(note, rect(x, line, self.x + self.w - x, 20.0), style(12.5, 400), ink);
        self.y = line + 20.0 + GAP;

        self.only_if("webhook", cfg.share, |u| {
            let col = u.row("Message to add", "Written above every clip you send.", TALL);
            u.field("share_text", rect(col.x, middle(col, TALL), col.w, TALL), &mut cfg.share_text, false, "Nothing");
            u.switch("share_replays", "Send replays", "", &mut cfg.share_replays);
            u.switch("share_recordings", "Send recordings", "", &mut cfg.share_recordings);
            u.rule();

            const OWN: u32 = 0;
            let usual = [10, 50, 100].contains(&cfg.share_limit_mb);
            let mut limit = if u.s.own_limit || !usual { OWN } else { cfg.share_limit_mb };
            let options = [(10, "10 MB"), (50, "50 MB"), (100, "100 MB"), (OWN, "Other")];
            u.choice("limit", "Biggest file", "10 MB works on every Discord server. Boosted servers allow more.", &options, &mut limit);
            u.s.own_limit = limit == OWN;
            if limit != OWN {
                cfg.share_limit_mb = limit;
            }
            u.fold("limit", limit == OWN, |u| {
                u.slider("share_limit_mb", "Your own limit", "What your server accepts.", &LIMITS, |v| format!("{v} MB"), &mut cfg.share_limit_mb);
            });
            let hint = "The video on this PC always stays as it is.";
            u.choice("share_shrink", "If a clip is too big", hint, &[(true, "Send a smaller copy"), (false, "Don\u{2019}t send")], &mut cfg.share_shrink);
        });
        self.rule();

        let (hint, ink) = match &self.s.test {
            Test::Done(Ok(())) => ("It worked. Have a look at your channel.".into(), self.p.good),
            Test::Done(Err(why)) => (format!("It did not work. {why}"), self.p.bad),
            Test::Running => ("Sending\u{2026}".into(), self.p.muted),
            Test::Idle => ("Posts a short message to the address above.".into(), self.p.muted),
        };
        let col = self.row_with("Try it out", &hint, ink, TALL);
        let running = matches!(self.s.test, Test::Running);
        let (r, cy) = (rect(col.x + col.w - 184.0, middle(col, TALL), 184.0, TALL), middle(col, 0.0));
        if running {
            // A light running from this PC to the channel.
            self.s.dirty |= !self.s.still && self.c.is_some();
            let (a, b) = (col.x + 28.0, r.x - 28.0);
            let t = if self.s.still { 0.5 } else { (self.s.age * 0.9).fract() };
            self.draw(|c| {
                c.line(a + 8.0, cy, b - 8.0, cy, 1.5, self.ink(alpha(self.p.muted, 0.4)));
                c.ring(a, cy, 4.0, 1.5, self.ink(self.p.muted));
                c.ring(b, cy, 4.0, 1.5, self.ink(self.p.muted));
                c.circle(a + (b - a) * ease(t), cy, 4.0, self.ink(LILAC));
            });
        }
        self.only_if("test", ok && !running, |u| {
            if u.button("test", r, "Send a test message") {
                u.s.test = Test::Running;
                // The address has to arrive before the wish to try it.
                let mut out = u.s.out.borrow_mut();
                out.push_back(Action::Changed(Box::new(cfg.clone())));
                out.push_back(Action::TestWebhook);
            }
        });
    }

    fn general(&mut self, cfg: &mut Config) {
        self.switch("start_with_windows", "Start with Windows", "Waits next to the clock and uses almost nothing.", &mut cfg.start_with_windows);
        self.rule();
        self.switch("status", "Status on the screen", "The small display in the corner while a recording or the replay runs.", &mut cfg.status);
        self.only_if("status", cfg.status, |u| {
            u.corners("status_corner", "Its corner", "Click where you want it on your screen.", &mut cfg.status_corner);
        });
        self.switch("notices", "Short messages", "Such as \u{201C}Recording saved\u{201D}.", &mut cfg.notices);
        let shown = if cfg.on_shared {
            "Menu and status can be seen there, but are also in videos of the whole screen."
        } else {
            "Menu and status are hidden there while the whole screen is recorded, and never in the video."
        };
        self.switch("on_shared", "Show in Parsec, AnyDesk and shared screens", shown, &mut cfg.on_shared);
        self.rule();
        let options = [(Theme::Auto, "Match Windows"), (Theme::Dark, "Dark"), (Theme::Light, "Light")];
        self.choice("theme", "Theme", "For this window, the menu and the messages.", &options, &mut cfg.theme);
        self.switch("animate", "Animations", "Off makes everything appear at once.", &mut cfg.animate);
    }
}

// ---- small helpers ----

/// Colours on the way from light (0) to dark (1).
fn between(t: f32) -> Palette {
    let (a, b) = (Palette::of(Theme::Light), Palette::of(Theme::Dark));
    let m = |x: Color, y: Color| mix(x, y, t);
    Palette {
        dark: t > 0.5,
        back: m(a.back, b.back),
        surface: m(a.surface, b.surface),
        raised: m(a.raised, b.raised),
        line: m(a.line, b.line),
        text: m(a.text, b.text),
        muted: m(a.muted, b.muted),
        accent: m(a.accent, b.accent),
        good: m(a.good, b.good),
        bad: m(a.bad, b.bad),
        shadow: m(a.shadow, b.shadow),
    }
}

/// Top of something `h` tall in the middle of `r`.
fn middle(r: Rect, h: f32) -> f32 {
    r.y + ((r.h - h) / 2.0).round()
}

/// One step of `g`. True while there is more to come.
fn glide(g: &mut Glide, dt: f32, speed: f32, near: f32) -> bool {
    let moved = g.step(dt, speed);
    if (g.to - g.now).abs() < near {
        g.now = g.to;
    }
    moved && g.now != g.to
}

fn ease(t: f32) -> f32 {
    t * t * (3.0 - 2.0 * t)
}

fn modifier(key: u32) -> u32 {
    match key {
        0x10 | 0xA0 | 0xA1 => SHIFT,
        0x11 | 0xA2 | 0xA3 => CTRL,
        0x12 | 0xA4 | 0xA5 => ALT,
        0x5B | 0x5C => WIN,
        _ => 0,
    }
}

/// The name of a control that is one of many. Each is made once and stays: there are only so many.
fn name(it: std::fmt::Arguments) -> &'static str {
    thread_local!(static ALL: RefCell<HashSet<&'static str>> = RefCell::default());
    let text = it.to_string();
    ALL.with_borrow_mut(|all| {
        let known = all.get(text.as_str()).copied();
        known.unwrap_or_else(|| {
            let new = &*text.leak();
            all.insert(new);
            new
        })
    })
}

/// Invisible, but there for everything else.
fn cloak(hwnd: HWND, on: bool) {
    let on = on as i32;
    unsafe {
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_CLOAK, &on as *const i32 as _, 4);
    }
}

/// Two digits are enough: nobody needs to know that it is 91.4 MB.
fn bytes(n: f64) -> String {
    let (v, unit) = if n >= 0.995e9 { (n / 1e9, "GB") } else { (n / 1e6, "MB") };
    let coarse = 10f64.powf(v.max(0.1).log10().floor() - 1.0);
    let v = (v / coarse).round() * coarse;
    if v < 9.95 { format!("{v:.1} {unit}") } else { format!("{v:.0} {unit}") }
}

/// Free space the way Windows counts it.
fn room(n: u64) -> String {
    let gb = n as f64 / (1u64 << 30) as f64;
    if gb < 10.0 { format!("{gb:.1} GB") } else { format!("{gb:.0} GB") }
}

fn minutes(m: f64) -> String {
    let (n, unit) = match m {
        ..1.0 => return "nothing more".into(),
        ..60.0 => (m, "minute"),
        ..2880.0 => (m / 60.0, "hour"),
        _ => (m / 1440.0, "day"),
    };
    let n = n.floor();
    format!("{n} {unit}{}", if n == 1.0 { "" } else { "s" })
}

fn span(secs: u32) -> String {
    if secs.is_multiple_of(60) { format!("{} min", secs / 60) } else { format!("{secs} sec") }
}

/// Only the last part of a webhook address is secret; the rest shows that the right thing was pasted.
fn masked(t: &str) -> String {
    let open = t.find("/webhooks/").map_or(0, |i| i + 10);
    t[..open].to_owned() + &"\u{2022}".repeat(t[open..].encode_utf16().count())
}

impl Edit {
    fn selected(&self) -> (usize, usize) {
        (self.caret.min(self.from), self.caret.max(self.from))
    }

    /// Replaces the selection.
    fn put(&mut self, t: &mut Vec<u16>, new: &[u16]) {
        let (a, b) = self.selected();
        // Discord takes 2000 characters.
        let fits = &new[..new.len().min(2000usize.saturating_sub(t.len() - (b - a)))];
        t.splice(a..b, fits.iter().copied());
        self.caret = a + fits.len();
        self.from = self.caret;
    }
}

fn index_at(l: &IDWriteTextLayout, x: f32) -> usize {
    let (mut after, mut inside, mut m) = Default::default();
    unsafe {
        let _ = l.HitTestPoint(x, 1.0, &mut after, &mut inside, &mut m);
    }
    let m: DWRITE_HIT_TEST_METRICS = m;
    (m.textPosition + if after.as_bool() { m.length } else { 0 }) as usize
}

fn x_of(l: &IDWriteTextLayout, i: usize) -> f32 {
    let (mut x, mut y, mut m) = Default::default();
    unsafe {
        let _ = l.HitTestTextPosition(i as u32, false, &mut x, &mut y, &mut m);
    }
    x
}

/// Where the caret can stand: between letters, never inside one that is made of several characters.
fn stops(l: &IDWriteTextLayout) -> Vec<usize> {
    let mut n = 0;
    unsafe {
        let _ = l.GetClusterMetrics(None, &mut n);
        let mut m = vec![DWRITE_CLUSTER_METRICS::default(); n as usize];
        let _ = l.GetClusterMetrics(Some(&mut m), &mut n);
        std::iter::once(0)
            .chain(m.iter().scan(0, |at, c| {
                *at += c.length as usize;
                Some(*at)
            }))
            .collect()
    }
}

fn pasted(hwnd: HWND) -> Option<String> {
    unsafe {
        OpenClipboard(Some(hwnd)).ok()?;
        let text = GetClipboardData(CF_UNICODETEXT.0 as u32).ok().and_then(|h| {
            let memory = HGLOBAL(h.0);
            let p = GlobalLock(memory) as *const u16;
            if p.is_null() {
                return None;
            }
            let max = GlobalSize(memory) / 2;
            let t = std::slice::from_raw_parts(p, max);
            let s = String::from_utf16_lossy(&t[..t.iter().position(|&c| c == 0).unwrap_or(max)]);
            let _ = GlobalUnlock(memory);
            Some(s)
        });
        let _ = CloseClipboard();
        text
    }
}

/// Windows' own dialog for a folder, or for a file of a kind (its name and patterns). On its own thread: recordings and
/// shortcuts go on while it is open.
fn pick(owner: HWND, id: &'static str, start: PathBuf, file: Option<(&'static str, &'static str)>, done: Sender<(&'static str, PathBuf)>) {
    let owner = owner.0 as isize;
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        let owner = HWND(owner as _);
        let ask = || -> Result<PathBuf> {
            let d: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
            d.SetOptions(d.GetOptions()? | FOS_FORCEFILESYSTEM | if file.is_none() { FOS_PICKFOLDERS } else { FOS_FILEMUSTEXIST })?;
            if let Some((kind, patterns)) = file.map(|f| (HSTRING::from(f.0), HSTRING::from(f.1))) {
                d.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: PCWSTR(kind.as_ptr()), pszSpec: PCWSTR(patterns.as_ptr()) }])?;
            }
            // Without one Windows begins where it was the last time.
            if let Some(there) = start.ancestors().find(|p| p.is_dir())
                && let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(there), None)
            {
                let _ = d.SetFolder(&item);
            }
            d.Show(Some(owner))?;
            let name = d.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
            let path = name.to_string().unwrap_or_default();
            CoTaskMemFree(Some(name.0 as _));
            Ok(path.into())
        };
        if let Ok(path) = ask() {
            let _ = done.send((id, path));
            // Wakes the main loop.
            let _ = PostMessageW(Some(owner), WM_NULL, WPARAM(0), LPARAM(0));
        }
        CoUninitialize();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_read_well() {
        assert_eq!(bytes(91.2e6), "91 MB");
        assert_eq!(bytes(187.4e6), "190 MB");
        assert_eq!(bytes(1.2e6), "1.2 MB");
        assert_eq!(bytes(3.84e9), "3.8 GB");
        assert_eq!((span(90), span(120)), ("90 sec".into(), "2 min".into()));
        assert_eq!((minutes(61.0), minutes(599.0), minutes(3000.0)), ("1 hour".into(), "9 hours".into(), "2 days".into()));
    }

    #[test]
    fn the_secret_stays_hidden() {
        let shown = masked("https://discord.com/api/webhooks/12/abc");
        assert_eq!(shown, "https://discord.com/api/webhooks/\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}");
        assert_eq!(masked("ab"), "\u{2022}\u{2022}");
    }

    #[test]
    fn typing_replaces_the_selection() {
        let mut t: Vec<u16> = "hello".encode_utf16().collect();
        let mut e = Edit { caret: 4, from: 1, scroll: 0.0 };
        e.put(&mut t, &[b'u' as u16]);
        assert_eq!((String::from_utf16_lossy(&t).as_str(), e.caret), ("huo", 2));
    }
}
