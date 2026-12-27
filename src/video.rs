//! Picture side of a recording: Windows hands us each changed picture on the graphics card, `stage.rs` turns it into
//! a picture of the video there, and the card's own encoder compresses it. The processor only sees the small finished
//! packets, and only a few times a second: pictures wait on the card until there are enough to be worth waking up for.

use crate::app::Target;
use crate::config::{Codec, Config, Quality, Shape};
use crate::gfx::{Rect, rect};
use crate::ink::Drawn;
use crate::mp4::{Format, nals};
use crate::nvenc::Nvenc;
use crate::reel::Shelf;
use crate::ring::{Packet, SEC};
use crate::show::{LIVES, Left, Now, Order, Show, Spots};
use crate::stage::{self, Pictures, Quad, Sheet, Stage};
use crate::studio::Scene;
use std::mem::ManuallyDrop;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::thread::Thread;
use std::time::Duration;
use windows::Foundation::TimeSpan;
use windows::Graphics::Capture::*;
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dwm::{DWM_TIMING_INFO, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetCompositionTimingInfo, DwmGetWindowAttribute};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_RATIONAL};
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Threading::*;
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsWindow};
use windows::core::{Error, GUID, Interface, Ref, Result, factory, implement};

/// A key picture (where a clip can start) at least this often while a lot moves ...
const KEY_EVERY: i64 = 2 * SEC;
/// ... and this often on a calm screen, where key pictures are nearly all that costs space.
const KEY_EVERY_CALM: i64 = 10 * SEC;
/// Something wakes us at least this often.
const HEARTBEAT: i64 = SEC / 2;
/// Whether the card has finished a picture costs as much to ask as to wait for it, and after this long it always has.
const SURELY: i64 = SEC / 40;
/// A still screen is repeated this often so that time keeps running in the file.
const REPEAT: i64 = 2 * SEC;

/// Now, in 100 ns on the performance clock.
pub fn now() -> i64 {
    let mut t = 0;
    let _ = unsafe { QueryPerformanceCounter(&mut t) };
    moment(t)
}

/// A count of the performance clock in 100 ns.
pub fn moment(count: i64) -> i64 {
    let mut f = 1;
    let _ = unsafe { QueryPerformanceFrequency(&mut f) };
    (count as i128 * SEC as i128 / f as i128) as i64
}

/// Lets other threads steer the capture threads.
pub struct Control {
    pub stop: AtomicBool,
    want_key: AtomicBool,
    /// Nobody needs pictures at the moment. `key_now` when that changes.
    pub rest: AtomicBool,
    anew: AtomicBool,
    /// What there is to see besides the screen, and whether that is news.
    scene: Mutex<Option<Arc<Scene>>>,
    news: AtomicBool,
    sketch: Mutex<Option<Sketch>>,
    /// The graphics card that makes the pictures, once it is known.
    gpu: OnceLock<Gpu>,
    /// Sleeps up to 100 ms at a time; woken so that stopping feels instant.
    pub sound: OnceLock<Thread>,
    wake: Event,
}

impl Control {
    pub fn new() -> Result<Self> {
        let no = || AtomicBool::new(false);
        Ok(Control { stop: no(), want_key: no(), rest: no(), anew: no(), scene: Mutex::default(), news: no(), sketch: Mutex::default(), gpu: OnceLock::new(), sound: OnceLock::new(), wake: Event::new()? })
    }
    pub fn stop(&self) {
        self.stop.store(true, Relaxed);
        self.poke();
        if let Some(t) = self.sound.get() {
            t.unpark();
        }
    }
    /// Make the very next picture one a file can start with.
    pub fn key_now(&self) {
        self.want_key.store(true, Relaxed);
        self.poke();
    }
    /// The same for a recording that begins or goes on. What the user did until now is not to be seen in it.
    pub fn anew(&self) {
        self.anew.store(true, Relaxed);
        self.key_now();
    }
    /// The pictures show this scene as soon as it is ready; without one, only the screen.
    pub fn show(&self, scene: Option<Arc<Scene>>) {
        let mut present = self.scene.lock().unwrap();
        if *present != scene {
            *present = scene;
            self.news.store(true, Relaxed);
            self.poke();
        }
    }
    /// What the user has drawn on the screen lies on the program `target`.
    pub fn sketch(&self, drawn: Option<&Drawn>, target: Target) {
        let mut present = self.sketch.lock().unwrap();
        if drawn.map(|d| d.version) != present.as_ref().map(|s| s.version) {
            // The program may be on a screen of another card by now.
            let gpu = self.gpu.get().cloned().map_or_else(|| Gpu::shared(target), Ok);
            *present = drawn.zip(gpu.ok()).and_then(|(d, gpu)| Sketch::new(present.take(), d, &gpu).ok());
        }
    }
    fn poke(&self) {
        self.wake.set();
    }
}

/// What the user has drawn on the screen, for videos of a single program.
#[derive(Clone)]
struct Sketch {
    texture: ID3D11Texture2D,
    /// On the desktop.
    place: Rect,
    version: u64,
}

impl Sketch {
    /// Mostly the one `before` with a few pixels more.
    fn new(before: Option<Sketch>, d: &Drawn, gpu: &Gpu) -> Result<Sketch> {
        let place = rect(d.x as f32, d.y as f32, d.width as f32, d.height as f32);
        let (w, h) = (d.width as u32, d.height as u32);
        let before = before.filter(|b| b.place == place);
        let part = match &before {
            Some(b) if b.version + 1 == d.version => d.part,
            _ => RECT { left: 0, top: 0, right: d.width, bottom: d.height },
        };
        let texture = match before {
            Some(b) => b.texture,
            None => stage::picture(&gpu.device, (w, h), DXGI_FORMAT_B8G8R8A8_UNORM, D3D11_BIND_SHADER_RESOURCE, None)?,
        };
        let r = D3D11_BOX { left: part.left as u32, top: part.top as u32, front: 0, right: part.right as u32, bottom: part.bottom as u32, back: 1 };
        if r.left < r.right && r.top < r.bottom {
            let pixels = &d.pixels[r.top as usize * d.stride + r.left as usize * 4..];
            assert!(r.right <= w && r.bottom <= h && pixels.len() >= (r.bottom - r.top - 1) as usize * d.stride + (r.right - r.left) as usize * 4);
            unsafe { texture.GetDevice()?.GetImmediateContext()?.UpdateSubresource(&texture, 0, Some(&r), pixels.as_ptr() as _, d.stride as u32, 0) };
        }
        Ok(Sketch { texture, place, version: d.version })
    }
}

pub enum Out {
    /// Sent once, before the first packet.
    Format(Format),
    Packet(Packet),
}

#[derive(PartialEq, Debug)]
pub enum End {
    Stopped,
    /// The recorded program was closed or the screen unplugged.
    TargetGone,
}

