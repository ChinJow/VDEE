//! What there is to see at every moment: where the screen lies and how far it is zoomed, the mouse and its marks, and
//! the things on top. For each picture of the video that is a short list of rectangles; the rest is up to the graphics
//! card. The recording and the preview on the Studio page both ask here, so they cannot differ.

use crate::app::Target;
use crate::gfx::{Gfx, Glide, Rect, ease_out, rect};
use crate::props::{self, Atlas, Pointers, Prop, Sprite};
use crate::reel::{LARGEST, Reel};
use crate::ring::SEC;
use crate::senses::{self, Ear, Mouse};
use crate::stage::{Pictures, Quad, colour};
use crate::studio::{Back, Item, Kind, Look, Mark, Scene, Thing, Zoom};
use crate::video::{Gpu, around};
use crate::web::{Page, address};
use std::mem::take;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::Media::MediaFoundation::MF_E_NOT_FOUND;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::core::Result;

/// How long the ring of a click takes, and how long a click keeps the picture zoomed in.
const RING: i64 = SEC * 45 / 100;
const LINGER: i64 = SEC * 5 / 2;
/// A pointer that rests disappears after this long; so do the keys of the last shortcut.
const REST: i64 = SEC * 2;

/// What the person in front of the screen is doing.
#[derive(Clone, Copy, Default, Debug)]
pub struct Now {
    pub t: i64,
    /// Its place is measured from the left top corner of what is recorded.
    pub mouse: Mouse,
    pub keys: [u64; 4],
    /// Number of keys pressed so far.
    pub pressed: u32,
    /// How loud the microphone is, 0 to 1.
    pub level: f32,
}

struct Piece {
    thing: Thing,
    prop: Prop,
    /// Width and height in sizes, see `Item::size`.
    shape: (f32, f32),
    /// The size its drawings were made for, and by how much they are enlarged now.
    made: f32,
    k: f32,
    /// The place it covers, measured like everything on the screen. It is a place on the whole screen, as in the
    /// preview, whatever is recorded of that. From then on it goes with a window that is moved.
    spot: Rect,
}

/// The places in a recorded window that were ever covered, and what each one is in the scene: x, y, size and height. So
/// they stay where they are in it, whatever scenes come and go, until the next recording.
pub type Spots = Arc<Mutex<Vec<([f32; 4], Rect)>>>;

impl Piece {
    /// Something that covers a place on the screen, or in a window what was there when it was covered first.
    fn area(thing: &Thing, target: Target, spots: &Spots) -> Piece {
        let (i, shape) = (&thing.item, (1.0, thing.item.tall));
        let measured = || {
            let whole = around(target)?;
            let r = thing.place((whole.w, whole.h), shape);
            Some(rect(r.x + whole.x, r.y + whole.y, r.w, r.h))
        };
        let spot = if let Target::Program(_) = target {
            let (mut spots, at) = (spots.lock().unwrap(), [i.x, i.y, i.size, i.tall]);
            let known = spots.iter().find(|s| s.0 == at).map(|s| s.1);
            known.or_else(|| measured().inspect(|&r| spots.push((at, r))))
        } else {
            measured()
        };
        Piece { thing: thing.clone(), prop: Prop::Area, shape, made: 1.0, k: 1.0, spot: spot.unwrap_or(EVERYWHERE) }
    }
}

/// Covers all of a window that is minimised, until it is back and the right place in it is known.
const EVERYWHERE: Rect = rect(-1e5, -1e5, 2e5, 2e5);

/// Something whose pictures come from elsewhere.
pub enum Live {
    Reel(Arc<Reel>),
    Page(Arc<Page>),
}

impl Live {
    /// `all`: everything in the scene.
    fn open(device: &ID3D11Device, thing: &Thing, all: &[Thing], wide: u32) -> std::result::Result<Live, String> {
        let i = &thing.item;
        let code = |e: windows::core::Error| format!("(code {:08X})", e.code().0);
        match thing.kind {
            Kind::Film if i.what.is_empty() => Err("No video file was chosen yet.".into()),
            Kind::Film => Reel::open(device, &i.what, true, wide).map(Live::Reel).map_err(|e| format!("Windows cannot play {} {}.", thing.title(), code(e))),
            Kind::Page if i.what.trim().is_empty() => Err("No address was entered yet.".into()),
            Kind::Page => {
                let size = (i.amount.clamp(100, 4096), ((i.amount as f32 * i.tall) as u32).clamp(20, 4096));
                // The same page in two sizes is opened twice.
                let same = all.iter().map(|t| (t.kind, &t.item)).filter(|(k, t)| *k == Kind::Page && t.style == i.style && address(&t.what) == address(&i.what));
                let nth = same.map(|(_, t)| (t.amount, t.tall)).position(|s| s == (i.amount, i.tall)).unwrap_or(0);
                Page::open(device, &i.what, nth, i.style == 1, size).map(Live::Page).map_err(|e| format!("Windows\u{2019} browser could not be started {}.", code(e)))
            }
            _ => Reel::open(device, &i.what, false, wide).map(Live::Reel).map_err(|e| match e.code() {
                MF_E_NOT_FOUND => "No camera was found. Is it plugged in?".into(),
                _ => format!("The camera cannot be used {}.", code(e)),
            }),
        }
    }

