//! The preview on the Studio page: the screen and everything on it exactly as a video shows them, and the frames by
//! which things are moved. It lives on a thread of its own, and while nothing changes it does nothing.
//!
//! Our own window would cover most of the screen in its own preview. So a picture of the screen is taken before the
//! page is shown, and the preview shows that wherever the window is.

use crate::app::Target;
use crate::config::Config;
use crate::gfx::{Rect, rect};
use crate::play::{canvases, curtain};
use crate::ring::SEC;
use crate::show::{Left, Making, Order, Show, Trouble};
use crate::stage::{Quad, Stage, colour, picture};
use crate::studio::Scene;
use crate::video::*;
use crate::win::{Pane, Window};
use std::sync::{Arc, Mutex};
use windows::Graphics::Capture::Direct3D11CaptureFrame;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_UNKNOWN};
use windows::Win32::Graphics::Dxgi::{DXGI_PRESENT, DXGI_SWAP_CHAIN_FLAG};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Threading::{INFINITE, WaitForSingleObject};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, GetWindowRect, GetWindowThreadProcessId, PostMessageW, WM_NULL, WindowFromPoint};
use windows::core::Result;

/// What the page wants to see.
#[derive(Clone)]
pub struct Wish {
    pub scene: Arc<Scene>,
    /// Shape and size of the video and what becomes of the pointer depend on it.
    pub cfg: Config,
    /// Things with a frame around them, counted among those that are switched on: chosen, and under the mouse.
    pub chosen: Option<usize>,
    pub hovered: Option<usize>,
    /// Lines that a moved thing sticks to right now, in pixels of the video: one going down, one going across.
    pub lines: [Option<f32>; 2],
    /// Zoomed in until then, to try it.
    pub trial: i64,
    /// The window is minimised.
    pub away: bool,
    end: bool,
}

/// What came of it.
#[derive(Clone, Default)]
pub struct Seen {
    /// Size of the video, in its own pixels.
    pub video: (u32, u32),
    pub screen: (f32, f32),
    /// Where each thing lies on the video, counted among those that are switched on.
    pub places: Vec<Rect>,
    /// Where the screen lies on it, and which part of the screen that is.
    pub lens: (Rect, Rect),
    pub trouble: Trouble,
    /// Something new is still being made.
    pub busy: bool,
    /// There is something to see in the pane.
    pub ready: bool,
}

pub struct Desk {
    pub pane: Pane,
    shared: Arc<Shared>,
}

struct Shared {
    wish: Mutex<Wish>,
    seen: Mutex<Seen>,
    wake: Event,
    /// To be told when `seen` changed in a way that the page shows.
    window: isize,
}

/// Pictures come this often while something moves. A preview need not be smoother.
const PACE: i64 = SEC / 30;
/// Side of a handle, in pixels at 100 %.
pub const HANDLE: f32 = 9.0;
/// So far the shadow of a window reaches, in pixels at 100 %.
const SHADOW: f32 = 48.0;

/// A picture of the main screen, as it looked at one moment.
#[derive(Default)]
pub struct Still {
    size: (u32, u32),
    pixels: Vec<u8>,
    /// Once it is on the graphics card, only there. A card is forgotten when nobody uses it any more.
    texture: Option<(Gpu, ID3D11Texture2D)>,
}