/// Captures until told to stop. Runs on its own thread; Media Foundation must be started.
/// Everything has been sent when this returns; letting go of the encoder takes a moment longer.
/// `trouble` hears about things in the scene that cannot be shown.
pub fn run(cfg: &Config, target: Target, ctl: &Arc<Control>, trouble: impl Fn(String), mut send: impl FnMut(Out)) -> Result<(End, Press)> {
    let gpu = Gpu::shared(target)?;
    let _ = ctl.gpu.set(gpu.clone());
    let item = capture_item(target)?;
    let size = item.Size()?;
    let part = area(target, size);
    let video = picture_size(cfg, (part.w, part.h));

    let spots = Spots::default();
    let prepare = |scene: Arc<Scene>, size: SizeInt32| {
        let (gpu, ctl, mic, spots) = (gpu.clone(), ctl.clone(), cfg.mic_device.clone(), spots.clone());
        Order { gpu, scene, target, part: area(target, size), video, scale: scale(target), mic, cursor: cfg.cursor, spots }.make(move || ctl.poke())
    };
    ctl.news.store(false, Relaxed);
    let first = ctl.scene.lock().unwrap().clone();
    let mut own_pointer = first.as_ref().is_some_and(|s| s.look.own_pointer());
    // Whether something has to be covered as soon as the scene is ready.
    let mut covers = first.as_ref().is_some_and(|s| s.covers());
    let (mut coming, mut news) = (first.map(|scene| prepare(scene, size)), None);

    // Windows stamps a picture with the moment the screen will show it, one refresh after it was made.
    let (tick, refresh) = (SEC / cfg.fps as i64, refresh_time());
    // Every how much of the time a picture comes in: every refresh or, if those are more than we need, every second or third.
    let step = refresh * (tick * 102 / 100 / refresh).max(1);
    let filming = Filming::new(&gpu.device, &item, size, buffers(size), cfg.cursor && !own_pointer, step - refresh / 2)?;
    let mut film = Film::new(&gpu, cfg, target, video, Source { filming, size, outgrown: false, refresh, step })?;
    film.hold = coming.is_some();
    let direct = matches!(film.press, Press::Direct { .. });

    let timer = Event::timer()?;
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
    }
    film.source.filming.roll()?;

    let (mut looked, mut round) = (0, 0);
    // How many rounds in a row took more than two thirds of the time they stand for, or of three steps if that is more. After
    // three of them the encoder is at its limit: until `weak`, pictures of a steady rate that repeat the one before are only
    // made in a round that is on time, or half a step late at most.
    let (mut slow, mut weak) = (0, 0);
    // Until then a file waits for pictures: it begins or ends with them.
    let mut hurry = 0;
    let end = loop {
        let t = now();
        film.notice(t);
        // Only the mouse and the keys have to be looked at that often. Pictures wait until there are some.
        if t >= round {
            let stop = ctl.stop.load(Relaxed);
            // In this order: whoever begins anew says so first.
            let key = ctl.want_key.swap(false, Relaxed);
            if ctl.anew.swap(false, Relaxed) {
                film.finish(t, &mut send)?;
                if film.steady {
                    film.due = film.last.max(t) + SEC / 1000; // all steps of what begins here are alike
                }
                film.show.iter_mut().for_each(Show::anew);
            }
            film.want_key |= key;
            if film.want_key {
                hurry = t + step + SURELY;
            }
            if ctl.news.swap(false, Relaxed) {
                news = Some(ctl.scene.lock().unwrap().clone());
            }
            match news.take() {
                Some(None) => {
                    film.change(t, None, &mut send)?;
                    coming = None;
                }
                // One at a time: somebody may be moving things around right now.
                Some(scene) if coming.is_some() => news = Some(scene),
                Some(Some(scene)) => {
                    let left = film.show.as_mut().map_or(Left::Everything, |s| s.follow(&scene));
                    film.hold = left == Left::Everything;
                    covers = scene.covers();
                    coming = (left != Left::Nothing).then(|| prepare(scene, film.source.size));
                }
                None => {}
            }
            if let Some(made) = coming.as_ref().and_then(|c| c.try_recv().ok()) {
                coming = None;
                match made {
                    Ok((show, missing)) => {
                        film.change(t, Some(show), &mut send)?;
                        missing.into_iter().for_each(|(_, why)| trouble(why));
                    }
                    // Better no video than one with what the user wanted covered.
                    Err(e) if covers && film.show.is_none() => return Err(e),
                    Err(e) => trouble(format!("Windows could not draw it (code {:08X}).", e.code().0)),
                }
                film.hold = false;
            }
            if !film.hold && own_pointer != film.show.as_ref().is_some_and(Show::own_pointer) {
                own_pointer = !own_pointer;
                if cfg.cursor {
                    film.source.filming.session.SetIsCursorCaptureEnabled(!own_pointer)?;
                    // The picture we have is with the wrong pointer. Like this another one comes at once, even of a still screen.
                    film.early = None;
                    film.renew()?;
                    film.wait = t + SEC / 10;
                }
            }
            let sketch = ctl.sketch.lock().unwrap().clone();
            if sketch.as_ref().map(|s| s.version) != film.sketch.as_ref().map(|s| s.version) {
                (film.sketch, film.drawn) = (sketch, t);
            }
            // One scene is still being made, and another one waits already: at least it covers what it should.
            if let Some(Some(scene)) = &news {
                covers |= scene.covers();
                if let Some(show) = &mut film.show {
                    show.cover(scene);
                }
            }
            // It waits for the scene if nothing was in the video yet, or if something in it has to be covered.
            let rest = ctl.rest.load(Relaxed) || film.hold && (film.last < 0 || covers && film.show.is_none());
            if std::mem::replace(&mut film.rest, rest) && !rest {
                film.begin(t);
            }
            // The first slow round is still filled completely: once is no reason for a step that is longer than the others.
            let enough = now() + (t - film.due).min(SEC / 2).max(3 * step) * 2 / 3;
            // Even a round that is on time finds its first place up to `step + (refresh + tick) / 2` late.
            let late = film.due + (3 * step + refresh + tick) / 2;
            film.enough = if t < weak { late } else if slow > 0 { enough } else { i64::MAX };
            film.round(t, &mut send)?;
            if stop {
                break End::Stopped;
            }
            slow = if film.steady && now() > enough { slow + 1 } else { 0 };
            if slow > 2 {
                weak = t + SEC;
            }
            film.enough = i64::MAX;
            // The capture's own Closed event never reaches a plain thread like this one.
            if t - looked >= HEARTBEAT {
                looked = t;
                if !exists(target) {
                    break End::TargetGone;
                }
            }
            let lively = t - film.drawn < SEC || film.show.as_ref().is_some_and(Show::lively);
            let together = if direct && !lively && t >= hurry.max(weak) { TOGETHER.min(buffers(film.source.size) as i64 - 3) } else { 1 };
            // A busy encoder is asked again shortly.
            round = if film.steady || film.press.ready() { film.after(t) + step * (together - 1) } else { t + SEC / 500 };
        }
        let next = if film.watches() { film.after(t).min(round) } else { round };
        if timer.sleep(next, &ctl.wake)? {
            // Somebody waits for what there is so far.
            film.press.collect(true, &mut send)?;
            round = 0;
        }
    };
    drop(film.source.filming);
    film.press.finish(&mut send)?;
    Ok((end, film.press))
}

/// Windows filming something, until this is dropped.
pub struct Filming {
    pub pool: Direct3D11CaptureFramePool,
    pub session: GraphicsCaptureSession,
}

impl Filming {
    /// Prepares it: room for `count` pictures, and no more of them than one every `pace`.
    pub fn new(device: &ID3D11Device, item: &GraphicsCaptureItem, size: SizeInt32, count: i32, cursor: bool, pace: i64) -> Result<Filming> {
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&winrt(device)?, FORMAT, count, size)?;
        let session = pool.CreateCaptureSession(item)?;
        session.SetIsCursorCaptureEnabled(cursor)?;
        // Newer Windows only: no coloured frame around what is filmed, and no copies faster than we need them.
        if let Ok(wish) = GraphicsCaptureAccess::RequestAccessAsync(GraphicsCaptureAccessKind::Borderless) {
            let _ = wish.join();
        }
        let _ = session.SetIsBorderRequired(false);
        let _ = session.SetMinUpdateInterval(TimeSpan { Duration: pace });
        Ok(Filming { pool, session })
    }

    pub fn roll(&self) -> Result<()> {
        self.session.StartCapture()?;
        // Windows may have been too busy to agree before.
        if self.session.IsBorderRequired().unwrap_or(false) {
            let _ = self.session.SetIsBorderRequired(false);
        }
        Ok(())
    }

    /// Gives up all captured pictures; another one follows at once, even of a still screen.
    pub fn renew(&self, device: &ID3D11Device, size: SizeInt32, count: i32) -> Result<()> {
        self.pool.Recreate(&winrt(device)?, FORMAT, count, size)
    }
}

