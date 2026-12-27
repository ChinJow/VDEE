//! Drawing: colours, icons, text and easing on top of Direct2D. Units are 1/96 inch.

use crate::config::Theme;
use std::cell::{OnceCell, RefCell};
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::core::{HSTRING, Interface, Result, w};
use windows_numerics::{Matrix3x2, Vector2};

pub type Color = D2D1_COLOR_F;

pub const fn rgb(hex: u32) -> Color {
    Color {
        r: ((hex >> 16) & 255) as f32 / 255.0,
        g: ((hex >> 8) & 255) as f32 / 255.0,
        b: (hex & 255) as f32 / 255.0,
        a: 1.0,
    }
}

/// The same colour, `a` times as solid.
pub const fn alpha(c: Color, a: f32) -> Color {
    Color { a: c.a * a, ..c }
}

pub fn mix(a: Color, b: Color, t: f32) -> Color {
    let m = |x: f32, y: f32| x + (y - x) * t;
    Color { r: m(a.r, b.r), g: m(a.g, b.g), b: m(a.b, b.b), a: m(a.a, b.a) }
}

/// Colours taken from the logo, the same in both themes.
pub const BLUE: Color = rgb(0x5E9BFA);
pub const LILAC: Color = rgb(0xB18AF2);
pub const MINT: Color = rgb(0x6FE3D6);
pub const RED: Color = rgb(0xF2453F);

#[derive(Clone, Copy)]
pub struct Palette {
    pub dark: bool,
    /// Window background.
    pub back: Color,
    /// Cards and menu buttons.
    pub surface: Color,
    /// Controls lying on a surface.
    pub raised: Color,
    pub line: Color,
    pub text: Color,
    /// Explanations. Readable on `back` and `surface` (at least 4.5:1).
    pub muted: Color,
    pub accent: Color,
    pub good: Color,
    pub bad: Color,
    pub shadow: Color,
}

static DARK: Palette = Palette {
    dark: true,
    back: rgb(0x111218),
    surface: rgb(0x191B23),
    raised: rgb(0x262934),
    line: Color { r: 1.0, g: 1.0, b: 1.0, a: 0.08 },
    text: rgb(0xEDEFF7),
    muted: rgb(0x969CB2),
    accent: rgb(0x7FAEFF),
    good: rgb(0x5FD9A8),
    bad: rgb(0xFF7A74),
    shadow: Color { r: 0.0, g: 0.0, b: 0.0, a: 0.45 },
};

static LIGHT: Palette = Palette {
    dark: false,
    back: rgb(0xF1F2F8),
    surface: rgb(0xFFFFFF),
    raised: rgb(0xE8EAF3),
    line: Color { r: 0.07, g: 0.09, b: 0.2, a: 0.10 },
    text: rgb(0x191C29),
    muted: rgb(0x5B6179),
    accent: rgb(0x3F6FE0),
    good: rgb(0x14835A),
    bad: rgb(0xC9302B),
    shadow: Color { r: 0.10, g: 0.12, b: 0.28, a: 0.22 },
};

impl Palette {
    pub fn of(theme: Theme) -> &'static Palette {
        let dark = match theme {
            Theme::Dark => true,
            Theme::Light => false,
            Theme::Auto => !windows_is_light(),
        };
        if dark { &DARK } else { &LIGHT }
    }
}

fn windows_is_light() -> bool {
    let (mut v, mut n) = (0u32, 4u32);
    unsafe {
        let key = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
        let _ = RegGetValueW(HKEY_CURRENT_USER, key, w!("AppsUseLightTheme"), RRF_RT_REG_DWORD, None, Some(&mut v as *mut _ as _), Some(&mut n));
    }
    v == 1
}

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

pub const fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect { x, y, w, h }
}

impl Rect {
    pub fn has(&self, x: f32, y: f32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.w && y < self.y + self.h
    }
    /// Smaller on every side by `d` (bigger when negative).
    pub fn inset(&self, d: f32) -> Rect {
        rect(self.x + d, self.y + d, self.w - 2.0 * d, self.h - 2.0 * d)
    }
    fn d2d(&self) -> D2D_RECT_F {
        D2D_RECT_F { left: self.x, top: self.y, right: self.x + self.w, bottom: self.y + self.h }
    }
}

// ---- movement ----

/// Fast start, soft landing. `t` runs 0..1.
pub fn ease_out(t: f32) -> f32 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(4)
}

/// Lands with one small overshoot, like something with weight.
pub fn spring(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (-6.5 * t).exp() * (t * 8.0).cos() * (1.0 - t)
}

/// A value that glides to where it is told to go.
#[derive(Clone, Copy, Debug)]
pub struct Glide {
    pub now: f32,
    pub to: f32,
}