impl Still {
    pub fn take() -> Still {
        let main = unsafe { MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY) };
        let r = crate::win::screen(main).0;
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        let header = BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default() };
        unsafe {
            let screen = GetDC(None);
            let dc = CreateCompatibleDC(Some(screen));
            let mut bits = std::ptr::null_mut();
            let mut pixels = vec![];
            if let Ok(bitmap) = CreateDIBSection(Some(dc), &BITMAPINFO { bmiHeader: header, ..Default::default() }, DIB_RGB_COLORS, &mut bits, None, 0) {
                let old = SelectObject(dc, bitmap.into());
                if BitBlt(dc, 0, 0, w, h, Some(screen), r.left, r.top, SRCCOPY).is_ok() {
                    let _ = GdiFlush();
                    pixels = std::slice::from_raw_parts(bits as *const u8, w as usize * h as usize * 4).to_vec();
                }
                SelectObject(dc, old);
                let _ = DeleteObject(bitmap.into());
            }
            let _ = DeleteDC(dc);
            ReleaseDC(None, screen);
            Still { size: (w as u32, h as u32), pixels, texture: None }
        }
    }

    /// Only if the screen still has this size.
    fn on(&mut self, gpu: &Gpu, size: (u32, u32)) -> Option<ID3D11Texture2D> {
        if !self.pixels.is_empty() {
            let texture = picture(&gpu.device, self.size, DXGI_FORMAT_B8G8R8A8_UNORM, D3D11_BIND_SHADER_RESOURCE, Some(&self.pixels)).ok()?;
            (self.texture, self.pixels) = (Some((gpu.clone(), texture)), vec![]);
        }
        self.texture.as_ref().filter(|t| t.0.device == gpu.device && self.size == size).map(|t| t.1.clone())
    }
}

impl Desk {
    /// `still`: the screen without `window`.
    pub fn open(window: &Window, scene: Arc<Scene>, cfg: &Config, mut still: Still) -> Result<Desk> {
        let pane = Pane::new(window)?;
        let wish = Wish { scene, cfg: cfg.clone(), chosen: None, hovered: None, lines: [None; 2], trial: 0, away: false, end: false };
        let shared = Arc::new(Shared { wish: Mutex::new(wish), seen: Mutex::default(), wake: Event::new()?, window: window.hwnd.0 as isize });
        let (theirs, to) = (shared.clone(), pane.0.0 as isize);
        crate::engine::spawn("preview", move || {
            let (pane, mut hidden) = (HWND(to as _), false);
            loop {
                let wish = theirs.wish.lock().unwrap().clone();
                if wish.end {
                    return;
                }
                hidden &= covered(pane);
                if wish.away || hidden {
                    // Nothing stays open for something nobody sees: no camera, no microphone, no browser.
                    unsafe { WaitForSingleObject(theirs.wake.0, if wish.away { INFINITE } else { 200 }) };
                    continue;
                }
                hidden = run(&theirs, pane, &mut still).unwrap_or_else(|_| {
                    // The screen is locked or the driver starts over. It comes back by itself.
                    theirs.tell(|s| s.ready = false);
                    std::thread::sleep(std::time::Duration::from_millis(500));
                    false
                });
            }
        });
        Ok(Desk { pane, shared })
    }

    pub fn want(&self, change: impl FnOnce(&mut Wish)) {
        change(&mut self.shared.wish.lock().unwrap());
        self.shared.wake.set();
    }

    pub fn seen(&self) -> Seen {
        self.shared.seen.lock().unwrap().clone()
    }
}

impl Drop for Desk {
    fn drop(&mut self) {
        self.want(|w| w.end = true);
    }
}

impl Shared {
    /// Changes what the page shows about the preview.
    fn tell(&self, change: impl FnOnce(&mut Seen)) {
        change(&mut self.seen.lock().unwrap());
        let _ = unsafe { PostMessageW(Some(HWND(self.window as _)), WM_NULL, WPARAM(0), LPARAM(0)) };
    }
}

