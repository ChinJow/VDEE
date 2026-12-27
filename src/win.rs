//! Thin layer over Win32 windows. A window only queues what happened to it; its owner reads the queue
//! from the main loop. No callbacks, so nothing can be re-entered half way; `set_last_call` is the one exception.

use crate::gfx::{Canvas, Gfx, Rect, rect};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::IDXGISurface1;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::*;
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, GetSystemMetricsForDpi, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, Interface, PCWSTR, Result, w};

/// Positions are in design units (1/96 inch) inside the window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Input {
    Move(f32, f32),
    Down(f32, f32),
    Up(f32, f32),
    RightDown(f32, f32),
    /// Notches; positive = away from the user.
    Wheel(f32),
    Leave,
    /// Virtual key and the held modifiers (`config::CTRL` and friends).
    Key(u32, u32),
    KeyUp(u32),
    Char(char),
    /// Another window became active.
    Blur,
    Timer,
    /// Must be drawn again (uncovered, resized or moved to a screen with another scale).
    Paint,
    /// Windows' colours or theme changed.
    Theme,
    Close,
    /// A message other programs registered by name, such as "TaskbarCreated".
    Named(u32),
    /// A shortcut was pressed (its number).
    Hotkey(usize),
    /// The PC woke up again.
    Wake,
}

struct Shared {
    queue: RefCell<VecDeque<Input>>,
    scale: Cell<f32>,
    /// Height of the strip that drags the window, and how much of its right end holds buttons.
    caption: Cell<(f32, f32)>,
    hand: Cell<bool>,
    beam: Cell<bool>,
    /// Any other cursor, for what can be pulled.
    pull: Cell<Option<PCWSTR>>,
    /// Smallest size in units, if the user may change the size.
    least: Cell<Option<(f32, f32)>>,
    /// The edge being pulled, with the mouse and the window as they were at the start.
    sizing: Cell<Option<(u32, POINT, RECT)>>,
    /// Take Alt combinations too, instead of letting Windows open its window menu.
    all_keys: Cell<bool>,
    /// A key that is held down counts once, unless it moves something.
    calm: Cell<bool>,
    inside: Cell<bool>,
    hidden: Cell<bool>,
    /// First half of an emoji being typed.
    half: Cell<u16>,
    last_call: RefCell<Option<Box<dyn Fn()>>>,
}

pub struct Window {
    pub hwnd: HWND,
    shared: Box<Shared>,
}