impl Glide {
    pub const fn at(v: f32) -> Self {
        Glide { now: v, to: v }
    }
    /// Moves on by `dt` seconds; `speed` around 14 feels quick, 8 calm. True while still moving.
    pub fn step(&mut self, dt: f32, speed: f32) -> bool {
        let d = self.to - self.now;
        if d.abs() < 0.002 {
            self.now = self.to;
            return false;
        }
        self.now += d * (1.0 - (-speed * dt).exp());
        true
    }
}

// ---- text ----

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum Align {
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy, PartialEq)]
pub struct Style {
    pub size: f32,
    pub weight: i32,
    pub align: Align,
    /// Break long text into lines instead of ending it with "…".
    pub wrap: bool,
    /// All digits equally wide, so that a running clock stands still.
    pub clock: bool,
}

pub const fn style(size: f32, weight: i32) -> Style {
    Style { size, weight, align: Align::Left, wrap: false, clock: false }
}

impl Style {
    pub const fn center(self) -> Self {
        Style { align: Align::Center, ..self }
    }
    pub const fn right(self) -> Self {
        Style { align: Align::Right, ..self }
    }
    pub const fn wrap(self) -> Self {
        Style { wrap: true, ..self }
    }
    pub const fn clock(self) -> Self {
        Style { clock: true, ..self }
    }
}

// ---- icons ----

macro_rules! icons {
    ($($name:ident = $path:expr;)*) => {
        /// Line icons on a 24 x 24 grid.
        #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
        pub enum Icon { $($name),* }
        impl Icon {
            fn path(self) -> &'static str { match self { $(Icon::$name => $path),* } }
        }
    };
}

