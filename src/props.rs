//! Turns the things of a scene into pictures on the graphics card, all of them side by side in one: the atlas.
//! That happens once, when a scene begins. While it is shown, nothing is drawn by the processor any more.

use crate::config::Rgb;
use crate::gfx::{Align, Canvas, Color, Gfx, Rect, Style, alpha, rect, rgb, style};
use crate::menu::Pixels;
use crate::ring::SEC;
use crate::senses::{self, cap};
use crate::show::Live;
use crate::stage;
use crate::studio::{Item, Kind, Thing};
use crate::toys::{self, Toy};
use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use windows::Win32::Foundation::{E_OUTOFMEMORY, GENERIC_READ};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Error, HSTRING, PCWSTR, Result, w};

/// Empty pixels around every drawing, so that no neighbour shines in.
const GAP: f32 = 2.0;
/// The largest picture every card can hold.
const HIGHEST: f32 = 16_384.0;
/// Pixels a moving picture may have in all its frames together (32 MB on the card).
/// ponytail: a longer or bigger one gets less sharp; a video file shows it better.
const MOST: f32 = 8e6;

/// A drawing that is part of a thing: where it lies next to the thing's middle, and where in the atlas.
#[derive(Clone, Copy, Default, Debug)]
pub struct Sprite {
    pub at: Rect,
    pub from: Rect,
}

/// What a thing consists of. Everything is measured from its middle.
pub enum Prop {
    Still(Sprite),
    /// Paws up, left one down, right one down, both down.
    Cat([Sprite; 4]),
    /// All keys up, and every key when it is down.
    Keys { up: Sprite, down: Vec<(u8, Sprite)> },
    /// A cap for every key; the ones pressed last, since when, and how many key presses were seen.
    Shortcuts { caps: Vec<(u8, Sprite)>, gap: f32, shown: Vec<u8>, at: i64, seen: u32 },
    /// By the pressed buttons.
    Mouse(Vec<Sprite>),
    /// Frames and the time each one ends; how long all take.
    Moving { frames: Vec<(Sprite, i64)>, all: i64 },
    /// Words that change: digits 0 to 9, a colon, and what stands in front; each with the room it takes.
    Digits { glyphs: Vec<(Sprite, f32)>, label: Option<(Sprite, f32)>, high: f32, plate: Option<[f32; 4]> },
    /// Mouth closed and open, then the same with closed eyes.
    Talker { faces: Vec<Sprite>, open_until: i64 },
    /// A camera, a video or a web page, and which of the pictures next to the atlas it is.
    Live(usize, Live),
    /// Drawn by the graphics card itself.
    Area,
}

/// Room for drawings that are painted later, all in one go.
pub struct Atlas<'a> {
    width: f32,
    /// Top, height and how far it is filled.
    rows: Vec<(f32, f32, f32)>,
    jobs: Vec<(Rect, Box<dyn FnOnce(&Canvas) + 'a>)>,
    pub full: bool,
}

impl<'a> Atlas<'a> {
    /// `video`: size of the video; nothing gets bigger than that.
    pub fn new(video: (f32, f32)) -> Atlas<'a> {
        let width = if video.0.max(video.1) + 2.0 * GAP <= 2048.0 { 2048.0 } else { 4096.0 };
        Atlas { width, rows: vec![], jobs: vec![], full: false }
    }

    /// Keeps room for a drawing. `draw` paints it with its left top corner at 0, 0.
    pub fn add(&mut self, w: f32, h: f32, draw: impl FnOnce(&Canvas) + 'a) -> Rect {
        let (w, h) = (w.ceil().max(1.0), h.ceil().max(1.0));
        // A row for drawings of about the same height.
        let row = self.rows.iter().position(|&(_, high, end)| h <= high && h * 1.4 >= high && end + w + GAP <= self.width);
        let row = row.unwrap_or_else(|| {
            self.rows.push((self.height(), h, GAP));
            self.rows.len() - 1
        });
        let (top, _, end) = &mut self.rows[row];
        let at = rect(*end, *top, w, h);
        if at.x + w + GAP > self.width || at.y + h + GAP > HIGHEST {
            if at.x == GAP {
                self.rows.pop();
            }
            self.full = true;
            return Rect::default();
        }
        *end += w + GAP;
        self.jobs.push((at, Box::new(draw)));
        at
    }

    fn height(&self) -> f32 {
        self.rows.last().map_or(GAP, |&(top, high, _)| top + high + GAP)
    }

    /// Paints everything and calls `done` with the pixels.
    pub fn paint<T>(self, gfx: &Gfx, wic: &IWICImagingFactory, done: impl FnOnce((u32, u32), &[u8]) -> Result<T>) -> Result<T> {
        let size = (self.width as u32, self.height() as u32);
        unsafe {
            let bitmap = wic.CreateBitmap(size.0, size.1, &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnLoad)?;
            let rt = gfx.d2d.CreateWicBitmapRenderTarget(
                &bitmap,
                &D2D1_RENDER_TARGET_PROPERTIES {
                    pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                    dpiX: 96.0,
                    dpiY: 96.0,
                    ..Default::default()
                },
            )?;
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            rt.BeginDraw();
            let c = Canvas::new(gfx, rt.clone())?;
            c.clear(alpha(rgb(0), 0.0));
            for (at, draw) in self.jobs {
                c.clipped(at, || c.shifted(at.x, at.y, 1.0, || draw(&c)));
            }
            rt.EndDraw(None, None)?;
            let lock = bitmap.Lock(std::ptr::null(), WICBitmapLockRead.0 as u32)?;
            let (mut length, mut bytes) = (0, std::ptr::null_mut());
            lock.GetDataPointer(&mut length, &mut bytes)?;
            done(size, std::slice::from_raw_parts(bytes, length as usize))
        }
    }
}

