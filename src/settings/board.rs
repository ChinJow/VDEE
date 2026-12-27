//! The Studio page: the live preview with everything that lies on the video, the lists below it, and on the right the
//! settings of whatever is chosen.

use super::*;
use crate::desk::{Desk, HANDLE, Seen, Still, handles};
use crate::ring::SEC;
use crate::studio::*;
use crate::{reel, video};
use std::borrow::Cow;
use std::sync::Arc;

/// Height of a row in the lists.
const ROW: f32 = 34.0;
/// Width of the settings on the right, with the space around them.
const PANEL: f32 = 344.0;
/// The lists below the preview get at least this much.
const LISTS: f32 = 236.0;
/// A pulled thing sticks to edges and middle lines this near, in units of the page.
const STICK: f32 = 6.0;
/// The name of everything that belongs to the scene itself.
const ITSELF: &str = "Mouse, zoom, background";
/// So many steps back are kept.
const STEPS: usize = 50;

const PICTURES: (&str, &str) = ("Pictures", "*.png;*.jpg;*.jpeg;*.gif;*.webp;*.bmp;*.tif;*.tiff;*.heic;*.avif;*.ico");
const FILMS: (&str, &str) = ("Videos", "*.mp4;*.mov;*.m4v;*.mkv;*.webm;*.avi;*.wmv;*.3gp");

/// What the settings on the right are about.
#[derive(Clone, Copy, PartialEq, Default)]
enum Side {
    /// The scene itself.
    #[default]
    Scene,
    /// One of its things, by its number.
    Thing(usize),
    /// Everything that can be added.
    Add,
}

/// What the page remembers besides the scenes themselves.
#[derive(Default)]
pub struct Board {
    /// The page is open, and the window has its size.
    pub open: bool,
    desk: Option<Desk>,
    /// Where the preview is, in pixels of the window, and whether it is shown.
    placed: Option<([i32; 4], bool)>,
    seen: Seen,
    told: Option<Told>,
    side: Side,
    grip: Option<Grip>,
    /// The thing under the mouse, in the preview or in the list.
    hovered: Option<usize>,
    lines: [Option<f32>; 2],
    trial: i64,
    pub cursor: Option<PCWSTR>,
    /// Scenes and things.
    rolls: [Roll; 2],
    /// The field with a colour that is being typed, and what is in it so far.
    typed: (&'static str, String),
    /// Names and addresses of the cameras, and where the answer to that question comes from.
    cameras: Vec<(String, String)>,
    asked: Option<Receiver<Vec<(String, String)>>>,
    /// The scene and the side a file is being chosen for.
    picking: (u32, Side),
    /// The window is minimised: then the preview does not run.
    away: bool,
    pub steps: Steps,
    /// Wanted by the user: back (true) or forth.
    pub step: Option<bool>,
}

/// All scenes before each change, and which was in use; and what was taken back.
pub type Steps = [Vec<(Studio, u32)>; 2];

/// What the preview knows already.
struct Told {
    scene: Arc<Scene>,
    cfg: Config,
    marks: Marks,
}

/// Chosen and under the mouse, lines it sticks to, and until when to zoom in, see `desk::Wish`.
type Marks = (Option<usize>, Option<usize>, [Option<f32>; 2], i64);

/// A list with too many rows for its place.
struct Roll {
    area: Rect,
    at: Glide,
    depth: f32,
}

impl Default for Roll {
    fn default() -> Roll {
        Roll { area: Rect::default(), at: Glide::at(0.0), depth: 0.0 }
    }
}

/// Something in the preview that is being pulled. Pixels of the video.
struct Grip {
    thing: usize,
    /// The handle, as a share of the frame; the thing itself if there is none.
    handle: Option<(f32, f32)>,
    /// It can have any shape and lies on the screen, not on the video.
    free: bool,
    /// How everything was at the start.
    from: (f32, f32),
    place: Rect,
    item: Item,
}

/// How the screen lies on the video, see `desk::Seen`.
struct View {
    video: (f32, f32),
    screen: (f32, f32),
    lens: (Rect, Rect),
}

/// Something a button in a list does to its row.
#[derive(Clone, Copy)]
enum Act {
    To(usize),
    Copy,
    Delete,
    Hide,
}

impl Board {
    pub fn new(steps: Steps) -> Board {
        Board { steps, ..Board::default() }
    }

    /// The page opens. Our window must not be on the screen at this moment, see `desk`.
    pub fn enter(&mut self, win: &Window, cfg: &Config, studio: &Studio) {
        let still = Still::take();
        let scene = Arc::new(studio.scene(cfg.scene).clone());
        self.side = Side::of(&scene);
        self.desk = Desk::open(win, scene.clone(), cfg, still).ok();
        self.told = Some(Told { scene, cfg: cfg.clone(), marks: Marks::default() });
        self.open = true;
    }

    pub fn leave(&mut self) {
        // A dialog may still be open.
        *self = Board { picking: self.picking, ..Board::new(std::mem::take(&mut self.steps)) };
    }

    /// Asks the preview for news. True if the page shows something of them. `away`: the window is minimised.
    pub fn look(&mut self, away: bool) -> bool {
        let cameras = self.asked.as_ref().and_then(|a| a.try_recv().ok());
        let found = cameras.map(|c| self.cameras = c).is_some();
        let Some(desk) = &self.desk else { return found };
        if std::mem::replace(&mut self.away, away) != away {
            desk.want(|w| w.away = away);
        }
        let new = desk.seen();
        let news = (new.ready, new.video, &new.trouble) != (self.seen.ready, self.seen.video, &self.seen.trouble);
        self.seen = new;
        found | news
    }

    /// Somebody can see the preview.
    pub fn shows(&self) -> bool {
        self.seen.ready && !self.away
    }

    /// Another scene is in use now, and nobody clicked on it here. Nothing that is being pulled belongs to it.
    pub fn turned(&mut self, scene: &Scene) {
        (self.side, self.grip, self.rolls[1].at) = (Side::of(scene), None, Glide::at(0.0));
    }

    /// The chosen thing is a web page.
    pub fn page(&self, scene: &Scene) -> bool {
        self.chosen().and_then(|n| scene.things.get(n)).is_some_and(|t| t.kind == Kind::Page)
    }

    /// Tells the preview what changed on the page. `half`: the address of a page is still being typed. It is not
    /// opened before that is done: what is there so far may be somebody else's.
    pub fn show(&mut self, cfg: &Config, studio: &Studio, half: bool) {
        let mut scene = Cow::Borrowed(studio.scene(cfg.scene));
        if let (true, Some(n), Some(told)) = (half, self.chosen(), &self.told) {
            let known = told.scene.things.get(n).filter(|t| t.kind == Kind::Page).map(|t| t.item.what.clone());
            scene.to_mut().things[n].item.what = known.unwrap_or_default();
        }
        let shown = |n: Option<usize>| n.and_then(|n| scene.shown(n));
        let marks = (shown(self.chosen()), shown(self.hovered), self.lines, self.trial);
        let (Some(desk), Some(told)) = (&self.desk, &mut self.told) else { return };
        let same = *told.scene == *scene;
        if same && told.cfg == *cfg && told.marks == marks {
            return;
        }
        if !same {
            told.scene = Arc::new(scene.into_owned());
        }
        (told.cfg, told.marks) = (cfg.clone(), marks);
        desk.want(|w| {
            (w.scene, w.cfg) = (told.scene.clone(), told.cfg.clone());
            (w.chosen, w.hovered, w.lines, w.trial) = marks;
        });
    }

    /// A change is finished; this is how it was before, and which scene was in use.
    pub fn done(&mut self, before: Studio, scene: u32) {
        let [past, future] = &mut self.steps;
        if past.len() == STEPS {
            past.remove(0);
        }
        past.push((before, scene));
        future.clear();
    }

