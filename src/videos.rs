//! The window with everything recorded so far. A click opens a video above the list, to watch it and to cut it.
//!
//! As in the settings, one walk through the window (`pass`) answers an input or draws. While a video plays only the
//! strip with its time is drawn again; the pictures themselves go past this window, see `play`.

use crate::app::{Action, Actions};
use crate::clip::Clip;
use crate::config::{CTRL, Config, SHIFT};
use crate::edit::{self, Job, NEAR, Piece, Project, SHORTEST, Source};
use crate::engine::{clock, size_text, spawn};
use crate::gfx::*;
use crate::hud::animations;
use crate::play::{self, Player, Shrinker, Small};
use crate::ring::SEC;
use crate::settings::{ON_BLEND, PLAIN, STRONG, WHITE};
use crate::video::{Gpu, fit};
use crate::win::{Input, Pane, Window, centre, copy};
use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::Storage::FileSystem::FileTimeToLocalFileTime;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
use windows::Win32::System::Time::FileTimeToSystemTime;
use windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime;
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, Result};

/// The strip on top that moves the window.
const BAR: f32 = 48.0;
const PAD: f32 = 24.0;
const GAP: f32 = 16.0;
/// A card is at least so wide.
const CARD: f32 = 230.0;
/// Below the picture of a card.
const LINES: f32 = 56.0;
/// Height of the film strip, and of everything below the picture of an open video.
const STRIP: f32 = 56.0;
const FOOT: f32 = 184.0;
/// Heights of the small pictures in pixels.
const CARD_PICTURE: u32 = 200;
const STRIP_PICTURE: u32 = 72;

/// The flags of the markers, to be told from everything else on dark and on light.
const FLAG: Color = rgb(0xE58A00);

const SPEEDS: [(u32, &str); 7] = [(25, "¼×"), (50, "½×"), (75, "¾×"), (100, "1×"), (150, "1½×"), (200, "2×"), (400, "4×")];
const SHAPES: [(Option<f32>, &str); 4] = [(None, "Free"), (Some(16.0 / 9.0), "16:9"), (Some(9.0 / 16.0), "9:16"), (Some(1.0), "1:1")];

type Id = (&'static str, usize);

pub struct Videos {
    gfx: Rc<Gfx>,
    cfg: Config,
    s: State,
    sheet: Option<Sheet>,
    news: Receiver<News>,
    last: Instant,
}

/// The window's picture in memory. Drawn by the processor, like the settings: there is nothing here a graphics card
/// would do better. Kept, so that only what has changed goes to the window.
struct Sheet {
    target: ID2D1RenderTarget,
    memory: IWICBitmap,
    width: u32,
    height: u32,
}

impl Sheet {
    fn new(gfx: &Gfx, width: u32, height: u32) -> Result<Sheet> {
        unsafe {
            let maker: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let memory = maker.CreateBitmap(width, height, &GUID_WICPixelFormat32bppBGR, WICBitmapCacheOnLoad)?;
            let format = D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_IGNORE };
            let kind = D2D1_RENDER_TARGET_PROPERTIES { r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE, pixelFormat: format, ..Default::default() };
            let target = gfx.d2d.CreateWicBitmapRenderTarget(&memory, &kind)?;
            target.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            Ok(Sheet { target, memory, width, height })
        }
    }

    /// Puts a part of it on the window.
    fn show(&self, window: HWND, part: Rect, k: f32) -> Result<()> {
        let (x, y) = ((part.x * k).max(0.0) as i32, (part.y * k).max(0.0) as i32);
        let (w, h) = (((part.x + part.w) * k).ceil() as i32 - x, ((part.y + part.h) * k).ceil() as i32 - y);
        let r = WICRect { X: x, Y: y, Width: w.min(self.width as i32 - x), Height: h.min(self.height as i32 - y) };
        unsafe {
            let lock = self.memory.Lock(&r, WICBitmapLockRead.0 as u32)?;
            let (mut size, mut bits) = (0, std::ptr::null_mut());
            lock.GetDataPointer(&mut size, &mut bits)?;
            let head = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: lock.GetStride()? as i32 / 4,
                biHeight: -r.Height,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            };
            let info = BITMAPINFO { bmiHeader: head, ..Default::default() };
            let dc = GetDC(Some(window));
            let high = r.Height as u32;
            SetDIBitsToDevice(dc, r.X, r.Y, r.Width as u32, high, 0, 0, 0, high, bits as _, &info, DIB_RGB_COLORS);
            ReleaseDC(Some(window), dc);
            Ok(())
        }
    }
}

/// How much has to be drawn again.
#[derive(Clone, Copy, PartialEq, PartialOrd, Debug)]
enum Need {
    Nothing,
    /// What moves while a video plays.
    Time,
    /// The tools and the film strip.
    Foot,
    /// The open video.
    Panel,
    All,
}

struct State {
    win: Window,
    out: Actions,
    need: Need,
    /// Where a drawing of nothing but the time has changed something.
    touched: Vec<Rect>,
    glides: HashMap<(Id, u8), Glide>,
    mouse: Option<(f32, f32)>,
    /// What the mouse went down on.
    down: Option<Id>,
    /// Reached with the Tab key; Enter and Space press it.
    focus: Option<Id>,
    order: Vec<Id>,
    reveal: bool,
    hand: bool,
    pull: Option<PCWSTR>,
    /// Explains what the mouse is on.
    tip: &'static str,
    /// No gliding, please.
    still: bool,

    files: Vec<File>,
    /// The folder has been read.
    known: bool,
    /// Another window was in front, so the folder may have changed.
    away: bool,
    shelf: HashMap<Key, Shown>,
    wishes: Vec<Wish>,
    helper: Arc<Helper>,
    news: Sender<News>,
    scroll: Glide,
    depth: f32,
    /// Where a press on the scroll bar took hold of it.
    grip: f32,

    opening: Option<Arc<Path>>,
    /// A message at the bottom of the list, and the file it is about.
    note: Option<(String, Option<PathBuf>)>,
    open: Option<Editor>,
    /// When that was.
    begun: Instant,
    /// Could not be saved while another video was open; comes back after that one.
    failed: Option<(Arc<Project>, String)>,
    /// The list is open to pick another video for the open one.
    choosing: bool,
    saving: Option<Saving>,
    ticking: bool,
    /// The user closed the window. It goes for good as soon as nothing is being saved any more.
    closed: bool,
}

#[derive(Clone, PartialEq)]
struct File {
    path: Arc<Path>,
    name: String,
    bytes: u64,
    /// When it was written (Windows file time, UTC).
    time: u64,
}

impl File {
    fn key(&self) -> Key {
        let mut h = DefaultHasher::new();
        // Written again means other pictures.
        (&self.path, self.bytes, self.time).hash(&mut h);
        (h.finish(), CARD_KEY)
    }
}

/// A small picture: which file or clip, and the time of the picture.
type Key = (u64, i64);
const CARD_KEY: i64 = -1;

struct Shown {
    picture: Option<ID2D1Bitmap>,
    length: Option<i64>,
    /// When it was last drawn.
    seen: Instant,
}

enum Wish {
    Card(Key, Arc<Path>),
    Strip(Key, Arc<Clip>),
}

impl Wish {
    fn key(&self) -> Key {
        match self {
            Wish::Card(k, _) | Wish::Strip(k, _) => *k,
        }
    }
}

/// What the thread that makes small pictures and the window share.
#[derive(Default)]
struct Helper {
    list: Mutex<List>,
    changed: Condvar,
    gpu: Mutex<Option<Gpu>>,
}

#[derive(Default)]
struct List {
    wishes: Vec<Wish>,
    now: Option<Key>,
    /// Nobody is looking and no video is open.
    rest: bool,
    over: bool,
}

/// After so long without anybody looking, the graphics card is let go.
const REST: Duration = Duration::from_secs(20);

impl Helper {
    /// The graphics card, started when it is first needed and again after its driver was.
    fn gpu(&self) -> Result<Gpu> {
        let mut gpu = self.gpu.lock().unwrap();
        if gpu.as_ref().is_none_or(|g| unsafe { g.device.GetDeviceRemovedReason() }.is_err()) {
            *gpu = Some(play::card()?);
        }
        Ok(gpu.clone().unwrap())
    }

    fn run(&self, news: &Sender<News>, window: isize) {
        // This takes longest, so it begins before the list is known.
        let mut shrinker = self.gpu().ok().map(|g| (g.clone(), Shrinker::new(g)));
        loop {
            let wish = {
                let nothing = |l: &mut List| l.wishes.is_empty() && !l.over;
                let (mut list, late) = self.changed.wait_timeout_while(self.list.lock().unwrap(), REST, nothing).unwrap();
                if list.over {
                    return;
                }
                if late.timed_out() {
                    if list.rest {
                        drop(list);
                        shrinker = None;
                        *self.gpu.lock().unwrap() = None;
                    }
                    continue;
                }
                let wish = list.wishes.remove(0);
                list.now = Some(wish.key());
                wish
            };
            let key = wish.key();
            let (clip, t, height) = match wish {
                Wish::Card(_, path) => match Clip::open(&path) {
                    // Many videos begin black.
                    Ok(c) => {
                        let t = (c.length / 10).min(3 * SEC);
                        (Some(Arc::new(c)), t, CARD_PICTURE)
                    }
                    Err(_) => (None, 0, 0),
                },
                Wish::Strip(_, clip) => (Some(clip), key.1, STRIP_PICTURE),
            };
            if shrinker.as_ref().is_some_and(|(g, _)| unsafe { g.device.GetDeviceRemovedReason() }.is_err()) {
                shrinker = None;
            }
            if shrinker.is_none() {
                shrinker = self.gpu().ok().map(|g| (g.clone(), Shrinker::new(g)));
            }
            let picture = clip.as_ref().and_then(|c| shrinker.as_mut()?.1.picture(c, t, height).ok());
            tell(news, window, News::Made(key, picture, clip.map(|c| c.length)));
        }
    }
}

/// What other threads report.
enum News {
    Files(Vec<File>),
    Made(Key, Option<Small>, Option<i64>),
    Opened(Arc<Path>, std::result::Result<Arc<Clip>, &'static str>),
    Saved(std::result::Result<(u64, PathBuf), String>),
}

/// Tells the window and wakes the main loop.
fn tell(news: &Sender<News>, window: isize, n: News) {
    let _ = news.send(n);
    let _ = unsafe { PostMessageW(Some(HWND(window as _)), WM_NULL, WPARAM(0), LPARAM(0)) };
}

struct Saving {
    job: Arc<Job>,
    thread: Option<JoinHandle<()>>,
    project: Arc<Project>,
    /// Stopped while another video was open.
    away: bool,
    /// The percentage on the screen.
    told: u32,
}

/// An open video, together with what was joined to it.
struct Editor {
    project: Arc<Project>,
    /// As it was opened or last saved.
    kept: Arc<Project>,
    undo: Vec<Arc<Project>>,
    redo: Vec<Arc<Project>>,
    // Before the pane: it paints there.
    player: Player,
    pane: Pane,
    /// Where the pane is, in pixels.
    at: RECT,
    /// The player failed and got a second chance.
    revived: Option<Instant>,
    /// It failed again at once. The next click brings another one.
    dead: bool,
    /// The film strip: how many times bigger than all of it at once, and how far it is moved to the left.
    zoom: f64,
    left: f64,
    /// What the film strip shows at the moment: where the present moment is, its piece, and `left`.
    shown: (f32, usize, f64),
    held: Option<Held>,
    /// Choosing a part of the picture, in this shape.
    crop: Option<usize>,
    /// "Leave without saving?", and whether that closes the window too.
    asking: Option<bool>,
    said: Option<(String, bool)>,
    saved: Option<PathBuf>,
}

/// What the mouse is pulling at, and how things were before.
enum Held {
    /// The time; playing goes on afterwards.
    Time(bool),
    Edge { right: bool, piece: usize, scale: f64, left: f64, grab: f64, before: Arc<Project> },
    Volume(Arc<Project>),
    Crop { grip: (i32, i32), from: (f32, f32), crop: [u32; 4], before: Arc<Project> },
}

impl Editor {
    fn time(&self) -> i64 {
        self.player.state.time().clamp(0, self.project.length())
    }

    fn playing(&self) -> bool {
        self.player.state.playing.load(Relaxed)
    }

    /// The piece at the present time. That is the one all tools work on.
    fn piece(&self) -> usize {
        self.project.find(self.time()).0
    }

    fn unsaved(&self) -> bool {
        !same(&self.project, &self.kept)
    }

    fn seek(&mut self, t: i64) {
        self.player.seek(t.clamp(0, self.project.length()));
    }

    /// Puts another version on the screen, with the picture at `t`.
    fn put(&mut self, project: Arc<Project>, t: i64) {
        let old = std::mem::replace(&mut self.project, project);
        let crops = |p: &Project| p.sources.iter().map(|s| s.crop).collect::<Vec<_>>();
        if self.project.sounds_like(&old) && crops(&self.project) == crops(&old) {
            self.player.volume(self.project.clone());
        } else {
            self.player.show(self.project.clone(), t.clamp(0, self.project.length()));
        }
    }