pub fn wic() -> Result<IWICImagingFactory> {
    unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
}

/// The atlas on the graphics card.
pub fn upload(device: &ID3D11Device, size: (u32, u32), pixels: &[u8]) -> Result<ID3D11Texture2D> {
    stage::picture(device, size, DXGI_FORMAT_B8G8R8A8_UNORM, D3D11_BIND_SHADER_RESOURCE, Some(pixels))
}

fn of(c: Rgb) -> Color {
    rgb(c.0)
}

/// A rectangle of this size around 0, 0.
fn around(w: f32, h: f32) -> Rect {
    rect(-w / 2.0, -h / 2.0, w, h)
}

/// Makes the drawings of one thing. `unit`: `Item::size` in pixels. The second result is its shape, see `Thing::place`.
/// `Err`: what the user should know.
pub fn make<'a>(thing: &Thing, unit: f32, gfx: &'a Gfx, wic: &IWICImagingFactory, atlas: &mut Atlas<'a>) -> std::result::Result<(Prop, (f32, f32)), String> {
    let i = &thing.item;
    let (colour, accent) = (of(i.colour), of(i.accent));
    Ok(match thing.kind {
        Kind::Cat => {
            let toy = if i.style == 1 { Toy::Keys } else { Toy::Bongos };
            let (w, h) = (unit, unit * toys::CAT.1 / toys::CAT.0);
            let sprites = [0, 1, 2, 3].map(|n| {
                let from = atlas.add(w, h, move |c| c.shifted(0.0, 0.0, w / toys::CAT.0, || toys::cat(c, toy, n & 1 != 0, n & 2 != 0, colour, accent)));
                Sprite { at: around(w, h), from }
            });
            (Prop::Cat(sprites), (1.0, h / w))
        }
        Kind::Keys => {
            let (keys, (columns, rows)) = layout(if i.style as usize >= PADS.len() { &i.what } else { PADS[i.style as usize] });
            if keys.is_empty() {
                return Err("None of the keys in your own key list is known.".into());
            }
            let (k, glow) = (unit / columns, unit / columns / 4.0);
            let place = move |r: Rect| rect(r.x * k, r.y * k, r.w * k, r.h * k).inset(k * 0.04);
            let caps: Vec<_> = keys.iter().map(|(_, name, r)| (name.clone(), place(*r))).collect();
            let (w, h) = (unit, k * rows);
            let up = atlas.add(w, h, move |c| caps.iter().for_each(|(name, r)| toys::key(c, *r, name, false, accent)));
            let down = keys.into_iter().map(|(key, name, r)| {
                let r = place(r);
                let from = atlas.add(r.w + 2.0 * glow, r.h + 2.0 * glow, move |c| toys::key(c, rect(glow, glow, r.w, r.h), &name, true, accent));
                (key, Sprite { at: rect(r.x - w / 2.0 - glow, r.y - h / 2.0 - glow, from.w, from.h), from })
            });
            (Prop::Keys { down: down.collect(), up: Sprite { at: around(w, h), from: up } }, (1.0, rows / columns))
        }
        Kind::Shortcuts => {
            let (mut caps, mut names): (Vec<(u8, Sprite)>, Vec<(String, Sprite)>) = Default::default();
            for key in 1..=254u8 {
                let Some(name) = cap(key) else { continue };
                if let Some((_, known)) = names.iter().find(|n| n.0 == name) {
                    caps.push((key, *known));
                    continue;
                }
                let words = gfx.measure(&name, style(40.0, 600), 1e4).0 * unit * 0.36 / 40.0 + unit * 0.6;
                let w = if name.chars().count() == 1 { unit } else { words.max(unit).round() };
                let shown = name.clone();
                let from = atlas.add(w, unit, move |c| toys::key(c, rect(0.0, 0.0, w, unit), &shown, false, accent));
                let sprite = Sprite { at: around(w, unit), from };
                names.push((name, sprite));
                caps.push((key, sprite));
            }
            (Prop::Shortcuts { caps, gap: unit * 0.12, shown: vec![], at: i64::MIN / 2, seen: senses::pressed() }, (3.0, 1.0))
        }
        Kind::Mouse => {
            let (w, h, glow) = (unit, unit * 1.5, unit / 10.0);
            let one = |n: u8| {
                let [left, right, middle] = [senses::LEFT, senses::RIGHT, senses::MIDDLE].map(|bit| n & bit != 0);
                let r = rect(glow, glow, w, h);
                let from = atlas.add(w + 2.0 * glow, h + 2.0 * glow, move |c| toys::mouse(c, r, left, middle, right, accent));
                Sprite { at: around(from.w, from.h), from }
            };
            (Prop::Mouse((0..8).map(one).collect()), (1.0, 1.5))
        }
        Kind::Picture => picture(&i.what, unit, wic, atlas)?,
        Kind::Text => {
            let words = Words::new(i, unit);
            let ((w, h), text) = (words.size(gfx, &i.what), i.what.clone());
            let from = atlas.add(w, h, move |c| words.draw(c, &text, w, h));
            (Prop::Still(Sprite { at: around(w, h), from }), (w / unit, h / unit))
        }
        Kind::Clock | Kind::Timer | Kind::Counter => {
            // The plate cannot be part of the drawings: it grows with the number.
            let plate = (i.style == 1).then_some(stage::colour(i.accent.0, 0.8));
            let words = Words { look: if i.style == 1 { 3 } else { i.style }, style: style(40.0, 700).clock(), ..Words::new(i, unit) };
            let mut add = |text: String| {
                let (w, h) = words.size(gfx, &text);
                let from = atlas.add(w, h, move |c| words.draw(c, &text, w, h));
                (Sprite { at: rect(-words.rim, -h / 2.0, w, h), from }, w - 2.0 * words.rim)
            };
            let glyphs = "0123456789:".chars().map(|c| add(c.into())).collect();
            let label = (thing.kind == Kind::Counter && !i.what.trim().is_empty()).then(|| add(format!("{}  ", i.what.trim())));
            (Prop::Digits { glyphs, label, high: unit, plate }, (4.0, 1.0))
        }
        Kind::Talker if i.what.is_empty() => {
            let faces = [(false, false), (true, false), (false, true), (true, true)].map(|(open, blink)| {
                let from = atlas.add(unit, unit, move |c| c.shifted(0.0, 0.0, unit / toys::FACE.0, || toys::face(c, open, blink, colour, accent)));
                Sprite { at: around(unit, unit), from }
            });
            (Prop::Talker { faces: faces.into(), open_until: 0 }, (1.0, 1.0))
        }
        Kind::Talker => {
            let other = if i.other.is_empty() { &i.what } else { &i.other };
            let ((closed, shape), (open, _)) = (picture(&i.what, unit, wic, atlas)?, picture(other, unit, wic, atlas)?);
            // Of moving pictures the first one is enough here.
            let faces = [closed, open].into_iter().filter_map(|p| match p {
                Prop::Still(s) => Some(s),
                Prop::Moving { frames, .. } => frames.first().map(|f| f.0),
                _ => None,
            });
            (Prop::Talker { faces: faces.collect(), open_until: 0 }, shape)
        }
        Kind::Blur | Kind::Cover => (Prop::Area, (1.0, i.tall)),
        Kind::Camera | Kind::Film | Kind::Page => unreachable!(),
    })
}