/// Shows the preview until the page is closed or the video gets another size, or until it has been behind other windows for
/// a while: then the result is true.
fn run(shared: &Arc<Shared>, pane: HWND, still: &mut Still) -> Result<bool> {
    // ponytail: always the main screen; with several, let the user pick one here.
    let target = Target::Screen(unsafe { MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY) }.0 as isize);
    let gpu = Gpu::shared(target)?;
    let item = capture_item(target)?;
    let size = item.Size()?;
    let part = area(target, size);
    let mut wish = shared.wish.lock().unwrap().clone();
    let cfg = wish.cfg.clone();
    let video = picture_size(&cfg, (part.w, part.h));
    let same = |c: &Config| picture_size(c, (part.w, part.h)) == video && (c.shape, c.cursor, &c.mic_device) == (cfg.shape, cfg.cursor, &cfg.mic_device);
    let scene_of = |w: &Wish| w.scene.on_video(cfg.shape, true).unwrap_or_default();
    let make = |scene: &Arc<Scene>| -> Option<Making> {
        shared.tell(|s| s.busy = true);
        let (done, mic) = (shared.clone(), cfg.mic_device.clone());
        Some(Order { gpu: gpu.clone(), scene: scene.clone(), target, part, video, scale: scale(target), mic, cursor: cfg.cursor, spots: Default::default() }.make(move || done.wake.set()))
    };
    let mut scene = scene_of(&wish);
    let (mut show, mut coming) = (None::<Show>, make(&scene));

    let mut own_pointer = scene.look.own_pointer();
    let refresh = refresh_time();
    let pixels = (size.Width as u32, size.Height as u32);
    let still = still.on(&gpu, pixels);
    let screen = picture(&gpu.device, pixels, DXGI_FORMAT_B8G8R8A8_UNORM, D3D11_BIND_SHADER_RESOURCE, None)?;
    let filming = Filming::new(&gpu.device, &item, size, 2, cfg.cursor && !own_pointer, PACE - refresh / 2)?;
    filming.roll()?;
    let (curtain, _target, visual) = curtain(&gpu.device, pane)?;
    let mut wide = inside(pane);
    let chain = canvases(&gpu.device, wide)?;
    unsafe {
        visual.SetContent(&chain)?;
        curtain.Commit()?;
    }
    let mut stage = Stage::new(&gpu.device, video, Some(wide))?;
    let mut sheet = stage.sheet(&unsafe { chain.GetBuffer(0)? }, 0)?;
    shared.tell(|s| (s.video, s.screen) = (video, (part.w, part.h)));

    let timer = Event::timer()?;
    let (mut quads, mut before) = (vec![], vec![]);
    let (mut filmed, mut again, mut mouse, mut drawn) = (false, true, None, 0);
    // When drawings that were enlarged are made once more in their new size: not while somebody is still pulling.
    let mut sharper = i64::MAX;
    // When to look whether somebody can see it, and how often nobody could.
    let (mut look, mut hidden) = (0, 0);
    loop {
        let t = now();
        if t >= look {
            (look, hidden) = (t + SEC, if covered(pane) { hidden + 1 } else { 0 });
            if hidden > 5 {
                shared.tell(|s| s.ready = false);
                return Ok(true);
            }
        }
        if wide != inside(pane) {
            wide = inside(pane);
            // Nothing may hold the old pictures.
            drop(std::mem::take(&mut sheet));
            unsafe { chain.ResizeBuffers(0, wide.0, wide.1, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0))? };
            stage.resize(video, Some(wide))?;
            sheet = stage.sheet(&unsafe { chain.GetBuffer(0)? }, 0)?;
            again = true;
        }

        if let Some(made) = coming.as_ref().and_then(|c| c.try_recv().ok()) {
            coming = None;
            let (mut new, trouble) = made?;
            new.desk.sample = true;
            show = Some(match show.take() {
                Some(old) => new.after(old),
                None => new,
            });
            stage.forget();
            shared.tell(|s| (s.trouble, s.busy) = (trouble, false));
            sharper = follow(&mut show, &scene, t, sharper);
        }
        if t >= sharper && coming.is_none() {
            (coming, sharper) = (make(&scene), i64::MAX);
        }

        if let Some(show) = &mut show {
            if own_pointer != show.own_pointer() {
                own_pointer = !own_pointer;
                filming.session.SetIsCursorCaptureEnabled(cfg.cursor && !own_pointer)?;
                filming.renew(&gpu.device, size, 2)?;
            }
            let corner = corner(target);
            let ours = ours(shared.window, corner);
            show.desk.zoom = Some(t < wish.trial);
            while let Ok(frame) = filming.pool.TryGetNextFrame() {
                if frame.ContentSize()? != size {
                    return Ok(false);
                }
                if !filmed || new_in(&frame, ours) {
                    (filmed, again) = (true, true);
                    unsafe { gpu.context.CopyResource(&screen, &texture(&frame)?) };
                    if let Some(still) = &still {
                        paste(&gpu.context, still, &screen, ours, pixels);
                    }
                }
            }
            let present = show.sense(t, corner);
            // Windows does not say so when only its pointer moved.
            let there = !own_pointer && !ours.has(present.mouse.x as f32, present.mouse.y as f32);
            again |= there && mouse.replace(present.mouse) != Some(present.mouse);
            show.quads(&present, &mut quads);
            frames(&mut quads, &show.desk.places, &shared.seen.lock().unwrap().trouble, &wish, &scene, video, video.0 as f32 / wide.0 as f32 * zoom(pane));
            if filmed && (again || quads != before) {
                stage.draw(&sheet, &quads, &screen, &show.pictures)?;
                unsafe { chain.Present(0, DXGI_PRESENT(0)).ok()? };
                std::mem::swap(&mut quads, &mut before);
                (again, drawn) = (false, t);
                let mut seen = shared.seen.lock().unwrap();
                seen.places.clone_from(&show.desk.places);
                seen.lens = show.desk.lens;
                let first = !std::mem::replace(&mut seen.ready, true);
                drop(seen);
                if first {
                    shared.tell(|_| {});
                }
            }
        }

        if timer.sleep(t + PACE, &shared.wake)? {
            // Somebody pulls at something. More often than the screen shows it would be for nothing.
            while now() < drawn + refresh {
                timer.sleep(drawn + refresh, &shared.wake)?;
            }
            wish = shared.wish.lock().unwrap().clone();
            if wish.away {
                shared.tell(|s| s.ready = false);
            }
            if wish.end || wish.away || !same(&wish.cfg) {
                return Ok(false);
            }
            let news = scene_of(&wish);
            if news != scene {
                scene = news;
                sharper = follow(&mut show, &scene, t, sharper);
            }
        }
    }
}