    /// One step back or forth from `now`. The scene in use stays in use as long as it is there.
    // ponytail: also takes back what a shortcut has counted since; keep the counters out of it if somebody misses that.
    pub fn go(&mut self, back: bool, now: &Studio, scene: u32) -> Option<(Studio, u32)> {
        let [past, future] = &mut self.steps;
        let (from, to) = if back { (past, future) } else { (future, past) };
        let (there, then) = from.pop()?;
        to.push((now.clone(), scene));
        let at = there.scenes.iter().position(|s| s == now.scene(scene)).map_or(then, |n| n as u32);
        Some((there, at))
    }

    /// A file was chosen in Windows' dialog. Meanwhile only a shortcut could change something: the scene in use.
    pub fn chose(&mut self, id: &str, path: PathBuf, studio: &mut Studio) {
        let (n, path) = (studio.at(self.picking.0), path.to_string_lossy().into_owned());
        let scene = &mut studio.scenes[n];
        match (id, self.picking.1) {
            ("back_file", _) => scene.look.back_file = path,
            (_, Side::Thing(n)) if n < scene.things.len() => {
                let i = &mut scene.things[n].item;
                *(if id == "other" { &mut i.other } else { &mut i.what }) = path;
            }
            _ => {}
        }
    }

    fn chosen(&self) -> Option<usize> {
        if let Side::Thing(n) = self.side { Some(n) } else { None }
    }

    /// Something is being pulled in the preview.
    pub fn pulls(&self) -> bool {
        self.grip.is_some()
    }

    /// The wheel was turned by `n`. False if no list is under the mouse.
    pub fn wheel(&mut self, n: f32, mouse: Option<(f32, f32)>) -> bool {
        let under = self.rolls.iter_mut().find(|r| mouse.is_some_and(|(x, y)| r.area.has(x, y)));
        under.map(|r| r.at.to = (r.at.to - n * 2.0 * ROW).clamp(0.0, r.depth)).is_some()
    }

    /// What is at a place on the video: the chosen thing with its handles, even if others cover it, or else the front one.
    /// `unit`: pixels of the video per unit of the page.
    fn hit(&self, scene: &Scene, (x, y): (f32, f32), unit: f32, chosen: Option<usize>) -> Option<(usize, Option<(f32, f32)>, Rect)> {
        let on = (0..scene.things.len()).filter(|&n| scene.things[n].item.on);
        let all: Vec<_> = on.zip(self.seen.places.iter().copied()).collect();
        let free = |n: usize| scene.things[n].on_screen();
        if let Some(&(n, r)) = all.iter().find(|a| Some(a.0) == chosen) {
            // Small things keep a middle to be moved by.
            let reach = (r.w.min(r.h) / 4.0).clamp(HANDLE * 0.5 * unit, HANDLE * unit);
            let near = |h: &(f32, f32)| (r.x + r.w * h.0 - x).abs() < reach && (r.y + r.h * h.1 - y).abs() < reach;
            if let Some(h) = handles(free(n)).find(near) {
                return Some((n, Some(h), r));
            }
            if r.has(x, y) {
                return Some((n, None, r));
            }
        }
        // What covers a place on the screen lies below everything else.
        let (low, high): (Vec<_>, Vec<_>) = all.into_iter().partition(|a| free(a.0));
        high.iter().rev().chain(low.iter().rev()).find(|a| a.1.has(x, y)).map(|&(n, r)| (n, None, r))
    }
}

impl Side {
    /// What to begin with.
    fn of(scene: &Scene) -> Side {
        if scene.things.is_empty() { Side::Add } else { Side::Scene }
    }
}

impl Grip {
    /// How the thing is when the mouse is at `to`, and the lines it sticks to. `near`: how close is close enough for that.
    fn pull(&self, to: (f32, f32), v: &View, near: f32) -> (Item, [Option<f32>; 2]) {
        let (mut item, mut lines, p, mut r) = (self.item.clone(), [None; 2], self.place, self.place);
        let (dx, dy) = (to.0 - self.from.0, to.1 - self.from.1);
        match self.handle {
            None => {
                (r.x, lines[0]) = stick(p.x + dx, p.w, v.video.0, near);
                (r.y, lines[1]) = stick(p.y + dy, p.h, v.video.1, near);
            }
            Some((hx, hy)) if self.free => {
                const LEAST: f32 = 8.0;
                let side = |h: f32, from: f32, long: f32, d: f32| match h {
                    0.0 => (from + d.min(long - LEAST), long - d.min(long - LEAST)),
                    1.0 => (from, (long + d).max(LEAST)),
                    _ => (from, long),
                };
                ((r.x, r.w), (r.y, r.h)) = (side(hx, p.x, p.w, dx), side(hy, p.y, p.h, dy));
            }
            // The shape stays, and so does the opposite corner.
            Some((hx, hy)) => {
                let k = ((p.w + dx * (2.0 * hx - 1.0)) / p.w).max((p.h + dy * (2.0 * hy - 1.0)) / p.h);
                item.size = (self.item.size * k).clamp(0.01, 5.0);
                let k = item.size / self.item.size;
                (r.w, r.h) = (p.w * k, p.h * k);
                (r.x, r.y) = (p.x + (p.w - r.w) * (1.0 - hx), p.y + (p.h - r.h) * (1.0 - hy));
            }
        }
        let (x, y) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
        if self.free {
            let (lens, part) = v.lens;
            let k = lens.w / part.w;
            item.size = (r.w / k / v.screen.0.min(v.screen.1)).clamp(0.01, 5.0);
            item.tall = (r.h / r.w).clamp(0.02, 20.0);
            (item.x, item.y) = ((part.x + (x - lens.x) / k) / v.screen.0, (part.y + (y - lens.y) / k) / v.screen.1);
        } else {
            item.x += (x - p.x - p.w / 2.0) / v.video.0;
            item.y += (y - p.y - p.h / 2.0) / v.video.1;
        }
        // The middle stays where it can be reached again.
        (item.x, item.y) = (item.x.clamp(0.0, 1.0), item.y.clamp(0.0, 1.0));
        (item, lines)
    }
}

/// Moves a stretch from `at`, `long` of `all`, to the edge or the middle that is `near` enough. And the line it is on then.
fn stick(at: f32, long: f32, all: f32, near: f32) -> (f32, Option<f32>) {
    let places = [(0.0, 0.0), ((all - long) / 2.0, all / 2.0), (all - long, all)];
    let best = places.into_iter().min_by(|a, b| (a.0 - at).abs().total_cmp(&(b.0 - at).abs())).unwrap();
    if (best.0 - at).abs() < near { (best.0, Some(best.1)) } else { (at, None) }
}

fn icon(kind: Kind) -> Icon {
    match kind {
        Kind::Cat => Icon::Cat,
        Kind::Keys => Icon::Keys,
        Kind::Shortcuts => Icon::Marker,
        Kind::Mouse => Icon::Mouse,
        Kind::Picture => Icon::Picture,
        Kind::Text => Icon::Text,
        Kind::Clock => Icon::Clock,
        Kind::Timer => Icon::Timer,
        Kind::Counter => Icon::Counter,
        Kind::Talker => Icon::Face,
        Kind::Camera => Icon::Camera,
        Kind::Film => Icon::Film,
        Kind::Page => Icon::Globe,
        Kind::Blur => Icon::Blur,
        Kind::Cover => Icon::Cover,
    }
}

// ---- preview and lists ----

impl Ui<'_> {
    /// Everything of the page but the settings on the right. Gives back where those go.
    pub(super) fn bench(&mut self, cfg: &mut Config, studio: &mut Studio) -> Rect {
        let r = self.view;
        // This part never scrolls, so nothing in it has to be brought into view.
        let reveal = std::mem::take(&mut self.s.reveal);
        self.switches(cfg);
        let panel = rect(r.x + r.w - PANEL, r.y, PANEL, r.h);
        let left = rect(r.x + 24.0, r.y + 4.0, r.w - PANEL - 40.0, r.h - 20.0);

        let n = studio.at(cfg.scene);
        let scene = &mut studio.scenes[n];
        if matches!(self.s.board.side, Side::Thing(n) if n >= scene.things.len()) {
            self.choose(Side::of(scene));
        }
        if self.c.is_none() {
            (self.s.board.hovered, self.s.board.cursor) = (None, None);
        }
        let video = if self.s.board.seen.ready { self.s.board.seen.video } else { self.picture(cfg) };
        let tall = (left.w * video.1 as f32 / video.0 as f32).min(left.h - LISTS - 16.0);
        self.preview(rect(left.x, left.y, left.w, tall), video, scene);

        let below = rect(left.x, left.y + tall + 16.0, left.w, left.h - tall - 16.0);
        let scenes = rect(below.x, below.y, (below.w * 0.36).min(220.0), below.h);
        self.scenes(scenes, cfg, studio);
        let n = studio.at(cfg.scene);
        let beside = scenes.w + 16.0;
        self.things(rect(below.x + beside, below.y, below.w - beside, below.h), &mut studio.scenes[n]);
        self.keys(video, &mut studio.scenes[n]);
        self.s.reveal = reveal;
        panel
    }