// ---- words ----

/// How words are painted. `look`: 0 with a soft shadow, 1 on a plate, 2 with an outline, 3 without anything.
#[derive(Clone, Copy)]
struct Words {
    look: u32,
    style: Style,
    ink: Color,
    back: Color,
    /// Height of a line, and what is needed around the letters.
    line: f32,
    rim: f32,
}

impl Words {
    /// Height of a line of the size used for all words, which are then enlarged: every other size would stay in memory
    /// for good.
    const LINE: f32 = 53.2;

    fn new(i: &Item, line: f32) -> Words {
        let rim = line * [0.1, 0.35, 0.07][i.style.min(2) as usize];
        Words { look: i.style.min(2), style: style(40.0, 700).center(), ink: of(i.colour), back: of(i.accent), line, rim }
    }

    fn size(&self, gfx: &Gfx, text: &str) -> (f32, f32) {
        let (w, h) = gfx.measure(text, self.style, 1e5);
        let k = self.line / Words::LINE;
        ((w * k + 2.0 * self.rim).ceil(), (h * k + self.line * 0.2).ceil())
    }

    fn draw(&self, c: &Canvas, text: &str, w: f32, h: f32) {
        let k = self.line / Words::LINE;
        let put = |x: f32, y: f32, ink: Color| {
            // Wider than the words are: rounding must not shorten them to "...".
            let (from, left) = if self.style.align == Align::Center { (w / 2.0, -5e4) } else { (self.rim, 0.0) };
            c.shifted(from + x, h / 2.0 + y, k, || c.text(text, rect(left, -5e3, 1e5, 1e4), self.style, ink));
        };
        let ring = |far: f32, down: f32, ink: Color| {
            for n in 0..24 {
                let (sin, cos) = (n as f32 * std::f32::consts::TAU / 24.0).sin_cos();
                put(cos * far, sin * far + down, ink);
            }
        };
        match self.look {
            0 => [1.0, 0.7, 0.4].iter().for_each(|far| ring(self.rim * far * 0.8, self.rim * 0.2, alpha(rgb(0), 0.045))),
            1 => c.fill(rect(0.0, 0.0, w, h), self.line * 0.3, alpha(self.back, 0.8)),
            2 => ring(self.rim, 0.0, self.back),
            _ => {}
        }
        put(0.0, 0.0, self.ink);
    }
}