    /// The newest picture, its number and its size.
    fn picture(&self) -> Option<(ID3D11Texture2D, u32, (f32, f32))> {
        let (texture, version, size) = match self {
            Live::Reel(r) => r.picture().map(|(t, version)| (t, version, r.size()))?,
            Live::Page(p) => p.picture()?,
        };
        Some((texture, version, (size.0 as f32, size.1 as f32)))
    }

    /// Width and height in sizes, see `Item::size`.
    fn shape(&self, i: &Item) -> (f32, f32) {
        match self {
            Live::Page(_) => (1.0, i.tall),
            _ if i.style == 1 => (1.0, 1.0),
            Live::Reel(r) => (1.0, r.size().1 as f32 / r.size().0.max(1) as f32),
        }
    }
}

/// What has to be done before a changed scene looks right.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Left {
    Nothing,
    /// It can be seen, but in drawings made for another size.
    Sharper,
    Everything,
}

pub struct Show {
    look: Look,
    pieces: Vec<Piece>,
    /// What the scene covers that comes next. That cannot wait until the rest of it is ready.
    next: Vec<Piece>,
    spots: Spots,
    target: Target,
    pub pictures: Pictures,
    pointers: Pointers,
    /// Where the picture for the background is in the atlas.
    back: Option<Rect>,
    ear: Option<Ear>,
    listens: bool,
    /// The user wants a pointer in videos.
    cursor: bool,
    /// What is used of the captured picture. All other places on the screen are measured from its corner.
    part: Rect,
    screen: (f32, f32),
    video: (f32, f32),
    view: View,
    before: Now,
    /// Clicks whose rings are still to be seen: when, where on the screen, and whether with the right button.
    clicks: Vec<(i64, f32, f32, bool)>,
    /// When the mouse last did something, and how much of the pointer can be seen.
    moved: i64,
    seen: Glide,
    /// Until when a paw stays down at least.
    paws: [i64; 2],
    /// When a picture that comes from elsewhere last changed, and the numbers of all their pictures.
    stirred: i64,
    versions: [u32; LIVES],
    pub desk: Desk,
}

/// What only the preview on the Studio page needs.
#[derive(Default)]
pub struct Desk {
    /// Where each thing was on the video the last time.
    pub places: Vec<Rect>,
    /// Where the screen was on the video, and which part of it that is.
    pub lens: (Rect, Rect),
    /// Zoomed in or not, whatever the scene says.
    pub zoom: Option<bool>,
    /// Shows something even where a video has nothing to show at the moment.
    pub sample: bool,
}

/// What could not be shown: the number of the thing among those that are switched on, if it is one, and why.
pub type Trouble = Vec<(Option<usize>, String)>;

/// A show that is being made on a thread of its own: that takes longer than one picture may.
pub type Making = Receiver<Result<(Show, Trouble)>>;

pub struct Order {
    pub gpu: Gpu,
    pub scene: Arc<Scene>,
    pub target: Target,
    /// What is used of the captured picture.
    pub part: Rect,
    pub video: (u32, u32),
    /// Of the screen, 1.5 for 150 %.
    pub scale: f32,
    pub mic: String,
    /// The user wants a pointer in videos.
    pub cursor: bool,
    /// The same for all scenes of one recording.
    pub spots: Spots,
}

impl Order {
    /// `ready` is called when the show can be fetched.
    pub fn make(self, ready: impl FnOnce() + Send + 'static) -> Making {
        let (tell, coming) = channel();
        crate::engine::spawn("scene", move || {
            let _ = tell.send(Show::new(&self));
            ready();
        });
        coming
    }
}

// Made on one thread and then used on another, never on two at once.
unsafe impl Send for Show {}

/// The part of the screen that the video shows.
struct View {
    begun: bool,
    x: Glide,
    y: Glide,
    /// As a logarithm: every doubling takes as long.
    zoom: Glide,
    /// Zoomed in because of a click until then.
    until: i64,
}