    /// A finished step that can be undone.
    fn change(&mut self, project: Project, t: i64) {
        let before = self.project.clone();
        self.put(Arc::new(project), t);
        self.keep(before);
    }

    /// Is this a version of the video that is open?
    fn knows(&self, p: &Arc<Project>) -> bool {
        same(&self.kept, p) || self.undo.iter().chain(&self.redo).chain([&self.project]).any(|q| Arc::ptr_eq(q, p))
    }

    /// Ends what the mouse is pulling at.
    fn let_go(&mut self) {
        if let Some(Held::Edge { before, .. } | Held::Volume(before) | Held::Crop { before, .. }) = self.held.take() {
            self.keep(before);
        }
    }

    fn keep(&mut self, before: Arc<Project>) {
        if !same(&before, &self.project) {
            self.undo.push(before);
            self.redo.clear();
            (self.said, self.saved) = (None, None);
        }
    }

    fn back(&mut self, forward: bool) {
        let (from, to) = if forward { (&mut self.redo, &mut self.undo) } else { (&mut self.undo, &mut self.redo) };
        if let Some(p) = from.pop() {
            to.push(self.project.clone());
            let t = self.time();
            self.put(p, t);
        }
    }

    fn split(&mut self) {
        let (t, mut p) = (self.time(), (*self.project).clone());
        if p.split(t) {
            self.change(p, t);
        } else {
            self.said = Some(("There is too little on one side to cut here".into(), false));
        }
    }

    /// Puts a marker here, or takes the one here away.
    fn mark(&mut self) {
        let (t, mut p) = (self.time(), (*self.project).clone());
        p.mark(t);
        self.change(p, t);
    }

    fn delete(&mut self) {
        let (i, mut p) = (self.piece(), (*self.project).clone());
        if p.pieces.len() == 1 {
            self.said = Some(("This is the only part. Cut it first, then delete what you do not want".into(), false));
            return;
        }
        p.pieces.remove(i);
        let t = p.start(i).min(p.length() - 1);
        self.change(p, t);
    }

    /// Swaps the piece with the one before or after it.
    fn shift(&mut self, by: isize) {
        let (i, mut p) = (self.piece(), (*self.project).clone());
        let Some(j) = i.checked_add_signed(by).filter(|&j| j < p.pieces.len()) else { return };
        let inside = self.time() - p.start(i);
        p.pieces.swap(i, j);
        let t = p.start(j) + inside;
        self.change(p, t);
    }

    fn toggle(&mut self) {
        self.player.play(!self.playing());
    }

    /// One picture on or back.
    fn step(&mut self, by: isize) {
        self.player.play(false);
        self.seek(step(&self.project, self.time(), by));
    }
}

/// The same video would come out.
fn same(a: &Project, b: &Project) -> bool {
    let files = |p: &Project| p.pieces.iter().map(|x| (p.sources[x.source].clip.path.clone(), p.sources[x.source].crop)).collect::<Vec<_>>();
    let plain = |p: &Project| p.pieces.iter().map(|x| Piece { source: 0, ..*x }).collect::<Vec<_>>();
    plain(a) == plain(b) && files(a) == files(b) && a.marks().eq(b.marks())
}

/// The markers as YouTube wants chapters in a description: the first at 0:00, and three or more of 10 seconds or more.
fn chapters(p: &Project) -> std::result::Result<String, &'static str> {
    let mut lines = vec![(0, "Start")];
    for (t, name) in p.marks() {
        let (second, last) = (t / SEC, lines[lines.len() - 1].0);
        if second == 0 {
            lines[0].1 = name;
        } else if second - last >= 10 && p.length() - second * SEC >= 10 * SEC {
            lines.push((second, name));
        }
    }
    if lines.len() < 3 {
        return Err("Needs 3 chapters of 10 seconds or more");
    }
    Ok(lines.iter().map(|(s, name)| format!("{} {name}", clock(s * SEC))).collect::<Vec<_>>().join("\r\n"))
}

/// The moment one picture after (or before) the one at `t`.
fn step(p: &Project, t: i64, by: isize) -> i64 {
    let (i, inside) = p.find(t);
    let (piece, clip, start) = (p.pieces[i], &p.source(i).clip, p.start(i));
    let first = clip.at(piece.from);
    let n = clip.at(piece.inside(inside)) as isize + by;
    if n < first as isize {
        return (start - 1).max(0);
    }
    match clip.times.get(n as usize) {
        Some(&time) if time < piece.to => {
            let mut at = piece.outside(time.max(piece.from));
            // Rounding must not land on the picture before.
            while piece.inside(at) < time {
                at += 1;
            }
            start + at
        }
        _ => (start + piece.length()).min(p.length()),
    }
}

/// The beginning of the picture nearest to `t`, or the end of the clip. Only `t` if both are far away.
fn snap(clip: &Clip, t: i64) -> i64 {
    let n = clip.at(t);
    let (this, next) = (clip.times[n], clip.times.get(n + 1).copied().unwrap_or(clip.length));
    let near = if t - this > next - t { next } else { this };
    if (t - near).abs() < NEAR { near } else { t }
}

/// The part of a picture `[x, y, w, h]` after an edge or corner was pulled `by` so many pixels. `grip` is -1, 0 or 1
/// for each direction; (0, 0) moves all of it.
fn pulled(crop: [u32; 4], grip: (i32, i32), by: (f32, f32), full: (u32, u32), shape: Option<f32>) -> [u32; 4] {
    let full = (full.0 & !1, full.1 & !1);
    let (fw, fh) = (full.0 as f32, full.1 as f32);
    let [x, y, w, h] = crop.map(|v| v as f32);
    // Encoders do not take anything smaller than this. (`min` and `max`: `clamp` would panic if there is less.)
    let (lw, lh) = match shape {
        None => (160f32.min(fw), 160f32.min(fh)),
        Some(k) => {
            let (w, h) = (fw.min(fh * k), fh.min(fw / k));
            let s = (160.0 / w.min(h)).min(1.0);
            (w * s, h * s)
        }
    };
    let (mut l, mut t, mut r, mut b) = (x, y, (x + w).min(fw), (y + h).min(fh));
    if grip == (0, 0) {
        let (dx, dy) = (by.0.min(fw - r).max(-l), by.1.min(fh - b).max(-t));
        (l, t, r, b) = (l + dx, t + dy, r + dx, b + dy);
    } else {
        match grip.0 {
            -1 => l = (l + by.0).min(r - lw).max(0.0),
            1 => r = (r + by.0).max(l + lw).min(fw),
            _ => {}
        }
        match grip.1 {
            -1 => t = (t + by.1).min(b - lh).max(0.0),
            1 => b = (b + by.1).max(t + lh).min(fh),
            _ => {}
        }
        if let Some(k) = shape {
            let (cx, cy, mut w, mut h) = ((l + r) / 2.0, (t + b) / 2.0, r - l, b - t);
            if grip.1 == 0 || (grip.0 != 0 && w / k > h) {
                h = w / k;
            } else {
                w = h * k;
            }
            // Grows from the opposite side, as far as there is room.
            let room = |grip: i32, a: f32, b: f32, all: f32, mid: f32| match grip {
                -1 => b,
                1 => all - a,
                _ => 2.0 * mid.min(all - mid),
            };
            let s = (room(grip.0, l, r, fw, cx) / w).min(room(grip.1, t, b, fh, cy) / h).min(1.0);
            let s = s.max(lw / w).max(lh / h);
            (w, h) = (w * s, h * s);
            let begin = |grip: i32, a: f32, b: f32, mid: f32, long: f32| match grip {
                -1 => b - long,
                1 => a,
                _ => mid - long / 2.0,
            };
            (l, t) = (begin(grip.0, l, r, cx, w), begin(grip.1, t, b, cy, h));
            (r, b) = (l + w, t + h);
        }
    }
    let even = |v: f32| (v.max(0.0) / 2.0).round() as u32 * 2;
    let (w, h) = (even(r - l).min(full.0), even(b - t).min(full.1));
    [even(l).min(full.0 - w), even(t).min(full.1 - h), w, h]
}

/// The biggest part of this shape around the middle of the present one.
fn shaped([x, y, w, h]: [u32; 4], full: (u32, u32), k: f32) -> [u32; 4] {
    let (fw, fh) = (full.0 as f32, full.1 as f32);
    let (bw, bh) = (fw.min(fh * k), fh.min(fw / k));
    let l = (x as f32 + w as f32 / 2.0 - bw / 2.0).clamp(0.0, fw - bw);
    let t = (y as f32 + h as f32 / 2.0 - bh / 2.0).clamp(0.0, fh - bh);
    pulled([l as u32, t as u32, bw as u32, bh as u32], (0, 0), (0.0, 0.0), full, None)
}

/// Every video of the folder and of the program folders in it, newest first.
fn scan(folder: &Path) -> Vec<File> {
    let (mut all, mut folders) = (vec![], vec![(folder.to_path_buf(), true)]);
    while let Some((dir, top)) = folders.pop() {
        for f in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let (path, Ok(m)) = (f.path(), f.metadata()) else { continue };
            let is_video = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("mp4"));
            if m.is_dir() && top {
                folders.push((path, false));
            } else if m.is_file() && is_video && m.len() > 0 && !crate::ours(&f.file_name().to_string_lossy()) {
                let name = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
                all.push(File { path: path.into(), name, bytes: m.len(), time: m.last_write_time() });
            }
        }
    }
    all.sort_by(|a, b| b.time.cmp(&a.time).then_with(|| a.path.cmp(&b.path)));
    all
}

/// "Today 14:23", "Yesterday 9:05", "3 Mar 14:23", "3 Mar 2024".
fn when(time: u64, now: u64) -> String {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let local = |t: u64| unsafe {
        let (mut l, mut s) = (FILETIME::default(), SYSTEMTIME::default());
        let _ = FileTimeToLocalFileTime(&FILETIME { dwLowDateTime: t as u32, dwHighDateTime: (t >> 32) as u32 }, &mut l);
        let _ = FileTimeToSystemTime(&l, &mut s);
        ((l.dwHighDateTime as u64) << 32 | l.dwLowDateTime as u64, s)
    };
    let ((then, t), (now, n)) = (local(time), local(now));
    let day = |t: u64| t / (86_400 * SEC as u64);
    let month = MONTHS[(t.wMonth.clamp(1, 12) - 1) as usize];
    match day(now).checked_sub(day(then)) {
        Some(0) => format!("Today {}:{:02}", t.wHour, t.wMinute),
        Some(1) => format!("Yesterday {}:{:02}", t.wHour, t.wMinute),
        _ if t.wYear == n.wYear => format!("{} {month} {}:{:02}", t.wDay, t.wHour, t.wMinute),
        _ => format!("{} {month} {}", t.wDay, t.wYear),
    }
}

/// "1:04.2"
fn moment(t: i64) -> String {
    let t = t / (SEC / 10);
    let (m, s) = (t / 600, t % 600);
    if m >= 60 { format!("{}:{:02}:{:02}.{}", m / 60, m % 60, s / 10, s % 10) } else { format!("{m}:{:02}.{}", s / 10, s % 10) }
}

impl Videos {
    pub fn open(gfx: Rc<Gfx>, cfg: &Config, out: Actions) -> Result<Videos> {
        let (x, y, w, h) = centre(1180.0, 780.0);
        let style = WS_THICKFRAME | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_MAXIMIZEBOX | WS_CLIPCHILDREN;
        let win = Window::new("VDEE videos", style, WS_EX_APPWINDOW, x, y, w, h)?;
        win.set_sizable(860.0, 580.0);
        win.set_caption(BAR, 264.0);
        win.set_calm_keys();
        let hwnd = win.hwnd;
        let (send, news) = channel();
        let s = State {
            win,
            out,
            need: Need::All,
            glides: HashMap::new(),
            mouse: None,
            down: None,
            focus: None,
            order: vec![],
            reveal: false,
            hand: false,
            pull: None,
            tip: "",
            still: false,
            files: vec![],
            known: false,
            away: false,
            shelf: HashMap::new(),
            wishes: vec![],
            helper: Arc::default(),
            news: send.clone(),
            scroll: Glide::at(0.0),
            depth: 0.0,
            grip: 0.0,
            opening: None,
            note: None,
            open: None,
            begun: Instant::now(),
            failed: None,
            choosing: false,
            saving: None,
            ticking: false,
            touched: vec![],
            closed: false,
        };
        let (helper, window) = (s.helper.clone(), hwnd.0 as isize);
        spawn("small pictures", move || helper.run(&send, window));
        let mut me = Videos { gfx, cfg: cfg.clone(), s, sheet: None, news, last: Instant::now() };
        me.restyle();
        me.look();
        // Nearly always there at once, and then the first picture is already right.
        if let Ok(n) = me.news.recv_timeout(Duration::from_millis(60)) {
            me.learn(n);
        }
        let attribute = |what, value: i32| unsafe {
            let _ = DwmSetWindowAttribute(hwnd, what, &value as *const i32 as _, 4);
        };
        attribute(DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND.0);
        // Windows only gives a shadow to windows with a frame; one pixel of it is enough.
        unsafe {
            let _ = DwmExtendFrameIntoClientArea(hwnd, &MARGINS { cyBottomHeight: 1, ..Default::default() });
        }
        // Shown only once the first picture is in it, so it never flashes empty.
        attribute(DWMWA_CLOAK, 1);
        me.s.win.show(true);
        me.draw();
        attribute(DWMWA_CLOAK, 0);
        Ok(me)
    }