icons! {
    Save = "M5.5 3.5H16L20.5 8v10.5a2 2 0 0 1-2 2h-13a2 2 0 0 1-2-2v-13a2 2 0 0 1 2-2z M8 3.8V8h7V3.8 M7.5 20.2V13.5h9v6.7";
    Replay = "M3.6 9.2A9 9 0 1 1 3 12 M3.4 4.4v5h5 M10.2 8.9v6.2l5-3.1z";
    Mic = "M12 3a3 3 0 0 1 3 3v5a3 3 0 0 1-6 0V6a3 3 0 0 1 3-3z M5.5 10.5v.5a6.5 6.5 0 0 0 13 0v-.5 M12 17.5v3.5 M8.8 21h6.4";
    Gear = "M10.28 5.11L10.61 2.7A9.4 9.4 0 0 1 13.39 2.7L13.72 5.11A7.1 7.1 0 0 1 15.66 5.91L17.59 4.44A9.4 9.4 0 0 1 19.56 6.41L18.09 8.34A7.1 7.1 0 0 1 18.89 10.28L21.3 10.61A9.4 9.4 0 0 1 21.3 13.39L18.89 13.72A7.1 7.1 0 0 1 18.09 15.66L19.56 17.59A9.4 9.4 0 0 1 17.59 19.56L15.66 18.09A7.1 7.1 0 0 1 13.72 18.89L13.39 21.3A9.4 9.4 0 0 1 10.61 21.3L10.28 18.89A7.1 7.1 0 0 1 8.34 18.09L6.41 19.56A9.4 9.4 0 0 1 4.44 17.59L5.91 15.66A7.1 7.1 0 0 1 5.11 13.72L2.7 13.39A9.4 9.4 0 0 1 2.7 10.61L5.11 10.28A7.1 7.1 0 0 1 5.91 8.34L4.44 6.41A9.4 9.4 0 0 1 6.41 4.44L8.34 5.91A7.1 7.1 0 0 1 10.28 5.11z M12 8.7a3.3 3.3 0 1 0 0 6.6 3.3 3.3 0 0 0 0-6.6z";
    Power = "M12 3.5v8 M7.2 6.6a7.5 7.5 0 1 0 9.6 0";
    Send = "M20.5 3.5L10.5 13.5 M20.5 3.5l-6.3 17-3.7-7-7-3.7z";
    Screen = "M4.5 4h15A1.5 1.5 0 0 1 21 5.5v10a1.5 1.5 0 0 1-1.5 1.5h-15A1.5 1.5 0 0 1 3 15.5v-10A1.5 1.5 0 0 1 4.5 4z M12 17v3.5 M8 20.5h8";
    Window = "M4.5 4.5h15A1.5 1.5 0 0 1 21 6v12a1.5 1.5 0 0 1-1.5 1.5h-15A1.5 1.5 0 0 1 3 18V6a1.5 1.5 0 0 1 1.5-1.5z M3 9h18 M6 6.8h.01 M8.5 6.8h.01";
    Camera = "M4.5 6.5h9A1.5 1.5 0 0 1 15 8v8a1.5 1.5 0 0 1-1.5 1.5h-9A1.5 1.5 0 0 1 3 16V8a1.5 1.5 0 0 1 1.5-1.5z M15 10.7l6-3.2v9l-6-3.2z";
    Speaker = "M4 9.5v5h3.5L12 18.5v-13L7.5 9.5z M15.5 9a4.2 4.2 0 0 1 0 6 M18.2 6.3a8 8 0 0 1 0 11.4";
    Keys = "M4 6.5h16A1.5 1.5 0 0 1 21.5 8v8a1.5 1.5 0 0 1-1.5 1.5H4A1.5 1.5 0 0 1 2.5 16V8A1.5 1.5 0 0 1 4 6.5z M6.5 10h.01 M10 10h.01 M13.5 10h.01 M17 10h.01 M8 14h8";
    Folder = "M3 7a1.5 1.5 0 0 1 1.5-1.5h4.7l2.3 2.5h8A1.5 1.5 0 0 1 21 9.5v8a1.5 1.5 0 0 1-1.5 1.5h-15A1.5 1.5 0 0 1 3 17.5z";
    Close = "M6.5 6.5l11 11 M17.5 6.5l-11 11";
    Minimize = "M6 12h12";
    Check = "M5 12.5l4.7 4.7L19 7.5";
    Down = "M6.5 9.5L12 15l5.5-5.5";
    Warning = "M12 4L2.8 19.5h18.4z M12 10v4.5 M12 17h.01";
    Play = "M8 5.2v13.6L18.8 12z";
    Pause = "M8.7 5.5v13 M15.3 5.5v13";
    Split = "M6 3.2a2.8 2.8 0 1 0 0 5.6 2.8 2.8 0 0 0 0-5.6z M6 15.2a2.8 2.8 0 1 0 0 5.6 2.8 2.8 0 0 0 0-5.6z M8.4 7.6L20 18.5 M8.4 16.4L20 5.5";
    Crop = "M6.5 2.5v15h15 M2.5 6.5h15v15";
    Trash = "M4 6.5h16 M9 6.5v-3h6v3 M6 6.5l1 14h10l1-14 M10.2 10.5v6 M13.8 10.5v6";
    Undo = "M8 5L3.5 9.5 8 14 M3.5 9.5H15a5 5 0 0 1 0 10h-4";
    Redo = "M16 5l4.5 4.5L16 14 M20.5 9.5H9a5 5 0 0 0 0 10h4";
    Plus = "M12 5v14 M5 12h14";
    Left = "M14.5 6L8.5 12l6 6";
    Right = "M9.5 6l6 6-6 6";
    Maximize = "M6.5 6.5h11v11h-11z";
    Restore = "M5.5 9h9.5v9.5H5.5z M9 9V5.5h9.5V15H15";
    Info = "M12 3.5a8.5 8.5 0 1 0 0 17 8.5 8.5 0 0 0 0-17z M12 11.2v4.8 M12 8h.01";
    Flag = "M6 21V4h12l-2.8 4.2L18 12.5H6";
    Pen = "M4 20l1.1-4.4L16 4.7a2 2 0 0 1 2.8 0l.5.5a2 2 0 0 1 0 2.8L8.4 18.9z M13.9 6.8l3.3 3.3";
    Marker = "M14.3 3.4l5.9 5.9-7.3 6.9H8.7L7 14.5v-4.2z M8 15.5L5.6 17.9 M3.5 21h17";
    Arrow = "M5.5 18.5l13-13 M9 5.5h9.5V15";
    Square = "M5.5 5h13A1.5 1.5 0 0 1 20 6.5v11a1.5 1.5 0 0 1-1.5 1.5h-13A1.5 1.5 0 0 1 4 17.5v-11A1.5 1.5 0 0 1 5.5 5z";
    Oval = "M12 5.2a8.6 6.8 0 1 0 0 13.6 8.6 6.8 0 0 0 0-13.6z";
    Line = "M5.5 18.5l13-13";
    Pointer = "M5.5 3.8l13.4 7.1-5.9 1.8-2.7 5.6z";
    Zoom = "M10.5 4a6.5 6.5 0 1 0 0 13 6.5 6.5 0 0 0 0-13z M15.3 15.3l5.2 5.2 M10.5 7.8v5.4 M7.8 10.5h5.4";
    Layers = "M12 3.5L3 8.5l9 5 9-5z M3.5 12.5l8.5 4.7 8.5-4.7 M3.5 16.5l8.5 4.7 8.5-4.7";
    Cat = "M4.5 4.5l4 2.6a9 9 0 0 1 7 0l4-2.6v8a7.5 7.5 0 0 1-15 0z M9 11.8h.01 M15 11.8h.01 M10.5 15l1.5 1 1.5-1";
    Mouse = "M12 3a6 6 0 0 1 6 6v6a6 6 0 0 1-12 0V9a6 6 0 0 1 6-6z M12 6.5v4";
    Picture = "M4.5 5h15A1.5 1.5 0 0 1 21 6.5v11a1.5 1.5 0 0 1-1.5 1.5h-15A1.5 1.5 0 0 1 3 17.5v-11A1.5 1.5 0 0 1 4.5 5z M3.5 16l5-5 4.5 4.5 3-3 4.5 4.5 M15.5 9h.01";
    Text = "M5 7V4.5h14V7 M12 4.5v15 M9 19.5h6";
    Clock = "M12 3.5a8.5 8.5 0 1 0 0 17 8.5 8.5 0 0 0 0-17z M12 7.5V12l3 2";
    Timer = "M12 6a7.5 7.5 0 1 0 0 15 7.5 7.5 0 0 0 0-15z M12 9.5v4 M9.5 3h5 M12 3v3 M18.5 6.5l1 1";
    Counter = "M4 12h6 M7 9v6 M14 8.5l3-2.5v12 M14 18h6";
    Face = "M12 3.5a8.5 8.5 0 1 0 0 17 8.5 8.5 0 0 0 0-17z M9 9.5h.01 M15 9.5h.01 M12 13a2.2 2.2 0 1 0 0 4.4 2.2 2.2 0 0 0 0-4.4z";
    Film = "M4.5 5h15A1.5 1.5 0 0 1 21 6.5v11a1.5 1.5 0 0 1-1.5 1.5h-15A1.5 1.5 0 0 1 3 17.5v-11A1.5 1.5 0 0 1 4.5 5z M8 5v14 M16 5v14 M3 9.7h5 M3 14.3h5 M16 9.7h5 M16 14.3h5";
    Globe = "M12 3.5a8.5 8.5 0 1 0 0 17 8.5 8.5 0 0 0 0-17z M3.5 12h17 M12 3.5c2.5 2.3 3.6 5.2 3.6 8.5c0 3.3-1.1 6.2-3.6 8.5c-2.5-2.3-3.6-5.2-3.6-8.5c0-3.3 1.1-6.2 3.6-8.5z";
    Blur = "M12 3.5C8.5 7.5 6 10.8 6 14a6 6 0 0 0 12 0C18 10.8 15.5 7.5 12 3.5z";
    Cover = "M5 5h14v14H5z M5 19L19 5 M5 12l7-7 M12 19l7-7";
    Eye = "M2.5 12C5 7.5 8.3 5.5 12 5.5C15.7 5.5 19 7.5 21.5 12C19 16.5 15.7 18.5 12 18.5C8.3 18.5 5 16.5 2.5 12z M12 9a3 3 0 1 0 0 6 3 3 0 0 0 0-6z";
    EyeOff = "M4 4l16 16 M6.5 7C4.9 8.2 3.6 9.9 2.5 12c2.5 4.5 5.8 6.5 9.5 6.5c1.6 0 3.1-.4 4.5-1.1 M10 5.7c.7-.1 1.3-.2 2-.2c3.7 0 7 2 9.5 6.5c-.8 1.4-1.7 2.6-2.7 3.5";
    Up = "M6.5 14.5L12 9l5.5 5.5";
    Copy = "M9 8.5h9.5a1 1 0 0 1 1 1V19a1 1 0 0 1-1 1H9a1 1 0 0 1-1-1V9.5a1 1 0 0 1 1-1z M5.5 15.5h-1a1 1 0 0 1-1-1V5a1 1 0 0 1 1-1H14a1 1 0 0 1 1 1v.8";
}