impl Drop for Filming {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

fn winrt(device: &ID3D11Device) -> Result<IDirect3DDevice> {
    unsafe { CreateDirect3D11DeviceFromDXGIDevice(&device.cast::<IDXGIDevice>()?)?.cast() }
}

/// The picture in it. Windows leaves it alone as long as the frame is there.
pub fn texture(frame: &Direct3D11CaptureFrame) -> Result<ID3D11Texture2D> {
    unsafe { frame.Surface()?.cast::<IDirect3DDxgiInterfaceAccess>()?.GetInterface() }
}

fn dims(texture: &ID3D11Texture2D) -> SizeInt32 {
    let mut d = D3D11_TEXTURE2D_DESC::default();
    unsafe { texture.GetDesc(&mut d) };
    SizeInt32 { Width: d.Width as i32, Height: d.Height as i32 }
}

/// This many pictures wait together before they are made into pictures of the video.
const TOGETHER: i64 = 4;

const FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;

/// Room for captured pictures: one is kept for repeats, one is being made, and one is there for when we are late. The
/// others may wait together.
fn buffers(s: SizeInt32) -> i32 {
    const MEMORY: i64 = 100_000_000;
    (MEMORY / (s.Width as i64 * s.Height as i64 * 4).max(1)).clamp(4, 8) as i32
}

/// Where the captured pictures come from.
struct Source {
    filming: Filming,
    size: SizeInt32,
    /// The pool still makes pictures of another size.
    outgrown: bool,
    /// Time between two pictures of the screen, and between two that we get.
    refresh: i64,
    step: i64,
}

/// A captured picture and when it was made.
struct Picture {
    texture: ID3D11Texture2D,
    time: i64,
    /// What there is to see in it, and how large it is.
    sizes: [SizeInt32; 2],
    /// As long as this is here, Windows leaves the texture alone.
    _frame: Direct3D11CaptureFrame,
}

/// Decides which captured picture becomes which picture of the video.
struct Film {
    press: Press,
    stage: Stage,
    device: ID3D11Device,
    source: Source,
    target: Target,
    /// The scene, if there is one.
    show: Option<Show>,
    /// What the user has drawn on the program, and when that was last something new.
    sketch: Option<Sketch>,
    drawn: i64,
    /// What there is to see, the captured picture included, and room for the next such list.
    quads: Vec<Quad>,
    spare: Vec<Quad>,
    /// The sizes of `current`, and what is used of it.
    sizes: [SizeInt32; 2],
    part: Rect,
    video: (u32, u32),
    tick: i64,
    steady: bool,
    current: Option<Picture>,
    /// Came too early for this round.
    early: Option<Picture>,
    /// No longer needed. Letting go of a picture is expensive while the card has not been told what to do with it.
    old: Vec<Picture>,
    /// What the user did since the last round, one entry for every step; the present one of them.
    seen: Vec<Now>,
    now: Now,
    /// From the corner of the window to that of its picture.
    rim: (i32, i32),
    /// `current` is not in the video yet.
    fresh: bool,
    /// Something else is not, no matter whether anything moves.
    again: bool,
    /// When the next picture is wanted.
    due: i64,
    /// After that moment, pictures of a steady rate that repeat the one before are left out.
    enough: i64,
    last: i64,
    last_key: i64,
    want_key: bool,
    /// Another scene is on its way. No file shall begin with the present one, so there are no key pictures.
    hold: bool,
    /// Until then a better picture than `current` may come.
    wait: i64,
    rest: bool,
}

impl Film {
    fn new(gpu: &Gpu, cfg: &Config, target: Target, video: (u32, u32), source: Source) -> Result<Film> {
        let stage = Stage::new(&gpu.device, video, None)?;
        Ok(Film {
            press: Press::new(gpu, cfg, video, &stage)?,
            stage,
            device: gpu.device.clone(),
            sizes: [source.size; 2],
            part: area(target, source.size),
            source,
            target,
            show: None,
            sketch: None,
            drawn: i64::MIN / 2,
            quads: vec![],
            spare: vec![],
            video,
            tick: SEC / cfg.fps as i64,
            steady: cfg.steady,
            current: None,
            early: None,
            old: vec![],
            seen: vec![],
            now: Now::default(),
            rim: (0, 0),
            fresh: false,
            again: false,
            due: 0,
            enough: i64::MAX,
            last: i64::MIN / 2,
            last_key: i64::MIN / 2,
            want_key: false,
            hold: false,
            wait: 0,
            rest: false,
        })
    }

    fn resize(&mut self) {
        self.part = area(self.target, self.sizes[0]);
        self.stage.forget();
        if let Some(show) = &mut self.show {
            show.resize(self.part);
        }
    }

    /// What came until now still belongs to the time before, and no recording begins with it.
    fn finish(&mut self, t: i64, send: &mut impl FnMut(Out)) -> Result<()> {
        // There was no time before, and the first picture may have to wait for the scene.
        if self.last < 0 {
            return Ok(());
        }
        let (hold, end) = (std::mem::replace(&mut self.hold, true), now());
        self.round(t, send)?;
        if self.steady {
            // The next picture keeps its place. Nothing better than `current` will come for those before it.
            let wait = std::mem::take(&mut self.wait);
            self.fill(end + SEC / 1000 + self.tick / 2, send)?;
            self.wait = wait;
        }
        self.hold = hold;
        // Nor does what comes now ever belong to the time before: a recording may have ended there that covers things, and
        // even after `t`.
        self.last = self.last.max(end);
        Ok(())
    }

    /// Puts another scene around the screen, or none.
    fn change(&mut self, t: i64, show: Option<Show>, send: &mut impl FnMut(Out)) -> Result<()> {
        self.finish(t, send)?;
        self.show = match (show, self.show.take()) {
            (Some(new), Some(old)) => Some(new.after(old)),
            (new, _) => new,
        };
        (self.again, self.hold) = (true, false);
        self.resize();
        self.aim();
        self.notice(t);
        Ok(())
    }

    /// The first pictures, or the first ones after a pause. Nothing that was done before that is to be seen in them.
    fn begin(&mut self, t: i64) {
        self.last = self.last.max(t - SEC / 1000);
        self.due = self.last + SEC / 1000;
        if let Some(show) = &mut self.show {
            show.anew();
        }
        self.seen.clear();
        self.aim();
        self.notice(t);
    }

    fn aim(&mut self) {
        if self.watches() {
            let ((x, y), (left, top)) = (corner(self.target), edge(self.target));
            self.rim = (x - left, y - top);
        }
    }

    /// By this long after it was made, a picture has arrived, even from a busy card.
    fn behind(&self) -> i64 {
        self.source.refresh / 2
    }

    /// The next moment at which a picture has just arrived.
    fn after(&self, t: i64) -> i64 {
        let since = self.current.as_ref().map_or(0, |c| c.time) + self.behind();
        since + self.source.step * ((t - since).div_euclid(self.source.step) + 1)
    }

    /// Something in the scene follows the mouse, the keys or the microphone.
    fn watches(&self) -> bool {
        !self.rest && self.show.as_ref().is_some_and(Show::watches)
    }

    /// Remembers what the user does at this moment.
    fn notice(&mut self, t: i64) {
        if self.watches()
            && let Some(show) = &self.show
        {
            let (x, y) = edge(self.target);
            self.seen.push(show.sense(t, (x + self.rim.0, y + self.rim.1)));
        }
    }

    /// Makes pictures of the video out of everything that came until `t`.
    fn round(&mut self, t: i64, send: &mut impl FnMut(Out)) -> Result<()> {
        self.press.collect(false, send)?;
        let mut seen = std::mem::take(&mut self.seen);
        if seen.is_empty() {
            // Nobody had to look, but things may have moved. After a pause only the end of it counts.
            let steps = ((t - self.now.t) / self.source.step).clamp(1, TOGETHER);
            seen.extend((0..steps).rev().map(|n| Now { t: t - n * self.source.step, ..self.now }));
        }
        for now in seen.drain(..) {
            self.now = now;
            let t = now.t - self.behind();
            // Windows is not that exact: what is a little younger belongs to this moment, too.
            while (self.steady || self.press.ready())
                && let Some(picture) = self.next(t + SEC / 1000)?
            {
                self.take(picture, send)?;
            }
            self.fill(t, send)?;
        }
        self.seen = seen;
        self.press.go()?;
        self.old.clear();
        if std::mem::take(&mut self.source.outgrown) {
            self.renew()?;
        }
        self.aim();
        Ok(())
    }

    /// The next captured picture, in order, if it was made before `t`.
    fn next(&mut self, t: i64) -> Result<Option<Picture>> {
        while self.early.is_none() {
            let Ok(frame) = self.source.filming.pool.TryGetNextFrame() else { return Ok(None) };
            let (texture, size) = (texture(&frame)?, frame.ContentSize()?);
            if size != self.source.size && size.Width > 0 && size.Height > 0 {
                (self.source.size, self.source.outgrown) = (size, true);
            }
            // While a window grows, its pictures are cut to the size it had before.
            let (s, room) = (self.source.size, dims(&texture));
            let sizes = [SizeInt32 { Width: s.Width.min(room.Width), Height: s.Height.min(room.Height) }, room];
            let time = frame.SystemRelativeTime()?.Duration - self.source.refresh;
            self.early = Some(Picture { texture, time, sizes, _frame: frame });
        }
        Ok(self.early.take_if(|p| p.time <= t))
    }