    /// Already open: bring to front.
    pub fn front(&mut self) {
        self.s.closed = false;
        self.look();
        self.s.need(Need::All);
        self.s.front();
    }

    pub fn closed(&self) -> bool {
        self.s.closed && self.s.saving.is_none()
    }

    /// Closes the window, or asks first when work would be lost.
    pub fn close(&mut self) {
        self.s.leave(true);
        self.s.need(Need::All);
    }

    /// Closed but not finished, or the user has not answered yet.
    pub fn leaving(&self) -> bool {
        self.s.closed || self.s.open.as_ref().is_some_and(|ed| ed.asking.is_some())
    }

    /// Closed, and a video is still being saved.
    pub fn saving(&self) -> bool {
        self.s.closed && self.s.saving.is_some()
    }

    pub fn sync(&mut self, cfg: &Config) {
        let moved = self.cfg.videos != cfg.videos;
        self.cfg = cfg.clone();
        self.restyle();
        if moved {
            self.look();
        }
    }

    /// Reads the folder again. On its own thread: a drive may sleep, a network folder may be gone.
    pub fn look(&self) {
        let (folder, news, window) = (self.cfg.videos.clone(), self.s.news.clone(), self.s.win.hwnd.0 as isize);
        std::thread::spawn(move || tell(&news, window, News::Files(scan(&folder))));
    }

    /// Handles what happened, moves animations on, draws if needed. True while it still needs frames.
    pub fn tick(&mut self) -> bool {
        while let Ok(n) = self.news.try_recv() {
            self.learn(n);
        }
        let mut moved = false;
        while let Some(i) = self.s.win.next() {
            moved |= !matches!(i, Input::Timer);
            self.input(i);
        }
        self.check();
        if self.s.closed || unsafe { IsIconic(self.s.win.hwnd) }.as_bool() {
            return false;
        }
        if self.s.need != Need::Nothing {
            self.draw();
        }
        // A mouse speaks up to a thousand times a second: until the next picture of the screen it can wait.
        self.s.need != Need::Nothing || moved
    }

    fn restyle(&mut self) {
        self.s.still = !animations(&self.cfg);
        self.s.need(Need::All);
        let on = Palette::of(self.cfg.theme).dark as i32;
        unsafe {
            let _ = DwmSetWindowAttribute(self.s.win.hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &on as *const i32 as _, 4);
        }
    }

    fn learn(&mut self, n: News) {
        let s = &mut self.s;
        match n {
            News::Files(files) => {
                if !s.known || s.files != files {
                    (s.files, s.known) = (files, true);
                    s.need(Need::All);
                }
            }
            News::Made(key, small, length) => {
                let picture = small.and_then(|p| {
                    let kind = D2D1_BITMAP_PROPERTIES {
                        pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_IGNORE },
                        ..Default::default()
                    };
                    let size = D2D_SIZE_U { width: p.width, height: p.height };
                    unsafe { self.sheet.as_ref()?.target.CreateBitmap(size, Some(p.bgra.as_ptr() as _), p.width * 4, &kind).ok() }
                });
                s.shelf.insert(key, Shown { picture, length, seen: Instant::now() });
                // Hours of video, looked at closely, have thousands of them.
                if s.shelf.len() > 600 {
                    s.shelf.retain(|k, p| k.1 == CARD_KEY || p.seen.elapsed() < Duration::from_secs(5));
                }
                s.need(if key.1 == CARD_KEY { Need::All } else { Need::Foot });
            }
            News::Opened(path, result) => {
                if s.opening.take_if(|p| *p == path).is_none() {
                    return;
                }
                s.need(Need::All);
                let mute = result.as_ref().is_ok_and(|c| c.mute);
                if let Ok(clip) = &result {
                    // One that was there before may have had the same address.
                    s.shelf.retain(|k, _| k.1 == CARD_KEY || k.0 != Arc::as_ptr(clip) as u64);
                }
                match (result, &mut s.open) {
                    (Err(why), _) => s.note = Some((why.into(), Some(path.to_path_buf()))),
                    (Ok(clip), Some(ed)) => {
                        (s.choosing, s.begun) = (false, Instant::now());
                        ed.let_go();
                        let (mut p, t) = ((*ed.project).clone(), ed.project.length());
                        p.add(clip);
                        ed.pane.show(true);
                        ed.change(p, t);
                    }
                    (Ok(clip), None) => {
                        let mut p = Project::default();
                        p.add(clip);
                        s.begin(Arc::new(p));
                    }
                }
                if let Some(ed) = s.open.as_mut().filter(|_| mute) {
                    ed.said = Some(("The sound of this video cannot be used here".into(), false));
                }
            }
            News::Saved(result) => {
                let Some(mut done) = s.saving.take() else { return };
                if let Some(t) = done.thread.take() {
                    let _ = t.join();
                }
                s.need(Need::All);
                let (good, stopped) = (result.is_ok(), result.as_ref().is_err_and(String::is_empty));
                let (title, detail, path) = match result {
                    Ok((bytes, path)) => {
                        (format!("Saved as {}", path.file_name().unwrap_or_default().to_string_lossy()), size_text(bytes), Some(path))
                    }
                    Err(_) if stopped => ("Stopped, nothing was saved".into(), String::new(), None),
                    Err(why) => ("The video could not be saved".into(), why, None),
                };
                let line = if detail.is_empty() { title.clone() } else { format!("{title}  ·  {detail}") };
                if s.closed {
                    s.out.borrow_mut().push_back(Action::Tell(good, title, detail));
                }
                let lost = !good && (!stopped || done.away);
                match &mut s.open {
                    Some(ed) if ed.knows(&done.project) => {
                        ed.said = Some((line, good));
                        if good {
                            (ed.kept, ed.saved) = (done.project, path);
                        }
                    }
                    // It was put away because it was being saved. The work in it must not be lost.
                    Some(ed) if lost => {
                        ed.said = Some((line.clone(), false));
                        s.failed = Some((done.project, line));
                    }
                    None if lost => s.rescue(done.project, line),
                    _ => s.note = Some((line, path)),
                }
                self.look();
            }
        }
    }

    /// Looks after the player and the clock.
    fn check(&mut self) {
        let s = &mut self.s;
        if let Some(ed) = &mut s.open
            && ed.player.state.failed.swap(false, Relaxed)
        {
            // The graphics driver may just have been restarted.
            if ed.revived.is_none_or(|t| t.elapsed() > Duration::from_secs(10)) {
                s.revive();
            } else if ed.unsaved() {
                ed.dead = true;
                ed.said = Some(("This video cannot be shown right now. Click to try again".into(), false));
            } else {
                let path = ed.project.source(0).clip.path.clone();
                s.go(false);
                s.note = Some(("This video cannot be shown here".into(), Some(path)));
            }
            s.need(Need::All);
        }
        let ticking = !s.closed && (s.saving.is_some() || s.open.as_ref().is_some_and(|ed| ed.playing()));
        if ticking != std::mem::replace(&mut s.ticking, ticking) {
            unsafe {
                if ticking {
                    SetTimer(Some(s.win.hwnd), 1, 100, None);
                } else {
                    let _ = KillTimer(Some(s.win.hwnd), 1);
                }
            }
            s.need(Need::Foot);
        }
    }

    fn input(&mut self, i: Input) {
        let s = &mut self.s;
        match i {
            // The mouse was taken from us, see `win`. That is not a click.
            Input::Up(x, _) if x == f32::MIN => {
                if s.down.is_some() {
                    s.mouse = None;
                }
            }
            // The second half of the double click that opened this video.
            Input::Down(..) if s.open.is_some() && s.begun.elapsed().as_millis() < unsafe { GetDoubleClickTime() } as u128 => return,
            // One thing at a time: a pulled edge must still be there when the mouse lets go.
            Input::Key(..) if s.down.is_some() => return,
            Input::Move(x, y) | Input::Down(x, y) | Input::Up(x, y) => s.mouse = Some((x, y)),
            Input::Leave if s.down.is_none() => s.mouse = None,
            Input::Close => return self.close(),
            Input::Theme => return self.restyle(),
            Input::Blur => {
                s.away = true;
                return s.rest();
            }
            Input::Timer => {
                let more = s.saving.as_mut().is_some_and(|w| {
                    let done = w.job.done.load(Relaxed) / 10;
                    std::mem::replace(&mut w.told, done) != done
                });
                // The list does not show how far it is.
                return match &s.open {
                    Some(_) if more => s.need(Need::Panel),
                    Some(ed) if ed.playing() && !ed.player.state.unseen.load(Relaxed) => s.need(Need::Time),
                    _ => {}
                };
            }
            Input::Paint => {
                s.need(Need::All);
                if std::mem::take(&mut s.away) {
                    self.look();
                }
                return;
            }
            _ => {}
        }
        if matches!(i, Input::Down(..)) {
            s.focus = None;
        }
        if matches!(i, Input::Down(..) | Input::Key(..)) && s.open.as_ref().is_some_and(|ed| ed.dead) {
            s.revive();
        }
        let (up, tip) = (matches!(i, Input::Up(..)), self.s.tip);
        self.pass(Some(i), None, 0.0, Need::All);
        let s = &mut self.s;
        if s.tip != tip {
            s.need(Need::Foot);
        }
        if up {
            s.down = None;
            if let Some(ed) = &mut s.open {
                ed.let_go();
            }
        }
        if let Input::Key(0x09, m) = i {
            s.next_stop(m & SHIFT != 0);
        }
        // Pointing around only costs a frame when something lights up.
        if !matches!(i, Input::Move(..) | Input::Leave | Input::KeyUp(_) | Input::Char(_)) {
            s.need(Need::Panel);
        }
        s.win.set_hand(s.hand);
        s.win.set_pull(s.pull);
    }

    fn draw(&mut self) {
        let now = Instant::now();
        // After a rest the clock starts again instead of jumping ahead.
        let dt = if now - self.last < Duration::from_millis(100) { (now - self.last).as_secs_f32() } else { 0.016 };
        self.last = now;
        let mut need = std::mem::replace(&mut self.s.need, Need::Nothing);
        if !self.s.modal() || self.s.closed {
            need = Need::All;
        }
        let (gfx, hwnd, k) = (self.gfx.clone(), self.s.win.hwnd, self.s.win.scale());
        let mut r = RECT::default();
        let _ = unsafe { GetClientRect(hwnd, &mut r) };
        let (wide, high) = (r.right as u32, r.bottom as u32);
        if self.sheet.as_ref().is_none_or(|s| (s.width, s.height) != (wide, high)) {
            need = Need::All;
            self.sheet = Sheet::new(&gfx, wide, high).ok();
        }
        let Some(rt) = self.sheet.as_ref().map(|s| s.target.clone()) else { return };
        if need != Need::Time {
            self.s.wishes.clear();
        }
        let (wide, high) = (wide as f32 / k, high as f32 / k);
        let part = match need {
            Need::Foot => foot(panel(wide, high)),
            Need::Panel => panel(wide, high),
            _ => rect(0.0, 0.0, wide, high),
        };
        unsafe {
            rt.SetDpi(k * 96.0, k * 96.0);
            rt.BeginDraw();
            if let Ok(c) = Canvas::new(&gfx, rt.clone()) {
                c.clipped(part, || self.pass(None, Some(&c), if self.s.still { 1e3 } else { dt }, need));
            }
            if rt.EndDraw(None, None).is_err() {
                self.sheet = None;
                self.s.shelf.clear();
            } else if let Some(s) = &self.sheet {
                let parts = std::mem::take(&mut self.s.touched);
                for part in if need == Need::Time { parts } else { vec![part] } {
                    let _ = s.show(hwnd, part, k);
                }
            }
        }
        if need != Need::Time {
            self.s.wish();
        }
    }

    fn pass(&mut self, ev: Option<Input>, c: Option<&Canvas>, dt: f32, part: Need) {
        let mut r = RECT::default();
        unsafe {
            let _ = GetClientRect(self.s.win.hwnd, &mut r);
        }
        let k = self.s.win.scale();
        let s = &mut self.s;
        if part == Need::All {
            s.order.clear();
        }
        if c.is_none() {
            (s.hand, s.pull, s.tip) = (false, None, "");
        }
        let at = s.mouse;
        let (p, modal, wide, high) = (Palette::of(self.cfg.theme), s.modal(), r.right as f32 / k, r.bottom as f32 / k);
        let mut u = Ui { gfx: &self.gfx, cfg: &self.cfg, c, p, at, ev, s, k, dt, live: true, modal, wide, high };
        if part == Need::All {
            u.title();
        }
        // What lies on top gets the input first and is drawn last.
        if modal && u.c.is_none() {
            // The title bar may just have closed it.
            return u.editor(part);
        }
        if part == Need::All {
            u.live = !modal;
            if u.c.is_none() {
                u.bar();
                u.list();
            } else {
                u.list();
                u.bar();
            }
            u.live = true;
        }
        if modal {
            u.editor(part);
        }
    }
}