    /// Where the scenes are used, next to the buttons of the window.
    fn switches(&mut self, cfg: &mut Config) {
        let mut x = self.wide - 116.0;
        for (id, text, on) in [("studio_replay", "In replays", &mut cfg.studio_replay), ("studio", "In recordings", &mut cfg.studio)] {
            let w = self.gfx.measure(text, STRONG, 200.0).0;
            let area = rect(x - w - 54.0, 22.0, w + 54.0, 36.0);
            self.toggle(id, rect(x - 44.0, 28.0, 44.0, 24.0), area, on);
            self.text(text, rect(area.x, 28.0, w + 4.0, 24.0), STRONG, self.p.text);
            x = area.x - 24.0;
        }
    }

    fn choose(&mut self, side: Side) {
        if self.s.board.side != side {
            self.s.board.side = side;
            self.s.scroll = Glide::at(0.0);
            // The field that was typed in belonged to something else.
            if self.s.focus == self.s.writing {
                (self.s.focus, self.s.pause) = (None, None);
            }
            self.s.dirty = true;
        }
    }

    fn preview(&mut self, area: Rect, video: (u32, u32), scene: &mut Scene) {
        let (vw, vh) = (video.0 as f32, video.1 as f32);
        let px = |v: f32| (v * self.k).round();
        // Exactly the shape of the video, in whole pixels.
        let k = (area.w / vw).min(area.h / vh);
        let (w, h) = (px(vw * k), px(vh * k));
        let (x, y) = (px(area.x + area.w / 2.0) - (w / 2.0).floor(), px(area.y));
        let r = rect(x / self.k, y / self.k, w / self.k, h / self.k);
        self.draw(|c| {
            c.outline(r.inset(-1.0), 0.0, 1.0, self.ink(self.p.line));
            c.fill(r, 0.0, self.ink(self.p.back));
        });
        self.text("The preview starts\u{2026}", r, PLAIN.center(), self.p.muted);

        let ready = self.s.board.seen.ready;
        self.stop("stage", r, 0.0);
        let b = &mut self.s.board;
        if self.c.is_some() {
            let place = [x, y, x + w, y + h].map(|v| v as i32);
            if let Some(desk) = &b.desk
                && b.placed.replace((place, ready)) != Some((place, ready))
            {
                desk.pane.place(RECT { left: place[0], top: place[1], right: place[2], bottom: place[3] });
                desk.pane.show(ready);
            }
            return;
        }

        let unit = vw / r.w;
        let at = self.s.mouse.map(|(x, y)| ((x - r.x) * unit, (y - r.y) * unit));
        let over = ready && self.over(r);
        let hit = at.filter(|_| over).and_then(|at| self.s.board.hit(scene, at, unit, self.s.board.chosen()));
        let pressed = over && matches!(self.ev, Some(Input::Down(..)));
        // A click that moved nothing chooses what is in front.
        if self.clicked("stage", r)
            && let (Some(g), Some(at)) = (&self.s.board.grip, at)
            && scene.things.get(g.thing).is_some_and(|t| t.item == g.item)
            && let Some(front) = self.s.board.hit(scene, at, unit, None)
        {
            self.choose(Side::Thing(front.0));
        }
        if pressed {
            self.choose(hit.map_or(Side::Scene, |h| Side::Thing(h.0)));
            self.s.board.grip = hit.zip(at).map(|((thing, handle, place), from)| {
                let t = &scene.things[thing];
                Grip { thing, handle, free: t.on_screen(), from, place, item: t.item.clone() }
            });
        }
        let b = &mut self.s.board;
        if self.s.down != Some("stage") {
            (b.grip, b.lines) = (None, [None; 2]);
        }
        if let (Some(g), Some(at)) = (&b.grip, at)
            && let Some(t) = scene.things.get_mut(g.thing)
            // A click alone moves nothing.
            && (at != g.from || t.item != g.item)
        {
            let near = if held_mods() & CTRL == 0 { STICK * unit } else { 0.0 };
            (t.item, b.lines) = g.pull(at, &View { video: (vw, vh), screen: b.seen.screen, lens: b.seen.lens }, near);
        }
        // What is pulled keeps the cursor, wherever the mouse is.
        let under = b.grip.as_ref().map(|g| (g.thing, g.handle)).or(hit.filter(|_| self.s.down.is_none()).map(|h| (h.0, h.1)));
        b.hovered = under.map(|u| u.0);
        b.cursor = under.map(|(_, handle)| match handle {
            None => IDC_SIZEALL,
            Some((0.5, _)) => IDC_SIZENS,
            Some((_, 0.5)) => IDC_SIZEWE,
            Some((x, y)) => if x == y { IDC_SIZENWSE } else { IDC_SIZENESW },
        });
    }

    /// The frame of a list and its title. Gives back where the rows go.
    fn dock(&mut self, r: Rect, title: &str) -> Rect {
        self.draw(|c| c.fill(r, 10.0, self.ink(mix(self.p.surface, self.p.back, 0.7))));
        self.text(title, rect(r.x + 14.0, r.y + 8.0, r.w - 60.0, 24.0), LABEL, self.p.text);
        rect(r.x + 6.0, r.y + 38.0, r.w - 12.0, r.h - 44.0)
    }

    /// Walks through the rows of a list. `row` gets their numbers and places.
    fn list(&mut self, n: usize, area: Rect, rows: usize, mut row: impl FnMut(&mut Self, usize, Rect)) {
        let roll = &mut self.s.board.rolls[n];
        (roll.area, roll.depth) = (area, (rows as f32 * ROW - area.h).max(0.0));
        roll.at.to = roll.at.to.min(roll.depth);
        if self.c.is_some() {
            self.s.dirty |= glide(&mut roll.at, self.dt, 18.0, CLOSE_BY);
        }
        let (depth, now) = (roll.depth, (roll.at.now * self.k).round() / self.k);
        let at = self.at;
        self.at = at.filter(|&(x, y)| area.has(x, y));
        let mut all = |u: &mut Self| {
            for i in 0..rows {
                let r = rect(area.x, area.y + i as f32 * ROW - now, area.w, ROW);
                if r.y + ROW > area.y && r.y < area.y + area.h {
                    row(u, i, r);
                }
            }
        };
        match self.c {
            Some(c) => c.clipped(area, || all(self)),
            None => all(self),
        }
        self.at = at;
        if depth > 0.0 {
            let long = area.h * area.h / (area.h + depth);
            let bar = rect(area.x + area.w - 2.0, area.y + (area.h - long) * now / depth, 3.0, long);
            self.draw(|c| c.fill(bar, 1.5, self.ink(alpha(self.p.muted, 0.4))));
        }
    }