impl Show {
    /// Prepares everything that can be seen in this scene. What did not work out is left away and told in the second
    /// result.
    pub fn new(order: &Order) -> Result<(Show, Trouble)> {
        let Order { gpu, scene, target, part, video, scale, mic, cursor, spots } = order;
        // First, as a camera may take a moment to answer, and the window may be moved meanwhile.
        for thing in scene.things.iter().filter(|t| t.item.on && t.on_screen()) {
            Piece::area(thing, *target, spots);
        }
        let (device, part, video) = (&gpu.device, *part, (video.0 as f32, video.1 as f32));
        let (gfx, wic) = (Gfx::new()?, props::wic()?);
        let (mut atlas, mut trouble) = (Atlas::new(video), vec![]);
        let pointers = Pointers::new(&mut atlas, *scale);
        let (mut pieces, mut lives) = (vec![], 0);
        for thing in scene.things.iter().filter(|t| t.item.on) {
            if thing.on_screen() {
                pieces.push(Piece::area(thing, *target, spots));
                continue;
            }
            let made = size(thing, video);
            let made_of = match thing.kind {
                Kind::Camera | Kind::Film | Kind::Page if lives == LIVES => Err(format!("A scene can only have {LIVES} cameras, videos and web pages.")),
                Kind::Camera | Kind::Film | Kind::Page => {
                    let wide = match thing.kind {
                        // Somebody may enlarge it later, and it is only opened once.
                        Kind::Film => video.0.max(video.1),
                        // It goes on when the scene changes, and may be larger there.
                        Kind::Camera => LARGEST.load(Relaxed) as f32 / 1000.0 * video.0.min(video.1),
                        _ => 0.0,
                    };
                    Live::open(device, thing, &scene.things, made.max(wide) as u32).map(|l| {
                        lives += 1;
                        let shape = l.shape(&thing.item);
                        (Prop::Live(lives - 1, l), shape)
                    })
                }
                _ => props::make(thing, made, &gfx, &wic, &mut atlas),
            };
            let (prop, shape) = made_of.unwrap_or_else(|why| {
                trouble.push((Some(pieces.len()), why));
                (Prop::Area, (1.0, 1.0))
            });
            pieces.push(Piece { thing: thing.clone(), prop, shape, made, k: 1.0, spot: Rect::default() });
        }
        let look = scene.look.clone();
        let mut back = None;
        if look.back == Back::Picture {
            match props::backdrop(&look.back_file, video, &wic, &mut atlas) {
                Ok(from) => back = Some(from),
                Err(why) => trouble.push((None, why)),
            }
        }
        if take(&mut atlas.full) {
            trouble.push((None, "There is too much in this scene, so some of it is missing.".into()));
        }
        let picture = atlas.paint(&gfx, &wic, |size, pixels| props::upload(device, size, pixels))?;
        let any = |kinds: &[Kind]| pieces.iter().any(|p| kinds.contains(&p.thing.kind));
        let ear = any(&[Kind::Talker]).then(|| Ear::new(mic));
        if ear.as_ref().is_some_and(Ear::missing) {
            trouble.push((None, "There is no microphone for the talking face.".into()));
        }
        let show = Show {
            listens: any(&[Kind::Cat, Kind::Keys, Kind::Shortcuts]),
            look,
            pieces,
            next: vec![],
            spots: spots.clone(),
            target: *target,
            pictures: Pictures { atlas: Some(picture), ..Default::default() },
            pointers,
            back,
            ear,
            cursor: *cursor,
            part,
            screen: (part.w, part.h),
            video,
            view: View { begun: false, x: Glide::at(0.0), y: Glide::at(0.0), zoom: Glide::at(0.0), until: 0 },
            before: Now::default(),
            clicks: vec![],
            moved: 0,
            seen: Glide::at(1.0),
            paws: [0; 2],
            stirred: 0,
            versions: [0; LIVES],
            desk: Desk::default(),
        };
        Ok((show, trouble))
    }

    /// Takes over whatever does not need other drawings: places, sizes, how the mouse looks. What the scene covers is
    /// covered from now on in any case.
    pub fn follow(&mut self, scene: &Scene) -> Left {
        self.cover(scene);
        let on = || scene.things.iter().filter(|t| t.item.on);
        let back = |l: &Look| (l.back == Back::Picture).then(|| l.back_file.clone());
        if on().count() != self.pieces.len() || !on().zip(&self.pieces).all(|(t, p)| drawn(t) == drawn(&p.thing)) || back(&scene.look) != back(&self.look) {
            return Left::Everything;
        }
        self.look = scene.look.clone();
        let (mut left, mut areas) = (Left::Nothing, take(&mut self.next).into_iter());
        for (t, p) in on().zip(&mut self.pieces) {
            if t.on_screen() {
                areas.next().into_iter().for_each(|area| *p = area);
                continue;
            }
            p.thing = t.clone();
            p.k = size(t, self.video) / p.made;
            if p.k != 1.0 && !matches!(p.prop, Prop::Live(..)) {
                left = Left::Sharper;
            }
        }
        left
    }