/// Changes what is shown to `scene` as far as possible. Gives back when the rest should be made.
fn follow(show: &mut Option<Show>, scene: &Scene, t: i64, planned: i64) -> i64 {
    match show.as_mut().map(|s| s.follow(scene)) {
        Some(Left::Nothing) => i64::MAX,
        Some(Left::Sharper) => t + SEC / 5,
        Some(Left::Everything) => t,
        // The very first one is being made.
        None => planned,
    }
}

/// Windows of other programs lie over its corners and its middle.
fn covered(pane: HWND) -> bool {
    let mut r = RECT::default();
    let _ = unsafe { GetWindowRect(pane, &mut r) };
    let (right, bottom) = (r.right - 1, r.bottom - 1);
    [(r.left, r.top), (right, r.top), (r.left, bottom), (right, bottom), ((r.left + right) / 2, (r.top + bottom) / 2)].into_iter().all(|(x, y)| {
        let mut whose = 0;
        unsafe { GetWindowThreadProcessId(WindowFromPoint(POINT { x, y }), Some(&mut whose)) };
        // 0: no window there, because no screen is.
        whose != 0 && whose != std::process::id()
    })
}

fn inside(pane: HWND) -> (u32, u32) {
    let mut r = RECT::default();
    let _ = unsafe { GetClientRect(pane, &mut r) };
    (r.right.max(8) as u32, r.bottom.max(8) as u32)
}

/// Our window with its shadow, measured from this corner on the desktop.
fn ours(window: isize, corner: (i32, i32)) -> Rect {
    let (window, mut r) = (HWND(window as _), RECT::default());
    let _ = unsafe { GetWindowRect(window, &mut r) };
    let r = rect((r.left - corner.0) as f32, (r.top - corner.1) as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32);
    r.inset(-(SHADOW * zoom(window)).round())
}