impl Drop for Videos {
    fn drop(&mut self) {
        self.s.end();
        self.s.helper.list.lock().unwrap().over = true;
        self.s.helper.changed.notify_all();
        // Quitting in the middle of saving: no half file stays behind.
        if let Some(mut s) = self.s.saving.take() {
            s.job.stop.store(true, Relaxed);
            if let Some(t) = s.thread.take() {
                let _ = t.join();
            }
        }
    }
}

fn player(helper: &Arc<Helper>, win: &Window, pane: &Pane, at: RECT, project: Arc<Project>, t: i64) -> Player {
    let (helper, size) = (helper.clone(), ((at.right - at.left) as u32, (at.bottom - at.top) as u32));
    Player::new(move || helper.gpu(), pane.0, win.hwnd, size, project, t)
}

impl State {
    fn need(&mut self, n: Need) {
        if n > self.need {
            self.need = n;
        }
    }

    /// An open video lies over the list.
    fn modal(&self) -> bool {
        self.open.is_some() && !self.choosing
    }

    /// Reads a file and opens it, or adds it to the open video.
    fn pick(&mut self, path: Arc<Path>) {
        self.note = None;
        self.opening = Some(path.clone());
        let (news, window) = (self.news.clone(), self.win.hwnd.0 as isize);
        let (helper, adding) = (self.helper.clone(), self.choosing);
        spawn("open video", move || {
            let clip = Clip::open(&path).map(Arc::new).and_then(|c| {
                // What cannot be shown must not get into a video that is being worked on.
                let shown = !adding || helper.gpu().and_then(|g| Shrinker::new(g).picture(&c, 0, 16)).is_ok();
                if shown { Ok(c) } else { Err("This kind of video cannot be opened here") }
            });
            tell(&news, window, News::Opened(path, clip));
        });
    }

    fn begin(&mut self, project: Arc<Project>) {
        let Ok(pane) = Pane::new(&self.win) else { return };
        self.begun = Instant::now();
        let mut r = RECT::default();
        unsafe {
            let _ = GetClientRect(self.win.hwnd, &mut r);
        }
        let k = self.win.scale();
        let at = place(area(panel(r.right as f32 / k, r.bottom as f32 / k)), project.size(), k);
        pane.place(at);
        let player = player(&self.helper, &self.win, &pane, at, project.clone(), 0);
        player.play(true);
        self.open = Some(Editor {
            kept: project.clone(),
            project,
            undo: vec![],
            redo: vec![],
            player,
            pane,
            at,
            revived: None,
            dead: false,
            zoom: 1.0,
            left: 0.0,
            shown: (0.0, usize::MAX, 0.0),
            held: None,
            crop: None,
            asking: None,
            said: None,
            saved: None,
        });
        (self.down, self.focus) = (None, None);
    }

    /// Puts the open video away.
    fn end(&mut self) {
        (self.open, self.choosing, self.opening, self.down) = (None, false, None, None);
        self.shelf.retain(|k, _| k.1 == CARD_KEY);
        self.need(Need::All);
    }

    /// Closes the open video, or the whole window. Asks instead when work would be lost.
    fn leave(&mut self, window: bool) {
        if let Some(ed) = &mut self.open {
            // Being saved right now counts as saved.
            let safe = |s: &Saving| same(&s.project, &ed.project) && !s.job.stop.load(Relaxed);
            if ed.unsaved() && !self.saving.as_ref().is_some_and(safe) {
                ed.let_go();
                ed.asking = Some(window);
                ed.player.play(false);
                if std::mem::take(&mut self.choosing) {
                    ed.pane.show(true);
                }
                // Asked from the taskbar or the tray, the window may be out of sight.
                return self.front();
            }
        }
        self.go(window);
    }

    fn front(&self) {
        unsafe {
            if IsIconic(self.win.hwnd).as_bool() {
                let _ = ShowWindow(self.win.hwnd, SW_RESTORE);
            }
        }
        self.win.show(true);
    }

    /// Opens a video again that could not be saved.
    fn rescue(&mut self, project: Arc<Project>, why: String) {
        self.opening = None;
        self.begin(project);
        if let Some(ed) = &mut self.open {
            ed.player.play(false);
            (ed.kept, ed.said) = (Arc::default(), Some((why, false)));
        }
        if std::mem::take(&mut self.closed) {
            self.win.show(false);
        }
    }

    /// A new player instead of one that has failed.
    fn revive(&mut self) {
        let Some(ed) = &mut self.open else { return };
        (ed.revived, ed.dead, ed.said) = (Some(Instant::now()), false, None);
        self.shelf.retain(|k, p| k.1 == CARD_KEY || p.picture.is_some());
        ed.player = player(&self.helper, &self.win, &ed.pane, ed.at, ed.project.clone(), ed.time());
        if ed.crop.is_some() {
            ed.player.crop(true);
        }
    }

    fn go(&mut self, window: bool) {
        self.end();
        if let Some((project, why)) = self.failed.take() {
            return self.rescue(project, why);
        }
        if window {
            self.closed = true;
            unsafe {
                let _ = ShowWindow(self.win.hwnd, SW_HIDE);
            }
        }
    }

    fn save(&mut self, cfg: &Config) {
        let Some(ed) = self.open.as_mut().filter(|_| self.saving.is_none()) else { return };
        if !ed.unsaved() {
            return;
        }
        (ed.said, ed.saved, ed.asking) = (None, None, None);
        let (project, job) = (ed.project.clone(), Arc::new(Job::default()));
        let (p, j, cfg) = (project.clone(), job.clone(), cfg.clone());
        let (news, window) = (self.news.clone(), self.win.hwnd.0 as isize);
        let thread = spawn("save video", move || tell(&news, window, News::Saved(edit::save(&p, &cfg, &j))));
        self.saving = Some(Saving { job, thread: Some(thread), project, away: false, told: 0 });
    }

    fn next_stop(&mut self, back: bool) {
        let n = self.order.len();
        if n == 0 {
            return;
        }
        let next = match (self.order.iter().position(|&id| Some(id) == self.focus), back) {
            (Some(i), false) => (i + 1) % n,
            (Some(i), true) => (i + n - 1) % n,
            (None, false) => 0,
            (None, true) => n - 1,
        };
        (self.focus, self.reveal) = (Some(self.order[next]), true);
    }

    fn scroll_to(&mut self, y: f32) {
        self.scroll.to = y.clamp(0.0, self.depth);
        self.need(Need::All);
    }

    fn rest(&self) {
        self.helper.list.lock().unwrap().rest = self.away && self.open.is_none();
    }

    /// Asks for the small pictures that were missing in the last drawing, and for nothing else.
    fn wish(&mut self) {
        self.rest();
        // The film strip first, somebody is working with it.
        self.wishes.sort_by_key(|w| w.key().1 == CARD_KEY);
        let mut list = self.helper.list.lock().unwrap();
        let now = list.now;
        self.wishes.retain(|w| Some(w.key()) != now);
        std::mem::swap(&mut list.wishes, &mut self.wishes);
        self.helper.changed.notify_one();
    }
}

// ---- where things are ----

/// The open video lies on this.
fn panel(wide: f32, high: f32) -> Rect {
    rect(12.0, BAR + 4.0, wide - 24.0, high - BAR - 16.0)
}

/// Its lower part: tools and film strip.
fn foot(p: Rect) -> Rect {
    rect(p.x, p.y + p.h - FOOT, p.w, FOOT)
}

/// Room for the picture.
fn area(p: Rect) -> Rect {
    rect(p.x + 16.0, p.y + 52.0, p.w - 32.0, p.h - 52.0 - FOOT)
}

/// The biggest place for a picture of this shape, in pixels.
fn place(r: Rect, size: (u32, u32), k: f32) -> RECT {
    let (x, y) = ((r.x * k).round() as i32, (r.y * k).round() as i32);
    let f = fit(size, ((r.w * k).max(8.0) as u32, (r.h * k).max(8.0) as u32));
    RECT { left: x + f.left, top: y + f.top, right: x + f.right, bottom: y + f.bottom }
}

/// One walk through the window, see the top of this file.
struct Ui<'a> {
    gfx: &'a Gfx,
    cfg: &'a Config,
    c: Option<&'a Canvas<'a>>,
    s: &'a mut State,
    p: &'static Palette,
    /// The input, until somebody used it.
    ev: Option<Input>,
    at: Option<(f32, f32)>,
    /// Pixels per unit.
    k: f32,
    dt: f32,
    /// Can be used, not only seen.
    live: bool,
    /// An open video lies over the list.
    modal: bool,
    wide: f32,
    high: f32,
}

/// What the mouse does with something that can be pulled.
#[derive(PartialEq)]
enum Grip {
    Free,
    Begun,
    Pulled,
    Over,
}

// ---- building blocks ----

impl Ui<'_> {
    fn draw(&self, f: impl FnOnce(&Canvas)) {
        if let Some(c) = self.c {
            f(c);
        }
    }

    fn text(&self, s: &str, r: Rect, st: Style, c: Color) {
        self.draw(|d| d.text(s, r, st, c));
    }

    fn over(&self, r: Rect) -> bool {
        self.live && self.at.is_some_and(|(x, y)| r.has(x, y))
    }

    /// 0..1 while the mouse is on it.
    fn hover(&mut self, id: Id, r: Rect) -> f32 {
        let over = self.over(r) && self.s.down.is_none_or(|d| d == id);
        if self.c.is_none() {
            self.s.hand |= over;
        }
        let to = over as u8 as f32;
        let g = self.s.glides.entry((id, 1)).or_insert(Glide::at(0.0));
        g.to = to;
        let moves = if self.c.is_some() {
            let more = g.step(self.dt, 22.0);
            // Only a shade lighter, so it may end early and save frames.
            if (g.to - g.now).abs() < 0.04 {
                g.now = g.to;
            }
            more && g.now != g.to
        } else {
            g.now != g.to
        };
        let now = g.now;
        if moves {
            self.s.need(if self.modal { Need::Panel } else { Need::All });
        }
        now
    }

    /// Clicked, or Space or Enter pressed after it was reached with the Tab key.
    fn press(&mut self, id: Id, r: Rect, radius: f32) -> bool {
        if self.live && !self.s.order.contains(&id) {
            self.s.order.push(id);
        }
        if self.live && self.s.focus == Some(id) {
            self.draw(|c| c.outline(r.inset(-3.0), radius + 3.0, 2.0, self.p.accent));
            if matches!(self.ev, Some(Input::Key(0x20 | 0x0D, _))) {
                self.ev = None;
                return true;
            }
        }
        self.grip(id, r) == Grip::Over && self.over(r)
    }

    fn grip(&mut self, id: Id, r: Rect) -> Grip {
        let held = self.s.down == Some(id);
        let now = match self.ev {
            Some(Input::Down(..)) if self.over(r) => Grip::Begun,
            Some(Input::Up(..)) if held => Grip::Over,
            Some(Input::Move(..)) if held => Grip::Pulled,
            _ => return Grip::Free,
        };
        self.s.down = (now != Grip::Over).then_some(id);
        self.ev = None;
        if now == Grip::Pulled {
            self.s.need(if self.modal { Need::Foot } else { Need::All });
        }
        now
    }

    fn button(&mut self, id: Id, r: Rect, text: &str) -> bool {
        let hit = self.press(id, r, 9.0);
        let h = self.hover(id, r);
        self.draw(|c| {
            c.fill(r, 9.0, mix(self.p.raised, self.p.text, 0.08 * h));
            c.text(text, r, STRONG.center(), self.p.text);
        });
        hit
    }

    fn round_button(&mut self, id: Id, x: f32, y: f32, icon: Icon, size: f32, hot: Color) -> bool {
        let r = rect(x - 16.0, y - 16.0, 32.0, 32.0);
        let hit = self.press(id, r, 16.0);
        let h = self.hover(id, r);
        self.draw(|c| {
            c.circle(x, y, 13.0 + 3.0 * h, alpha(hot, h));
            c.icon(icon, x, y, size, 1.6, mix(self.p.muted, if hot == RED { WHITE } else { self.p.text }, h));
        });
        hit
    }

    /// The button for what somebody most likely wants next.
    fn main_button(&mut self, id: Id, r: Rect, icon: Icon, text: &str) -> bool {
        let hit = self.press(id, r, 9.0);
        let h = self.hover(id, r);
        self.draw(|c| {
            c.fill_blend(r, 9.0, mix(BLUE, WHITE, 0.18 * h), mix(LILAC, WHITE, 0.18 * h));
            c.icon(icon, r.x + 20.0, r.y + r.h / 2.0, 16.0, 1.7, ON_BLEND);
            c.text(text, rect(r.x + 36.0, r.y, r.w - 44.0, r.h), STRONG.center(), ON_BLEND);
        });
        hit
    }

    /// A tool in a row, beginning at `x` and moving it on. `text` may be empty; `tip` shows up below.
    fn tool(&mut self, id: Id, x: &mut f32, y: f32, icon: Icon, text: &str, tip: &'static str, on: bool) -> bool {
        let wide = if text.is_empty() { 34.0 } else { self.gfx.measure(text, STRONG, 200.0).0 + 46.0 };
        let r = rect(*x, y, wide, 34.0);
        *x += wide + 4.0;
        if self.over(r) && self.c.is_none() {
            self.s.tip = tip;
        }
        let live = self.live;
        self.live &= on;
        let hit = self.press(id, r, 9.0);
        let h = self.hover(id, r);
        self.live = live;
        let ink = if on { mix(self.p.text, self.p.accent, 0.3 * h) } else { alpha(self.p.muted, 0.45) };
        self.draw(|c| {
            c.fill(r, 9.0, alpha(self.p.raised, h));
            c.icon(icon, r.x + 17.0, r.y + 17.0, 18.0, 1.6, ink);
            c.text(text, rect(r.x + 33.0, r.y, wide - 38.0, r.h), STRONG, ink);
        });
        hit
    }

    /// A few choices side by side, beginning at `x` and moving it on.
    fn chips(&mut self, id: &'static str, x: &mut f32, y: f32, options: impl Iterator<Item = &'static str>, chosen: Option<usize>) -> Option<usize> {
        let mut hit = None;
        for (i, text) in options.enumerate() {
            let r = rect(*x, y, self.gfx.measure(text, STRONG, 200.0).0 + 20.0, 28.0);
            *x += r.w + 4.0;
            if self.press((id, i), r, 8.0) {
                hit = Some(i);
            }
            let h = self.hover((id, i), r);
            self.draw(|c| {
                if chosen == Some(i) {
                    c.fill_blend(r, 8.0, mix(self.p.raised, BLUE, 0.4), mix(self.p.raised, LILAC, 0.4));
                } else {
                    c.fill(r, 8.0, mix(self.p.raised, self.p.text, 0.08 * h));
                }
                c.text(text, r, STRONG.center(), if chosen == Some(i) { self.p.text } else { mix(self.p.muted, self.p.text, h) });
            });
        }
        hit
    }

    /// A small picture, or its place. True when it still has to be made.
    fn small(&mut self, key: Key, r: Rect, radius: f32) -> bool {
        let known = self.s.shelf.get_mut(&key).map(|s| {
            s.seen = Instant::now();
            s.picture.clone()
        });
        match known {
            Some(Some(p)) => {
                self.draw(|c| c.picture(&p, r, radius));
                false
            }
            known => {
                let known = known.is_some();
                self.draw(|c| {
                    c.fill(r, radius, self.p.raised);
                    if known && r.w > 60.0 {
                        c.icon(Icon::Camera, r.x + r.w / 2.0, r.y + r.h / 2.0, 30.0, 1.4, alpha(self.p.muted, 0.6));
                    }
                });
                !known && self.c.is_some()
            }
        }
    }
}