    fn renew(&mut self) -> Result<()> {
        self.stage.forget();
        self.source.filming.renew(&self.device, self.source.size, buffers(self.source.size))
    }

    fn take(&mut self, picture: Picture, send: &mut impl FnMut(Out)) -> Result<()> {
        let time = picture.time;
        if self.steady && !self.rest {
            if self.current.is_none() || time - self.due > SEC / 2 {
                // The start, or after a pause: no catching up, and nothing before what is in the video already.
                self.due = time.max(self.last + SEC / 1000);
            }
            // The one before stays as long as it is nearer to the moment that is due.
            self.fill_up(time, send)?;
        }
        if std::mem::replace(&mut self.sizes, picture.sizes) != picture.sizes {
            self.resize();
        }
        self.old.extend(self.current.replace(picture));
        (self.fresh, self.wait) = (true, 0);
        if !self.steady && !self.rest && self.is_due(time) {
            self.picture(time, send)?;
            self.next_after(time);
        }
        Ok(())
    }

    /// At a steady rate: what is due until `t`.
    fn fill_up(&mut self, t: i64, send: &mut impl FnMut(Out)) -> Result<()> {
        while self.due + self.tick / 2 <= t {
            if self.fresh || now() < self.enough {
                self.picture(self.due, send)?;
            }
            self.due += self.tick;
        }
        Ok(())
    }

    fn is_due(&self, time: i64) -> bool {
        time >= self.due - self.tick / 2
    }

    /// Keeps to the grid, but never tries to catch up after a pause.
    fn next_after(&mut self, time: i64) {
        self.due = if self.due > time - self.tick { self.due + self.tick } else { time + self.tick };
    }

    /// What the video needs although nothing new came. By now everything that Windows made until `t` is here.
    fn fill(&mut self, t: i64, send: &mut impl FnMut(Out)) -> Result<()> {
        let Some(current) = &self.current else { return Ok(()) };
        if self.rest || t < self.wait || !self.steady && !self.press.ready() {
            return Ok(());
        }
        if self.steady {
            self.due = self.due.max(t - SEC / 2);
            return self.fill_up(t, send);
        }
        // Its own time only if that is not right behind the picture before, as when it just missed that one.
        let shown = current.time;
        if self.fresh && shown > self.last + self.tick / 2 && t >= self.due {
            self.picture(shown, send)?;
            self.due = shown.max(self.due) + self.tick;
        }
        // Things on the video move although the screen does not.
        let late = self.again || t > self.last + self.tick / 2;
        if late && self.is_due(t) && self.look(t) | std::mem::take(&mut self.again) | self.fresh {
            self.draw(t, send)?;
            self.next_after(t);
        }
        // Some encoders only give a picture back when the next one comes in.
        let repeat = if self.press.packer().key_size > 0 { REPEAT } else { HEARTBEAT };
        if self.want_key && !self.hold || t - self.last >= repeat {
            self.picture(t, send)?;
        }
        Ok(())
    }

    /// Finds out what there is to see at this moment. True if that is something else than before.
    fn look(&mut self, time: i64) -> bool {
        match &mut self.show {
            Some(show) => show.quads(&Now { t: time, ..self.now }, &mut self.spare),
            None => self.spare = stage::screen_only(self.part, self.video),
        }
        if let Some(s) = &self.sketch {
            // As in pictures of the whole screen: right on it, and below everything else.
            let screen = self.spare.iter().rposition(|q| q.kind == 1).unwrap_or(0);
            let ((x, y), p) = (corner(self.target), s.place);
            let to = self.spare[screen].place(rect(p.x - x as f32, p.y - y as f32, p.w, p.h));
            let q = Quad::live(to, LIVES, s.version as u32, rect(0.0, 0.0, p.w, p.h), false, [0.0; 4], 1.0);
            self.spare.insert(screen + 1, q.on_screen());
        }
        std::mem::swap(&mut self.quads, &mut self.spare);
        self.quads != self.spare
    }

    fn picture(&mut self, time: i64, send: &mut impl FnMut(Out)) -> Result<()> {
        self.look(time);
        self.draw(time, send)
    }

    fn draw(&mut self, time: i64, send: &mut impl FnMut(Out)) -> Result<()> {
        let Some(screen) = &self.current else { return Ok(()) };
        let time = time.max(self.last + SEC / 1000);
        let sizes = self.press.packer();
        let key_age = if self.fresh && sizes.since_key >= sizes.key_size { KEY_EVERY } else { KEY_EVERY_CALM };
        let key = !self.hold && (self.want_key || time - self.last_key >= key_age);
        if self.steady {
            self.press.wait(self.tick, send)?;
        }
        let Some((sheet, place)) = self.press.place(&self.stage, send)? else { return Ok(()) };
        let mut none = Pictures::default();
        let pictures = self.show.as_mut().map_or(&mut none, |s| &mut s.pictures);
        pictures.live[LIVES] = self.sketch.as_ref().map(|s| s.texture.clone());
        self.stage.draw(&sheet, &self.quads, &screen.texture, pictures)?;
        self.press.picture(sheet, place, time, key)?;
        (self.last, self.fresh) = (time, false);
        if key {
            (self.last_key, self.want_key) = (time, false);
        }
        Ok(())
    }
}

/// Whoever compresses the pictures of a recording.
pub enum Press {
    /// NVIDIA's encoder and the pictures it reads, used in turns.
    /// `ways`: time of each picture, whether a file can start with it, and since when it is with the encoder. Then how
    /// many were drawn, given to the encoder and came back so far.
    Direct { nvenc: Nvenc, packer: Packer, sheets: Vec<Sheet>, ways: [(i64, bool, i64); PLACES], drawn: usize, given: usize, back: usize },
    /// Any other, through Media Foundation.
    Windows { encoder: Encoder, buffers: Buffers },
}

/// Pictures that can be on their way through the encoder: a whole round. Each one costs 2 to 4 MB of memory.
const PLACES: usize = TOGETHER as usize;

enum Place {
    Number(usize),
    Sample(IMFSample),
}

impl Press {
    fn new(gpu: &Gpu, cfg: &Config, size: (u32, u32), stage: &Stage) -> Result<Press> {
        // Simple pictures do not need their whole share: this sharp is enough for every eye.
        let sharpest = match cfg.quality {
            Quality::Small | Quality::Balanced => 20,
            Quality::High => 16,
            Quality::Custom => 0,
        };
        let direct = || -> Result<Press> {
            let uses = D3D11_BIND_RENDER_TARGET | D3D11_BIND_VIDEO_ENCODER;
            let empty = |_| stage::picture(&gpu.device, size, DXGI_FORMAT_NV12, uses, None);
            let pictures = (0..PLACES).map(empty).collect::<Result<Vec<_>>>()?;
            let sheets = pictures.iter().map(|p| stage.sheet(p, 0)).collect::<Result<_>>()?;
            let nvenc = Nvenc::new(&gpu.device, cfg, size, sharpest, pictures)?;
            Ok(Press::Direct { nvenc, packer: Packer::new(cfg.codec, size), sheets, ways: [(0, false, 0); PLACES], drawn: 0, given: 0, back: 0 })
        };
        direct().or_else(|_| {
            let encoder = Encoder::new(gpu, cfg, size.0, size.1, sharpest)?;
            Ok(Press::Windows { encoder, buffers: Buffers::new(gpu, size.0, size.1, cfg.fps)? })
        })
    }

    /// Takes a picture right now.
    fn ready(&self) -> bool {
        match self {
            Press::Direct { .. } => true,
            Press::Windows { encoder, .. } => encoder.wants > 0,
        }
    }

    /// At a steady rate as few pictures as possible are left out: a busy encoder gets a moment, but never more time than
    /// there is.
    fn wait(&mut self, most: i64, send: &mut impl FnMut(Out)) -> Result<()> {
        let end = now() + most;
        while !self.ready() && now() < end {
            std::thread::sleep(Duration::from_millis(1));
            self.collect(false, send)?;
        }
        Ok(())
    }