/// Puts this part of one picture into another of the same size.
fn paste(context: &ID3D11DeviceContext, from: &ID3D11Texture2D, to: &ID3D11Texture2D, r: Rect, size: (u32, u32)) {
    let (x, y) = (r.x.max(0.0) as u32, r.y.max(0.0) as u32);
    let (right, bottom) = (((r.x + r.w).max(0.0) as u32).min(size.0), ((r.y + r.h).max(0.0) as u32).min(size.1));
    if x < right && y < bottom {
        let part = D3D11_BOX { left: x, top: y, front: 0, right, bottom, back: 1 };
        unsafe { context.CopySubresourceRegion(to, 0, x, y, 0, from, 0, Some(&part)) };
    }
}

fn zoom(pane: HWND) -> f32 {
    unsafe { GetDpiForWindow(pane) as f32 / 96.0 }
}

/// Something changed on the screen, not only in our own window.
fn new_in(frame: &Direct3D11CaptureFrame, ours: Rect) -> bool {
    // Older Windows cannot tell.
    let Ok(parts) = frame.DirtyRegions() else { return true };
    parts.into_iter().any(|p| !ours.has(p.X as f32, p.Y as f32) || !ours.has((p.X + p.Width) as f32, (p.Y + p.Height) as f32))
}

/// Frames around what is chosen and what the mouse is on, handles to pull at, and the lines a moved thing sticks to.
/// What cannot be shown gets a grey area in its place. `unit`: pixels of the video per unit of the page.
fn frames(out: &mut Vec<Quad>, places: &[Rect], trouble: &Trouble, wish: &Wish, scene: &Scene, video: (u32, u32), unit: f32) {
    let (blue, dark) = (colour(0x5E9BFA, 1.0), [0.0, 0.0, 0.0, 0.45]);
    out.extend(trouble.iter().filter_map(|t| places.get(t.0?)).map(|r| Quad::plain(*r, [0.4, 0.42, 0.5, 0.6])));
    let mut outline = |r: Rect, wide: f32, c: [f32; 4]| out.push(Quad { width: wide * unit, ..Quad::plain(r.inset(-wide * unit), c) });
    let at = |n: Option<usize>| n.and_then(|n| places.get(n)).copied();
    if let Some(r) = at(wish.hovered).filter(|_| wish.hovered != wish.chosen) {
        outline(r, 1.0, colour(0xFFFFFF, 0.8));
    }
    if let Some(r) = at(wish.chosen) {
        outline(r, 2.5, dark);
        outline(r, 1.5, blue);
        let free = scene.things.iter().filter(|t| t.item.on).nth(wish.chosen.unwrap()).is_some_and(|t| t.on_screen());
        for (x, y) in handles(free) {
            let side = HANDLE * unit;
            let h = rect(r.x + r.w * x - side / 2.0, r.y + r.h * y - side / 2.0, side, side);
            out.push(Quad::plain(h.inset(-unit), dark).round(3.0 * unit));
            out.push(Quad::plain(h, blue).round(2.0 * unit));
            out.push(Quad::plain(h.inset(1.5 * unit), [1.0; 4]).round(unit));
        }
    }
    let (w, h) = (video.0 as f32, video.1 as f32);
    let [down, across] = wish.lines;
    out.extend(down.map(|x| Quad::plain(rect(x - unit / 2.0, 0.0, unit, h), colour(0x6FE3D6, 0.9))));
    out.extend(across.map(|y| Quad::plain(rect(0.0, y - unit / 2.0, w, unit), colour(0x6FE3D6, 0.9))));
}

/// Where the handles of a frame are, as shares of it: at the corners, and at the sides of what can have any shape.
pub fn handles(free: bool) -> impl Iterator<Item = (f32, f32)> {
    let all = [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0), (0.5, 0.0), (1.0, 0.5), (0.5, 1.0), (0.0, 0.5)];
    all.into_iter().take(if free { 8 } else { 4 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_picture_behind_our_window_outlives_a_break() {
        let mut still = Still { size: (8, 8), pixels: vec![7; 256], texture: None };
        for _ in 0..2 {
            let gpu = Gpu::shared(Target::Screen(0)).unwrap();
            assert!(still.on(&gpu, (8, 8)).is_some());
        }
    }
}