    /// Brings row `i` of a list into view.
    fn roll_to(&mut self, n: usize, i: usize) {
        let roll = &mut self.s.board.rolls[n];
        let (top, h) = (i as f32 * ROW, roll.area.h);
        roll.at.to = roll.at.to.max(top + ROW - h).min(top);
    }

    /// Back, sign and name of a row, and its small buttons from the right. What was clicked: `None` for the row itself.
    /// Pressing the mouse is enough for that.
    fn line(&mut self, id: &'static str, r: Rect, on: bool, faint: bool, icon: Icon, text: &str, buttons: &[(Icon, Act)]) -> Option<Option<Act>> {
        let h = self.hover(id, 1, r);
        let t = self.glide(id, 0, on as u8 as f32, 18.0);
        let p = self.p;
        self.draw(|c| {
            let back = rect(r.x, r.y + 1.0, r.w, r.h - 2.0);
            c.fill(back, 8.0, self.ink(alpha(p.raised, h * (1.0 - t))));
            if t > 0.0 {
                c.fill_blend(back, 8.0, self.ink(alpha(BLUE, 0.26 * t)), self.ink(alpha(LILAC, 0.26 * t)));
            }
        });
        let ink = if faint { mix(p.surface, p.muted, 0.6) } else { mix(p.muted, p.text, h.max(t)) };
        self.draw(|c| c.icon(icon, r.x + 19.0, r.y + ROW / 2.0, 17.0, 1.6, self.ink(ink)));
        let mut done = None;
        let mut x = r.x + r.w - 18.0;
        for (i, &(icon, act)) in buttons.iter().enumerate() {
            // In a small window the name is worth more than all of them.
            if i > 0 && x < r.x + 106.0 {
                break;
            }
            // The one for hiding always shows; the others come with the mouse.
            if matches!(act, Act::Hide) || on || self.over(r) {
                let y = r.y + ROW / 2.0;
                if self.round_button(name(format_args!("{id} {i}")), x, y, icon, 16.0, self.p.raised) {
                    done = Some(Some(act));
                }
            }
            x -= 30.0;
        }
        self.text(text, rect(r.x + 38.0, r.y, (x + 12.0 - r.x - 38.0).max(20.0), ROW), if on { STRONG } else { PLAIN }, ink);
        if matches!(self.ev, Some(Input::Down(..))) && self.over(r) {
            done = Some(None);
        }
        self.clicked(id, r);
        done
    }

    fn scenes(&mut self, r: Rect, cfg: &mut Config, studio: &mut Studio) {
        let rows = self.dock(r, "Scenes");
        let (now, count) = (studio.at(cfg.scene), studio.scenes.len());
        let mut to = now;
        if self.round_button("add scene", r.x + r.w - 22.0, r.y + 20.0, Icon::Plus, 17.0, self.p.raised) {
            let fresh = |n: &usize| studio.scenes.iter().all(|s| s.look.name != format!("Scene {n}"));
            let look = Look { name: format!("Scene {}", (1..).find(fresh).unwrap_or(0)), ..Look::default() };
            studio.scenes.push(Scene { look, things: vec![] });
            to = count;
        }
        self.stop("scenes", rows, 8.0);
        to = (to as i32 + self.arrows("scenes")).clamp(0, studio.scenes.len() as i32 - 1) as usize;
        let mut act = None;
        let buttons = [(Icon::Trash, Act::Delete), (Icon::Copy, Act::Copy)];
        self.list(0, rows, count, |u, i, r| {
            let id = name(format_args!("scene {i}"));
            let buttons = if count > 1 { &buttons[..] } else { &buttons[1..] };
            match u.line(id, r, i == now, false, Icon::Layers, &studio.scenes[i].look.name, buttons) {
                Some(None) => to = i,
                Some(Some(a)) => act = Some((i, a)),
                None => {}
            }
            if u.s.focus == Some(id) {
                u.s.focus = Some("scenes");
            }
        });
        match act {
            Some((i, Act::Copy)) => {
                let mut new = studio.scenes[i].clone();
                new.look.name += " copy";
                studio.scenes.insert(i + 1, new);
                to = i + 1;
            }
            Some((i, Act::Delete)) => {
                studio.scenes.remove(i);
                to = if now > i { now - 1 } else { now }.min(count - 2);
                self.choose(Side::of(&studio.scenes[to]));
            }
            _ => {}
        }
        if to != now {
            self.choose(Side::of(&studio.scenes[to]));
            self.roll_to(0, to);
            self.s.board.rolls[1].at = Glide::at(0.0);
        }
        // Only what the user did changes the setting: it may name a scene that is gone.
        if to != now || act.is_some() {
            cfg.scene = to as u32;
        }
    }

    /// Everything on the video, what is in front on top. The last row stands for the scene itself.
    fn things(&mut self, r: Rect, scene: &mut Scene) {
        // On a small screen the buttons need the place.
        let rows = self.dock(r, if r.w > 260.0 { "On the video" } else { "" });
        let count = scene.things.len();
        let b = &self.s.board;
        let (side, mut buttons) = (b.side, vec![(Icon::Redo, "redo", !b.steps[1].is_empty()), (Icon::Undo, "undo", !b.steps[0].is_empty())]);
        let mut x = r.x + r.w - 92.0;
        for (icon, id, there) in buttons.drain(..) {
            x -= 32.0;
            self.only_if(id, there, |u| {
                if u.round_button(id, x + 16.0, r.y + 20.0, icon, 16.0, u.p.raised) {
                    u.s.board.step = Some(id == "undo");
                }
            });
        }
        let add = rect(r.x + r.w - 84.0, r.y + 6.0, 76.0, 28.0);
        if self.button("add", add, "Add") {
            self.choose(Side::Add);
        }

        // Row 0 is the front, which is the end of the list.
        let row_of = |side: Side| match side {
            Side::Thing(n) => count - 1 - n,
            _ => count,
        };
        self.stop("things", rows, 8.0);
        match self.arrows("things") {
            0 => {}
            step => {
                let i = (row_of(side) as i32 + step).clamp(0, count as i32) as usize;
                self.choose(if i < count { Side::Thing(count - 1 - i) } else { Side::Scene });
                self.roll_to(1, i);
            }
        }
        let now = self.s.board.side;
        let mut act = None;
        self.list(1, rows, count + 1, |u, i, r| {
            let general = u.s.board.seen.trouble.iter().any(|t| t.0.is_none());
            if i == count {
                let icon = if general { Icon::Warning } else { Icon::Screen };
                if u.line("scene itself", r, now == Side::Scene, false, icon, ITSELF, &[]).is_some() {
                    u.choose(Side::Scene);
                    u.s.focus = Some("things");
                }
                return;
            }
            let n = count - 1 - i;
            let (id, t) = (name(format_args!("thing {n}")), &scene.things[n]);
            let bad = scene.shown(n).is_some_and(|n| u.s.board.seen.trouble.iter().any(|t| t.0 == Some(n)));
            let mut buttons = vec![
                (if t.item.on { Icon::Eye } else { Icon::EyeOff }, Act::Hide),
                (Icon::Trash, Act::Delete),
                (Icon::Copy, Act::Copy),
            ];
            if n > 0 {
                buttons.push((Icon::Down, Act::To(n - 1)));
            }
            if n + 1 < count {
                buttons.push((Icon::Up, Act::To(n + 1)));
            }
            match u.line(id, r, now == Side::Thing(n), !t.item.on, if bad { Icon::Warning } else { icon(t.kind) }, &t.title(), &buttons) {
                Some(None) => u.choose(Side::Thing(n)),
                Some(Some(a)) => act = Some((n, a)),
                None => {}
            }
            if u.s.focus == Some(id) {
                u.s.focus = Some("things");
            }
            if u.c.is_none() && u.over(r) {
                u.s.board.hovered = Some(n);
            }
            // A row that is held goes where the mouse is.
            if u.s.down == Some(id) && let Some((_, y)) = u.s.mouse {
                let to = (i as f32 + ((y - r.y) / ROW).floor()).clamp(0.0, count as f32 - 1.0) as usize;
                if to != i {
                    act = Some((n, Act::To(count - 1 - to)));
                    u.s.down = Some(name(format_args!("thing {}", count - 1 - to)));
                }
            }
        });
        if let Some((n, act)) = act {
            self.act(scene, n, act);
        }
    }