    fn packer(&self) -> &Packer {
        match self {
            Press::Direct { packer, .. } => packer,
            Press::Windows { encoder, .. } => &encoder.packer,
        }
    }

    /// An empty picture to draw on. `None` when every one is still with the encoder.
    fn place(&mut self, stage: &Stage, send: &mut impl FnMut(Out)) -> Result<Option<(Sheet, Place)>> {
        if let Press::Direct { drawn, back, .. } = self
            && *drawn - *back == PLACES
        {
            self.go()?;
            self.fetch(send)?;
        }
        match self {
            Press::Direct { sheets, drawn, .. } => {
                let i = *drawn % PLACES;
                Ok(Some((std::mem::take(&mut sheets[i]), Place::Number(i))))
            }
            Press::Windows { encoder, .. } if encoder.wants == 0 => Ok(None),
            Press::Windows { buffers, .. } => {
                let Some((sample, texture, slice)) = buffers.next()? else { return Ok(None) };
                Ok(Some((stage.sheet(&texture, slice)?, Place::Sample(sample))))
            }
        }
    }

    /// Compresses what was drawn, at the latest with the next `go`. The packet comes with one of the next `collect`s.
    fn picture(&mut self, sheet: Sheet, place: Place, time: i64, key: bool) -> Result<()> {
        match (self, place) {
            (Press::Direct { sheets, drawn, ways, .. }, Place::Number(i)) => {
                (sheets[i], ways[i]) = (sheet, (time, key, 0));
                *drawn += 1;
                Ok(())
            }
            (Press::Windows { encoder, .. }, Place::Sample(sample)) => encoder.encode(&sample, time, key),
            _ => unreachable!(),
        }
    }

    /// Everything that was drawn goes to the encoder in one go: every trip to the card costs.
    fn go(&mut self) -> Result<()> {
        let Press::Direct { nvenc, ways, drawn, given, .. } = self else { return Ok(()) };
        while given < drawn {
            let i = *given % PLACES;
            nvenc.encode(i, ways[i].0, ways[i].1)?;
            (ways[i].2, *given) = (now(), *given + 1);
        }
        Ok(())
    }

    /// The oldest picture that is on its way; waits for it.
    fn fetch(&mut self, send: &mut impl FnMut(Out)) -> Result<()> {
        let Press::Direct { nvenc, packer, back, .. } = self else { return Ok(()) };
        *back += 1;
        nvenc.fetch((*back - 1) % PLACES, |data, time, key| packer.pack(data, true, key, time, time, send))
    }

    /// Passes finished packets on, without waiting unless `all` are wanted.
    fn collect(&mut self, all: bool, send: &mut impl FnMut(Out)) -> Result<()> {
        if let Press::Windows { encoder, .. } = self {
            return encoder.pump(send);
        }
        while let Press::Direct { given, back, ways, .. } = self
            && back < given
            && (all || now() - ways[*back % PLACES].2 >= SURELY)
        {
            self.fetch(send)?;
        }
        Ok(())
    }

    fn finish(&mut self, send: &mut impl FnMut(Out)) -> Result<()> {
        self.go()?;
        match self {
            Press::Direct { .. } => self.collect(true, send),
            Press::Windows { encoder, .. } => encoder.finish(send),
        }
    }
}

/// Time between two pictures on the screen, in 100 ns.
pub fn refresh_time() -> i64 {
    let mut info = DWM_TIMING_INFO { cbSize: size_of::<DWM_TIMING_INFO>() as u32, ..Default::default() };
    let mut per_second = 0;
    unsafe {
        let known = DwmGetCompositionTimingInfo(HWND::default(), &mut info).is_ok();
        let _ = QueryPerformanceFrequency(&mut per_second);
        if known && per_second > 0 { (info.qpcRefreshPeriod as i64 * SEC / per_second).clamp(SEC / 500, SEC / 24) } else { SEC / 60 }
    }
}

/// Something of Windows' that can be waited for.
pub struct Event(pub HANDLE);
unsafe impl Send for Event {}
unsafe impl Sync for Event {}

impl Event {
    pub fn new() -> Result<Event> {
        Ok(Event(unsafe { CreateEventW(None, false, false, None)? }))
    }

    /// For `sleep`: a clock that rings on time, unlike the one threads usually sleep by.
    pub fn timer() -> Result<Event> {
        Ok(Event(unsafe { CreateWaitableTimerExW(None, None, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0)? }))
    }

    pub fn set(&self) {
        let _ = unsafe { SetEvent(self.0) };
    }

    /// Until the moment `t`, or until `wake` is set: then it gives back true.
    pub fn sleep(&self, t: i64, wake: &Event) -> Result<bool> {
        let relative = (now() - t).min(-SEC / 2000);
        unsafe {
            SetWaitableTimer(self.0, &relative, 0, None, None, false)?;
            Ok(WaitForMultipleObjects(&[self.0, wake.0], false, INFINITE) != WAIT_OBJECT_0)
        }
    }
}
impl Drop for Event {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

pub fn capture_item(target: Target) -> Result<GraphicsCaptureItem> {
    let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    unsafe {
        match target {
            Target::Screen(m) | Target::Part(m, _) => interop.CreateForMonitor(HMONITOR(m as _)),
            Target::Program(w) => interop.CreateForWindow(HWND(w as _)),
        }
    }
}

pub fn exists(target: Target) -> bool {
    unsafe {
        match target {
            Target::Screen(m) | Target::Part(m, _) => {
                let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
                GetMonitorInfoW(HMONITOR(m as _), &mut info).as_bool()
            }
            Target::Program(w) => IsWindow(Some(HWND(w as _))).as_bool(),
        }
    }
}

/// The part of the captured picture that is wanted.
pub fn area(target: Target, s: SizeInt32) -> Rect {
    let (w, h) = (s.Width.max(2), s.Height.max(2));
    let [x, y, pw, ph] = if let Target::Part(_, p) = target { p } else { [0, 0, w, h] };
    // The screen may have become smaller.
    let (pw, ph) = (pw.clamp(2, w), ph.clamp(2, h));
    rect(x.clamp(0, w - pw) as f32, y.clamp(0, h - ph) as f32, pw as f32, ph as f32)
}

/// The left top corner of a window. Not exactly that of its picture, but quickly found.
fn edge(target: Target) -> (i32, i32) {
    let mut r = RECT::default();
    if let Target::Program(w) = target {
        let _ = unsafe { GetWindowRect(HWND(w as _), &mut r) };
    }
    (r.left, r.top)
}

/// The left top corner of what is recorded, on the desktop.
pub fn corner(target: Target) -> (i32, i32) {
    unsafe {
        if let Target::Program(w) = target {
            let mut r = RECT::default();
            let _ = DwmGetWindowAttribute(HWND(w as _), DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut _ as _, size_of::<RECT>() as u32);
            return (r.left, r.top);
        }
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(target.screen(), &mut info);
        let [x, y, ..] = if let Target::Part(_, p) = target { p } else { [0; 4] };
        (info.rcMonitor.left + x, info.rcMonitor.top + y)
    }
}

/// The screen that it lies on, measured from the left top corner of what is recorded. A minimised window lies nowhere:
/// Windows puts it at -32000, and leaves it there for a while after it says that it is back.
pub fn around(target: Target) -> Option<Rect> {
    let (x, y) = corner(target);
    if x < -30_000 {
        return None;
    }
    let r = crate::win::screen(target.screen()).0;
    Some(rect((r.left - x) as f32, (r.top - y) as f32, (r.right - r.left) as f32, (r.bottom - r.top) as f32))
}

/// How large Windows shows everything there: 1.5 for 150 %.
pub fn scale(target: Target) -> f32 {
    crate::win::screen(target.screen()).2
}

impl Target {
    fn screen(self) -> HMONITOR {
        match self {
            Target::Screen(m) | Target::Part(m, _) => HMONITOR(m as _),
            Target::Program(w) => unsafe { MonitorFromWindow(HWND(w as _), MONITOR_DEFAULTTONEAREST) },
        }
    }
}

/// Size of the finished video for a screen of this size: always even, and within what encoders accept. Larger than
/// the screen only for sizes above 1080, which nobody picks for anything else.
pub fn picture_size(cfg: &Config, (w, h): (f32, f32)) -> (u32, u32) {
    let short = if cfg.height > 0 { cfg.height as f32 } else { w.min(h) };
    let (w, h, k) = match cfg.shape {
        Shape::Screen if cfg.height > 1080 => (w, h, cfg.height as f32 / h),
        Shape::Screen if cfg.height > 0 => (w, h, (cfg.height as f32 / h).min(1.0)),
        Shape::Screen => (w, h, 1.0),
        Shape::Upright => (short, short * 16.0 / 9.0, 1.0),
        Shape::Square => (short, short, 1.0),
    };
    let widest = if cfg.codec == Codec::H264 { 4096.0 } else { 8192.0 };
    // No encoder takes very small pictures.
    let k = k.max(160.0 / w.min(h)).min(widest / w.max(h));
    let even = |v: f32| ((v * k / 2.0).round() as u32 * 2).max(160);
    (even(w), even(h))
}

// ---- graphics card ----

#[derive(Clone)]
pub struct Gpu(Arc<Card>);

pub struct Card {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    pub manager: IMFDXGIDeviceManager,
    luid: LUID,
}

// The device is told below that several threads use it.
unsafe impl Send for Card {}
unsafe impl Sync for Card {}

impl std::ops::Deref for Gpu {
    type Target = Card;
    fn deref(&self) -> &Card {
        &self.0
    }
}

impl Gpu {
    /// A device for one user alone, on the card the screen is plugged into, so pictures never travel between two cards.
    pub fn for_target(target: Target) -> Result<Gpu> {
        Ok(Gpu(Arc::new(Card::new(&adapter(target)?)?)))
    }