    /// Covers what this scene covers as well, long before the rest of it is ready.
    pub fn cover(&mut self, scene: &Scene) {
        self.next = scene.things.iter().filter(|t| t.item.on && t.on_screen()).map(|t| Piece::area(t, self.target, &self.spots)).collect();
    }

    /// Finds out where the covered places are. In a window they stay where they are, see `Spots`.
    fn measure(&mut self) {
        for p in self.pieces.iter_mut().chain(&mut self.next).filter(|p| p.thing.on_screen()) {
            *p = Piece::area(&p.thing, self.target, &self.spots);
        }
    }

    /// Takes the place of `old` without a jump: zoom, rings and pointer go on from where they are.
    pub fn after(mut self, old: Show) -> Show {
        // Without this it does not know what the mouse did.
        if old.watches() {
            (self.view, self.before, self.clicks) = (old.view, old.before, old.clicks);
            (self.moved, self.seen, self.paws) = (old.moved, old.seen, old.paws);
        }
        self
    }

    /// Whatever the user did until now is not to be seen.
    pub fn anew(&mut self) {
        (self.view.begun, self.view.until) = (false, 0);
        self.clicks.clear();
    }

    /// Windows' own pointer has to stay out of the picture.
    pub fn own_pointer(&self) -> bool {
        self.look.own_pointer()
    }

    /// Something follows the mouse, the keys or the microphone.
    pub fn watches(&self) -> bool {
        self.own_pointer() || self.look.follow || self.listens || self.ear.is_some() || self.pieces.iter().any(|p| p.thing.kind == Kind::Mouse)
    }

    /// Something moves by itself in pictures that do not wait for us, or did so within the last second.
    pub fn lively(&self) -> bool {
        self.before.t - self.stirred < SEC && self.pieces.iter().any(|p| matches!(p.prop, Prop::Live(..)))
    }

    pub fn resize(&mut self, part: Rect) {
        (self.part, self.screen) = (part, (part.w, part.h));
        self.measure();
    }

    /// Asks Windows what is needed for this scene. `corner`: of what is recorded, on the desktop.
    pub fn sense(&self, t: i64, corner: (i32, i32)) -> Now {
        let mut mouse = senses::mouse();
        (mouse.x, mouse.y) = (mouse.x - corner.0, mouse.y - corner.1);
        let keys = if self.listens { senses::held() } else { [0; 4] };
        let level = self.ear.as_ref().map_or(0.0, Ear::level);
        Now { t, mouse, keys, pressed: senses::pressed(), level }
    }

    /// Writes into `out` what there is to see now.
    pub fn quads(&mut self, now: &Now, out: &mut Vec<Quad>) {
        out.clear();
        if self.pieces.iter().chain(&self.next).any(|p| p.spot == EVERYWHERE) {
            self.measure();
        }
        let before = std::mem::replace(&mut self.before, *now);
        let begun = std::mem::replace(&mut self.view.begun, true);
        let dt = if begun { ((now.t - before.t) as f32 / SEC as f32).clamp(0.0, 0.1) } else { 0.0 };
        let (mx, my) = (now.mouse.x as f32, now.mouse.y as f32);
        let here = mx >= 0.0 && my >= 0.0 && mx < self.screen.0 && my < self.screen.1;
        // A click that was shorter than a picture is held for this one.
        let clicked = if begun { now.mouse.pressed(&before.mouse) } else { 0 };
        let mut held = *now;
        held.mouse.buttons |= clicked;
        let now = &held;
        let pressed = if here { clicked } else { 0 };
        if !begun || now.mouse != before.mouse {
            self.moved = now.t;
        }

        let (place, part, zoom) = self.view.look(&self.look, self.desk.zoom, now, begun, here.then_some(pressed), dt, self.screen, self.video);
        let k = place.w / part.w;
        let on_video = |x: f32, y: f32| (place.x + (x - part.x) * k, place.y + (y - part.y) * k);
        let least = self.video.0.min(self.video.1);
        let all = rect(0.0, 0.0, self.video.0, self.video.1);
        let corner = self.look.corners as f32 / 100.0 * 0.08 * place.w.min(place.h);
        // From here on in the captured picture.
        let of = |r: Rect| rect(r.x + self.part.x, r.y + self.part.y, r.w, r.h);
        let screen = Quad::screen(place, of(part)).round(corner);

        out.push(screen);
        if place != all || corner > 0.0 {
            let (a, b) = (colour(self.look.back_colour.0, 1.0), colour(self.look.back_to.0, 1.0));
            out.push(match (self.look.back, self.back) {
                (Back::Blend, _) => Quad::blend(all, a, b),
                // Darker, so that the screen stands out.
                (Back::Blur, _) => Quad::haze(all, of(cover(self.screen, self.video)), [0.62, 0.62, 0.62, 1.0]),
                (Back::Picture, Some(from)) => Quad::drawing(all, from, 1.0),
                _ => Quad::plain(all, a),
            });
            if self.look.shadow {
                let soft = least * 0.035;
                let r = rect(place.x, place.y + soft * 0.4, place.w, place.h);
                out.push(Quad { soft, ..Quad::plain(r, [0.0, 0.0, 0.0, 0.45]).round(corner) });
            }
        }
        out.push(screen);

        self.desk.lens = (place, part);
        self.desk.places.clear();
        self.desk.places.resize(self.pieces.len(), Rect::default());
        // What covers a place on the screen moves with it.
        for (n, p) in self.pieces.iter().chain(&self.next).enumerate().filter(|(_, p)| p.thing.on_screen()) {
            let (i, from) = (&p.thing.item, p.spot);
            let (x, y) = on_video(from.x, from.y);
            let r = rect(x, y, from.w * k, from.h * k);
            if let Some(place) = self.desk.places.get_mut(n) {
                *place = r;
            }
            let q = match p.thing.kind {
                Kind::Blur if i.style == 1 => Quad { extra: 16.0 + i.amount as f32 / 100.0 * 48.0, ..Quad::haze(r, of(from), [1.0; 4]) },
                Kind::Blur => Quad::haze(r, of(from), [1.0; 4]),
                _ => Quad::plain(r, colour(i.colour.0, 1.0)),
            };
            out.push(q.round(rounding(i, r)).on_screen());
        }

        self.mouse(now, pressed, here, dt, k, zoom, (place, corner), on_video, out);
        for i in 0..self.pieces.len() {
            self.piece(i, now, &before, begun, out);
        }
    }