impl Window {
    /// Creates a hidden window. `x, y, w, h` are physical pixels.
    pub fn new(title: &str, style: WINDOW_STYLE, ex: WINDOW_EX_STYLE, x: i32, y: i32, w: i32, h: i32) -> Result<Window> {
        let shared = Box::new(Shared {
            queue: RefCell::default(),
            scale: Cell::new(1.0),
            caption: Cell::default(),
            hand: Cell::default(),
            beam: Cell::default(),
            pull: Cell::default(),
            least: Cell::default(),
            sizing: Cell::default(),
            all_keys: Cell::default(),
            calm: Cell::default(),
            inside: Cell::default(),
            hidden: Cell::default(),
            half: Cell::default(),
            last_call: RefCell::default(),
        });
        let class = w!("VDEEWindow");
        unsafe {
            let module = GetModuleHandleW(None)?;
            // Fails harmlessly after the first time.
            RegisterClassExW(&WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: CS_DBLCLKS,
                lpfnWndProc: Some(proc),
                hInstance: module.into(),
                hIcon: LoadIconW(Some(module.into()), windows::core::PCWSTR(1 as _)).unwrap_or_default(),
                lpszClassName: class,
                ..Default::default()
            });
            let data = &*shared as *const Shared;
            let hwnd =
                CreateWindowExW(ex, class, &HSTRING::from(title), style, x, y, w, h, None, None, Some(module.into()), Some(data as _))?;
            shared.scale.set(GetDpiForWindow(hwnd) as f32 / 96.0);
            Ok(Window { hwnd, shared })
        }
    }

    pub fn next(&self) -> Option<Input> {
        self.shared.queue.borrow_mut().pop_front()
    }

    /// Physical pixels per design unit.
    pub fn scale(&self) -> f32 {
        self.shared.scale.get()
    }

    pub fn set_scale(&self, scale: f32) {
        self.shared.scale.set(scale);
    }

    /// The top `height` units drag the window, except the last `buttons` units on the right.
    pub fn set_caption(&self, height: f32, buttons: f32) {
        self.shared.caption.set((height, buttons));
    }

    /// The user may pull at the edges and maximise, down to `w` x `h` units. Our picture fills the whole window; of
    /// Windows' own frame only the shadow and the round corners stay.
    pub fn set_sizable(&self, w: f32, h: f32) {
        self.shared.least.set(Some((w, h)));
        unsafe {
            let _ = SetWindowPos(self.hwnd, None, 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }

    /// Cursor for something that can be pulled, such as `IDC_SIZEWE`.
    pub fn set_pull(&self, shape: Option<PCWSTR>) {
        if self.shared.pull.replace(shape) != shape {
            unsafe { SetCursor(cursor(&self.shared)) };
        }
    }

    /// Pointing-hand cursor for things that can be clicked.
    pub fn set_hand(&self, hand: bool) {
        if self.shared.hand.replace(hand) != hand {
            unsafe { SetCursor(cursor(&self.shared)) };
        }
    }

    /// Text cursor for things that can be typed in.
    pub fn set_beam(&self, beam: bool) {
        if self.shared.beam.replace(beam) != beam {
            unsafe { SetCursor(cursor(&self.shared)) };
        }
    }

    /// `work` runs right before the PC sleeps or shuts down. Windows does not wait for a queue to be read.
    pub fn set_last_call(&self, work: impl Fn() + 'static) {
        self.shared.last_call.replace(Some(Box::new(work)));
    }

    pub fn set_all_keys(&self, on: bool) {
        self.shared.all_keys.set(on);
    }

    pub fn set_calm_keys(&self) {
        self.shared.calm.set(true);
    }

    /// Keeps this window out of every picture of the screen. That includes what remote control programs
    /// (Parsec, AnyDesk) and screen sharing send, so only do it while we film the screen ourselves.
    pub fn hide_from_capture(&self, hide: bool) {
        if self.shared.hidden.replace(hide) != hide {
            unsafe {
                let _ = SetWindowDisplayAffinity(self.hwnd, if hide { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE });
            }
        }
    }

    pub fn show(&self, activate: bool) {
        unsafe {
            let _ = ShowWindow(self.hwnd, if activate { SW_SHOW } else { SW_SHOWNOACTIVATE });
            if activate {
                let _ = SetForegroundWindow(self.hwnd);
                let _ = SetFocus(Some(self.hwnd));
            }
        }
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        unsafe {
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// An empty window inside `parent` for pictures that somebody else paints. Hidden at first; the mouse goes through it.
pub struct Pane(pub HWND);

impl Pane {
    pub fn new(parent: &Window) -> Result<Pane> {
        let style = WS_CHILD | WS_CLIPSIBLINGS;
        // Windows' own class for labels lets the mouse through by itself.
        Ok(Pane(unsafe { CreateWindowExW(WS_EX_NOPARENTNOTIFY, w!("STATIC"), None, style, 0, 0, 8, 8, Some(parent.hwnd), None, None, None)? }))
    }

    /// Physical pixels inside the parent.
    pub fn place(&self, r: RECT) {
        unsafe {
            let _ = SetWindowPos(self.0, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }

    pub fn show(&self, on: bool) {
        unsafe {
            let _ = ShowWindow(self.0, if on { SW_SHOWNA } else { SW_HIDE });
        }
    }
}

impl Drop for Pane {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

/// Where a new window of `width` x `height` units goes, in pixels: the middle of the screen the mouse is on, and never
/// bigger than that.
pub fn centre(width: f32, height: f32) -> (i32, i32, i32, i32) {
    let mut p = POINT::default();
    let _ = unsafe { GetCursorPos(&mut p) };
    let (_, a, k) = screen(unsafe { MonitorFromPoint(p, MONITOR_DEFAULTTOPRIMARY) });
    let w = ((width * k) as i32).min(a.right - a.left);
    let h = ((height * k) as i32).min(a.bottom - a.top);
    ((a.left + a.right - w) / 2, (a.top + a.bottom - h) / 2, w, h)
}

/// The whole of a screen and the part without the taskbar, in pixels of the desktop, and its scale.
pub fn screen(monitor: HMONITOR) -> (RECT, RECT, f32) {
    let mut m = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    let (mut dpi, mut same) = (96, 96);
    unsafe {
        let _ = GetMonitorInfoW(monitor, &mut m);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut same);
    }
    (m.rcMonitor, m.rcWork, dpi as f32 / 96.0)
}

/// Puts text on the clipboard. False when another program is just using it.
pub fn copy(window: HWND, text: &str) -> bool {
    let text: Vec<u16> = text.encode_utf16().chain([0]).collect();
    unsafe {
        if OpenClipboard(Some(window)).is_err() {
            return false;
        }
        let _ = EmptyClipboard();
        let done = GlobalAlloc(GMEM_MOVEABLE, text.len() * 2).and_then(|memory| {
            std::ptr::copy_nonoverlapping(text.as_ptr(), GlobalLock(memory) as *mut u16, text.len());
            let _ = GlobalUnlock(memory);
            // Windows owns the memory from here on.
            SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(memory.0)))
        });
        let _ = CloseClipboard();
        done.is_ok()
    }
}

/// Held modifier keys as `config::CTRL | ...`.
pub fn held_mods() -> u32 {
    let down = |k: VIRTUAL_KEY| unsafe { GetKeyState(k.0 as i32) < 0 };
    (down(VK_MENU) as u32) | (down(VK_CONTROL) as u32) << 1 | (down(VK_SHIFT) as u32) << 2 | ((down(VK_LWIN) || down(VK_RWIN)) as u32) << 3
}

fn cursor(s: &Shared) -> Option<HCURSOR> {
    let shape = match (s.pull.get(), s.beam.get(), s.hand.get()) {
        (Some(shape), ..) => shape,
        (_, true, _) => IDC_IBEAM,
        (_, _, true) => IDC_HAND,
        _ => IDC_ARROW,
    };
    unsafe { LoadCursorW(None, shape).ok() }
}

/// How much of a maximised window Windows puts outside the screen, on every side.
fn overhang(hwnd: HWND) -> i32 {
    unsafe {
        let dpi = GetDpiForWindow(hwnd);
        GetSystemMetricsForDpi(SM_CXSIZEFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi)
    }
}

/// The edge or corner of a resizable window at `x, y` (pixels in the window).
fn edge(r: &RECT, x: i32, y: i32, k: f32) -> Option<u32> {
    let near = (6.0 * k) as i32;
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    // Corners are easier to hit than their edges are thick.
    let side = |v: i32, all: i32, near: i32| if v < near { 0 } else if v >= all - near { 2 } else { 1 };
    let at = match (side(x, w, near), side(y, h, near)) {
        (1, 1) => return None,
        (1, y) => (side(x, w, near * 3), y),
        (x, 1) => (x, side(y, h, near * 3)),
        both => both,
    };
    Some([[HTTOPLEFT, HTTOP, HTTOPRIGHT], [HTLEFT, HTCLIENT, HTRIGHT], [HTBOTTOMLEFT, HTBOTTOM, HTBOTTOMRIGHT]][at.1][at.0])
}

extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_NCCREATE {
            let create = &*(lp.0 as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
        }
        let Some(s) = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Shared).as_ref() else {
            return DefWindowProcW(hwnd, msg, wp, lp);
        };
        let push = |i: Input| s.queue.borrow_mut().push_back(i);
        let last_call = || {
            if let Some(work) = &*s.last_call.borrow() {
                work();
            }
        };
        let at = || {
            let k = s.scale.get();
            ((lp.0 as i16) as f32 / k, ((lp.0 >> 16) as i16) as f32 / k)
        };
        match msg {
            // Pulling at an edge. Windows would do it too, but nothing of ours is drawn until it is done.
            WM_NCLBUTTONDOWN if s.least.get().is_some() && (HTLEFT..=HTBOTTOMRIGHT).contains(&(wp.0 as u32)) => {
                let (mut p, mut r) = (POINT::default(), RECT::default());
                if GetCursorPos(&mut p).is_ok() && GetWindowRect(hwnd, &mut r).is_ok() {
                    SetCapture(hwnd);
                    s.sizing.set(Some((wp.0 as u32, p, r)));
                }
            }
            WM_MOUSEMOVE if s.sizing.get().is_some() => {
                let (edge, from, mut r) = s.sizing.get().unwrap();
                let (mut p, k, (w, h)) = (POINT::default(), s.scale.get(), s.least.get().unwrap_or_default());
                let _ = GetCursorPos(&mut p);
                let (dx, dy, w, h) = (p.x - from.x, p.y - from.y, (w * k) as i32, (h * k) as i32);
                match edge {
                    HTLEFT | HTTOPLEFT | HTBOTTOMLEFT => r.left = (r.left + dx).min(r.right - w),
                    HTRIGHT | HTTOPRIGHT | HTBOTTOMRIGHT => r.right = (r.right + dx).max(r.left + w),
                    _ => {}
                }
                match edge {
                    HTTOP | HTTOPLEFT | HTTOPRIGHT => r.top = (r.top + dy).min(r.bottom - h),
                    HTBOTTOM | HTBOTTOMLEFT | HTBOTTOMRIGHT => r.bottom = (r.bottom + dy).max(r.top + h),
                    _ => {}
                }
                let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
            }
            WM_LBUTTONUP if s.sizing.get().is_some() => {
                let _ = ReleaseCapture();
            }
            // Something else took the mouse: whatever was held is let go.
            WM_CAPTURECHANGED if s.least.get().is_some() => {
                if s.sizing.take().is_none() {
                    push(Input::Up(f32::MIN, f32::MIN));
                }
            }
            WM_NCCALCSIZE if s.least.get().is_some() && wp.0 != 0 => {
                if IsZoomed(hwnd).as_bool() {
                    let (r, out) = (&mut *(lp.0 as *mut RECT), overhang(hwnd));
                    *r = RECT { left: r.left + out, top: r.top + out, right: r.right - out, bottom: r.bottom - out };
                }
            }
            // Without this Windows would paint its old frame over our picture.
            WM_NCACTIVATE if s.least.get().is_some() => return DefWindowProcW(hwnd, msg, wp, LPARAM(-1)),
            WM_GETMINMAXINFO if s.least.get().is_some() => {
                let ((w, h), k) = (s.least.get().unwrap_or_default(), s.scale.get());
                (*(lp.0 as *mut MINMAXINFO)).ptMinTrackSize = POINT { x: (w * k) as i32, y: (h * k) as i32 };
            }
            WM_SIZE if s.least.get().is_some() => push(Input::Paint),
            WM_MOUSEMOVE => {
                if !s.inside.replace(true) {
                    let _ = TrackMouseEvent(&mut TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    });
                }
                let (x, y) = at();
                let mut q = s.queue.borrow_mut();
                // Only the newest position matters.
                if let Some(Input::Move(..)) = q.back() {
                    q.pop_back();
                }
                q.push_back(Input::Move(x, y));
            }
            WM_MOUSELEAVE => {
                s.inside.set(false);
                push(Input::Leave);
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                SetCapture(hwnd);
                let (x, y) = at();
                push(Input::Down(x, y));
            }
            WM_LBUTTONUP => {
                let (x, y) = at();
                push(Input::Up(x, y));
                let _ = ReleaseCapture();
            }
            WM_RBUTTONDOWN => {
                let (x, y) = at();
                push(Input::RightDown(x, y));
            }
            WM_MOUSEWHEEL => push(Input::Wheel(((wp.0 >> 16) as i16) as f32 / 120.0)),
            // Held down: only moving goes on and on.
            WM_KEYDOWN if s.calm.get() && lp.0 >> 30 & 1 == 1 && !matches!(wp.0, 0x09 | 0x21..=0x28) => {}
            WM_KEYDOWN => push(Input::Key(wp.0 as u32, held_mods())),
            WM_SYSKEYDOWN if s.all_keys.get() => push(Input::Key(wp.0 as u32, held_mods())),
            WM_KEYUP | WM_SYSKEYUP if s.all_keys.get() => push(Input::KeyUp(wp.0 as u32)),
            WM_SYSCHAR | WM_SYSCOMMAND if s.all_keys.get() && msg == WM_SYSCHAR => {}
            WM_CHAR => {
                let unit = wp.0 as u16;
                if (0xD800..0xDC00).contains(&unit) {
                    s.half.set(unit);
                } else if let Some(Ok(c)) = char::decode_utf16([s.half.take(), unit].into_iter().filter(|&u| u != 0)).next() {
                    push(Input::Char(c));
                }
            }
            WM_ACTIVATE => {
                // Coming back draws once more: a text caret, for example, belongs to the active window only.
                push(if wp.0 & 0xFFFF == WA_INACTIVE as usize { Input::Blur } else { Input::Paint });
                return DefWindowProcW(hwnd, msg, wp, lp);
            }
            WM_SETCURSOR if lp.0 & 0xFFFF == HTCLIENT as isize => {
                SetCursor(cursor(s));
                return LRESULT(1);
            }
            WM_INPUT => {
                crate::senses::hear(lp);
                return DefWindowProcW(hwnd, msg, wp, lp);
            }
            WM_TIMER => push(Input::Timer),
            WM_CLOSE => push(Input::Close),
            WM_SETTINGCHANGE | WM_THEMECHANGED | WM_DISPLAYCHANGE => push(Input::Theme),
            WM_HOTKEY => push(Input::Hotkey(wp.0)),
            WM_POWERBROADCAST => {
                match wp.0 as u32 {
                    PBT_APMSUSPEND => last_call(),
                    PBT_APMRESUMEAUTOMATIC => push(Input::Wake),
                    _ => {}
                }
                return LRESULT(1);
            }
            WM_ENDSESSION if wp.0 != 0 => last_call(),
            WM_PAINT => {
                let _ = ValidateRect(Some(hwnd), None);
                push(Input::Paint);
            }
            WM_ERASEBKGND => return LRESULT(1),
            WM_DPICHANGED => {
                s.scale.set((wp.0 & 0xFFFF) as f32 / 96.0);
                let r = *(lp.0 as *const RECT);
                let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                push(Input::Paint);
            }
            WM_NCHITTEST => {
                let (height, buttons) = s.caption.get();
                if height > 0.0 {
                    let mut r = RECT::default();
                    let _ = GetWindowRect(hwnd, &mut r);
                    let k = s.scale.get();
                    if IsZoomed(hwnd).as_bool() {
                        let out = overhang(hwnd);
                        r = RECT { left: r.left + out, top: r.top + out, right: r.right - out, bottom: r.bottom - out };
                    }
                    let (x, y) = ((lp.0 as i16) as i32 - r.left, ((lp.0 >> 16) as i16) as i32 - r.top);
                    if s.least.get().is_some()
                        && !IsZoomed(hwnd).as_bool()
                        && let Some(edge) = edge(&r, x, y, k)
                    {
                        return LRESULT(edge as isize);
                    }
                    if (y as f32) < height * k && (x as f32) < (r.right - r.left) as f32 - buttons * k {
                        return LRESULT(HTCAPTION as isize);
                    }
                }
                return DefWindowProcW(hwnd, msg, wp, lp);
            }
            // Explorer sends clicks on the tray icon straight to the window, past the queue our loop reads.
            WM_APP..0xC000 if InSendMessageEx(None) != 0 => {
                let _ = PostMessageW(Some(hwnd), msg, wp, lp);
            }
            0xC000.. => push(Input::Named(msg)),
            _ => return DefWindowProcW(hwnd, msg, wp, lp),
        }
        LRESULT(0)
    }
}

/// Pixels per line in the memory of a picture. The system leaves gaps after lines of odd lengths and does not tell how
/// big they are; at multiples of 16 there are none.
fn line(width: i32) -> i32 {
    (width + 15) & !15
}

/// A see-through picture for a layered window, drawn by the processor so that no graphics driver has to
/// be loaded for a small menu. Fully transparent pixels let clicks through.
pub struct Layer {
    target: ID2D1DeviceContext,
    surface: IDXGISurface1,
    pub width: i32,
    pub height: i32,
}

impl Layer {
    /// Size in physical pixels.
    pub fn new(gfx: &Gfx, width: i32, height: i32) -> Result<Layer> {
        unsafe {
            let (d3d, d2d) = gfx.soft()?;
            let mut texture = None;
            d3d.CreateTexture2D(
                &D3D11_TEXTURE2D_DESC {
                    Width: line(width) as u32,
                    Height: height as u32,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                    MiscFlags: D3D11_RESOURCE_MISC_GDI_COMPATIBLE.0 as u32,
                    ..Default::default()
                },
                None,
                Some(&mut texture),
            )?;
            let surface: IDXGISurface1 = texture.unwrap().cast()?;
            let target = d2d.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            target.SetTarget(&target.CreateBitmapFromDxgiSurface(&surface, None)?);
            target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            Ok(Layer { target, surface, width, height })
        }
    }

    /// The picture itself, not a copy: premultiplied BGRA, and how many bytes lie between the starts of two lines.
    pub fn pixels(&self) -> Option<(&[u8], usize)> {
        let (mut b, bytes) = (BITMAP::default(), line(self.width) as usize * 4);
        unsafe {
            // Handing out the DC also waits until everything is drawn. The bitmap in it is the memory of our texture.
            let dc = self.surface.GetDC(false).ok()?;
            GetObjectW(GetCurrentObject(dc, OBJ_BITMAP), size_of::<BITMAP>() as i32, Some(&mut b as *mut _ as _));
            self.surface.ReleaseDC(Some(&RECT::default())).ok()?;
            let there = !b.bmBits.is_null() && b.bmWidthBytes as usize == bytes && b.bmHeight == self.height;
            there.then(|| (std::slice::from_raw_parts(b.bmBits as *const u8, bytes * self.height as usize), bytes))
        }
    }

    /// Draws one frame and puts it on the screen at `x, y` (physical pixels).
    pub fn draw(&self, gfx: &Gfx, window: &Window, x: i32, y: i32, paint: impl FnOnce(&Canvas)) -> Result<()> {
        self.draw_part(gfx, window, x, y, rect(0.0, 0.0, 1e5, 1e5), paint)
    }

    /// Draws and sends only what lies in `part` (design units); everything else stays as it was.
    pub fn draw_part(&self, gfx: &Gfx, window: &Window, x: i32, y: i32, part: Rect, paint: impl FnOnce(&Canvas)) -> Result<()> {
        unsafe {
            let k = window.scale();
            let px = |v: f32, max: i32| (v as i32).clamp(0, max);
            let dirty = RECT {
                left: px((part.x * k).floor(), self.width),
                top: px((part.y * k).floor(), self.height),
                right: px(((part.x + part.w) * k).ceil(), self.width),
                bottom: px(((part.y + part.h) * k).ceil(), self.height),
            };
            let [left, top, right, bottom] = [dirty.left, dirty.top, dirty.right, dirty.bottom].map(|v| v as f32 / k);
            self.target.SetDpi(k * 96.0, k * 96.0);
            self.target.BeginDraw();
            self.target.PushAxisAlignedClip(&D2D_RECT_F { left, top, right, bottom }, D2D1_ANTIALIAS_MODE_ALIASED);
            self.target.Clear(None);
            paint(&Canvas::new(gfx, self.target.cast()?)?);
            self.target.PopAxisAlignedClip();
            self.target.EndDraw(None, None)?;
            let dc = self.surface.GetDC(false)?;
            let sent = UpdateLayeredWindowIndirect(
                window.hwnd,
                &UPDATELAYEREDWINDOWINFO {
                    cbSize: size_of::<UPDATELAYEREDWINDOWINFO>() as u32,
                    pptDst: &POINT { x, y },
                    psize: &SIZE { cx: self.width, cy: self.height },
                    hdcSrc: dc,
                    pptSrc: &POINT::default(),
                    pblend: &BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8, BlendFlags: 0 },
                    dwFlags: ULW_ALPHA,
                    prcDirty: &dirty,
                    ..Default::default()
                },
            )
            .ok();
            // Nothing was changed through the DC.
            self.surface.ReleaseDC(Some(&RECT::default()))?;
            sent
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pixels_lie_where_they_should() {
        let gfx = Gfx::new().unwrap();
        let window = Window::new("test", WS_POPUP, WS_EX_LAYERED, 0, 0, 1, 1).unwrap();
        window.set_scale(1.0);
        for width in [1, 33, 1050, 1366, 1367, 1920] {
            let layer = Layer::new(&gfx, width, 9).unwrap();
            layer.draw(&gfx, &window, 0, 0, |c| c.fill(rect(width as f32 - 1.0, 7.0, 1.0, 1.0), 0.0, crate::gfx::rgb(0x102030))).unwrap();
            let (all, stride) = layer.pixels().unwrap();
            let at = 7 * stride + (width as usize - 1) * 4;
            assert_eq!(all[at..at + 4], [0x30, 0x20, 0x10, 255]);
            assert_eq!(all.iter().filter(|&&b| b != 0).count(), 4);
        }
    }
}