// ---- keys ----

/// Key pads to choose from. `|` begins a row, `:` says how wide a key is, `_` leaves a gap.
const PADS: [&str; 4] = [
    "Tab:1.75 Q W E R|Shift:1.75 A S D F|Ctrl:1.25 Alt:1.25 Space:3.25",
    "_ W _|A S D",
    "_ ↑ _|← ↓ →",
    "` 1 2 3 4 5 6 7 8 9 0 - = Backspace:2|Tab:1.5 Q W E R T Y U I O P [ ] \\:1.5|Caps:1.75 A S D F G H J K L ; ' Enter:2.25\
    |Shift:2.25 Z X C V B N M , . / Shift:2.75|Ctrl:1.25 Win:1.25 Alt:1.25 Space:6.25 Alt:1.25 Win:1.25 Ctrl:2.5",
];

/// The keys of a pad with their names and places, and how many keys wide and high it is.
fn layout(pad: &str) -> (Vec<(u8, String, Rect)>, (f32, f32)) {
    let (mut keys, mut size) = (Vec::<(u8, String, Rect)>::new(), (1f32, 0f32));
    // Spaces are between the names, so "Page Up" is written in one word.
    let same = |a: &str, b: &str| a.replace(' ', "").to_lowercase() == b.to_lowercase();
    for row in pad.split('|').filter(|r| !r.trim().is_empty()) {
        let mut x = 0.0;
        for word in row.split_whitespace() {
            // "Q, W, E" is understood, too.
            let word = word.strip_suffix(',').filter(|w| !w.is_empty()).unwrap_or(word);
            let (name, wide) = word.rsplit_once(':').filter(|w| !w.0.is_empty()).unwrap_or((word, "1"));
            let wide = wide.parse().unwrap_or(1f32).clamp(0.5, 15.0);
            if let Some(key) = (1..=254u8).find(|&k| cap(k).is_some_and(|n| same(&n, name))) {
                // The second Shift in a pad is the right one, and the first one then the left.
                let right = match keys.iter_mut().find(|k| k.0 == key) {
                    Some(first) => {
                        let sides = senses::sides(key);
                        first.0 = sides.0;
                        sides.1
                    }
                    None => key,
                };
                keys.push((right, cap(key).unwrap_or_default(), rect(x, size.1, wide, 1.0)));
            }
            x += wide;
        }
        size = (size.0.max(x), size.1 + 1.0);
    }
    (keys, size)
}