// ---- shared resources ----

pub struct Gfx {
    pub d2d: ID2D1Factory,
    pub dw: IDWriteFactory,
    font: HSTRING,
    /// Lines with round ends and corners.
    pub round: ID2D1StrokeStyle,
    formats: RefCell<HashMap<(u32, i32, Align, bool), IDWriteTextFormat>>,
    shapes: RefCell<HashMap<*const u8, ID2D1PathGeometry>>,
    /// Finished text, so that only new text costs anything while something moves.
    layouts: RefCell<HashMap<u64, IDWriteTextLayout>>,
    soft: OnceCell<(ID3D11Device, ID2D1Device)>,
}

impl Gfx {
    pub fn new() -> Result<Gfx> {
        unsafe {
            let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let mut fonts = None;
            dw.GetSystemFontCollection(&mut fonts, false)?;
            let font = ["Segoe UI Variable Text", "Segoe UI"]
                .map(HSTRING::from)
                .into_iter()
                .find(|name| {
                    let (mut i, mut there) = (0, windows::core::BOOL(0));
                    fonts.as_ref().is_some_and(|f| f.FindFamilyName(name, &mut i, &mut there).is_ok()) && there.as_bool()
                })
                .unwrap_or_default();
            let round = d2d.CreateStrokeStyle(
                &D2D1_STROKE_STYLE_PROPERTIES {
                    startCap: D2D1_CAP_STYLE_ROUND,
                    endCap: D2D1_CAP_STYLE_ROUND,
                    dashCap: D2D1_CAP_STYLE_ROUND,
                    lineJoin: D2D1_LINE_JOIN_ROUND,
                    miterLimit: 1.0,
                    dashStyle: D2D1_DASH_STYLE_SOLID,
                    dashOffset: 0.0,
                },
                None,
            )?;
            Ok(Gfx { d2d, dw, font, round, formats: RefCell::default(), shapes: RefCell::default(), layouts: RefCell::default(), soft: OnceCell::new() })
        }
    }