    /// The marks of the mouse and the pointer itself.
    #[allow(clippy::too_many_arguments)]
    fn mouse(&mut self, now: &Now, pressed: u8, here: bool, dt: f32, k: f32, zoom: f32, (place, corner): (Rect, f32), on_video: impl Fn(f32, f32) -> (f32, f32), out: &mut Vec<Quad>) {
        let look = &self.look;
        if !look.own_pointer() {
            return;
        }
        let (mx, my) = (now.mouse.x as f32, now.mouse.y as f32);
        let r = 0.05 * self.video.0.min(self.video.1) * look.mark_size as f32 / 100.0 * zoom;
        let rests = look.pointer_rests && now.t - self.moved > REST;
        self.seen.to = if rests || !here || now.mouse.shape == 0 { 0.0 } else { 1.0 };
        self.seen.step(dt, 14.0);
        let seen = self.seen.now;
        let at = on_video(mx, my);
        let mark = |solid: f32| colour(look.mark_colour.0, solid * seen);
        if seen > 0.0 {
            match look.mark {
                Mark::Off => {}
                Mark::Glow => out.push(Quad { soft: r * 0.45, ..Quad::circle(at, r * 0.8, mark(0.5)) }.on_screen()),
                Mark::Ring => out.push(Quad { width: r * 0.14, ..Quad::circle(at, r, mark(0.95)) }.on_screen()),
                Mark::Spotlight => out.push(Quad::spotlight(place, at, r * 2.4, r * 0.8, [0.0, 0.0, 0.0, 0.6 * seen]).round(corner)),
            }
        }
        if look.clicks {
            for (bit, right) in [(senses::LEFT, false), (senses::RIGHT, true)] {
                if pressed & bit != 0 {
                    self.clicks.push((now.t, mx, my, right));
                }
            }
            self.clicks.retain(|c| now.t - c.0 < RING);
            for &(from, x, y, right) in &self.clicks {
                let age = (now.t - from) as f32 / RING as f32;
                let (far, left) = (r * (0.45 + 1.15 * ease_out(age)), 1.0 - age);
                let ring = |far: f32| Quad { width: r * 0.17 * (0.4 + 0.6 * left), ..Quad::circle(on_video(x, y), far, colour(look.mark_colour.0, left)) }.on_screen();
                out.push(ring(far));
                if right {
                    out.push(ring(far * 0.6));
                }
            }
        }
        if seen > 0.0
            && self.cursor
            && let Some(atlas) = &self.pictures.atlas
            && now.mouse.shape != 0
            && let Some(p) = self.pointers.find(now.mouse.shape, atlas)
        {
            let side = p.size * look.pointer as f32 / 100.0 * k;
            let r = rect(at.0 - p.hot.0 * side, at.1 - p.hot.1 * side, side, side);
            // Many shapes share one place in the atlas.
            out.push(Quad { version: now.mouse.shape as u32, ..Quad::drawing(r, p.from, seen) }.on_screen());
        }
    }