// ---- pictures ----

/// Paints a picture so that it fills `w` x `h`.
fn put(c: &Canvas, wic: &IWICImagingFactory, source: &IWICBitmapSource, w: f32, h: f32) -> Result<()> {
    unsafe {
        let source = WICConvertBitmapSource(&GUID_WICPixelFormat32bppPBGRA, source)?;
        let scaler = wic.CreateBitmapScaler()?;
        scaler.Initialize(&source, w as u32, h as u32, WICBitmapInterpolationModeHighQualityCubic)?;
        let picture = c.rt.CreateBitmapFromWicBitmap(&scaler, None)?;
        let all = D2D_RECT_F { left: 0.0, top: 0.0, right: w, bottom: h };
        c.rt.DrawBitmap(&picture, Some(&all), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR, None);
    }
    Ok(())
}

fn picture<'a>(file: &str, unit: f32, wic: &IWICImagingFactory, atlas: &mut Atlas<'a>) -> std::result::Result<(Prop, (f32, f32)), String> {
    if file.is_empty() {
        return Err("No picture was chosen yet.".into());
    }
    let sorry = |_: Error| {
        let name = Path::new(file).file_name().unwrap_or_default().to_string_lossy();
        format!("The picture \"{name}\" could not be opened.")
    };
    unsafe {
        let decoder = wic.CreateDecoderFromFilename(&HSTRING::from(file), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand).map_err(sorry)?;
        let count = decoder.GetFrameCount().map_err(sorry)?.max(1);
        let first = decoder.GetFrame(0).map_err(sorry)?;
        let (mut w, mut h) = (0, 0);
        first.GetSize(&mut w, &mut h).map_err(sorry)?;
        let moving = if count > 1 { Gif::new(decoder, &mut w, &mut h) } else { None };
        let shape = (1.0, h as f32 / w.max(1) as f32);
        let (w, h) = (unit, unit * shape.1);
        let frames = if moving.is_some() { count } else { 1 };
        // Never bigger than the atlas is wide, and all together not more than the card should carry.
        let k = ((atlas.width - 2.0 * GAP) / w.max(h)).min((MOST / (w * h * frames as f32)).sqrt()).min(1.0);
        let small = ((w * k).round().max(1.0), (h * k).round().max(1.0));
        let wic = wic.clone();
        let Some(moving) = moving else {
            let from = atlas.add(small.0, small.1, move |c| {
                let _ = put(c, &wic, &first, small.0, small.1);
            });
            return Ok((Prop::Still(Sprite { at: around(w, h), from }), shape));
        };
        let (mut frames, mut end) = (vec![], 0);
        let moving = Rc::new(RefCell::new(moving));
        for n in 0..count {
            end += moving.borrow().lasts(n);
            let (moving, wic) = (moving.clone(), wic.clone());
            // Painted in this order, and every frame needs the ones before it.
            let from = atlas.add(small.0, small.1, move |c| {
                let mut gif = moving.borrow_mut();
                let _ = gif.step(n).and_then(|()| {
                    let (w, h) = gif.size;
                    let source = wic.CreateBitmapFromMemory(w, h, &GUID_WICPixelFormat32bppPBGRA, w * 4, &gif.pixels)?;
                    put(c, &wic, &source, small.0, small.1)
                });
            });
            frames.push((Sprite { at: around(w, h), from }, end));
        }
        Ok((Prop::Moving { frames, all: end }, shape))
    }
}

/// The middle of a picture, in the shape of the video. Its place in the atlas.
pub fn backdrop(file: &str, video: (f32, f32), wic: &IWICImagingFactory, atlas: &mut Atlas) -> std::result::Result<Rect, String> {
    let (_, shape) = picture(file, 1.0, wic, &mut Atlas::new(video))?;
    let wide = video.0.max(video.1 / shape.1);
    let (Prop::Still(all), _) = picture(file, wide, wic, atlas)? else { return Err("The background has to be a picture that does not move.".into()) };
    // What is left of it after making it smaller for the atlas.
    let k = all.from.w / all.at.w;
    let (w, h) = (video.0 * k, video.1 * k);
    Ok(rect(all.from.x + (all.from.w - w) / 2.0, all.from.y + (all.from.h - h) / 2.0, w, h))
}