    /// Draws on the processor and on the calling thread only: for pictures this small, waking helper
    /// threads costs more than it saves.
    pub fn soft(&self) -> Result<&(ID3D11Device, ID2D1Device)> {
        if self.soft.get().is_none() {
            let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT
                | D3D11_CREATE_DEVICE_SINGLETHREADED
                | D3D11_CREATE_DEVICE_PREVENT_INTERNAL_THREADING_OPTIMIZATIONS;
            let mut d3d = None;
            unsafe {
                D3D11CreateDevice(None, D3D_DRIVER_TYPE_WARP, HMODULE::default(), flags, None, D3D11_SDK_VERSION, Some(&mut d3d), None, None)?;
                let d3d = d3d.unwrap();
                let d2d = self.d2d.cast::<ID2D1Factory1>()?.CreateDevice(&d3d.cast::<IDXGIDevice>()?)?;
                let _ = self.soft.set((d3d, d2d));
            }
        }
        Ok(self.soft.get().unwrap())
    }

    fn format(&self, s: Style) -> Result<IDWriteTextFormat> {
        let key = (s.size.to_bits(), s.weight, s.align, s.wrap);
        if let Some(f) = self.formats.borrow().get(&key) {
            return Ok(f.clone());
        }
        unsafe {
            let f = self.dw.CreateTextFormat(
                &self.font,
                None,
                DWRITE_FONT_WEIGHT(s.weight),
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                s.size,
                w!("en-us"),
            )?;
            f.SetTextAlignment(match s.align {
                Align::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
                Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
                Align::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
            })?;
            if s.wrap {
                f.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, (s.size * 1.42).round(), (s.size * 1.1).round())?;
            } else {
                f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                let sign = self.dw.CreateEllipsisTrimmingSign(&f)?;
                f.SetTrimming(&DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, ..Default::default() }, &sign)?;
            }
            self.formats.borrow_mut().insert(key, f.clone());
            Ok(f)
        }
    }

    pub fn layout(&self, text: &str, s: Style, w: f32, h: f32) -> Result<IDWriteTextLayout> {
        let mut hash = DefaultHasher::new();
        (text, s.size.to_bits(), s.weight, s.align, s.wrap, s.clock, w.to_bits(), h.to_bits()).hash(&mut hash);
        let key = hash.finish();
        if let Some(l) = self.layouts.borrow().get(&key) {
            return Ok(l.clone());
        }
        let utf16: Vec<u16> = text.encode_utf16().collect();
        let l = unsafe { self.dw.CreateTextLayout(&utf16, &self.format(s)?, w, h)? };
        if s.clock {
            unsafe {
                let t = self.dw.CreateTypography()?;
                t.AddFontFeature(DWRITE_FONT_FEATURE { nameTag: DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES, parameter: 1 })?;
                l.SetTypography(&t, DWRITE_TEXT_RANGE { startPosition: 0, length: utf16.len() as u32 })?;
            }
        }
        let mut all = self.layouts.borrow_mut();
        // Clocks and typing keep making new ones.
        if all.len() > 300 {
            all.clear();
        }
        all.insert(key, l.clone());
        Ok(l)
    }

    /// Width and height `text` needs when it may be at most `max` wide.
    pub fn measure(&self, text: &str, s: Style, max: f32) -> (f32, f32) {
        let mut m = DWRITE_TEXT_METRICS::default();
        if let Ok(l) = self.layout(text, s, max, 10_000.0) {
            unsafe {
                let _ = l.GetMetrics(&mut m);
            }
        }
        (m.widthIncludingTrailingWhitespace.ceil(), m.height.ceil())
    }

    /// Turns SVG path data into a shape; every distinct string is only built once.
    pub fn shape(&self, svg: &'static str) -> Result<ID2D1PathGeometry> {
        if let Some(g) = self.shapes.borrow().get(&svg.as_ptr()) {
            return Ok(g.clone());
        }
        let g = unsafe {
            let g = self.d2d.CreatePathGeometry()?;
            let sink = g.Open()?;
            sink.SetFillMode(D2D1_FILL_MODE_WINDING);
            svg_path(svg, &sink);
            sink.Close()?;
            g
        };
        self.shapes.borrow_mut().insert(svg.as_ptr(), g.clone());
        Ok(g)
    }
}