    fn act(&mut self, scene: &mut Scene, n: usize, act: Act) {
        let things = &mut scene.things;
        match act {
            Act::Hide => things[n].item.on ^= true,
            Act::To(to) => {
                let t = things.remove(n);
                things.insert(to, t);
                self.choose(Side::Thing(to));
            }
            Act::Copy => {
                let new = things[n].clone();
                self.add(scene, n + 1, new);
            }
            Act::Delete => {
                things.remove(n);
                self.choose(Side::of(scene));
            }
        }
    }

    /// Puts a thing into the list, and on the video next to its likes instead of exactly on them.
    fn add(&mut self, scene: &mut Scene, at: usize, mut new: Thing) {
        let (x, y) = (new.item.x, new.item.y);
        let aside = |v: f32, n: i32| v + if v > 0.5 { -0.03 } else { 0.03 } * n as f32;
        let free = |x: f32, y: f32| !scene.things.iter().any(|t| (t.item.x - x).abs().max((t.item.y - y).abs()) < 0.01);
        let n = (0..16).find(|&n| free(aside(x, n), aside(y, n))).unwrap_or(0);
        (new.item.x, new.item.y) = (aside(x, n), aside(y, n));
        scene.things.insert(at, new);
        self.choose(Side::Thing(at));
        self.roll_to(1, scene.things.len() - 1 - at);
    }

    /// Keys for what is chosen, while nobody types.
    fn keys(&mut self, video: (u32, u32), scene: &mut Scene) {
        let Some(Input::Key(key, mods)) = self.ev else { return };
        let focus = self.s.focus;
        if focus.is_some() && focus == self.s.writing || !self.live {
            return;
        }
        let (shift, ctrl) = (mods & SHIFT != 0, mods & (CTRL | ALT) == CTRL);
        let chosen = self.s.board.chosen();
        match (VIRTUAL_KEY(key as u16), chosen) {
            (VK_Z, _) if ctrl => self.s.board.step = Some(!shift),
            (VK_Y, _) if ctrl => self.s.board.step = Some(false),
            (VK_D, Some(n)) if ctrl => self.act(scene, n, Act::Copy),
            (VK_DELETE, Some(n)) => self.act(scene, n, Act::Delete),
            (VK_ESCAPE, _) => self.choose(Side::Scene),
            (VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN, Some(n)) if focus == Some("stage") => {
                let t = &mut scene.things[n];
                let (w, h) = if t.on_screen() { self.s.board.seen.screen } else { (video.0 as f32, video.1 as f32) };
                let d = if shift { 10.0 } else { 1.0 };
                let d = if key == VK_LEFT.0 as u32 || key == VK_UP.0 as u32 { -d } else { d };
                let (at, all) = if key == VK_LEFT.0 as u32 || key == VK_RIGHT.0 as u32 { (&mut t.item.x, w) } else { (&mut t.item.y, h) };
                *at = (*at + d / all.max(1.0)).clamp(0.0, 1.0);
                self.s.pause();
            }
            _ => return,
        }
        self.ev = None;
    }
}

// ---- settings on the right ----

const LOOKS: [(u32, &str); 3] = [(0, "Shadow"), (1, "Plate"), (2, "Outline")];
/// In percent of the shorter side of the video: for most things, and for words.
const SIZES: [u32; 100] = steps(2, 2);
const LETTERS: [u32; 40] = steps(1, 1);
const WIDTHS: [u32; 60] = steps(200, 40);
const HEIGHTS: [u32; 60] = steps(5, 5);
const ROOMS: [u32; 41] = steps(0, 1);
const SHARE: [u32; 21] = steps(0, 5);
const MARKS: [u32; 38] = steps(30, 10);
const POINTERS: [u32; 36] = steps(50, 10);
const ZOOMS: [u32; 16] = steps(125, 25);

fn percent(v: u32) -> String {
    format!("{v}%")
}