/// Puts the frames of a GIF together: each one only holds what changed. Those of a WebP come whole.
struct Gif {
    decoder: IWICBitmapDecoder,
    whole: bool,
    size: (u32, u32),
    pixels: Vec<u8>,
    /// What to do with the last frame before the next one: its place, and what was there before.
    clear: Option<([u32; 4], Option<Vec<u8>>)>,
}

impl Gif {
    fn new(decoder: IWICBitmapDecoder, w: &mut u32, h: &mut u32) -> Option<Gif> {
        // Other files with several pictures, an icon for example, hold the same one in different sizes.
        let about = unsafe { decoder.GetMetadataQueryReader().ok()? };
        let whole = number(&about, w!("/ANIM/LoopCount")).is_some();
        if !whole {
            (*w, *h) = (number(&about, w!("/logscrdesc/Width"))?, number(&about, w!("/logscrdesc/Height"))?);
        }
        Some(Gif { decoder, whole, size: (*w, *h), pixels: vec![0; room(*w, *h)?], clear: None })
    }

    fn about(&self, n: u32) -> Result<IWICMetadataQueryReader> {
        unsafe { self.decoder.GetFrame(n)?.GetMetadataQueryReader() }
    }

    fn lasts(&self, n: u32) -> i64 {
        let (name, unit) = if self.whole { (w!("/ANMF/FrameDuration"), SEC / 1000) } else { (w!("/grctlext/Delay"), SEC / 100) };
        let time = self.about(n).ok().and_then(|a| number(&a, name)).unwrap_or(0) as i64 * unit;
        // Browsers do the same: a GIF "without" a pace gets 10 pictures per second.
        if time < SEC / 50 { SEC / 10 } else { time }
    }

    fn step(&mut self, n: u32) -> Result<()> {
        let wide = self.size.0 as usize * 4;
        if let Some(([x, y, w, h], before)) = self.clear.take() {
            match before {
                Some(pixels) => self.pixels = pixels,
                None => (y..y + h).for_each(|y| self.pixels[y as usize * wide..][x as usize * 4..][..w as usize * 4].fill(0)),
            }
        }
        unsafe {
            let (frame, about) = (self.decoder.GetFrame(n)?, self.about(n)?);
            let (mut w, mut h) = (0, 0);
            frame.GetSize(&mut w, &mut h)?;
            let at = |name: PCWSTR| number(&about, name).unwrap_or(0);
            let (x, y) = (at(w!("/imgdesc/Left")).min(self.size.0), at(w!("/imgdesc/Top")).min(self.size.1));
            let mut new = vec![0; room(w, h).ok_or(E_OUTOFMEMORY)?];
            WICConvertBitmapSource(&GUID_WICPixelFormat32bppPBGRA, &frame)?.CopyPixels(std::ptr::null(), w * 4, &mut new)?;
            let (row, w, h) = (w as usize * 4, w.min(self.size.0 - x), h.min(self.size.1 - y));
            match if self.whole { 2 } else { at(w!("/grctlext/Disposal")) } {
                2 => self.clear = Some(([x, y, w, h], None)),
                3 => self.clear = Some(([x, y, w, h], Some(self.pixels.clone()))),
                _ => {}
            }
            for line in 0..h as usize {
                let to = &mut self.pixels[(y as usize + line) * wide..][x as usize * 4..][..w as usize * 4];
                let from = &new[line * row..][..w as usize * 4];
                for (to, from) in to.chunks_exact_mut(4).zip(from.chunks_exact(4)).filter(|(_, f)| f[3] > 0) {
                    to.copy_from_slice(from);
                }
            }
        }
        Ok(())
    }
}

/// Bytes of a picture. A damaged file may claim any size, and nobody needs more than this for something that moves.
fn room(w: u32, h: u32) -> Option<usize> {
    (w as usize * h as usize).checked_mul(4).filter(|&b| b > 0 && b <= 256 << 20)
}

fn number(about: &IWICMetadataQueryReader, name: PCWSTR) -> Option<u32> {
    let mut value = PROPVARIANT::default();
    unsafe { about.GetMetadataByName(name, &mut value).ok()? };
    u32::try_from(&value).ok()
}

// ---- the pointer ----

/// Side of a pointer in the atlas, and how many there is room for.
const SIDE: i32 = 128;
const SLOTS: usize = 12;