    /// The device of everybody who draws scenes: recordings, replay and preview. A camera or a web page is then only
    /// opened once for all of them.
    pub fn shared(target: Target) -> Result<Gpu> {
        static CARDS: Shelf<Card> = Shelf::new();
        let adapter = adapter(target)?;
        let id = unsafe { adapter.GetDesc1()?.AdapterLuid };
        let get = || CARDS.get((id.HighPart as usize) << 32 | id.LowPart as usize, "", || Card::new(&adapter));
        let card = get()?;
        if unsafe { card.device.GetDeviceRemovedReason() }.is_ok() {
            return Ok(Gpu(card));
        }
        // The driver was restarted, and somebody has not let go of the old one yet.
        CARDS.clear();
        get().map(Gpu)
    }
}

fn adapter(target: Target) -> Result<IDXGIAdapter1> {
    unsafe {
        let monitor = target.screen();
        let dxgi: IDXGIFactory1 = CreateDXGIFactory1()?;
        let adapters = || (0..).map_while(|i| dxgi.EnumAdapters1(i).ok());
        adapters()
            .find(|a| (0..).map_while(|i| a.EnumOutputs(i).ok()).any(|o| o.GetDesc().is_ok_and(|d| d.Monitor == monitor)))
            .or_else(|| adapters().next())
            .ok_or(Error::from(DXGI_ERROR_NOT_FOUND))
    }
}

impl Card {
    fn new(adapter: &IDXGIAdapter1) -> Result<Card> {
        unsafe {
            let luid = adapter.GetDesc1()?.AdapterLuid;
            let (mut device, mut context) = (None, None);
            D3D11CreateDevice(
                adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                // Helper threads of the driver only cost us time: our few commands are short.
                D3D11_CREATE_DEVICE_BGRA_SUPPORT
                    | D3D11_CREATE_DEVICE_VIDEO_SUPPORT
                    | D3D11_CREATE_DEVICE_PREVENT_INTERNAL_THREADING_OPTIMIZATIONS,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
            let (device, context) = (device.unwrap(), context.unwrap());
            // The encoder works from its own threads.
            let _ = device.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
            // Our few milliseconds must not queue behind a game that fills the card. Not always allowed.
            let _ = device.cast::<IDXGIDevice>()?.SetGPUThreadPriority(7);
            let (mut token, mut manager) = (0, None);
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager = manager.unwrap();
            manager.ResetDevice(&device, token)?;
            Ok(Card { device, context, manager, luid })
        }
    }

    /// Waits until the card has done what it was told, but not for ever.
    pub fn finish(&self) -> Result<()> {
        let done = Event::new()?;
        unsafe {
            self.device.cast::<IDXGIDevice2>()?.EnqueueSetEvent(done.0)?;
            WaitForSingleObject(done.0, 500);
        }
        Ok(())
    }
}

/// How colours are written: full-range RGB as on the screen, BT.709 in limited range as in every HD video. (Bit fields.)
pub const SCREEN: D3D11_VIDEO_PROCESSOR_COLOR_SPACE = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 2 << 4 };
pub const VIDEO: D3D11_VIDEO_PROCESSOR_COLOR_SPACE = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 1 << 2 | 1 << 4 };

/// The graphics card's video unit: takes a part of a picture, scales it and changes its colours.
pub struct Painter {
    video: ID3D11VideoDevice,
    pub context: ID3D11VideoContext,
    kinds: ID3D11VideoProcessorEnumerator,
    pub processor: ID3D11VideoProcessor,
}

impl Painter {
    /// `from`, `to`: sizes in pixels.
    pub fn new(gpu: &Gpu, from: (u32, u32), to: (u32, u32), fps: u32, colours: [D3D11_VIDEO_PROCESSOR_COLOR_SPACE; 2]) -> Result<Painter> {
        unsafe {
            let video: ID3D11VideoDevice = gpu.device.cast()?;
            let context: ID3D11VideoContext = gpu.context.cast()?;
            let rate = DXGI_RATIONAL { Numerator: fps, Denominator: 1 };
            let kinds = video.CreateVideoProcessorEnumerator(&D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: rate,
                InputWidth: from.0,
                InputHeight: from.1,
                OutputFrameRate: rate,
                OutputWidth: to.0,
                OutputHeight: to.1,
                Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
            })?;
            let processor = video.CreateVideoProcessor(&kinds, 0)?;
            context.VideoProcessorSetStreamColorSpace(&processor, 0, &colours[0]);
            context.VideoProcessorSetOutputColorSpace(&processor, &colours[1]);
            // No "video enhancement" from the driver: the recording should look like the screen.
            context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            Ok(Painter { video, context, kinds, processor })
        }
    }

    /// Where the picture goes on the other one.
    pub fn place(&self, r: RECT) {
        unsafe { self.context.VideoProcessorSetStreamDestRect(&self.processor, 0, true, Some(&r)) };
    }

    /// `slice`: which picture of the texture, if it holds several.
    pub fn output(&self, texture: &ID3D11Texture2D, slice: Option<u32>) -> Result<ID3D11VideoProcessorOutputView> {
        let mut desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC { ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D, ..Default::default() };
        if let Some(slice) = slice {
            desc.ViewDimension = D3D11_VPOV_DIMENSION_TEXTURE2DARRAY;
            desc.Anonymous.Texture2DArray = D3D11_TEX2D_ARRAY_VPOV { MipSlice: 0, FirstArraySlice: slice, ArraySize: 1 };
        }
        let mut out = None;
        unsafe { self.video.CreateVideoProcessorOutputView(texture, &self.kinds, &desc, Some(&mut out))? };
        Ok(out.unwrap())
    }

    /// `part` of the picture in `source`, painted on `to`.
    pub fn paint(&self, source: &ID3D11Texture2D, slice: u32, part: RECT, to: &ID3D11VideoProcessorOutputView) -> Result<()> {
        unsafe {
            let mut desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC { ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D, ..Default::default() };
            desc.Anonymous.Texture2D.ArraySlice = slice;
            let mut input = None;
            self.video.CreateVideoProcessorInputView(source, &self.kinds, &desc, Some(&mut input))?;
            self.context.VideoProcessorSetStreamSourceRect(&self.processor, 0, true, Some(&part));
            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM { Enable: true.into(), pInputSurface: ManuallyDrop::new(input), ..Default::default() };
            let done = self.context.VideoProcessorBlt(&self.processor, to, 0, std::slice::from_ref(&stream));
            ManuallyDrop::drop(&mut stream.pInputSurface);
            done
        }
    }
}