/// The parts of SVG path syntax used here: M L H V C A Z, absolute and relative.
fn svg_path(svg: &str, sink: &ID2D1GeometrySink) {
    let commands: Vec<_> = svg.char_indices().filter(|(_, c)| c.is_ascii_alphabetic()).collect();
    let (mut x, mut y, mut sx, mut sy, mut open) = (0f32, 0f32, 0f32, 0f32, false);
    for (n, &(at, c)) in commands.iter().enumerate() {
        let end = commands.get(n + 1).map_or(svg.len(), |c| c.0);
        let v = numbers(&svg[at + 1..end], c.eq_ignore_ascii_case(&'a'));
        let rel = c.is_ascii_lowercase();
        let count = match c.to_ascii_uppercase() {
            'M' | 'L' => 2,
            'H' | 'V' => 1,
            'C' => 6,
            'A' => 7,
            _ => 0,
        };
        unsafe {
            if count == 0 {
                sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                (x, y, open) = (sx, sy, false);
                continue;
            }
            for (k, a) in v.chunks_exact(count).enumerate() {
                let (ox, oy) = if rel { (x, y) } else { (0.0, 0.0) };
                let p = |i: usize| Vector2 { X: ox + a[i], Y: oy + a[i + 1] };
                if !open && !c.eq_ignore_ascii_case(&'m') {
                    sink.BeginFigure(Vector2 { X: x, Y: y }, D2D1_FIGURE_BEGIN_FILLED);
                    open = true;
                }
                match c.to_ascii_uppercase() {
                    'M' if k == 0 => {
                        if open {
                            sink.EndFigure(D2D1_FIGURE_END_OPEN);
                        }
                        (x, y) = (p(0).X, p(0).Y);
                        (sx, sy) = (x, y);
                        sink.BeginFigure(p(0), D2D1_FIGURE_BEGIN_FILLED);
                        open = true;
                    }
                    'M' | 'L' => {
                        sink.AddLine(p(0));
                        (x, y) = (p(0).X, p(0).Y);
                    }
                    'H' => {
                        x = ox + a[0];
                        sink.AddLine(Vector2 { X: x, Y: y });
                    }
                    'V' => {
                        y = oy + a[0];
                        sink.AddLine(Vector2 { X: x, Y: y });
                    }
                    'C' => {
                        sink.AddBezier(&D2D1_BEZIER_SEGMENT { point1: p(0), point2: p(2), point3: p(4) });
                        (x, y) = (p(4).X, p(4).Y);
                    }
                    _ => {
                        sink.AddArc(&D2D1_ARC_SEGMENT {
                            point: p(5),
                            size: D2D_SIZE_F { width: a[0], height: a[1] },
                            rotationAngle: a[2],
                            sweepDirection: if a[4] > 0.5 { D2D1_SWEEP_DIRECTION_CLOCKWISE } else { D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE },
                            arcSize: if a[3] > 0.5 { D2D1_ARC_SIZE_LARGE } else { D2D1_ARC_SIZE_SMALL },
                        });
                        (x, y) = (p(5).X, p(5).Y);
                    }
                }
            }
        }
    }
    if open {
        unsafe { sink.EndFigure(D2D1_FIGURE_END_OPEN) };
    }
}

/// Numbers may touch: "1-2", ".5.5", and in arcs the flags "01".
fn numbers(s: &str, arc: bool) -> Vec<f32> {
    let b = s.as_bytes();
    let (mut out, mut i) = (Vec::new(), 0);
    while i < b.len() {
        if b[i] == b' ' || b[i] == b',' {
            i += 1;
            continue;
        }
        let start = i;
        if arc && matches!(out.len() % 7, 3 | 4) {
            out.push((b[i] - b'0') as f32);
            i += 1;
            continue;
        }
        let mut dot = false;
        while i < b.len() && (b[i].is_ascii_digit() || (b[i] == b'-' && i == start) || (b[i] == b'.' && !dot)) {
            dot |= b[i] == b'.';
            i += 1;
        }
        match s[start..i].parse() {
            Ok(v) => out.push(v),
            Err(_) => i += 1,
        }
    }
    out
}