    fn piece(&mut self, n: usize, now: &Now, before: &Now, begun: bool, out: &mut Vec<Quad>) {
        let Piece { thing, prop, shape, made, k, .. } = &mut self.pieces[n];
        let k = *k;
        let i = &thing.item;
        // Not every camera has answered yet, and some films change their size on the way.
        if let Prop::Live(_, live) = prop {
            *shape = live.shape(i);
        }
        let (mut at, solid) = ((i.x * self.video.0, i.y * self.video.1), i.solid as f32 / 100.0);
        let (w, h) = (*made * k * shape.0, *made * k * shape.1);
        let around = |w: f32, h: f32| rect(at.0 - w / 2.0, at.1 - h / 2.0, w, h);
        if !thing.on_screen() {
            self.desk.places[n] = around(w, h);
        }
        let mut put = |at: (f32, f32), s: &Sprite, solid: f32| {
            let (mut to, mut from) = (rect((at.0 + s.at.x * k).round(), (at.1 + s.at.y * k).round(), s.at.w * k, s.at.h * k), s.from);
            if i.flip && !matches!(thing.kind, Kind::Clock | Kind::Shortcuts) {
                to.x = (at.0 - (s.at.x + s.at.w) * k).round();
                from = rect(from.x + from.w, from.y, -from.w, from.h);
            }
            out.push(Quad::drawing(to, from, solid).round(rounding(i, to)));
        };
        match prop {
            Prop::Still(s) => put(at, s, solid),
            Prop::Moving { frames, all } => {
                let t = now.t.rem_euclid(*all);
                put(at, &frames[frames.partition_point(|f| f.1 <= t).min(frames.len() - 1)].0, solid);
            }
            Prop::Cat(poses) => {
                let mut down = [false; 2];
                senses::each(now.keys).filter(|&k| k != SPACE).for_each(|k| down[!left_hand(k) as usize] = true);
                // Pressed and let go again between two pictures, and every second time the space bar.
                let new = if begun { now.pressed.wrapping_sub(before.pressed).min(16) } else { 0 };
                for n in (1..=new).map(|n| now.pressed.wrapping_sub(n)) {
                    let key = senses::latest(n);
                    let right = if key == SPACE { n & 1 == 1 } else { !left_hand(key) };
                    self.paws[right as usize] = now.t + SEC * 7 / 100;
                }
                let left = down[0] || now.t < self.paws[0];
                // The other hand is on the mouse.
                let right = down[1] || now.t < self.paws[1] || now.mouse.buttons != 0;
                let (left, right) = if i.flip { (right, left) } else { (left, right) };
                put(at, &poses[left as usize | (right as usize) << 1], solid);
            }
            Prop::Keys { up, down } => {
                put(at, up, solid);
                down.iter().filter(|(key, _)| senses::is_held(&now.keys, *key)).for_each(|(_, s)| put(at, s, solid));
            }
            Prop::Mouse(looks) => put(at, &looks[now.mouse.buttons as usize & 7], solid),
            Prop::Shortcuts { caps, gap, shown, at: since, seen } => {
                if !begun {
                    (*seen, *since) = (now.pressed, i64::MIN / 2);
                }
                let held = |k: VIRTUAL_KEY| senses::is_held(&now.keys, k.0 as u8);
                for n in (1..=now.pressed.wrapping_sub(*seen).min(16)).rev() {
                    let key = senses::latest(now.pressed.wrapping_sub(n));
                    if senses::is_modifier(key) {
                        continue;
                    }
                    let typing = senses::is_held(&now.keys, senses::ALT_GR);
                    let combined = !typing && (held(VK_CONTROL) || held(VK_MENU) || held(VK_LWIN));
                    let everything = i.style == 1;
                    if !(combined || everything || tells(key)) {
                        continue;
                    }
                    // Words that are typed go on, anything else begins anew.
                    if combined || !everything || now.t - *since > REST || shown.len() >= 12 {
                        shown.clear();
                    }
                    if combined || tells(key) {
                        let mods = [(VK_CONTROL, VK_LCONTROL), (VK_MENU, VK_LMENU), (VK_SHIFT, VK_LSHIFT), (VK_LWIN, VK_LWIN)];
                        shown.clear();
                        shown.extend(mods.iter().filter(|m| held(m.0)).map(|m| m.1.0 as u8));
                    }
                    shown.push(key);
                    *since = now.t;
                }
                *seen = now.pressed;
                let mut left = REST - (now.t - *since);
                if self.desk.sample && left <= 0 {
                    (*shown, left) = (vec![VK_LCONTROL.0 as u8, b'S'], REST);
                }
                if left > 0 {
                    let solid = solid * (left as f32 / (SEC / 4) as f32).min(1.0);
                    let sprites: Vec<_> = shown.iter().filter_map(|k| caps.iter().find(|c| c.0 == *k)).map(|c| c.1).collect();
                    let wide = (sprites.iter().map(|s| s.at.w).sum::<f32>() + *gap * sprites.len().saturating_sub(1) as f32) * k;
                    let mut x = at.0 - wide / 2.0;
                    for s in sprites {
                        put((x + s.at.w * k / 2.0, at.1), &s, solid);
                        x += (s.at.w + *gap) * k;
                    }
                }
            }
            Prop::Digits { glyphs, label, high, plate } => {
                let text = match thing.kind {
                    Kind::Clock => {
                        let t = unsafe { GetLocalTime() };
                        if i.flip { format!("{:02}:{:02}:{:02}", t.wHour, t.wMinute, t.wSecond) } else { format!("{:02}:{:02}", t.wHour, t.wMinute) }
                    }
                    Kind::Timer => {
                        let s = senses::recorded(now.t) / SEC;
                        if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
                    }
                    _ => i.amount.to_string(),
                };
                let chars = text.bytes().map(|b| if b == b':' { 10 } else { (b - b'0') as usize });
                let all: Vec<_> = label.iter().chain(chars.map(|n| &glyphs[n])).collect();
                let (wide, high) = (all.iter().map(|s| s.1).sum::<f32>() * k, *high * k);
                self.desk.places[n] = around(wide, high);
                if let Some(plate) = plate {
                    let (w, h) = (wide + high * 0.7, high * 1.2);
                    let r = rect((at.0 - w / 2.0).round(), (at.1 - h / 2.0).round(), w.round(), h.round());
                    self.desk.places[n] = r;
                    out.push(Quad::plain(r, [plate[0], plate[1], plate[2], plate[3] * solid]).round(high * 0.3));
                }
                let mut x = at.0 - wide / 2.0;
                for (s, room) in all {
                    let to = rect((x + s.at.x * k).round(), (at.1 + s.at.y * k).round(), s.at.w * k, s.at.h * k);
                    out.push(Quad::drawing(to, s.from, solid));
                    x += room * k;
                }
            }
            Prop::Talker { faces, open_until } => {
                // From -15 to -55 dB, by how good its ears should be.
                if now.level > 10f32.powf(-(15.0 + 0.4 * i.amount as f32) / 20.0) {
                    *open_until = now.t + SEC * 12 / 100;
                }
                let open = now.t < *open_until;
                let blink = faces.len() > 2 && now.t / (SEC / 100) % 370 < 13;
                if let Some(s) = faces.get(open as usize + 2 * blink as usize) {
                    at.1 -= if open { s.at.h * k * 0.025 } else { 0.0 };
                    put(at, s, solid);
                }
            }
            Prop::Live(n, live) => {
                let Some((texture, version, all)) = live.picture() else { return };
                self.pictures.live[*n] = Some(texture);
                if std::mem::replace(&mut self.versions[*n], version) != version {
                    self.stirred = now.t;
                }
                let to = around(w, h);
                let mut from = cover(all, *shape);
                if i.flip {
                    from = rect(from.x + from.w, from.y, -from.w, from.h);
                }
                let whole = matches!(live, Live::Reel(_));
                let corner = if whole && i.style == 1 { w / 2.0 } else { rounding(i, to) };
                let mut green = colour(i.colour.0, 0.0);
                green[3] = if whole { i.amount as f32 / 200.0 } else { 0.0 };
                out.push(Quad::live(to, *n, version, from, whole, green, solid).round(corner));
            }
            Prop::Area => {}
        }
    }
}