#[derive(Clone, Copy, Debug)]
pub struct Pointer {
    pub from: Rect,
    /// The spot that clicks, as a share of the size.
    pub hot: (f32, f32),
    /// Width and height on the screen in pixels.
    pub size: f32,
}

/// Windows' own shapes and the names of their files in the registry.
const USUAL: [(PCWSTR, PCWSTR); 14] = [
    (IDC_ARROW, w!("Arrow")),
    (IDC_IBEAM, w!("IBeam")),
    (IDC_HAND, w!("Hand")),
    (IDC_WAIT, w!("Wait")),
    (IDC_APPSTARTING, w!("AppStarting")),
    (IDC_CROSS, w!("Crosshair")),
    (IDC_SIZEALL, w!("SizeAll")),
    (IDC_SIZEWE, w!("SizeWE")),
    (IDC_SIZENS, w!("SizeNS")),
    (IDC_SIZENWSE, w!("SizeNWSE")),
    (IDC_SIZENESW, w!("SizeNESW")),
    (IDC_NO, w!("No")),
    (IDC_HELP, w!("Help")),
    (IDC_UPARROW, w!("UpArrow")),
];
const CURSORS: PCWSTR = w!("Control Panel\\Cursors");

/// The shapes of the pointer that came up so far.
pub struct Pointers {
    strip: Rect,
    /// Windows' own; those never change. Each one has its place in the strip, all others share the last one.
    known: Vec<(isize, Pointer)>,
    last: (isize, Option<Pointer>),
    /// Size of Windows' own on the screen.
    usual: f32,
}

impl Pointers {
    /// `scale`: 1.5 on a screen set to 150 %.
    pub fn new(atlas: &mut Atlas, scale: f32) -> Pointers {
        let strip = atlas.add(SIDE as f32 * SLOTS as f32, SIDE as f32, |_| {});
        let (mut base, mut size) = (32u32, 4);
        unsafe {
            let _ = RegGetValueW(HKEY_CURRENT_USER, CURSORS, w!("CursorBaseSize"), RRF_RT_REG_DWORD, None, Some(&mut base as *mut _ as _), Some(&mut size));
        }
        Pointers { strip, known: vec![], last: (0, None), usual: base.clamp(16, 256) as f32 * scale }
    }

    /// The picture of a shape. A new one is painted into the atlas.
    pub fn find(&mut self, shape: isize, atlas: &ID3D11Texture2D) -> Option<Pointer> {
        if shape != self.last.0 {
            let known = self.known.iter().find(|k| k.0 == shape).map(|k| k.1);
            self.last = (shape, known.or_else(|| self.paint(shape, atlas)));
        }
        self.last.1
    }

    fn paint(&mut self, shape: isize, atlas: &ID3D11Texture2D) -> Option<Pointer> {
        let usual = USUAL.iter().find(|(id, _)| unsafe { LoadCursorW(None, *id).is_ok_and(|c| c.0 as isize == shape) });
        let mut drawn = Drawn::new(HCURSOR(shape as _), usual.map(|u| u.1))?;
        if usual.is_some() {
            drawn.size = self.usual;
        }
        let slot = if usual.is_some() { self.known.len().min(SLOTS - 1) } else { SLOTS - 1 };
        let (x, y, side) = (self.strip.x as u32 + (slot as i32 * SIDE) as u32, self.strip.y as u32, drawn.side as u32);
        unsafe {
            let area = D3D11_BOX { left: x, top: y, front: 0, right: x + side, bottom: y + side, back: 1 };
            let context = atlas.GetDevice().ok()?.GetImmediateContext().ok()?;
            context.UpdateSubresource(atlas, 0, Some(&area), drawn.bgra.as_ptr() as _, side * 4, 0);
        }
        let pointer = Pointer { from: rect(x as f32, y as f32, side as f32, side as f32), hot: drawn.hot, size: drawn.size };
        if slot < SLOTS - 1 {
            self.known.push((shape, pointer));
        }
        Some(pointer)
    }
}

struct Drawn {
    /// At most `SIDE` in both directions.
    side: i32,
    bgra: Vec<u8>,
    hot: (f32, f32),
    size: f32,
}