impl Ui<'_> {
    pub(super) fn panel(&mut self, cfg: &mut Config, studio: &mut Studio) {
        let (n, many) = (studio.at(cfg.scene), studio.scenes.len() > 1);
        let scene = &mut studio.scenes[n];
        self.draw(|c| c.line(self.view.x - 0.5, self.view.y, self.view.x - 0.5, self.view.y + self.view.h, 1.0, self.p.line));
        match self.s.board.side {
            Side::Add => self.tiles(self.picture(cfg), scene),
            Side::Thing(n) if n < scene.things.len() => self.thing(cfg, scene, n),
            _ => self.scene(cfg, &mut scene.look, many),
        }
    }

    fn title(&mut self, icon: Icon, text: &str) {
        self.draw(|c| c.icon(icon, self.x + 10.0, self.y + 12.0, 20.0, 1.6, self.ink(self.p.accent)));
        self.text(text, rect(self.x + 30.0, self.y, self.w - 30.0, 24.0), style(16.0, 600), self.p.text);
        self.y += 38.0;
    }

    /// The name of a few rows that belong together.
    fn group(&mut self, text: &str) {
        self.hairline(self.x, self.y + 2.0, self.w);
        self.text(text, rect(self.x, self.y + 12.0, self.w, 20.0), STRONG, self.p.muted);
        self.y += 42.0;
    }

    /// A few words with a sign in front.
    fn note(&mut self, icon: Icon, text: &str, ink: Color) {
        let w = self.w - 24.0;
        let h = self.gfx.measure(text, HINT, w).1;
        self.draw(|c| c.icon(icon, self.x + 8.0, self.y + 9.0, 16.0, 1.6, self.ink(ink)));
        self.text(text, rect(self.x + 24.0, self.y, w, h), HINT, ink);
        self.y += h + self.gap();
    }

    /// A few colours to click, and a field for any other.
    fn colour(&mut self, id: &'static str, label: &str, v: &mut Rgb) {
        const ALL: [u32; 11] = [0xFFFFFF, 0x111218, 0x8A90A6, 0xF2453F, 0xF4A95B, 0xFFD84A, 0x3CCB7F, 0x6FE3D6, 0x5E9BFA, 0xB18AF2, 0xFF7AB8];
        let hex = name(format_args!("{id} hex"));
        self.text(label, rect(self.x, self.y + 4.0, self.w - 100.0, 20.0), LABEL, self.p.text);
        let typed = std::mem::take(&mut self.s.board.typed);
        let mine = self.s.focus == Some(hex) && typed.0 == hex;
        let mut text = if mine { typed.1.clone() } else { v.show() };
        self.field(hex, rect(self.x + self.w - 92.0, self.y, 92.0, 28.0), &mut text, false, "");
        if let Some(new) = Rgb::read(&format!("#{}", text.trim().trim_start_matches('#'))) {
            *v = new;
        }
        // What is typed in one field says nothing about the next.
        self.s.board.typed = if self.s.focus == Some(hex) { (hex, text) } else if typed.0 == hex { Default::default() } else { typed };

        let row = rect(self.x, self.y + 34.0, self.w, 26.0);
        let (step, last) = (row.w / ALL.len() as f32, ALL.len() as i32 - 1);
        let now = ALL.iter().position(|&c| c == v.0);
        let keyed = matches!(self.ev, Some(Input::Key(..)));
        let mut to = now.map_or(-1, |n| n as i32);
        if self.press(id, row, row, 13.0) {
            to = match self.at {
                Some((x, _)) if !keyed => ((x - row.x) / step) as i32,
                _ => (to + 1) % (last + 1),
            };
        }
        to += self.arrows(id);
        if (0..=last).contains(&to) {
            *v = Rgb(ALL[to as usize]);
        }
        for (i, &c) in ALL.iter().enumerate() {
            let (x, y) = (row.x + step * (i as f32 + 0.5), row.y + 13.0);
            let h = self.hover(id, 10 + i as u8, rect(x - step / 2.0, row.y, step, row.h));
            let on = self.glide(id, 30 + i as u8, (c == v.0) as u8 as f32, 18.0);
            self.draw(|d| {
                d.circle(x, y, 9.0 + h, self.ink(rgb(c)));
                d.ring(x, y, 9.0 + h, 1.0, self.ink(alpha(self.p.muted, 0.4)));
                d.ring(x, y, 12.0, 2.0, self.ink(alpha(self.p.accent, on)));
            });
        }
        self.y = row.y + row.h + self.gap();
    }

    /// A file to choose. The button shows its name.
    fn file(&mut self, id: &'static str, label: &str, path: &mut String, kind: (&'static str, &'static str)) {
        let col = self.row(label, "", TALL);
        let there = !path.is_empty();
        let shown = Path::new(path.as_str()).file_name().map_or("Choose\u{2026}".into(), |n| n.to_string_lossy());
        if self.button(id, rect(col.x, col.y, col.w - if there { 40.0 } else { 0.0 }, TALL), &shown) {
            self.browse(id, path, kind);
        }
        if there && self.round_button(name(format_args!("clear {id}")), col.x + col.w - 16.0, col.y + TALL / 2.0, Icon::Close, 16.0, self.p.raised) {
            path.clear();
        }
    }

    fn browse(&mut self, id: &'static str, now: &str, kind: (&'static str, &'static str)) {
        let b = &mut self.s.board;
        b.picking = (b.told.as_ref().map_or(0, |t| t.cfg.scene), b.side);
        let folder = Path::new(now).parent().unwrap_or(Path::new("")).into();
        pick(self.s.win.hwnd, id, folder, Some(kind), self.s.folders.0.clone());
    }

    /// A share kept as 0..1 and shown in percent.
    fn share(&mut self, id: &'static str, label: &str, steps: &[u32], v: &mut f32) {
        let was = (*v * 100.0).round() as u32;
        let mut now = was;
        self.slider(id, label, "", steps, percent, &mut now);
        if now != was {
            *v = now as f32 / 100.0;
        }
    }

    /// A button for number `i` of a few things that belong together, two in a row.
    fn tile(&mut self, i: usize, icon: Icon, text: &'static str) -> bool {
        let w = (self.w - 8.0) / 2.0;
        let r = rect(self.x + (i % 2) as f32 * (w + 8.0), self.y + (i / 2) as f32 * 48.0, w, 40.0);
        // One of the pages is called "Video" as well.
        let id = name(format_args!("add {text}"));
        let hit = self.press(id, r, r, 10.0);
        let h = self.hover(id, 1, r);
        self.draw(|c| {
            c.fill(r, 10.0, self.ink(mix(self.p.raised, self.p.text, 0.08 * h)));
            c.icon(icon, r.x + 21.0, r.y + 20.0, 20.0, 1.6, self.ink(mix(self.p.accent, self.p.text, h)));
        });
        self.text(text, rect(r.x + 40.0, r.y, r.w - 44.0, r.h), PLAIN, self.p.text);
        hit
    }

    /// Everything that can be added.
    fn tiles(&mut self, video: (u32, u32), scene: &mut Scene) {
        const GROUPS: [(&str, &[Kind]); 5] = [
            ("For fun", &[Kind::Cat, Kind::Talker]),
            ("What you press", &[Kind::Keys, Kind::Shortcuts, Kind::Mouse]),
            ("Pictures and words", &[Kind::Picture, Kind::Text, Kind::Clock, Kind::Timer, Kind::Counter]),
            ("Live", &[Kind::Camera, Kind::Film, Kind::Page]),
            ("Keep something private", &[Kind::Blur, Kind::Cover]),
        ];
        self.title(Icon::Plus, "Add to the video");
        let head = |u: &mut Self, title| {
            u.text(title, rect(u.x, u.y, u.w, 20.0), STRONG, u.p.muted);
            u.y += 26.0;
        };
        // Every scene has these two already; they only have to be switched on.
        head(self, "Your mouse");
        let l = &mut scene.look;
        if self.tile(0, Icon::Pointer, "Highlight") {
            if l.mark == Mark::Off {
                (l.mark, l.clicks) = (Mark::Glow, true);
            }
            self.choose(Side::Scene);
        }
        if self.tile(1, Icon::Zoom, "Zoom") {
            if l.zoom == Zoom::Off {
                l.zoom = Zoom::Click;
            }
            self.choose(Side::Scene);
        }
        self.y += 54.0;
        for (title, kinds) in GROUPS {
            head(self, title);
            for (i, &kind) in kinds.iter().enumerate() {
                if self.tile(i, icon(kind), kind.name()) {
                    self.add(scene, scene.things.len(), Thing::new(kind, video));
                    match kind {
                        Kind::Picture => self.browse("what", "", PICTURES),
                        Kind::Film => self.browse("what", "", FILMS),
                        // Ready to be typed over.
                        Kind::Text | Kind::Page => {
                            self.s.focus_on("what");
                            self.s.edit.caret = usize::MAX;
                        }
                        _ => {}
                    }
                }
            }
            self.y += kinds.len().div_ceil(2) as f32 * 48.0 + 6.0;
        }
    }

    /// What cannot be shown, and why. `n`: the thing, or nothing for the rest of the scene.
    fn troubles(&mut self, n: Option<usize>) {
        let texts: Vec<_> = self.s.board.seen.trouble.iter().filter(|t| t.0 == n).map(|t| t.1.clone()).collect();
        for t in texts {
            self.note(Icon::Warning, &t, self.p.bad);
        }
    }

    fn thing(&mut self, cfg: &mut Config, scene: &mut Scene, n: usize) {
        let shown = scene.shown(n);
        let Thing { kind, item: i } = &mut scene.things[n];
        let kind = *kind;
        self.title(icon(kind), kind.name());
        if shown.is_some() {
            self.troubles(shown);
        }
        let secret = |u: &mut Self| u.note(Icon::Warning, "Shows everything you type. Take care with passwords.", u.p.bad);
        if matches!(kind, Kind::Cat | Kind::Keys | Kind::Shortcuts) {
            self.note(Icon::Info, "Windows does not tell which keys go to a program that runs as administrator.", self.p.muted);
        }
        match kind {
            Kind::Cat => {
                self.choice("style", "It plays", "", &[(0, "Bongos"), (1, "Keyboard")], &mut i.style);
                self.colour("colour", "Fur", &mut i.colour);
                self.colour("accent", if i.style == 1 { "Keyboard and headphones" } else { "Bongos and headphones" }, &mut i.accent);
            }
            Kind::Keys => {
                let own = i.style >= 4;
                self.choice("style", "Which keys", "", &[(0, "Game"), (1, "WASD"), (2, "Arrows"), (3, "All"), (4, "Own")], &mut i.style);
                if i.style == 4 && !own && i.what.is_empty() {
                    i.what = "Q W E R | A S D F".into();
                }
                self.fold("own keys", i.style >= 4, |u| {
                    let r = u.row("Your keys", "Names with spaces between them, like Q, Enter or PageUp. | begins a new row, Space:3 is three keys wide.", TALL);
                    u.field("what", r, &mut i.what, false, "Q W E R | A S D F");
                });
                match i.style {
                    2 => {}
                    3 => secret(self),
                    _ => self.note(Icon::Info, "These keys also light up while you type something.", self.p.muted),
                }
                self.colour("accent", "Pressed keys", &mut i.accent);
            }
            Kind::Shortcuts => {
                self.choice("style", "It shows", "", &[(0, "Shortcuts"), (1, "Everything typed")], &mut i.style);
                if i.style == 1 {
                    secret(self);
                }
                self.colour("accent", "Colour", &mut i.accent);
            }
            Kind::Mouse => self.colour("accent", "Pressed buttons", &mut i.accent),
            Kind::Picture => self.file("what", "Picture or GIF", &mut i.what, PICTURES),
            Kind::Text => {
                let r = self.row("Text", "Shift + Enter begins a new line.", TALL);
                self.field("what", r, &mut i.what, false, "Your text");
                self.words(i);
            }
            Kind::Clock => {
                self.switch("seconds", "With seconds", "", &mut i.flip);
                self.words(i);
            }
            Kind::Timer => self.words(i),
            Kind::Counter => {
                let r = self.row("What it counts", "", TALL);
                self.field("what", r, &mut i.what, false, "Nothing");
                let hint = match cfg.key_count.parts() {
                    p if p.is_empty() => "Set a shortcut for it on the Shortcuts page.".into(),
                    p => format!("{} adds one while you record.", p.join(" + ")),
                };
                let r = self.row("Number", &hint, TALL);
                self.text(&i.amount.to_string(), rect(r.x + 36.0, r.y, 88.0, r.h), STRONG.center(), self.p.text);
                if self.round_button("less", r.x + 18.0, r.y + 18.0, Icon::Minimize, 16.0, self.p.raised) {
                    i.amount = i.amount.saturating_sub(1);
                }
                if self.round_button("more", r.x + 142.0, r.y + 18.0, Icon::Plus, 16.0, self.p.raised) {
                    i.amount = i.amount.saturating_add(1);
                }
                if self.button("zero", rect(r.x + r.w - 104.0, r.y, 104.0, r.h), "Back to 0") {
                    i.amount = 0;
                }
                self.words(i);
            }
            Kind::Talker => {
                if !cfg.mic {
                    self.note(Icon::Info, "The mouth moves with your microphone, which is off right now.", self.p.muted);
                }
                self.switch("mic", "Microphone", "Your voice is in the video, too.", &mut cfg.mic);
                self.slider("ears", "Hears quiet voices", "", &SHARE, percent, &mut i.amount);
                self.file("what", "Own picture, mouth closed", &mut i.what, PICTURES);
                self.fold("open mouth", !i.what.is_empty(), |u| u.file("other", "Own picture, mouth open", &mut i.other, PICTURES));
                self.fold("drawn face", i.what.is_empty(), |u| {
                    u.colour("colour", "Fur", &mut i.colour);
                    u.colour("accent", "Headphones", &mut i.accent);
                });
            }
            Kind::Camera => {
                self.camera(&mut i.what);
                if cfg.studio_replay {
                    self.note(Icon::Info, "\u{201c}In replays\u{201d} is on: the camera runs as long as the replay does.", self.p.muted);
                }
                self.choice("style", "Shape", "", &[(0, "Rectangle"), (1, "Circle")], &mut i.style);
                self.green(i);
            }
            Kind::Film => {
                self.file("what", "Video", &mut i.what, FILMS);
                self.note(Icon::Info, "Plays again and again, without its sound.", self.p.muted);
                self.green(i);
            }
            Kind::Page => {
                let r = self.row("Address", "A page, or a file on this PC. Enter opens it. It cannot be clicked, and its sound is in the video.", TALL);
                self.field("what", r, &mut i.what, false, "https://");
                self.note(Icon::Info, "An alert box stays empty until an alert comes. Send a test from its website.", self.p.muted);
                let mut clear = i.style == 1;
                self.switch("clear", "See-through", "Takes away the page\u{2019}s own background. Pages made for OBS have none.", &mut clear);
                i.style = clear as u32;
                self.slider("wide", "Width of the page", "", &WIDTHS, |v| format!("{v} px"), &mut i.amount);
                self.share("tall", "Height, compared with the width", &HEIGHTS, &mut i.tall);
            }
            Kind::Blur => {
                self.choice("style", "Look", "", &[(0, "Soft"), (1, "Blocks")], &mut i.style);
                self.fold("blocks", i.style == 1, |u| u.slider("blur", "Size of the blocks", "", &SHARE, percent, &mut i.amount));
                self.note(Icon::Info, "For passwords better use a covered area: what is only blurred can sometimes still be guessed.", self.p.muted);
            }
            Kind::Cover => self.colour("colour", "Colour", &mut i.colour),
        }
        let words = matches!(kind, Kind::Shortcuts | Kind::Text | Kind::Clock | Kind::Timer | Kind::Counter);
        let area = matches!(kind, Kind::Blur | Kind::Cover);
        if !area {
            self.share("size", "Size", if words { &LETTERS } else { &SIZES }, &mut i.size);
        }
        let own_face = kind == Kind::Talker && !i.what.is_empty();
        if own_face || area || matches!(kind, Kind::Picture | Kind::Page | Kind::Film) || kind == Kind::Camera && i.style == 0 {
            self.slider("round", "Round corners", "", &SHARE, percent, &mut i.round);
        }
        if !area {
            self.slider("solid", "How solid", "", &SHARE, percent, &mut i.solid);
        }
        if matches!(kind, Kind::Cat | Kind::Mouse | Kind::Picture | Kind::Talker | Kind::Camera | Kind::Film) {
            self.switch("flip", "Mirrored", "", &mut i.flip);
        }
        if area {
            let about = "Drag it over the place in the preview. It stays at this place of the screen, also when the picture zooms, but does not follow what you scroll. Other scenes need their own.";
            self.note(Icon::Info, about, self.p.muted);
            if !cfg.studio_replay {
                self.note(Icon::Warning, "Replays show this place, because \u{201c}In replays\u{201d} is off.", self.p.bad);
            }
        }
    }

    /// How words look.
    fn words(&mut self, i: &mut Item) {
        self.choice("style", "Look", "", &LOOKS, &mut i.style);
        self.colour("colour", "Colour", &mut i.colour);
        let behind = if i.style == 2 { "Outline" } else { "Plate" };
        self.fold("behind", i.style > 0, |u| u.colour("accent", behind, &mut i.accent));
    }

    /// Takes the green cloth behind somebody out of the picture.
    fn green(&mut self, i: &mut Item) {
        self.slider("green", "Remove a green screen", "", &SHARE, |v| if v == 0 { "Off".into() } else { percent(v) }, &mut i.amount);
        self.fold("green", i.amount > 0, |u| u.colour("colour", "Its colour", &mut i.colour));
    }

    fn camera(&mut self, chosen: &mut String) {
        let b = &mut self.s.board;
        if b.asked.is_none() {
            let (answer, ask) = channel();
            let window = self.s.win.hwnd.0 as isize;
            crate::engine::spawn("cameras", move || {
                let _ = answer.send(reel::cameras());
                // Wakes the main loop.
                let _ = unsafe { PostMessageW(Some(HWND(window as _)), WM_NULL, WPARAM(0), LPARAM(0)) };
            });
            b.asked = Some(ask);
        }
        let all = b.cameras.clone();
        let (at, usual) = (all.iter().position(|c| c.1 == *chosen), "The first one");
        let now = match at {
            Some(n) => all[n].0.as_str(),
            None if chosen.is_empty() => usual,
            None => "Not plugged in right now",
        };
        let names = || std::iter::once(usual.into()).chain(all.iter().map(|c| c.0.clone())).collect();
        if let Some(n) = self.picker("camera", "Which camera", "", now, at.map_or(0, |n| n + 1), names) {
            *chosen = if n == 0 { String::new() } else { all[n - 1].1.clone() };
        }
    }

    /// The scene itself: its name, the mouse, the zoom and what is around the screen.
    fn scene(&mut self, cfg: &mut Config, l: &mut Look, many: bool) {
        self.title(Icon::Screen, ITSELF);
        self.troubles(None);
        let hint = match cfg.key_scene.parts() {
            _ if !many => String::new(),
            p if p.is_empty() => "Set a shortcut to change scenes while you record.".into(),
            p => format!("{} goes to the next scene while you record.", p.join(" + ")),
        };
        let r = self.row("Name of the scene", &hint, TALL);
        self.field("scene name", r, &mut l.name, false, "Scene");

        self.group("Mouse");
        self.choice("mark", "Highlight", "", &[(Mark::Off, "Off"), (Mark::Glow, "Glow"), (Mark::Ring, "Ring"), (Mark::Spotlight, "Spotlight")], &mut l.mark);
        self.fold("mark", l.mark != Mark::Off, |u| u.slider("mark_size", "Size of the highlight", "", &MARKS, percent, &mut l.mark_size));
        self.switch("clicks", "Rings when you click", "", &mut l.clicks);
        self.fold("mark colour", l.clicks || matches!(l.mark, Mark::Glow | Mark::Ring), |u| u.colour("mark_colour", "Their colour", &mut l.mark_colour));
        if !cfg.cursor {
            self.note(Icon::Info, "The pointer itself is switched off on the Video page.", self.p.muted);
        }
        self.only_if("pointer", cfg.cursor, |u| {
            u.slider("pointer", "Size of the pointer", "", &POINTERS, percent, &mut l.pointer);
            u.switch("rests", "Hide it while it rests", "", &mut l.pointer_rests);
        });

        self.group("Zoom in on the mouse");
        let key = match cfg.key_zoom.parts() {
            p if p.is_empty() => "a shortcut (none is set)".into(),
            p => p.join(" + "),
        };
        let hint = match l.zoom {
            Zoom::Off => String::new(),
            Zoom::Switch => format!("{key} zooms in, and out again."),
            Zoom::Hold => format!("Zoomed in while you hold {key}."),
            Zoom::Click => "Zooms in where you click, and out when it gets quiet.".into(),
        };
        self.choice("zoom", "When", &hint, &[(Zoom::Off, "Never"), (Zoom::Switch, "Shortcut"), (Zoom::Hold, "Held"), (Zoom::Click, "Clicks")], &mut l.zoom);
        self.fold("zoom", l.zoom != Zoom::Off, |u| {
            u.slider("zoom_by", "How close", "", &ZOOMS, |v| format!("{:.2}x", v as f32 / 100.0), &mut l.zoom_by);
            let r = rect(u.x, u.y, 96.0, 32.0);
            if u.button("trial", r, "Try it") {
                u.s.board.trial = video::now() + 4 * SEC;
            }
            u.y += 32.0 + u.gap();
        });

        self.group("Shape and background");
        self.choice("shape", "Shape of the video", "For all scenes, and for replays, too.", &SHAPES, &mut cfg.shape);
        let upright = cfg.shape != Shape::Screen;
        self.fold("follow", upright, |u| u.switch("follow", "Follow the mouse", "Off shows the whole screen, smaller.", &mut l.follow));
        self.slider("room", "Space around the screen", "Above 0% you see the background.", &ROOMS, percent, &mut l.room);
        self.slider("corners", "Round corners", "", &SHARE, percent, &mut l.corners);
        let there = l.room > 0 || l.corners > 0 || upright && !l.follow;
        self.only_if("back", there, |u| {
            u.switch("shadow", "Shadow", "", &mut l.shadow);
            let kinds = [(Back::Blend, "Two colours"), (Back::Colour, "One"), (Back::Blur, "Blur"), (Back::Picture, "Picture")];
            u.choice("back", "Background", "", &kinds, &mut l.back);
            u.fold("back colour", matches!(l.back, Back::Colour | Back::Blend), |u| u.colour("back_colour", "Colour", &mut l.back_colour));
            u.fold("back to", l.back == Back::Blend, |u| u.colour("back_to", "Second colour", &mut l.back_to));
            u.fold("back file", l.back == Back::Picture, |u| u.file("back_file", "Picture", &mut l.back_file, PICTURES));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grip(handle: Option<(f32, f32)>, free: bool) -> Grip {
        let item = Item { x: 0.5, y: 0.5, size: 0.2, tall: 0.5, ..Item::default() };
        Grip { thing: 0, handle, free, from: (960.0, 540.0), place: rect(852.0, 486.0, 216.0, 108.0), item }
    }

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-4
    }

    #[test]
    fn a_pulled_thing_goes_with_the_mouse() {
        let whole = rect(0.0, 0.0, 1920.0, 1080.0);
        let v = View { video: (1920.0, 1080.0), screen: (1920.0, 1080.0), lens: (whole, whole) };
        // Moved, and stuck to the left edge and the middle.
        let (i, lines) = grip(None, false).pull((1056.0, 648.0), &v, 10.0);
        assert!(close(i.x, 0.55) && close(i.y, 0.6) && lines == [None; 2]);
        let (i, lines) = grip(None, false).pull((960.0 - 847.0, 545.0), &v, 10.0);
        assert!(close(i.x, 108.0 / 1920.0) && close(i.y, 0.5) && lines == [Some(0.0), Some(540.0)]);
        // Twice as large by its lower right corner: the upper left one stays.
        let (i, _) = grip(Some((1.0, 1.0)), false).pull((960.0 + 216.0, 560.0), &v, 10.0);
        assert!(close(i.size, 0.4) && close(i.x * 1920.0 - 216.0, 852.0) && close(i.y * 1080.0 - 108.0, 486.0));
        // Never inside out.
        assert_eq!(grip(Some((0.0, 0.0)), false).pull((1900.0, 1000.0), &v, 10.0).0.size, 0.01);
    }

    #[test]
    fn undo_keeps_the_scene_in_use_as_long_as_it_is_there() {
        let named = |names: &[&str]| Studio { scenes: names.iter().map(|n| Scene { look: Look { name: n.to_string(), ..Look::default() }, things: vec![] }).collect() };
        let (one, two, less) = (named(&["A", "B"]), named(&["A", "B", "C"]), named(&["B", "C"]));
        let mut b = Board::default();
        // "C" was added, which made it the one in use. Then "A" was thrown away while "B" was in use.
        b.done(one.clone(), 0);
        b.done(two.clone(), 1);
        assert!(b.go(true, &less, 0) == Some((two.clone(), 1)));
        assert!(b.go(true, &two, 2) == Some((one.clone(), 0)));
        assert!(b.go(true, &one, 0).is_none());
        assert!(b.go(false, &one, 0) == Some((two.clone(), 0)) && b.go(false, &two, 2) == Some((less, 1)));
    }

    #[test]
    fn a_file_finds_its_scene_when_another_page_was_opened_meanwhile() {
        let mut studio = Studio { scenes: vec![Scene::default(), Scene::default()] };
        let mut b = Board { picking: (1, Side::Scene), ..Board::default() };
        b.leave();
        b.chose("back_file", "a.png".into(), &mut studio);
        assert!(studio.scenes[0].look.back_file.is_empty() && studio.scenes[1].look.back_file == "a.png");
    }

    #[test]
    fn an_area_stays_on_its_place_of_the_screen() {
        // Zoomed in twice on the upper left quarter.
        let v = View { video: (1920.0, 1080.0), screen: (1920.0, 1080.0), lens: (rect(0.0, 0.0, 1920.0, 1080.0), rect(0.0, 0.0, 960.0, 540.0)) };
        // The right side is pulled out by 100 pixels of the video, which are 50 of the screen.
        let (i, _) = grip(Some((1.0, 0.5)), true).pull((1060.0, 700.0), &v, 10.0);
        assert!(close(i.size * 1080.0, 158.0) && close(i.tall * 158.0, 54.0));
        assert!(close(i.x * 1920.0, 426.0 + 79.0) && close(i.y * 1080.0, 270.0));
    }
}