// ---- the list ----

impl Ui<'_> {
    fn title(&mut self) {
        let hwnd = self.s.win.hwnd;
        let y = BAR / 2.0;
        let bytes: u64 = self.s.files.iter().map(|f| f.bytes).sum();
        let count = match self.s.files.len() {
            0 => String::new(),
            1 => format!("1 video  ·  {}", size_text(bytes)),
            n => format!("{n} videos  ·  {}", size_text(bytes)),
        };
        self.draw(|c| {
            // Drawn before everything else, so this is where the last picture goes away.
            c.clear(self.p.back);
            c.icon(Icon::Folder, 28.0, y, 20.0, 1.7, self.p.accent);
            c.text("Videos", rect(46.0, 0.0, 80.0, BAR), style(15.0, 600), self.p.text);
            c.text(&count, rect(106.0, 1.0, 300.0, BAR), PLAIN, self.p.muted);
        });
        let zoomed = unsafe { IsZoomed(hwnd) }.as_bool();
        let show = |how| unsafe {
            let _ = ShowWindow(hwnd, how);
        };
        if self.button(("folder", 0), rect(self.wide - 254.0, y - 15.0, 108.0, 30.0), "Open folder") {
            crate::open_folder(self.cfg.videos.clone());
        }
        if self.round_button(("minimise", 0), self.wide - 108.0, y, Icon::Minimize, 18.0, self.p.raised) {
            show(SW_MINIMIZE);
        }
        let icon = if zoomed { Icon::Restore } else { Icon::Maximize };
        if self.round_button(("maximise", 0), self.wide - 68.0, y, icon, 18.0, self.p.raised) {
            show(if zoomed { SW_RESTORE } else { SW_MAXIMIZE });
        }
        if self.round_button(("close", 0), self.wide - 28.0, y, Icon::Close, 18.0, RED) {
            self.s.leave(true);
        }
    }

    fn list(&mut self) {
        let view = rect(0.0, BAR, self.wide, self.high - BAR);
        if self.s.files.is_empty() {
            if self.s.known {
                let y = view.y + view.h / 2.0;
                self.draw(|c| c.icon(Icon::Camera, self.wide / 2.0, y - 46.0, 44.0, 1.3, self.p.muted));
                self.text("No videos yet", rect(0.0, y - 14.0, self.wide, 28.0), style(17.0, 600).center(), self.p.text);
                self.text("What you record shows up here.", rect(0.0, y + 14.0, self.wide, 24.0), PLAIN.center(), self.p.muted);
            }
            return;
        }
        let all = self.wide - 2.0 * PAD;
        let columns = ((all + GAP) / (CARD + GAP)).floor().max(1.0) as usize;
        let w = (all + GAP) / columns as f32 - GAP;
        let h = ((w - 16.0) * 9.0 / 16.0).round() + LINES + 8.0;
        let (step, rows) = (h + GAP, self.s.files.len().div_ceil(columns));
        self.s.depth = (rows as f32 * step + 12.0 - view.h).max(0.0);
        self.s.scroll.to = self.s.scroll.to.min(self.s.depth);
        if self.live {
            self.walk(columns, step, view.h);
        }
        if self.c.is_some() {
            if self.s.scroll.step(self.dt, 18.0) {
                // Closer than a pixel can show.
                if (self.s.scroll.to - self.s.scroll.now).abs() < 0.3 {
                    self.s.scroll.now = self.s.scroll.to;
                }
                self.s.need(Need::All);
            }
        }
        let scroll = (self.s.scroll.now * self.k).round() / self.k;
        self.scroll_bar(view, scroll);

        let row = |y: f32| (y / step).max(0.0) as usize * columns;
        let (first, last) = (row(scroll), (row(scroll + view.h) + columns).min(self.s.files.len()));
        // Cards in reach of the Tab key are those that can be seen.
        let mut wishes = vec![];
        let mut cards = |me: &mut Self| {
            for i in first..last {
                let r = rect(PAD + (i % columns) as f32 * (w + GAP), view.y + 4.0 + (i / columns) as f32 * step - scroll, w, h);
                me.card(i, r, &mut wishes);
            }
        };
        match self.c {
            Some(c) => c.clipped(view, || cards(self)),
            None => cards(self),
        }
        if self.c.is_none() {
            return;
        }
        // One more row, before somebody scrolls there.
        let files = &self.s.files;
        let missing = |f: &&File| !self.s.shelf.contains_key(&f.key());
        wishes.extend(files[last..(last + columns).min(files.len())].iter().filter(missing).map(|f| Wish::Card(f.key(), f.path.clone())));
        if !self.modal {
            self.s.wishes.append(&mut wishes);
        }
        // Pictures far away are made again when they are needed.
        if self.s.shelf.len() > last - first + columns * 12 {
            let near: Vec<Key> = files[first.saturating_sub(columns * 3)..(last + columns * 3).min(files.len())].iter().map(File::key).collect();
            self.s.shelf.retain(|k, _| k.1 != CARD_KEY || near.contains(k));
        }
    }

    /// Wheel and keys for the list.
    fn walk(&mut self, columns: usize, step: f32, high: f32) {
        let n = self.s.files.len();
        let now = self.s.focus.filter(|f| f.0 == "card").map(|f| f.1);
        let to = match self.ev {
            Some(Input::Wheel(v)) => return self.s.scroll_to(self.s.scroll.to - v * 110.0),
            Some(Input::Key(0x21, _)) => return self.s.scroll_to(self.s.scroll.to - high * 0.9),
            Some(Input::Key(0x22, _)) => return self.s.scroll_to(self.s.scroll.to + high * 0.9),
            Some(Input::Key(0x25, _)) => now.map_or(0, |i| i.saturating_sub(1)),
            Some(Input::Key(0x27, _)) => now.map_or(0, |i| (i + 1).min(n - 1)),
            Some(Input::Key(0x26, _)) => now.map_or(0, |i| i.checked_sub(columns).unwrap_or(i)),
            Some(Input::Key(0x28, _)) => now.map_or(0, |i| if i + columns < n { i + columns } else { i }),
            Some(Input::Key(0x24, _)) => 0,
            Some(Input::Key(0x23, _)) => n - 1,
            _ => {
                if std::mem::take(&mut self.s.reveal) && let Some(i) = now {
                    self.show_row(i / columns, step, high);
                }
                return;
            }
        };
        self.ev = None;
        self.s.focus = Some(("card", to));
        self.show_row(to / columns, step, high);
    }

    fn show_row(&mut self, row: usize, step: f32, high: f32) {
        let top = row as f32 * step;
        let y = self.s.scroll.to.min(top).max(top + step + 12.0 - high);
        self.s.scroll_to(y);
    }

    fn card(&mut self, i: usize, r: Rect, wishes: &mut Vec<Wish>) {
        let f = self.s.files[i].clone();
        let (id, key) = (("card", i), f.key());
        // Half hidden under the title bar, only the visible half can be clicked.
        let live = self.live;
        self.live &= self.at.is_none_or(|(_, y)| y >= BAR);
        if self.press(id, r, 12.0) {
            self.s.pick(f.path.clone());
        }
        let h = self.hover(id, r);
        self.live = live;
        if self.c.is_none() {
            return;
        }
        let picture = rect(r.x + 8.0, r.y + 8.0, r.w - 16.0, r.h - LINES - 8.0);
        self.draw(|c| c.fill(r, 12.0, mix(self.p.surface, self.p.raised, h)));
        if self.small(key, picture, 8.0) {
            wishes.push(Wish::Card(key, f.path.clone()));
        }
        let length = self.s.shelf.get(&key).and_then(|s| s.length).map(clock);
        let opening = self.s.opening.as_ref() == Some(&f.path);
        self.draw(|c| {
            if h > 0.0 {
                let (x, y) = (picture.x + picture.w / 2.0, picture.y + picture.h / 2.0);
                c.circle(x, y, 22.0, Color { r: 0.0, g: 0.0, b: 0.0, a: 0.55 * h });
                c.icon(Icon::Play, x, y, 22.0, 1.8, alpha(WHITE, h));
            }
            if let Some(length) = &length {
                let w = self.gfx.measure(length, SMALL, 200.0).0 + 12.0;
                let b = rect(picture.x + picture.w - w - 6.0, picture.y + picture.h - 24.0, w, 18.0);
                c.fill(b, 5.0, Color { r: 0.0, g: 0.0, b: 0.0, a: 0.68 });
                c.text(length, b, SMALL.center(), WHITE);
            }
            let now = unsafe { GetSystemTimeAsFileTime() };
            let now = (now.dwHighDateTime as u64) << 32 | now.dwLowDateTime as u64;
            let line = if opening { "Opening…".into() } else { format!("{}  ·  {}", when(f.time, now), size_text(f.bytes)) };
            c.text(&f.name, rect(r.x + 12.0, r.y + r.h - LINES + 8.0, r.w - 24.0, 20.0), STRONG, self.p.text);
            c.text(&line, rect(r.x + 12.0, r.y + r.h - LINES + 28.0, r.w - 24.0, 18.0), style(12.0, 400), self.p.muted);
        });
    }

    fn scroll_bar(&mut self, v: Rect, scroll: f32) {
        let depth = self.s.depth;
        if depth < 1.0 {
            return;
        }
        let track = rect(v.x + v.w - 14.0, v.y + 4.0, 6.0, v.h - 16.0);
        let long = (track.h * v.h / (v.h + depth)).max(32.0);
        let bar = rect(track.x, track.y + (track.h - long) * scroll / depth, 6.0, long);
        let id = ("scroll", 0);
        let y = self.at.map_or(0.0, |a| a.1);
        match self.grip(id, rect(track.x - 6.0, track.y, 18.0, track.h)) {
            Grip::Begun => self.s.grip = if y >= bar.y && y < bar.y + long { y - bar.y } else { long / 2.0 },
            Grip::Pulled => {
                self.s.scroll_to((y - self.s.grip - track.y) / (track.h - long) * depth);
                self.s.scroll.now = self.s.scroll.to;
            }
            _ => {}
        }
        let h = self.hover(id, bar.inset(-5.0));
        self.draw(|c| c.fill(bar, 3.0, alpha(self.p.muted, 0.35 + 0.35 * h)));
    }

    /// The bar at the bottom of the list: a message, or what to do now.
    fn bar(&mut self) {
        let choosing = self.s.choosing;
        if choosing && matches!(self.ev, Some(Input::Key(0x1B, _))) {
            self.ev = None;
            return self.stop_choosing();
        }
        let (text, about) = match &self.s.note {
            Some((text, about)) => (text.clone(), about.clone()),
            None if choosing => ("Choose a video to put behind yours".into(), None),
            None => return,
        };
        let more = if about.is_some() { 190.0 } else { 0.0 };
        let need = self.gfx.measure(&text, STRONG, 2000.0).0 + 32.0 + more + 84.0;
        let w = need.min(self.wide - 2.0 * PAD);
        let r = rect((self.wide - w) / 2.0, self.high - 68.0, w, 48.0);
        self.draw(|c| {
            c.shadow(r, 14.0, 18.0, alpha(self.p.shadow, 0.35));
            c.fill(r, 14.0, mix(self.p.raised, self.p.surface, 0.3));
            c.outline(r, 14.0, 1.0, self.p.line);
        });
        self.text(&text, rect(r.x + 18.0, r.y, w - 24.0 - more - 84.0, r.h), STRONG, self.p.text);
        if let Some(path) = about {
            let ours = self.s.files.iter().any(|f| *f.path == *path) && text.starts_with("Saved");
            let label = if ours { "Show in folder" } else { "Open with Windows" };
            if self.button(("about", 0), rect(r.x + w - 84.0 - more + 6.0, r.y + 8.0, more - 12.0, 32.0), label) {
                if ours { crate::show_file(path) } else { crate::open_file(path) }
                self.s.note = None;
            }
        }
        if self.button(("enough", 0), rect(r.x + w - 84.0, r.y + 8.0, 76.0, 32.0), if choosing { "Cancel" } else { "Close" }) {
            if self.s.note.take().is_none() {
                self.stop_choosing();
            }
        }
        // Clicks next to the buttons do not go through to the cards below.
        if matches!(self.ev, Some(Input::Down(..))) && self.over(r) {
            self.ev = None;
        }
    }

    fn stop_choosing(&mut self) {
        (self.s.choosing, self.s.note, self.s.opening) = (false, None, None);
        if let Some(ed) = &self.s.open {
            ed.pane.show(true);
        }
        self.s.need(Need::All);
    }
}