impl Drawn {
    /// `name`: where to find the file of one of Windows' own, which holds larger pictures as well.
    fn new(shape: HCURSOR, name: Option<PCWSTR>) -> Option<Drawn> {
        unsafe {
            let file = name.and_then(|name| {
                let (mut path, mut bytes) = ([0u16; 260], 520);
                RegGetValueW(HKEY_CURRENT_USER, CURSORS, name, RRF_RT_REG_SZ, None, Some(path.as_mut_ptr() as _), Some(&mut bytes)).ok().ok()?;
                LoadImageW(None, PCWSTR(path.as_ptr()), IMAGE_CURSOR, SIDE, SIDE, LR_LOADFROMFILE).ok()
            });
            let large = file.map(|f| HCURSOR(f.0));
            let icon = large.unwrap_or(shape);
            let (mut about, mut size) = (ICONINFO::default(), BITMAP::default());
            let known = GetIconInfo(icon.into(), &mut about).is_ok();
            // Black and white ones have no colours, only two masks above each other: the width is the same.
            let bitmap = if about.hbmColor.is_invalid() { about.hbmMask } else { about.hbmColor };
            GetObjectW(bitmap.into(), size_of::<BITMAP>() as i32, Some(&mut size as *mut _ as _));
            for b in [about.hbmMask, about.hbmColor] {
                let _ = DeleteObject(b.into());
            }
            let own = size.bmWidth.max(1);
            let small = known.then(|| Pixels::of(icon.into(), own.min(SIDE))).flatten();
            if let Some(large) = large {
                let _ = DestroyCursor(large);
            }
            let (small, side) = (small?.bgra, own.min(SIDE));
            // Enlarged pixel by pixel, a small one keeps its sharp edges.
            let k = SIDE / side;
            let pixel = |n: i32| (n / (side * k) / k * side + n % (side * k) / k) as usize * 4;
            let bgra = (0..side * k * side * k).flat_map(|n| <[u8; 4]>::try_from(&small[pixel(n)..][..4]).unwrap()).collect();
            Some(Drawn { side: side * k, bgra, hot: (about.xHotspot as f32 / own as f32, about.yHotspot as f32 / own as f32), size: own as f32 })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pad_knows_its_keys() {
        let (keys, size) = layout(PADS[3]);
        assert_eq!((keys.len(), size), (14 + 14 + 13 + 12 + 7, (15.0, 5.0)));
        let shift: Vec<_> = keys.iter().filter(|k| k.1 == "Shift").map(|k| k.0).collect();
        assert_eq!(shift, [0xA0, 0xA1]);
        // Names nobody knows leave a gap, and nothing at all is no pad.
        assert_eq!(layout("Q foo w:2|enter").0.iter().map(|k| (k.0, k.2)).collect::<Vec<_>>(), [
            (b'Q', rect(0.0, 0.0, 1.0, 1.0)), (b'W', rect(2.0, 0.0, 2.0, 1.0)), (0x0D, rect(0.0, 1.0, 1.0, 1.0)),
        ]);
        assert!(layout(" | ").0.is_empty());
        assert_eq!(layout("pageup Num1").0.iter().map(|k| k.0).collect::<Vec<_>>(), [0x21, 0x61]);
        assert_eq!(layout("Q, w:2, ,").0.iter().map(|k| k.0).collect::<Vec<_>>(), [b'Q', b'W', 0xBC]);
        assert_eq!(layout(PADS[1]).0.len() + layout(PADS[2]).0.len(), 8);
    }

    #[test]
    fn nobody_can_ask_for_endless_room() {
        assert!(room(1920, 1080) == Some(1920 * 1080 * 4) && room(65_535, 65_535).is_none() && room(u32::MAX, u32::MAX).is_none() && room(0, 5).is_none());
    }

    #[test]
    fn drawings_never_touch() {
        let mut atlas = Atlas::new((1920.0, 1080.0));
        let mut all: Vec<Rect> = vec![];
        for n in 0..300 {
            all.push(atlas.add(20.0 + (n * 37 % 400) as f32, 10.0 + (n * 53 % 300) as f32, |_| {}));
        }
        for (i, a) in all.iter().enumerate() {
            assert!(a.x >= GAP && a.y >= GAP && a.x + a.w + GAP <= atlas.width && a.y + a.h + GAP <= atlas.height());
            for b in &all[..i] {
                assert!(a.x >= b.x + b.w + GAP || b.x >= a.x + a.w + GAP || a.y >= b.y + b.h + GAP || b.y >= a.y + a.h + GAP, "{a:?} {b:?}");
            }
        }
        // What cannot fit gets no room and does no harm.
        assert_eq!(atlas.add(5000.0, 10.0, |_| {}), Rect::default());
        assert!(atlas.full);
    }
}