const SPACE: u8 = VK_SPACE.0 as u8;

/// Keys that say something on their own and never belong to a word.
fn tells(key: u8) -> bool {
    matches!(VIRTUAL_KEY(key as u16), VK_ESCAPE | VK_TAB | VK_RETURN | VK_DELETE | VK_INSERT | VK_HOME | VK_END | VK_PRIOR | VK_NEXT | VK_SNAPSHOT)
        || (VK_LEFT.0..=VK_DOWN.0).contains(&(key as u16))
        || (VK_F1.0..=VK_F24.0).contains(&(key as u16))
}

fn left_hand(key: u8) -> bool {
    b"`12345QWERTASDFGZXCVB".contains(&key)
        || (VK_F1.0..=VK_F5.0).contains(&(key as u16))
        || matches!(VIRTUAL_KEY(key as u16), VK_ESCAPE | VK_TAB | VK_CAPITAL | VK_OEM_3 | VK_LSHIFT | VK_LCONTROL | VK_LMENU | VK_LWIN)
}

/// Pixels of one size, see `Item::size`.
fn size(t: &Thing, video: (f32, f32)) -> f32 {
    (t.item.size * video.0.min(video.1)).max(4.0).round()
}

/// Only what the drawings of a thing depend on, apart from its size.
fn drawn(t: &Thing) -> Thing {
    let i = &t.item;
    let words = Item { style: i.style, what: i.what.clone(), other: i.other.clone(), ..Item::default() };
    let item = match t.kind {
        Kind::Blur | Kind::Cover => Item::default(),
        Kind::Camera | Kind::Film => Item { what: i.what.clone(), ..Item::default() },
        Kind::Page => Item { tall: i.tall, amount: i.amount, ..words },
        _ => Item { colour: i.colour, accent: i.accent, ..words },
    };
    Thing { kind: t.kind, item }
}