const SMALL: Style = style(11.5, 600);

// ---- the open video ----

/// What a button in the open video asks the window to do.
enum Todo {
    /// Closes the video, or with it the window.
    Leave(bool),
    /// The same after asking.
    Go(bool),
    Save,
    StopSaving,
    Add,
}

impl Ui<'_> {
    fn editor(&mut self, part: Need) {
        let Some(mut ed) = self.s.open.take() else { return };
        let (p, mut todo) = (panel(self.wide, self.high), None);
        let (f, x, w) = (foot(p), p.x + 16.0, p.w - 32.0);
        let (tools, film) = (rect(x, f.y + 10.0, w, 34.0), rect(x, f.y + 62.0, w, STRIP));
        if part == Need::Time {
            self.clock(&ed, tools, true);
            self.film(&mut ed, film, true);
            self.s.open = Some(ed);
            return;
        }
        self.draw(|c| {
            if part == Need::All {
                c.fill(rect(0.0, BAR, self.wide, self.high - BAR), 0.0, alpha(self.p.back, 0.74));
                c.shadow(p, 14.0, 12.0, alpha(self.p.shadow, 0.3));
            }
            c.fill(p, 14.0, self.p.surface);
            c.outline(p, 14.0, 1.0, self.p.line);
        });
        if part != Need::Foot {
            self.head(&mut ed, rect(x, p.y + 9.0, w, 34.0), &mut todo);
            self.screen(&mut ed, area(p));
        }
        self.tools(&mut ed, tools, &mut todo);
        self.film(&mut ed, film, false);
        self.extras(&mut ed, rect(x, f.y + 136.0, w, 30.0));
        self.keys(&mut ed, &mut todo);
        self.s.open = Some(ed);
        match todo {
            None => {}
            Some(Todo::Leave(window)) => self.s.leave(window),
            Some(Todo::Go(window)) => self.s.go(window),
            Some(Todo::Save) => self.s.save(self.cfg),
            Some(Todo::StopSaving) => {
                if let Some(s) = &mut self.s.saving {
                    s.job.stop.store(true, Relaxed);
                    s.away = self.s.open.as_ref().is_some_and(|ed| !ed.knows(&s.project));
                }
            }
            Some(Todo::Add) => {
                self.s.choosing = true;
                if let Some(ed) = &self.s.open {
                    ed.player.play(false);
                    ed.pane.show(false);
                }
                self.s.need(Need::All);
            }
        }
    }

    /// Name, messages and saving.
    fn head(&mut self, ed: &mut Editor, r: Rect, todo: &mut Option<Todo>) {
        let mut right = r.x + r.w - 40.0;
        let mut place = |w: f32| {
            right -= w + 8.0;
            rect(right + 8.0, r.y, w, r.h)
        };
        if self.round_button(("leave", 0), r.x + r.w - 14.0, r.y + r.h / 2.0, Icon::Close, 18.0, RED) {
            *todo = Some(Todo::Leave(false));
        }
        if let Some(window) = ed.asking {
            if self.button(("stay", 0), place(90.0), "Stay") {
                ed.asking = None;
            }
            if self.button(("go", 0), place(90.0), "Leave") {
                *todo = Some(Todo::Go(window));
            }
            let left = place(0.0).x - 16.0 - r.x;
            return self.text("Your changes are not saved. Leave anyway?", rect(r.x, r.y, left, r.h), style(15.0, 600), self.p.text);
        }
        let (mut said, mut ink) = match &ed.said {
            Some((text, good)) => (text.clone(), if *good { self.p.good } else { self.p.bad }),
            None => (String::new(), self.p.muted),
        };
        if let Some(saving) = &self.s.saving {
            let done = saving.job.done.load(Relaxed).min(1000);
            let b = place(90.0);
            if self.button(("cancel", 0), b, "Cancel") {
                *todo = Some(Todo::StopSaving);
            }
            let track = rect(b.x - 176.0, r.y + r.h / 2.0 - 2.0, 160.0, 4.0);
            self.draw(|c| {
                c.fill(track, 2.0, self.p.raised);
                c.fill_blend(rect(track.x, track.y, (track.w * done as f32 / 1000.0).max(4.0), 4.0), 2.0, BLUE, LILAC);
            });
            place(170.0);
            (said, ink) = (format!("Saving {} %", done / 10), self.p.muted);
        } else {
            let b = place(178.0);
            if ed.unsaved() {
                if self.main_button(("save", 0), b, Icon::Save, "Save as new video") {
                    *todo = Some(Todo::Save);
                }
            } else {
                self.draw(|c| {
                    c.fill(b, 9.0, alpha(self.p.raised, 0.6));
                    c.icon(Icon::Save, b.x + 20.0, b.y + b.h / 2.0, 16.0, 1.7, alpha(self.p.muted, 0.5));
                    c.text("Save as new video", rect(b.x + 36.0, b.y, b.w - 44.0, b.h), STRONG.center(), alpha(self.p.muted, 0.5));
                });
            }
            if let Some(path) = ed.saved.clone()
                && self.button(("show", 0), place(120.0), "Show in folder")
            {
                crate::show_file(path);
            }
            if ed.project.marks().next().is_some() && self.button(("chapters", 0), place(136.0), "Copy chapters") {
                ed.said = Some(match chapters(&ed.project) {
                    Ok(text) if copy(self.s.win.hwnd, &text) => ("Copied. Paste it into YouTube and name the chapters".into(), true),
                    Ok(_) => ("The clipboard is busy. Try again".into(), false),
                    Err(why) => (why.into(), false),
                });
            }
        }
        let more = ed.project.sources.len() - 1;
        let name = ed.project.source(0).clip.path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let name = if more > 0 { format!("{name} and {more} more") } else { name };
        let room = place(0.0).x - 16.0 - r.x;
        let mut need = self.gfx.measure(&said, PLAIN, 2000.0).0;
        need = if said.is_empty() { 0.0 } else { (need + 20.0).min(room * 0.6) };
        self.text(&name, rect(r.x, r.y, (room - need).max(0.0), r.h), style(15.0, 600), self.p.text);
        self.text(&said, rect(r.x + room - need, r.y, need, r.h), PLAIN.right(), ink);
    }

    /// The picture. It is painted by the player in a window of its own; here is only its place and the mouse.
    fn screen(&mut self, ed: &mut Editor, r: Rect) {
        self.draw(|c| c.fill(r, 8.0, rgb(0x07080B)));
        let n = ed.project.pieces[ed.piece()].source;
        let source: Source = ed.project.sources[n].clone();
        let full = (source.clip.width, source.clip.height);
        let at = match ed.crop {
            // Its handles have to be in reach from outside, too.
            Some(_) => place(r.inset(10.0), full, self.k),
            None => place(r, ed.project.size(), self.k),
        };
        if self.c.is_some() && at != ed.at {
            ed.at = at;
            ed.pane.place(at);
            ed.player.size((at.right - at.left) as u32, (at.bottom - at.top) as u32);
        }
        let k = self.k;
        let p = rect(at.left as f32 / k, at.top as f32 / k, (at.right - at.left) as f32 / k, (at.bottom - at.top) as f32 / k);
        let (Some(shape), Some((x, y))) = (ed.crop, self.at) else {
            if self.grip(("picture", 0), p) == Grip::Over && self.over(p) {
                ed.toggle();
            }
            return;
        };
        if self.c.is_some() {
            return;
        }
        // Pixels of the video per unit.
        let zoom = full.0 as f32 / p.w;
        let [cx, cy, cw, ch] = source.crop.map(|v| v as f32 / zoom);
        let used = rect(p.x + cx, p.y + cy, cw, ch);
        let side = |v: f32, from: f32, long: f32| {
            let near = 12f32.min(long / 4.0);
            if v < from + near { -1 } else if v > from + long - near { 1 } else { 0 }
        };
        let grip = match &ed.held {
            Some(Held::Crop { grip, .. }) => *grip,
            _ => (side(x, used.x, used.w), side(y, used.y, used.h)),
        };
        if self.over(used.inset(-10.0)) || self.s.down == Some(("crop", 0)) {
            self.s.pull = Some(match grip {
                (0, 0) => IDC_SIZEALL,
                (0, _) => IDC_SIZENS,
                (_, 0) => IDC_SIZEWE,
                (a, b) if a == b => IDC_SIZENWSE,
                _ => IDC_SIZENESW,
            });
        }
        match self.grip(("crop", 0), used.inset(-10.0)) {
            Grip::Begun => ed.held = Some(Held::Crop { grip, from: (x, y), crop: source.crop, before: ed.project.clone() }),
            Grip::Pulled => {
                if let Some(Held::Crop { grip, from, crop, .. }) = &ed.held {
                    let by = ((x - from.0) * zoom, (y - from.1) * zoom);
                    let next = pulled(*crop, *grip, by, full, SHAPES[shape].0);
                    use_part(ed, n, next);
                }
            }
            Grip::Over => {
                if let Some(Held::Crop { before, .. }) = ed.held.take() {
                    ed.keep(before);
                }
            }
            Grip::Free => {}
        }
    }

    fn tools(&mut self, ed: &mut Editor, r: Rect, todo: &mut Option<Todo>) {
        let (i, n, playing) = (ed.piece(), ed.project.pieces.len(), ed.playing());
        let b = rect(r.x, r.y - 1.0, 36.0, 36.0);
        if self.press(("play", 0), b, 18.0) {
            ed.toggle();
        }
        let h = self.hover(("play", 0), b);
        self.draw(|c| {
            c.fill_blend(b, 18.0, mix(BLUE, WHITE, 0.18 * h), mix(LILAC, WHITE, 0.18 * h));
            c.icon(if playing { Icon::Pause } else { Icon::Play }, b.x + 18.0, b.y + 18.0, 18.0, 2.0, ON_BLEND);
        });
        let (mut x, y) = (r.x + 48.0 + 2.0 * self.clock(ed, r, false) + 24.0, r.y);
        if self.tool(("split", 0), &mut x, y, Icon::Split, "Split", "Cuts here  ·  S", true) {
            ed.split();
        }
        if self.tool(("delete", 0), &mut x, y, Icon::Trash, "Delete", "Takes this part out  ·  Del", n > 1) {
            ed.delete();
        }
        if self.tool(("earlier", 0), &mut x, y, Icon::Left, "", "Puts this part before the one on its left", i > 0) {
            ed.shift(-1);
        }
        if self.tool(("later", 0), &mut x, y, Icon::Right, "", "Puts this part behind the one on its right", i + 1 < n) {
            ed.shift(1);
        }
        if self.tool(("crop", 1), &mut x, y, Icon::Crop, "Crop", "Keeps only a part of the picture", true) {
            self.choose_part(ed);
        }
        if self.tool(("mark", 0), &mut x, y, Icon::Flag, "", "Adds or removes a marker  ·  M", true) {
            ed.mark();
        }
        if self.tool(("add", 0), &mut x, y, Icon::Plus, "Add video", "Puts another video behind this one", true) {
            *todo = Some(Todo::Add);
        }
        let mut x = r.x + r.w - 72.0;
        if self.tool(("undo", 0), &mut x, y, Icon::Undo, "", "Undo  ·  Ctrl + Z", !ed.undo.is_empty()) {
            ed.back(false);
        }
        if self.tool(("redo", 0), &mut x, y, Icon::Redo, "", "Redo  ·  Ctrl + Y", !ed.redo.is_empty()) {
            ed.back(true);
        }
    }

    /// The present moment and the length, in the row of tools `r`. Returns how wide one of the two is.
    /// `only`: nothing but the time has changed.
    fn clock(&mut self, ed: &Editor, r: Rect, only: bool) -> f32 {
        let (now, all) = (moment(ed.time()), moment(ed.project.length()));
        let clock = style(15.0, 600).clock();
        let w = self.gfx.measure(&all, clock, 200.0).0;
        let place = rect(r.x + 46.0, r.y + 6.0, w + 3.0, r.h - 12.0);
        if only {
            self.s.touched.push(place);
        }
        self.draw(|c| {
            c.fill(place, 0.0, self.p.surface);
            c.text(&now, rect(r.x + 48.0, r.y, w, r.h), clock.right(), self.p.text);
            if only {
                return;
            }
            c.text(&all, rect(r.x + 48.0 + w + 9.0, r.y, w + 8.0, r.h), PLAIN.clock(), self.p.muted);
            c.line(r.x + 48.0 + w + 4.0, r.y + 11.0, r.x + 48.0 + w + 4.0, r.y + 23.0, 1.0, self.p.line);
        });
        w
    }

    /// Turns choosing a part of the picture on or off.
    fn choose_part(&mut self, ed: &mut Editor) {
        ed.crop = match ed.crop {
            Some(_) => None,
            None => {
                ed.player.play(false);
                Some(0)
            }
        };
        ed.player.crop(ed.crop.is_some());
        self.s.need(Need::Panel);
    }

    /// The film strip: every piece with its pictures, and the present moment. `only`: nothing else has changed.
    fn film(&mut self, ed: &mut Editor, r: Rect, only: bool) {
        let mx = self.at.map_or(0.0, |a| (a.0 - r.x) as f64);
        let whole = r.w as f64 / ed.project.length().max(1) as f64;
        // At most, a second is this wide.
        let most = (160.0 / (whole * SEC as f64)).max(1.0);
        if let Some(Input::Wheel(v)) = self.ev {
            self.ev = None;
            let old = whole * ed.zoom;
            if crate::win::held_mods() & CTRL != 0 {
                ed.zoom = (ed.zoom * 1.25f64.powf(v as f64)).clamp(1.0, most);
                ed.left = (mx + ed.left) / old * whole * ed.zoom - mx;
            } else {
                ed.left -= v as f64 * 90.0;
            }
        }
        ed.zoom = ed.zoom.min(most);
        let (mut scale, mut left) = (whole * ed.zoom, ed.left);
        if let Some(Held::Edge { right, piece, scale: s, left: l, before, .. }) = &ed.held {
            // Nothing but the pulled edge may move under the mouse.
            let grown = ed.project.pieces[*piece].length() - before.pieces[*piece].length();
            (scale, left) = (*s, if *right { *l } else { *l + grown as f64 * *s });
        } else {
            let head = ed.time() as f64 * scale;
            if ed.playing() && !(left..left + r.w as f64).contains(&head) {
                left = head - r.w as f64 * 0.1;
            }
            left = left.clamp(0.0, (ed.project.length() as f64 * scale - r.w as f64).max(0.0));
            ed.left = left;
        }
        if self.c.is_none() {
            return self.film_mouse(ed, r, mx, scale, left);
        }

        let (project, now) = (ed.project.clone(), ed.piece());
        let x = |t: i64| r.x + (t as f64 * scale - left) as f32;
        let (head, old) = (x(ed.time()), ed.shown);
        if only && (old.1, old.2) != (now, left) {
            // More than that, after all.
            return self.s.need(Need::Foot);
        }
        if only && (head - old.0).abs() * self.k < 1.0 {
            return;
        }
        ed.shown = (head, now, left);
        let mut view = rect(r.x - 6.0, r.y - 12.0, r.w + 12.0, r.h + 20.0);
        if only {
            (view.x, view.w) = (head.min(old.0) - 6.0, (head - old.0).abs() + 12.0);
            self.s.touched.push(view);
        }
        let paint = |me: &mut Self| {
            me.draw(|c| {
                c.fill(view, 0.0, me.p.surface);
                c.fill(r, 6.0, me.p.back);
            });
            for (i, p) in project.pieces.iter().enumerate() {
                let start = project.start(i);
                let (a, b) = (x(start), x(start + p.length()));
                let b = rect(a + 1.0, r.y, (b - a - 2.0).max(1.0), r.h);
                if b.x + b.w < view.x.max(r.x) || b.x > (view.x + view.w).min(r.x + r.w) {
                    continue;
                }
                me.tiles(p, &project.source(i).clip, b, r, view, scale);
                me.draw(|c| {
                    if i != now {
                        c.fill(b, 0.0, alpha(me.p.back, 0.5));
                    }
                    let speed = SPEEDS.iter().find(|s| s.0 == p.speed && p.speed != 100).map(|s| s.1);
                    let loud = (p.volume != 100).then(|| if p.volume == 0 { "no sound".into() } else { format!("{} %", p.volume) });
                    let label = [speed.map(str::to_string), loud].into_iter().flatten().collect::<Vec<_>>().join("  ·  ");
                    let w = me.gfx.measure(&label, SMALL, 200.0).0 + 12.0;
                    if !label.is_empty() && w + 28.0 < b.w {
                        let tag = rect(b.x + 14.0, b.y + 6.0, w, 18.0);
                        c.fill(tag, 5.0, Color { r: 0.0, g: 0.0, b: 0.0, a: 0.68 });
                        c.text(&label, tag, SMALL.center(), WHITE);
                    }
                });
            }
            me.draw(|c| {
                for x in project.marks().map(|m| x(m.0)).filter(|&x| x >= r.x && x <= r.x + r.w) {
                    c.fill(rect(x - 0.75, r.y - 12.0, 1.5, 11.0), 0.0, FLAG);
                    c.fill(rect(x, r.y - 12.0, 8.5, 6.5), 1.5, FLAG);
                }
            });
            // The chosen piece last, so that nothing covers its frame and its two handles.
            let start = project.start(now);
            let (a, b) = (x(start), x(start + project.pieces[now].length()));
            let (b, thick) = (rect(a, r.y - 1.0, (b - a).max(2.0), r.h + 2.0), 9f32.min((b - a) / 3.0));
            me.draw(|c| {
                // Far from its ends, the frame is two lines.
                let middle = view.x > b.x + 16.0 && view.x + view.w < b.x + b.w - 16.0;
                if middle {
                    for y in [b.y, b.y + b.h - 2.0] {
                        c.fill(rect(view.x, y, view.w, 2.0), 0.0, me.p.accent);
                    }
                } else {
                    c.outline(b, 5.0, 2.0, me.p.accent);
                }
                for x in [b.x, b.x + b.w - thick].into_iter().filter(|_| !middle) {
                    c.fill(rect(x, b.y, thick, b.h), 4.0, me.p.accent);
                    c.line(x + thick / 2.0, b.y + 20.0, x + thick / 2.0, b.y + b.h - 20.0, 1.5, ON_BLEND);
                }
                c.fill(rect(head - 1.0, r.y - 8.0, 2.0, r.h + 16.0), 1.0, me.p.text);
                c.circle(head, r.y - 8.0, 4.0, me.p.text);
            });
        };
        if let Some(c) = self.c {
            c.clipped(view, || paint(self));
        }
        // Where in the strip we are, once it does not fit any more.
        let all = ed.project.length() as f64 * scale;
        if all > r.w as f64 + 1.0 && !only {
            let part = |v: f64| (v / all * r.w as f64) as f32;
            self.draw(|c| c.fill(rect(r.x + part(left), r.y + r.h + 9.0, part(r.w as f64).max(16.0), 3.0), 1.5, alpha(self.p.muted, 0.6)));
        }
    }

    fn film_mouse(&mut self, ed: &mut Editor, r: Rect, mx: f64, scale: f64, left: f64) {
        let i = ed.piece();
        let start = ed.project.start(i);
        let x = |t: i64| r.x + (t as f64 * scale - left) as f32;
        let (a, b) = (x(start), x(start + ed.project.pieces[i].length()));
        let near = 9f32.min((b - a) / 3.0);
        for (right, e) in [(false, rect(a - 4.0, r.y, near + 4.0, r.h)), (true, rect(b - near, r.y, near + 4.0, r.h))] {
            let id = ("edge", right as usize);
            if self.s.down == Some(id) || (self.s.down.is_none() && self.over(e)) {
                self.s.pull = Some(IDC_SIZEWE);
                self.s.tip = "Pull to make this part shorter or longer";
            }
            match self.grip(id, e) {
                Grip::Begun => {
                    ed.player.play(false);
                    ed.held = Some(Held::Edge { right, piece: i, scale, left, grab: mx, before: ed.project.clone() });
                }
                Grip::Pulled => trim(ed, mx),
                Grip::Over => {
                    if let Some(Held::Edge { before, .. }) = ed.held.take() {
                        ed.keep(before);
                    }
                }
                Grip::Free => {}
            }
        }
        // On a flag, exactly its moment is meant.
        let flag = ed.project.marks().map(|m| m.0).filter(|&t| self.over(rect(x(t) - 4.0, r.y - 14.0, 15.0, 13.0))).last();
        if flag.is_some() {
            (self.s.hand, self.s.tip) = (true, "Jumps to this marker");
        }
        let t = flag.unwrap_or(((mx + left) / scale) as i64);
        match self.grip(("film", 0), rect(r.x - 8.0, r.y - 14.0, r.w + 16.0, r.h + 26.0)) {
            Grip::Begun => {
                ed.held = Some(Held::Time(ed.playing()));
                ed.player.play(false);
                ed.seek(t);
            }
            Grip::Pulled => ed.seek(t),
            Grip::Over => {
                if let Some(Held::Time(true)) = ed.held.take() {
                    ed.player.play(true);
                }
            }
            Grip::Free => {}
        }
    }

    /// The pictures of a piece that lies at `b` in the strip `r`, as far as they touch `view`.
    fn tiles(&mut self, p: &Piece, clip: &Arc<Clip>, b: Rect, r: Rect, view: Rect, scale: f64) {
        let wide = r.h * (clip.width as f32 / clip.height as f32).clamp(0.4, 3.0);
        // Source time in one unit. Tiles stick to the source, so they stand still while an edge is pulled.
        let each = p.speed as f64 / 100.0 / scale;
        let tile = wide as f64 * each;
        let at = |x: f32| p.from as f64 + (x - b.x) as f64 * each;
        let (from, to) = (b.x.max(r.x).max(view.x), (b.x + b.w).min(r.x + r.w).min(view.x + view.w));
        let (first, last) = ((at(from) / tile) as i64, (at(to) / tile) as i64);
        let paint = |me: &mut Self| {
            for n in first..=last {
                let t = ((n as f64 + 0.5) * tile) as i64;
                let time = clip.items[clip.key_before(t.clamp(p.from, p.to - 1))].time;
                let key = (Arc::as_ptr(clip) as u64, time.max(0));
                let x = b.x + ((n as f64 * tile - p.from as f64) / each) as f32;
                if me.small(key, rect(x, r.y, wide + 0.5, r.h), 0.0) && !me.s.wishes.iter().any(|w| w.key() == key) {
                    me.s.wishes.push(Wish::Strip(key, clip.clone()));
                }
            }
        };
        if let Some(c) = self.c {
            c.clipped(rect(from, r.y, (to - from).max(0.0), r.h), || paint(self));
        }
    }

    /// Below the film strip: speed and volume of the chosen piece, or the shape of the used part.
    fn extras(&mut self, ed: &mut Editor, r: Rect) {
        let (i, mut x) = (ed.piece(), r.x);
        let label = |me: &Self, x: &mut f32, text: &str| {
            let w = me.gfx.measure(text, PLAIN, 200.0).0;
            me.text(text, rect(*x, r.y, w, r.h), PLAIN, me.p.muted);
            *x += w + 10.0;
        };
        if let Some(shape) = ed.crop {
            let n = ed.project.pieces[i].source;
            let source = ed.project.sources[n].clone();
            let full = (source.clip.width, source.clip.height);
            label(self, &mut x, "Shape");
            let picked = self.chips("shape", &mut x, r.y + 1.0, SHAPES.iter().map(|s| s.1), Some(shape));
            x += 12.0;
            let whole = self.button(("whole", 0), rect(x, r.y + 1.0, 110.0, 28.0), "Whole picture");
            x += 126.0;
            let [_, _, w, h] = source.crop;
            label(self, &mut x, &format!("{w} × {h}"));
            let before = ed.project.clone();
            if let Some(s) = picked {
                ed.crop = Some(s);
                if let Some(k) = SHAPES[s].0 {
                    use_part(ed, n, shaped(source.crop, full, k));
                }
            } else if whole {
                ed.crop = Some(0);
                use_part(ed, n, Source::new(source.clip).crop);
            }
            ed.keep(before);
            if self.main_button(("done", 0), rect(r.x + r.w - 96.0, r.y - 1.0, 96.0, 32.0), Icon::Check, "Done") {
                self.choose_part(ed);
            }
            return;
        }
        let p = ed.project.pieces[i];
        label(self, &mut x, "Speed");
        if let Some(s) = self.chips("speed", &mut x, r.y + 1.0, SPEEDS.iter().map(|s| s.1), SPEEDS.iter().position(|s| s.0 == p.speed)) {
            let mut q = (*ed.project).clone();
            // The picture that is seen stays the same.
            let source = p.inside(ed.time() - q.start(i));
            q.pieces[i].speed = SPEEDS[s].0;
            if q.pieces[i].length() >= SHORTEST {
                let t = q.start(i) + q.pieces[i].outside(source);
                ed.change(q, t);
            }
        }
        x += 14.0;
        label(self, &mut x, "Volume");
        self.volume(ed, i, &mut x, r);
        let left = x + 16.0;
        self.text(self.s.tip, rect(left, r.y, (r.x + r.w - left).max(0.0), r.h), PLAIN.right(), self.p.muted);
    }

    fn volume(&mut self, ed: &mut Editor, i: usize, x: &mut f32, r: Rect) {
        let id = ("volume", 0);
        let (track, cy) = (rect(*x + 8.0, r.y + r.h / 2.0 - 2.0, 120.0, 4.0), r.y + r.h / 2.0);
        let area = rect(*x, r.y, 136.0, r.h);
        *x += 144.0;
        let has_sound = !ed.project.source(i).clip.sounds.is_empty();
        let live = self.live;
        self.live &= has_sound;
        let set = |ed: &mut Editor, v: u32| {
            let (mut q, t) = ((*ed.project).clone(), ed.time());
            q.pieces[i].volume = v;
            ed.put(Arc::new(q), t);
        };
        if self.live && !self.s.order.contains(&id) {
            self.s.order.push(id);
        }
        if self.live && self.s.focus == Some(id) {
            self.draw(|c| c.outline(area, 8.0, 2.0, self.p.accent));
            if let Some(Input::Key(k @ (0x25 | 0x27), _)) = self.ev {
                self.ev = None;
                let (v, before) = (ed.project.pieces[i].volume, ed.project.clone());
                set(ed, if k == 0x25 { v.saturating_sub(5) } else { (v + 5).min(200) });
                ed.keep(before);
            }
        }
        let here = ((self.at.map_or(0.0, |a| a.0) - track.x) / track.w * 40.0).round().clamp(0.0, 40.0) as u32 * 5;
        match self.grip(id, area) {
            Grip::Begun => {
                ed.held = Some(Held::Volume(ed.project.clone()));
                set(ed, here);
            }
            Grip::Pulled => set(ed, here),
            Grip::Over => {
                if let Some(Held::Volume(before)) = ed.held.take() {
                    ed.keep(before);
                }
            }
            Grip::Free => {}
        }
        let h = self.hover(id, area);
        self.live = live;
        let v = ed.project.pieces[i].volume;
        let (at, dim) = (track.x + track.w * v as f32 / 200.0, if has_sound { 1.0 } else { 0.35 });
        self.draw(|c| {
            c.fill(track, 2.0, self.p.raised);
            // Where nothing is changed.
            c.fill(rect(track.x + track.w / 2.0 - 0.5, track.y - 4.0, 1.0, 12.0), 0.0, self.p.line);
            c.fill_blend(rect(track.x, track.y, (at - track.x).max(4.0), 4.0), 2.0, alpha(BLUE, dim), alpha(LILAC, dim));
            c.circle(at, cy, 7.0 + h, mix(self.p.surface, LILAC, dim));
            let text = if has_sound { format!("{v} %") } else { "none".into() };
            c.text(&text, rect(*x, r.y, 48.0, r.h), STRONG, mix(self.p.surface, self.p.text, dim));
        });
        *x += 48.0;
    }

    fn keys(&mut self, ed: &mut Editor, todo: &mut Option<Todo>) {
        let Some(Input::Key(key, mods)) = self.ev else { return };
        let ctrl = mods & CTRL != 0;
        let t = ed.time();
        match key {
            0x1B if ed.asking.is_some() => ed.asking = None,
            0x1B if ed.crop.is_some() => self.choose_part(ed),
            0x1B => *todo = Some(Todo::Leave(false)),
            0x20 => ed.toggle(),
            0x25 | 0x27 => {
                let by = if key == 0x25 { -1 } else { 1 };
                if mods & (SHIFT | CTRL) != 0 {
                    ed.seek(t + by * SEC);
                } else {
                    ed.step(by as isize);
                }
            }
            0x24 => ed.seek(0),
            0x23 => ed.seek(ed.project.length()),
            0x2E => ed.delete(),
            0x53 if ctrl => *todo = Some(Todo::Save),
            0x53 => ed.split(),
            0x4D => ed.mark(),
            0x5A if ctrl => ed.back(mods & SHIFT != 0),
            0x59 if ctrl => ed.back(true),
            _ => return,
        }
        self.ev = None;
    }
}