// ---- drawing ----

pub struct Canvas<'a> {
    pub gfx: &'a Gfx,
    pub rt: ID2D1RenderTarget,
    brush: ID2D1SolidColorBrush,
}

impl<'a> Canvas<'a> {
    pub fn new(gfx: &'a Gfx, rt: ID2D1RenderTarget) -> Result<Canvas<'a>> {
        let brush = unsafe { rt.CreateSolidColorBrush(&rgb(0), None)? };
        Ok(Canvas { gfx, rt, brush })
    }

    pub fn ink(&self, c: Color) -> &ID2D1SolidColorBrush {
        unsafe { self.brush.SetColor(&c) };
        &self.brush
    }

    pub fn clear(&self, c: Color) {
        unsafe { self.rt.Clear(Some(&c)) };
    }

    pub fn circle(&self, x: f32, y: f32, r: f32, c: Color) {
        unsafe { self.rt.FillEllipse(&ellipse(x, y, r), self.ink(c)) };
    }

    pub fn ring(&self, x: f32, y: f32, r: f32, width: f32, c: Color) {
        unsafe { self.rt.DrawEllipse(&ellipse(x, y, r), self.ink(c), width, None) };
    }

    pub fn fill(&self, r: Rect, radius: f32, c: Color) {
        if radius == 0.0 {
            return unsafe { self.rt.FillRectangle(&r.d2d(), self.ink(c)) };
        }
        unsafe { self.rt.FillRoundedRectangle(&rounded(r, radius), self.ink(c)) };
    }

    /// The line lies fully inside `r`.
    pub fn outline(&self, r: Rect, radius: f32, width: f32, c: Color) {
        let r = r.inset(width / 2.0);
        unsafe { self.rt.DrawRoundedRectangle(&rounded(r, radius - width / 2.0), self.ink(c), width, None) };
    }

    /// Soft shadow around a rounded shape, `spread` wide. The middle of the shape stays empty.
    pub fn shadow(&self, r: Rect, radius: f32, spread: f32, c: Color) {
        let steps = (spread / 1.5).ceil();
        let width = spread / steps;
        // Starts a little inside, so that no gap shows when the shape lies slightly higher than its shadow.
        for i in -3..steps as i32 {
            let d = (i as f32 + 0.5) * width;
            let fade = (1.0 - d / spread).min(1.0);
            let ink = self.ink(alpha(c, fade * fade));
            unsafe { self.rt.DrawRoundedRectangle(&rounded(r.inset(-d), radius + d), ink, width, None) };
        }
    }

    pub fn line(&self, x0: f32, y0: f32, x1: f32, y1: f32, width: f32, c: Color) {
        let (a, b) = (Vector2 { X: x0, Y: y0 }, Vector2 { X: x1, Y: y1 });
        unsafe { self.rt.DrawLine(a, b, self.ink(c), width, &self.gfx.round) };
    }

    /// Straight blend from point `a` to point `b`.
    pub fn blend(&self, a: (f32, f32), b: (f32, f32), stops: &[(f32, Color)]) -> Result<ID2D1LinearGradientBrush> {
        unsafe {
            self.rt.CreateLinearGradientBrush(
                &D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                    startPoint: Vector2 { X: a.0, Y: a.1 },
                    endPoint: Vector2 { X: b.0, Y: b.1 },
                },
                None,
                &self.stops(stops)?,
            )
        }
    }

    fn stops(&self, stops: &[(f32, Color)]) -> Result<ID2D1GradientStopCollection> {
        let s: Vec<_> = stops.iter().map(|&(position, color)| D2D1_GRADIENT_STOP { position, color }).collect();
        unsafe { self.rt.CreateGradientStopCollection(&s, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP) }
    }

    pub fn fill_blend(&self, r: Rect, radius: f32, a: Color, b: Color) {
        if let Ok(brush) = self.blend((r.x, r.y), (r.x + r.w, r.y + r.h), &[(0.0, a), (1.0, b)]) {
            unsafe { self.rt.FillRoundedRectangle(&rounded(r, radius), &brush) };
        }
    }

    /// Soft light: `c` in the middle fading to nothing at `r`. Also used for shadows.
    pub fn glow(&self, x: f32, y: f32, r: f32, c: Color) {
        let stops = [(0.0, c), (0.35, alpha(c, 0.72)), (0.7, alpha(c, 0.22)), (1.0, alpha(c, 0.0))];
        self.radial(x, y, r, &stops);
    }