fn rounding(i: &Item, r: Rect) -> f32 {
    i.round as f32 / 200.0 * r.w.abs().min(r.h)
}

/// So many a scene can have next to the atlas. The shader takes one more: what the user draws, see `video::Sketch`.
pub const LIVES: usize = 5;

/// The largest part of a picture that has the shape of `to`, from its middle.
fn cover(from: (f32, f32), to: (f32, f32)) -> Rect {
    let k = (from.0 / to.0).min(from.1 / to.1);
    let (w, h) = (to.0 * k, to.1 * k);
    rect((from.0 - w) / 2.0, (from.1 - h) / 2.0, w, h)
}

impl View {
    /// Moves on by `dt` seconds. Where the screen lies on the video, which part of it that is, and how far it is zoomed in.
    /// `pressed`: mouse buttons that just went down, if the mouse is on this screen. `forced`: see `Desk::zoom`.
    #[allow(clippy::too_many_arguments)]
    fn look(&mut self, look: &Look, forced: Option<bool>, now: &Now, begun: bool, pressed: Option<u8>, dt: f32, screen: (f32, f32), video: (f32, f32)) -> (Rect, Rect, f32) {
        let (mx, my) = (now.mouse.x as f32, now.mouse.y as f32);
        let was = self.zoom.to > 0.0;
        let zoomed = match look.zoom {
            _ if forced.is_some() => forced == Some(true),
            Zoom::Off => false,
            Zoom::Switch | Zoom::Hold => senses::zoomed(),
            Zoom::Click => {
                if pressed.is_some_and(|p| p != 0) || (pressed.is_some() && was && now.mouse.buttons != 0) {
                    self.until = now.t + LINGER;
                }
                now.t < self.until
            }
        };
        self.zoom.to = if zoomed { (look.zoom_by as f32 / 100.0).ln() } else { 0.0 };
        if !begun {
            let (x, y) = if pressed.is_some() { (mx, my) } else { (screen.0 / 2.0, screen.1 / 2.0) };
            (self.x, self.y, self.zoom.now) = (Glide::at(x), Glide::at(y), self.zoom.to);
        }
        let (_, all) = look.frame(screen, video, (self.x.now, self.y.now));
        if pressed.is_some() {
            let zoom = self.zoom.to.exp();
            for (to, m, part, whole) in [(&mut self.x, mx, all.w, screen.0), (&mut self.y, my, all.h, screen.1)] {
                if zoomed && !was {
                    to.to = m;
                    // Everything was to be seen, so nothing jumps.
                    if part > whole - 0.5 && self.zoom.now == 0.0 {
                        to.now = m;
                    }
                }
                // The view stays where it is as long as the mouse is in the inner half of it.
                let free = part / zoom / 4.0;
                to.to = to.to.clamp(m - free, m + free);
                // Where it cannot go it does not have to come back from.
                let half = part / zoom / 2.0;
                to.to = to.to.clamp(half.min(whole / 2.0), (whole - half).max(whole / 2.0));
            }
        }
        self.x.step(dt, 8.0);
        self.y.step(dt, 8.0);
        self.zoom.step(dt, 7.0);
        let zoom = self.zoom.now.exp();
        let (place, all) = look.frame(screen, video, (self.x.now, self.y.now));
        let (w, h) = (all.w / zoom, all.h / zoom);
        let x = (self.x.now - w / 2.0).clamp(0.0, (screen.0 - w).max(0.0));
        let y = (self.y.now - h / 2.0).clamp(0.0, (screen.1 - h).max(0.0));
        (place, rect(x, y, w, h), zoom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_covered_stays_covered_wherever_it_is_by_now() {
        let (thing, spots) = (Thing::new(Kind::Cover, (1920, 1080)), Spots::default());
        let spot = |change: fn(&mut Thing)| {
            let mut t = thing.clone();
            change(&mut t);
            Piece::area(&t, Target::Program(0), &spots).spot
        };
        let there = rect(-300.0, 20.0, 400.0, 100.0);
        assert_ne!(spot(|_| ()), there);
        spots.lock().unwrap()[0].1 = there; // the window was moved
        assert_ne!(spot(|t| t.item.x = 0.1), there);
        assert_ne!(spot(|t| t.item.tall *= 2.0), there);
        assert_eq!(spot(|t| t.item.colour.0 = 0x123456), there);
        assert_eq!(spot(|t| t.kind = Kind::Blur), there);
    }
}