/// Uses only this part of the pictures of source `n`. Not yet a step that can be undone, see `Editor::keep`.
fn use_part(ed: &mut Editor, n: usize, crop: [u32; 4]) {
    if ed.project.sources[n].crop != crop {
        let (mut p, t) = ((*ed.project).clone(), ed.time());
        p.sources[n].crop = crop;
        ed.put(Arc::new(p), t);
    }
}

/// The mouse pulls an edge of a piece and is at `mx` in the film strip.
fn trim(ed: &mut Editor, mx: f64) {
    let Some(Held::Edge { right, piece, scale, grab, before, .. }) = &ed.held else { return };
    let (i, mut p) = (*piece, (**before).clone());
    let (old, source) = (before.pieces[i], before.source(i));
    let time = |units: f64| (units / scale * old.speed as f64 / 100.0) as i64;
    let moved = time(mx - grab);
    // A marker catches the edge from a little further away than a picture does.
    let snap = |t: i64, room: std::ops::RangeInclusive<i64>| {
        let near = |m: &i64| (m - t).abs();
        let marks = source.marks.iter().map(|m| m.time).filter(|m| near(m) < time(6.0) && room.contains(m));
        marks.min_by_key(near).unwrap_or_else(|| snap(&source.clip, t))
    };
    let t = if *right {
        // Not `clamp`: a clip may be shorter than that.
        let (least, most) = (old.from + SHORTEST, source.clip.length);
        p.pieces[i].to = snap((old.to + moved).max(least).min(most), least..=most);
        p.start(i) + p.pieces[i].length() - 1
    } else {
        let most = old.to - SHORTEST;
        p.pieces[i].from = snap((old.from + moved).min(most).max(0), 0..=most);
        p.start(i)
    };
    if p.pieces[i] != ed.project.pieces[i] {
        ed.put(Arc::new(p), t);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clip::tests::sample;

    #[test]
    fn stepping_meets_every_picture_once() {
        let clip = Arc::new(sample("step"));
        for speed in SPEEDS.map(|s| s.0) {
            let mut p = Project::default();
            p.add(clip.clone());
            assert!(p.split(clip.times[100]));
            p.pieces[1].speed = speed;
            let shown = |t: i64| {
                let (i, inside) = p.find(t);
                clip.at(p.pieces[i].inside(inside))
            };
            let mut t = 0;
            for n in 0..clip.times.len() {
                assert_eq!(shown(t), n, "forward at {speed}");
                t = step(&p, t, 1);
            }
            assert_eq!(t, p.length());
            for n in (0..clip.times.len() - 1).rev() {
                t = step(&p, t, -1);
                assert_eq!(shown(t), n, "back at {speed}");
            }
            assert_eq!(step(&p, t, -1), 0);
        }
        assert_eq!(snap(&clip, clip.times[7] + 100), clip.times[7]);
        assert_eq!(snap(&clip, clip.times[8] - 100), clip.times[8]);
        assert_eq!(snap(&clip, clip.length - 100), clip.length);
    }

    #[test]
    fn the_used_part_stays_inside_and_in_shape() {
        let mut seed = 7u32;
        let mut any = |n: u32| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (seed >> 8) % n
        };
        for full in [(1920, 1080), (1081, 1923), (640, 360), (200, 150), (2560, 1080)] {
            for (shape, _) in SHAPES {
                let mut crop = shape.map_or([0, 0, full.0 & !1, full.1 & !1], |k| shaped([0, 0, full.0, full.1], full, k));
                for _ in 0..3000 {
                    let grip = (any(3) as i32 - 1, any(3) as i32 - 1);
                    let by = (any(4000) as f32 - 2000.0, any(4000) as f32 - 2000.0);
                    let old = crop;
                    crop = pulled(crop, grip, by, full, shape);
                    let [x, y, w, h] = crop;
                    let least = shape.map_or(158, |_| 80).min(full.0 - 2).min(full.1 - 2);
                    assert!(x + w <= full.0 && y + h <= full.1, "{full:?} {crop:?}");
                    assert!(w >= least && h >= least && crop.iter().all(|v| v % 2 == 0), "{full:?} {shape:?} {crop:?}");
                    if let Some(k) = shape {
                        assert!((w as f32 - h as f32 * k).abs() <= 2.0 + 2.0 * k, "{full:?} {k} {crop:?}");
                    }
                    if grip == (0, 0) {
                        assert_eq!((w, h), (old[2], old[3]));
                    }
                }
            }
        }
        assert_eq!(pulled([0, 0, 1920, 1080], (1, 0), (-234.0, 9.0), (1920, 1080), None), [0, 0, 1686, 1080]);
        assert_eq!(shaped([0, 0, 1920, 1080], (1920, 1080), 1.0), [420, 0, 1080, 1080]);
    }

    #[test]
    fn chapters_for_youtube_keep_to_its_rules() {
        let mut clip = sample("youtube");
        clip.length = 4000 * SEC;
        let mut p = Project::default();
        p.add(Arc::new(clip));
        let mut with = |marks: &[(i64, &str)], to: i64| {
            p.sources[0].marks = marks.iter().map(|m| crate::mp4::Mark { time: m.0 * SEC / 10, name: m.1.into() }).collect();
            p.pieces[0].to = to * SEC;
            chapters(&p)
        };
        // Whole seconds, and never past the moment itself.
        let all = [(1359, "Boss"), (1400, "Too close"), (1459, "Won"), (36_610, "Late")];
        assert_eq!(with(&all, 4000).unwrap(), "0:00 Start\r\n2:15 Boss\r\n2:25 Won\r\n1:01:01 Late");
        // One at the very start gives that chapter its name; the last one is too short.
        let all = [(4, "Hello"), (99, "No"), (100, "Go"), (459, "Then"), (561, "End")];
        assert_eq!(with(&all, 65).unwrap(), "0:00 Hello\r\n0:10 Go\r\n0:45 Then");
        assert!(with(&[(4, "Hello"), (100, "Go")], 65).is_err() && with(&[(100, "Go"), (561, "End")], 65).is_err());
    }

    #[test]
    fn dates_are_short() {
        let now = {
            let t = unsafe { GetSystemTimeAsFileTime() };
            (t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64
        };
        let day = 86_400 * SEC as u64;
        assert!(when(now, now).starts_with("Today "));
        assert!(when(now - day, now).starts_with("Yesterday "));
        assert_eq!(when(now - 800 * day, now).split(' ').count(), 3);
        assert_eq!((moment(0), moment(64 * SEC + SEC / 5), moment(3700 * SEC)), ("0:00.0".into(), "1:04.2".into(), "1:01:40.0".into()));
    }
}