    pub fn radial(&self, x: f32, y: f32, r: f32, stops: &[(f32, Color)]) {
        let props = D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
            center: Vector2 { X: x, Y: y },
            gradientOriginOffset: Vector2 { X: 0.0, Y: 0.0 },
            radiusX: r,
            radiusY: r,
        };
        unsafe {
            if let Ok(brush) = self.stops(stops).and_then(|s| self.rt.CreateRadialGradientBrush(&props, None, &s)) {
                self.rt.FillEllipse(&ellipse(x, y, r), &brush);
            }
        }
    }

    /// A picture that fills all of `r`; what does not fit is cut off evenly.
    pub fn picture(&self, picture: &ID2D1Bitmap, r: Rect, radius: f32) {
        unsafe {
            let size = picture.GetSize();
            let k = (r.w / size.width).max(r.h / size.height);
            let (x, y) = (r.x + (r.w - size.width * k) / 2.0, r.y + (r.h - size.height * k) / 2.0);
            let place = D2D1_BRUSH_PROPERTIES { opacity: 1.0, transform: Matrix3x2 { M11: k, M12: 0.0, M21: 0.0, M22: k, M31: x, M32: y } };
            if let Ok(brush) = self.rt.CreateBitmapBrush(picture, None, Some(&place)) {
                self.rt.FillRoundedRectangle(&rounded(r, radius), &brush);
            }
        }
    }

    pub fn icon(&self, icon: Icon, x: f32, y: f32, size: f32, width: f32, c: Color) {
        let k = size / 24.0;
        self.shifted(x - size / 2.0, y - size / 2.0, k, || unsafe {
            if let Ok(g) = self.gfx.shape(icon.path()) {
                self.rt.DrawGeometry(&g, self.ink(c), width / k, &self.gfx.round);
            }
        });
    }

    /// One line is centred on the height of `r`; wrapped text starts at its top.
    pub fn text(&self, s: &str, r: Rect, st: Style, c: Color) {
        if let Ok(l) = self.gfx.layout(s, st, r.w.max(0.0), r.h.max(0.0)) {
            let at = Vector2 { X: r.x, Y: r.y };
            // The clock ticks all the time and has no pictures in it.
            let options = if st.clock { D2D1_DRAW_TEXT_OPTIONS_NONE } else { D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT };
            unsafe { self.rt.DrawTextLayout(at, &l, self.ink(c), options) };
        }
    }

    /// Draws with the origin moved to `x, y` and everything `k` times as big.
    pub fn shifted(&self, x: f32, y: f32, k: f32, draw: impl FnOnce()) {
        unsafe {
            let mut old = Matrix3x2::default();
            self.rt.GetTransform(&mut old);
            let m = Matrix3x2 { M11: k, M12: 0.0, M21: 0.0, M22: k, M31: x, M32: y };
            self.rt.SetTransform(&(m * old));
            draw();
            self.rt.SetTransform(&old);
        }
    }

    /// Draws `k` times as big around the point `x, y`.
    pub fn scaled(&self, x: f32, y: f32, k: f32, draw: impl FnOnce()) {
        self.shifted(x - x * k, y - y * k, k, draw);
    }

    /// Everything inside becomes see-through together.
    pub fn faded(&self, a: f32, draw: impl FnOnce()) {
        if a >= 0.999 {
            return draw();
        }
        if a <= 0.001 {
            return;
        }
        unsafe {
            let all = D2D_RECT_F { left: -1e6, top: -1e6, right: 1e6, bottom: 1e6 };
            let p = D2D1_LAYER_PARAMETERS {
                contentBounds: all,
                maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                maskTransform: Matrix3x2::identity(),
                opacity: a,
                ..Default::default()
            };
            self.rt.PushLayer(&p, None);
            draw();
            self.rt.PopLayer();
        }
    }

    pub fn clipped(&self, r: Rect, draw: impl FnOnce()) {
        unsafe {
            self.rt.PushAxisAlignedClip(&r.d2d(), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            draw();
            self.rt.PopAxisAlignedClip();
        }
    }
}

fn ellipse(x: f32, y: f32, r: f32) -> D2D1_ELLIPSE {
    D2D1_ELLIPSE { point: Vector2 { X: x, Y: y }, radiusX: r, radiusY: r }
}

fn rounded(r: Rect, radius: f32) -> D2D1_ROUNDED_RECT {
    let radius = radius.min(r.w / 2.0).min(r.h / 2.0).max(0.0);
    D2D1_ROUNDED_RECT { rect: r.d2d(), radiusX: radius, radiusY: radius }
}