/// The biggest place for a picture of the size `from` in the middle of one of the size `to`.
pub fn fit(from: (u32, u32), to: (u32, u32)) -> RECT {
    let ((w, h), (width, height)) = ((from.0 as f32, from.1 as f32), (to.0 as i32, to.1 as i32));
    let k = (width as f32 / w).min(height as f32 / h);
    let (dw, dh) = ((w * k).round() as i32, (h * k).round() as i32);
    let (x, y) = ((width - dw) / 2, (height - dh) / 2);
    // A rounding pixel is not worth a black line.
    if x.abs() <= 1 && y.abs() <= 1 {
        RECT { left: 0, top: 0, right: width, bottom: height }
    } else {
        RECT { left: x, top: y, right: x + dw, bottom: y + dh }
    }
}

/// Pictures for the encoder, used in turns.
pub struct Buffers(IMFVideoSampleAllocatorEx);

impl Buffers {
    pub fn new(gpu: &Gpu, width: u32, height: u32, fps: u32) -> Result<Buffers> {
        unsafe {
            let mut samples = None::<IMFVideoSampleAllocatorEx>;
            MFCreateVideoSampleAllocatorEx(&IMFVideoSampleAllocatorEx::IID, &mut samples as *mut _ as _)?;
            let samples = samples.unwrap();
            samples.SetDirectXManager(&gpu.manager)?;
            let mut attrs = None;
            MFCreateAttributes(&mut attrs, 1)?;
            let attrs = attrs.unwrap();
            attrs.SetUINT32(&MF_SA_D3D11_BINDFLAGS, (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_VIDEO_ENCODER.0) as u32)?;
            samples.InitializeSampleAllocatorEx(2, 12, &attrs, &picture_type(MFVideoFormat_NV12, width, height, fps)?)?;
            Ok(Buffers(samples))
        }
    }

    /// `None` when every one is still with the encoder.
    pub fn next(&self) -> Result<Option<(IMFSample, ID3D11Texture2D, u32)>> {
        let sample = match unsafe { self.0.AllocateSample() } {
            Err(e) if e.code() == MF_E_SAMPLEALLOCATOR_EMPTY => return Ok(None),
            s => s?,
        };
        let (texture, slice) = picture_of(&sample)?;
        Ok(Some((sample, texture, slice)))
    }
}

/// The texture a sample stands for, and which picture in it.
pub fn picture_of(sample: &IMFSample) -> Result<(ID3D11Texture2D, u32)> {
    unsafe {
        let buffer: IMFDXGIBuffer = sample.GetBufferByIndex(0)?.cast()?;
        let mut out = None::<ID3D11Texture2D>;
        buffer.GetResource(&ID3D11Texture2D::IID, &mut out as *mut _ as _)?;
        Ok((out.unwrap(), buffer.GetSubresourceIndex()?))
    }
}

pub fn picture_type(kind: GUID, width: u32, height: u32, fps: u32) -> Result<IMFMediaType> {
    let pair = |a: u32, b: u32| (a as u64) << 32 | b as u64;
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, &kind)?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, pair(width, height))?;
        t.SetUINT64(&MF_MT_FRAME_RATE, pair(fps, 1))?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
        t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
        t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        t.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
        Ok(t)
    }
}

// ---- encoder ----

/// Hears what the encoder says, on a thread of Media Foundation.
#[implement(IMFAsyncCallback)]
struct Ear(IMFMediaEventGenerator, Sender<Result<IMFMediaEvent>>);

impl IMFAsyncCallback_Impl for Ear_Impl {
    fn GetParameters(&self, _: *mut u32, _: *mut u32) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn Invoke(&self, result: Ref<IMFAsyncResult>) -> Result<()> {
        let _ = self.1.send(unsafe { self.0.EndGetEvent(result.ok()?) });
        Ok(())
    }
}
pub struct Encoder {
    mft: IMFTransform,
    events: IMFMediaEventGenerator,
    api: ICodecAPI,
    packer: Packer,
    /// Pictures the encoder has asked for, and those it has not given back.
    pub wants: u32,
    inside: u32,
    ear: Option<(IMFAsyncCallback, Receiver<Result<IMFMediaEvent>>)>,
}

/// NVIDIA's encoder may still have a task waiting in Windows' work queue, which crashes the program when it
/// runs after the encoder is gone. Nothing tells when it has run, so finished encoders are kept this long.
pub const LINGER: Duration = Duration::from_millis(300);

impl Drop for Encoder {
    fn drop(&mut self) {
        if let Ok(m) = self.mft.cast::<IMFShutdown>() {
            unsafe {
                let _ = m.Shutdown();
            }
        }
        std::thread::sleep(LINGER);
    }
}

impl Encoder {
    /// `sharpest`: how fine it may get (0 = no limit, 51 = coarsest).
    pub fn new(gpu: &Gpu, cfg: &Config, width: u32, height: u32, sharpest: u32) -> Result<Encoder> {
        let kind = if cfg.codec == Codec::Hevc { MFVideoFormat_HEVC } else { MFVideoFormat_H264 };
        unsafe {
            let mut attrs = None;
            MFCreateAttributes(&mut attrs, 1)?;
            let attrs = attrs.unwrap();
            let luid = std::slice::from_raw_parts(&gpu.luid as *const _ as *const u8, size_of::<LUID>());
            attrs.SetBlob(&MFT_ENUM_ADAPTER_LUID, luid)?;
            let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: kind };
            let (mut list, mut count) = (std::ptr::null_mut(), 0);
            let flags = MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER;
            MFTEnum2(MFT_CATEGORY_VIDEO_ENCODER, flags, None, Some(&output), &attrs, &mut list, &mut count)?;
            let found: Vec<IMFActivate> = (0..count as usize).filter_map(|i| std::ptr::read(list.add(i))).collect();
            windows::Win32::System::Com::CoTaskMemFree(Some(list as _));
            let mft: IMFTransform = found.first().ok_or(Error::from(MF_E_TOPO_CODEC_NOT_FOUND))?.ActivateObject()?;

            mft.GetAttributes()?.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
            mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, gpu.manager.as_raw() as usize)?;

            let api: ICodecAPI = mft.cast()?;
            let mean = (cfg.video_mbps(width, height) * 1e6) as u32;
            // Not every driver knows every setting; each one is a wish.
            let wish = |key: &GUID, v: u32| {
                let _ = api.SetValue(key, &VARIANT::from(v));
            };
            wish(&CODECAPI_AVEncCommonRateControlMode, eAVEncCommonRateControlMode_PeakConstrainedVBR.0 as u32);
            wish(&CODECAPI_AVEncCommonMeanBitRate, mean);
            wish(&CODECAPI_AVEncCommonMaxBitRate, mean.saturating_mul(3) / 2);
            wish(&CODECAPI_AVEncMPVGOPSize, cfg.fps * 60);
            if sharpest > 0 {
                wish(&CODECAPI_AVEncVideoMinQP, sharpest);
            }

            let t = picture_type(kind, width, height, cfg.fps)?;
            t.SetUINT32(&MF_MT_AVG_BITRATE, mean)?;
            let profile = if cfg.codec == Codec::Hevc { eAVEncH265VProfile_Main_420_8.0 } else { eAVEncH264VProfile_High.0 };
            t.SetUINT32(&MF_MT_MPEG2_PROFILE, profile as u32)?;
            mft.SetOutputType(0, &t, 0)?;
            mft.SetInputType(0, &picture_type(MFVideoFormat_NV12, width, height, cfg.fps)?, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(Encoder { events: mft.cast()?, mft, api, packer: Packer::new(cfg.codec, (width, height)), wants: 0, inside: 0, ear: None })
        }
    }

    pub fn encode(&mut self, sample: &IMFSample, time: i64, key: bool) -> Result<()> {
        unsafe {
            if key {
                let _ = self.api.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &VARIANT::from(1u32));
            }
            sample.SetSampleTime(time)?;
            sample.SetSampleDuration(SEC / 60)?;
            (self.wants, self.inside) = (self.wants - 1, self.inside + 1);
            self.mft.ProcessInput(0, sample, 0)
        }
    }

    /// Collects whatever the encoder has ready, without waiting.
    pub fn pump(&mut self, send: &mut impl FnMut(Out)) -> Result<()> {
        loop {
            match unsafe { self.events.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
                Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => return Ok(()),
                e => self.handle(&e?, send)?,
            };
        }
    }

    /// Waits until the encoder says something, but not for ever: drivers can hang.
    pub fn wait(&mut self, most: Duration, send: &mut impl FnMut(Out)) -> Result<()> {
        let (ear, heard) = self.ear.get_or_insert_with(|| {
            let (say, heard) = channel();
            (Ear(self.events.clone(), say).into(), heard)
        });
        unsafe { self.events.BeginGetEvent(&*ear, None)? };
        let event = heard.recv_timeout(most).map_err(|_| Error::from(E_FAIL))??;
        self.handle(&event, send).map(drop)
    }

    /// Waits for the last pictures and lets go of everything.
    pub fn finish(&mut self, send: &mut impl FnMut(Out)) -> Result<()> {
        self.drain(send)?;
        unsafe { self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0) }
    }

    /// Ready for more after `drain`.
    pub fn again(&mut self) -> Result<()> {
        self.wants = 0;
        unsafe { self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0) }
    }

    /// Waits for the last pictures.
    pub fn drain(&mut self, send: &mut impl FnMut(Out)) -> Result<()> {
        // NVIDIA's encoder may need five seconds when it is told to end while it works on a picture.
        let until = now() + SEC / 20;
        while self.inside > 0 && now() < until {
            std::thread::sleep(Duration::from_millis(1));
            self.pump(send)?;
        }
        unsafe {
            self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0)?;
            self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)?;
            // A driver that hangs must not hold up the file and the program for ever.
            let until = now() + 5 * SEC;
            loop {
                match self.events.GetEvent(MF_EVENT_FLAG_NO_WAIT) {
                    Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE && now() < until => std::thread::sleep(Duration::from_millis(1)),
                    e => {
                        if self.handle(&e?, send)? {
                            break;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// True when the encoder has nothing left.
    #[allow(non_upper_case_globals)]
    fn handle(&mut self, event: &IMFMediaEvent, send: &mut impl FnMut(Out)) -> Result<bool> {
        unsafe {
            event.GetStatus()?.ok()?;
            match MF_EVENT_TYPE(event.GetType()? as i32) {
                METransformNeedInput => self.wants += 1,
                METransformHaveOutput => self.output(send)?,
                METransformDrainComplete => return Ok(true),
                _ => {}
            }
        }
        Ok(false)
    }

    fn output(&mut self, send: &mut impl FnMut(Out)) -> Result<()> {
        unsafe {
            let mut out = [MFT_OUTPUT_DATA_BUFFER::default()];
            let mut status = 0;
            let got = self.mft.ProcessOutput(0, &mut out, &mut status);
            let sample = ManuallyDrop::take(&mut out[0].pSample);
            drop(ManuallyDrop::take(&mut out[0].pEvents));
            if got.as_ref().is_err_and(|e| e.code() == MF_E_TRANSFORM_STREAM_CHANGE) {
                return self.mft.SetOutputType(0, &self.mft.GetOutputAvailableType(0, 0)?, 0);
            }
            got?;
            let Some(sample) = sample else { return Ok(()) };
            self.inside = self.inside.saturating_sub(1);
            let pts = sample.GetSampleTime()?;
            let dts = sample.GetUINT64(&MFSampleExtension_DecodeTimestamp).map_or(pts, |t| t as i64);
            let key = sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
            let buffer = sample.ConvertToContiguousBuffer()?;
            let (mut data, mut len) = (std::ptr::null_mut(), 0);
            buffer.Lock(&mut data, None, Some(&mut len))?;
            self.packer.pack(std::slice::from_raw_parts(data, len as usize), false, key, pts, dts, send);
            buffer.Unlock()
        }
    }
}

/// Makes packets for the file out of an encoder's stream: start codes become lengths, as MP4 wants, and the stream's
/// description moves to the file's index.
pub struct Packer {
    codec: Codec,
    size: (u32, u32),
    /// The description went out already.
    described: bool,
    /// Bytes of the last key picture, and of everything after it.
    key_size: usize,
    since_key: usize,
}

impl Packer {
    fn new(codec: Codec, size: (u32, u32)) -> Packer {
        Packer { codec, size, described: false, key_size: 0, since_key: 0 }
    }

    /// `whole`: the picture is in one piece, so that nothing has to be looked for behind its start.
    fn pack(&mut self, stream: &[u8], whole: bool, key: bool, pts: i64, dts: i64, send: &mut impl FnMut(Out)) {
        let kind = |first: u8| match self.codec {
            Codec::H264 => first & 31,
            Codec::Hevc => first >> 1 & 63,
        };
        let picture = |first: u8| whole && kind(first) < if self.codec == Codec::H264 { 6 } else { 32 };
        let mut data = Vec::with_capacity(stream.len() + 8);
        let (mut vps, mut sps, mut pps) = (None, None, None);
        for nal in nals(stream, picture) {
            let Some(&first) = nal.first() else { continue };
            match (self.codec, kind(first)) {
                (Codec::Hevc, 32) => vps = Some(nal.to_vec()),
                (Codec::H264, 7) | (Codec::Hevc, 33) => sps = Some(nal.to_vec()),
                (Codec::H264, 8) | (Codec::Hevc, 34) => pps = Some(nal.to_vec()),
                // Separators and filler carry nothing.
                (Codec::H264, 9 | 12) | (Codec::Hevc, 35 | 38) => {}
                _ => {
                    data.extend((nal.len() as u32).to_be_bytes());
                    data.extend_from_slice(nal);
                }
            }
        }
        if !self.described {
            let (width, height) = self.size;
            let format = match (self.codec, vps, sps, pps) {
                (Codec::H264, _, Some(sps), Some(pps)) => Format::H264 { width, height, sps, pps },
                (Codec::Hevc, Some(vps), Some(sps), Some(pps)) => Format::Hevc { width, height, vps, sps, pps },
                _ => return, // nobody could make sense of this picture yet
            };
            debug_assert!(key);
            send(Out::Format(format));
            self.described = true;
        }
        (self.key_size, self.since_key) = if key { (data.len(), 0) } else { (self.key_size, self.since_key + data.len()) };
        send(Out::Packet(Packet { track: 0, key, pts, dts, data }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_sizes_are_even_and_only_enlarged_on_purpose() {
        let shaped = |w, h, height, codec, shape| picture_size(&Config { height, codec, shape, ..Default::default() }, (w as f32, h as f32));
        let size = |w: i32, h: i32, height, codec| shaped(w, h, height, codec, Shape::Screen);
        assert_eq!(size(1920, 1080, 0, Codec::H264), (1920, 1080));
        assert_eq!(size(1920, 1080, 720, Codec::H264), (1280, 720));
        assert_eq!(size(1280, 720, 1080, Codec::H264), (1280, 720));
        assert_eq!(size(1001, 667, 0, Codec::H264), (1002, 668));
        assert_eq!(size(5120, 1440, 0, Codec::H264), (4096, 1152));
        // Very small windows are enlarged, not stretched.
        assert_eq!((size(40, 30, 0, Codec::H264), size(400, 40, 0, Codec::H264)), ((214, 160), (1600, 160)));
        assert_eq!((size(1920, 1080, 1440, Codec::H264), size(1920, 1080, 2160, Codec::H264)), ((2560, 1440), (3840, 2160)));
        assert_eq!(size(2560, 1080, 2160, Codec::H264), (4096, 1728));
        assert_eq!(size(2560, 1080, 2160, Codec::Hevc), (5120, 2160));
        let (up, square) = (|h| shaped(1920, 1080, h, Codec::H264, Shape::Upright), |h| shaped(1920, 1080, h, Codec::H264, Shape::Square));
        assert_eq!((up(0), up(720), up(2160), square(0), square(1440)), ((1080, 1920), (720, 1280), (2160, 3840), (1080, 1080), (1440, 1440)));
    }

    #[test]
    fn a_part_stays_on_the_screen() {
        let size = SizeInt32 { Width: 1920, Height: 1080 };
        assert_eq!(area(Target::Screen(1), size), rect(0.0, 0.0, 1920.0, 1080.0));
        assert_eq!(area(Target::Part(1, [100, 50, 640, 360]), size), rect(100.0, 50.0, 640.0, 360.0));
        assert_eq!(area(Target::Part(1, [1800, 900, 640, 360]), size), rect(1280.0, 720.0, 640.0, 360.0));
        assert_eq!(area(Target::Part(1, [0, 0, 4000, 4000]), size), rect(0.0, 0.0, 1920.0, 1080.0));
    }
}
