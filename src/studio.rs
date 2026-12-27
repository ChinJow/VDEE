//! What the video shows besides the screen: scenes with the things lying on them, how the mouse looks, and what is
//! around the screen. Kept in `studio.txt` next to the settings: `[Scene]` begins a scene, `[Cat]` and the like a
//! thing in it, and below stands one line per setting, as in `settings.txt`.

use crate::config::{Rgb, STUDIO, Shape, Value, choice, settings};
use crate::gfx::{Rect, rect};
use std::io;
use std::path::PathBuf;
use std::sync::Arc;

choice!(Kind { Cat, Keys, Shortcuts, Mouse, Picture, Text, Clock, Timer, Counter, Talker, Camera, Film, Page, Blur, Cover });
choice!(
    /// What marks the mouse.
    Mark { Off, Glow, Ring, Spotlight }
);
choice!(
    /// When the picture zooms in on the mouse: never, a shortcut switches it, while the shortcut is held, or after a click.
    Zoom { Off, Switch, Hold, Click }
);
choice!(
    /// What is around the screen when it does not fill the video.
    Back { Colour, Blend, Blur, Picture }
);

settings!(
    /// Something lying on the video. Only some kinds use every setting.
    Item {
        on: bool = true;
        /// Centre, as a share of the video's width and height; of the screen's for what covers a place on it.
        x: f32 = 0.5;
        y: f32 = 0.5;
        /// Width as a share of the shorter side; for words the height of a line.
        size: f32 = 0.3;
        /// Height as a share of the width, for kinds without proportions of their own.
        tall: f32 = 0.5625;
        /// How solid, in percent.
        solid: u32 = 100;
        colour: Rgb = Rgb(0xFFFFFF);
        /// Of pressed keys, the cat's toy, and what lies behind words.
        accent: Rgb = Rgb(0x5E9BFA);
        /// Which cat, which keys, which look.
        style: u32 = 0;
        /// Round corners in percent; 100 makes a circle out of a square.
        round: u32 = 0;
        /// Strength of a blur, of taking out green, of the microphone; number of a counter; width of a web page in pixels.
        amount: u32 = 0;
        /// Mirrored; a clock with seconds.
        flip: bool = false;
        /// Words, file, address or device.
        what: String = String::new();
        /// A second file: the open mouth.
        other: String = String::new();
    }
);

settings!(
    /// Everything about a scene except the things in it.
    Look {
        name: String = "Scene 1".into();
        // ---- mouse ----
        mark: Mark = Mark::Off;
        mark_colour: Rgb = Rgb(0xFFD84A);
        /// Across, in percent of 1/10 of the shorter side.
        mark_size: u32 = 100;
        /// Clicks send out a ring.
        clicks: bool = false;
        /// Size of the pointer in percent.
        pointer: u32 = 100;
        /// A pointer that rests disappears.
        pointer_rests: bool = false;
        zoom: Zoom = Zoom::Off;
        /// Percent.
        zoom_by: u32 = 200;
        // ---- screen ----
        /// Space around the screen in percent of the shorter side.
        room: u32 = 0;
        corners: u32 = 0;
        shadow: bool = true;
        back: Back = Back::Blend;
        back_colour: Rgb = Rgb(0x5E9BFA);
        back_to: Rgb = Rgb(0xB18AF2);
        back_file: String = String::new();
        /// Upright and square videos show the part of the screen around the mouse instead of all of it.
        follow: bool = true;
    }
);

#[derive(Clone, PartialEq, Debug)]
pub struct Thing {
    pub kind: Kind,
    pub item: Item,
}

#[derive(Clone, PartialEq, Debug, Default)]
pub struct Scene {
    pub look: Look,
    /// The first lies at the back.
    pub things: Vec<Thing>,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Studio {
    /// Never empty.
    pub scenes: Vec<Scene>,
}

impl Default for Studio {
    fn default() -> Self {
        Studio { scenes: vec![Scene::default()] }
    }
}

const FUR: Rgb = Rgb(0xF4A95B);
const NIGHT: Rgb = Rgb(0x111218);
/// Of the cloth that people hang up behind themselves.
const GREEN: Rgb = Rgb(0x00B140);

impl Thing {
    /// A new one at a place where it is of use. `video`: the size of the video.
    pub fn new(kind: Kind, video: (u32, u32)) -> Thing {
        let base = Item::default();
        let mut item = match kind {
            Kind::Cat => Item { x: 0.86, y: 0.84, size: 0.42, colour: FUR, ..base },
            Kind::Keys => Item { x: 0.13, y: 0.86, size: 0.34, ..base },
            Kind::Shortcuts => Item { x: 0.5, y: 0.9, size: 0.075, ..base },
            Kind::Mouse => Item { x: 0.32, y: 0.86, size: 0.13, ..base },
            Kind::Picture => Item { size: 0.4, ..base },
            Kind::Text => Item { y: 0.1, size: 0.09, accent: NIGHT, what: "Your text".into(), ..base },
            Kind::Clock => Item { x: 0.93, y: 0.06, size: 0.06, style: 1, accent: NIGHT, ..base },
            Kind::Timer => Item { x: 0.07, y: 0.06, size: 0.06, style: 1, accent: NIGHT, ..base },
            Kind::Counter => Item { x: 0.12, y: 0.16, size: 0.06, style: 1, accent: NIGHT, what: "Deaths".into(), ..base },
            Kind::Talker => Item { x: 0.14, y: 0.8, size: 0.36, amount: 50, colour: FUR, ..base },
            Kind::Camera => Item { x: 0.86, y: 0.82, size: 0.5, round: 12, flip: true, colour: GREEN, ..base },
            Kind::Film => Item { size: 0.5, colour: GREEN, ..base },
            Kind::Page => Item { size: 0.7, tall: 0.75, amount: 800, ..base },
            Kind::Blur => Item { size: 0.4, tall: 0.3, amount: 50, round: 10, ..base },
            Kind::Cover => Item { size: 0.4, tall: 0.3, colour: NIGHT, round: 10, ..base },
        };
        // These places are made for 16:9. In any other shape things stay as far from the edge that is next to them.
        let short = video.0.min(video.1) as f32;
        let keep = |v: f32, long: f32, now: u32| {
            if v == 0.5 {
                return v;
            }
            let far = (v.min(1.0 - v) * long * short / now.max(1) as f32).min(0.5);
            // As exact as it is saved.
            ((if v < 0.5 { far } else { 1.0 - far }) * 1e4).round() / 1e4
        };
        (item.x, item.y) = (keep(item.x, 16.0 / 9.0, video.0), keep(item.y, 1.0, video.1));
        Thing { kind, item }
    }

    /// Covers a place on the screen and goes with it when the picture zooms.
    pub fn on_screen(&self) -> bool {
        matches!(self.kind, Kind::Blur | Kind::Cover)
    }

    /// A counter that can be seen.
    pub fn counts(&self) -> bool {
        self.kind == Kind::Counter && self.item.on
    }

    /// Where it lies on an area of this size. `shape`: width and height in sizes, see `Item::size`.
    pub fn place(&self, area: (f32, f32), shape: (f32, f32)) -> Rect {
        let i = &self.item;
        let unit = i.size * area.0.min(area.1);
        let (w, h) = (unit * shape.0, unit * shape.1);
        rect(i.x * area.0 - w / 2.0, i.y * area.1 - h / 2.0, w, h)
    }

    /// The name in the list.
    pub fn title(&self) -> String {
        let file = |s: &str| PathBuf::from(s).file_name().map(|n| n.to_string_lossy().into_owned());
        let own = match self.kind {
            Kind::Text => self.item.what.lines().next().map(String::from),
            Kind::Counter => Some(self.item.what.clone()),
            Kind::Picture | Kind::Film => file(&self.item.what),
            Kind::Page => {
                let address = self.item.what.trim();
                let after = address.split_once("//").map_or(address, |(_, rest)| rest);
                let on_this_pc = address.starts_with("file:") || address.contains('\\') || address.as_bytes().get(1) == Some(&b':');
                // Without passwords and keys that some addresses contain: others may see the list.
                let host = after.split(['/', '?', '#']).next().and_then(|s| s.rsplit('@').next());
                if on_this_pc { file(address) } else { host.map(String::from) }
            }
            _ => None,
        };
        own.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| self.kind.name().into())
    }
}

impl Kind {
    #[cfg(test)]
    pub const ALL: [Kind; 15] = [
        Kind::Cat,
        Kind::Keys,
        Kind::Shortcuts,
        Kind::Mouse,
        Kind::Picture,
        Kind::Text,
        Kind::Clock,
        Kind::Timer,
        Kind::Counter,
        Kind::Talker,
        Kind::Camera,
        Kind::Film,
        Kind::Page,
        Kind::Blur,
        Kind::Cover,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Kind::Cat => "Bongo cat",
            Kind::Keys => "Keys",
            Kind::Shortcuts => "Last shortcut",
            Kind::Mouse => "Mouse buttons",
            Kind::Picture => "Picture or GIF",
            Kind::Text => "Text",
            Kind::Clock => "Clock",
            Kind::Timer => "Recording time",
            Kind::Counter => "Counter",
            Kind::Talker => "Talking face",
            Kind::Camera => "Camera",
            Kind::Film => "Video",
            Kind::Page => "Web page",
            Kind::Blur => "Blurred area",
            Kind::Cover => "Covered area",
        }
    }
}

impl Look {
    /// The pointer is drawn by us and not by Windows.
    pub fn own_pointer(&self) -> bool {
        self.mark != Mark::Off || self.clicks || self.pointer != 100 || self.pointer_rests || self.zoom != Zoom::Off
    }

    /// Where the screen lies on the video, and which part of the screen that is without zoom. `mouse` on the screen.
    pub fn frame(&self, screen: (f32, f32), video: (f32, f32), mouse: (f32, f32)) -> (Rect, Rect) {
        let margin = (self.room.min(40) as f32 / 100.0 * video.0.min(video.1)).round();
        let inside = rect(margin, margin, video.0 - 2.0 * margin, video.1 - 2.0 * margin);
        let (want, have) = (inside.w / inside.h, screen.0 / screen.1);
        // A rounding pixel is not another shape.
        let same = (video.0 / video.1 / have - 1.0).abs() < 0.01;
        if self.follow && !same {
            let (w, h) = if want < have { (screen.1 * want, screen.1) } else { (screen.0, screen.0 / want) };
            // Rounding can make it larger than the screen by a hair.
            let x = (mouse.0 - w / 2.0).clamp(0.0, (screen.0 - w).max(0.0));
            let y = (mouse.1 - h / 2.0).clamp(0.0, (screen.1 - h).max(0.0));
            return (inside, rect(x, y, w, h));
        }
        let all = rect(0.0, 0.0, screen.0, screen.1);
        if same && margin == 0.0 {
            return (inside, all);
        }
        let k = (inside.w / screen.0).min(inside.h / screen.1);
        let (w, h) = ((screen.0 * k).round(), (screen.1 * k).round());
        (rect(((video.0 - w) / 2.0).round(), ((video.1 - h) / 2.0).round(), w, h), all)
    }
}

impl Scene {
    /// Nothing would look different from the screen itself.
    pub fn plain(&self) -> bool {
        self.things.iter().all(|t| !t.item.on) && !self.look.own_pointer() && self.look.room == 0 && self.look.corners == 0
    }

    /// Some of the screen is not to be seen.
    pub fn covers(&self) -> bool {
        self.things.iter().any(|t| t.item.on && t.on_screen())
    }

    /// The number of thing `n` among those that are switched on, if it is.
    pub fn shown(&self, n: usize) -> Option<usize> {
        self.things.get(n).filter(|t| t.item.on).map(|_| self.things[..n].iter().filter(|t| t.item.on).count())
    }

    /// The settings of its counters.
    pub fn counters(&mut self) -> impl Iterator<Item = &mut Item> {
        self.things.iter_mut().filter(|t| t.counts()).map(|t| &mut t.item)
    }

    /// Something in it reacts to keys.
    pub fn listens(&self) -> bool {
        self.things.iter().any(|t| t.item.on && matches!(t.kind, Kind::Cat | Kind::Keys | Kind::Shortcuts))
    }

    /// What a video of this shape shows besides the screen, if anything: everything, or only what its shape asks for.
    pub fn on_video(&self, shape: Shape, everything: bool) -> Option<Arc<Scene>> {
        let mut scene = self.clone();
        if !everything {
            let l = &self.look;
            let look = Look { follow: l.follow, back: l.back, back_colour: l.back_colour, back_to: l.back_to, back_file: l.back_file.clone(), ..Look::default() };
            scene = Scene { look, things: vec![] };
        }
        // A window that changes its size stays whole.
        scene.look.follow &= shape != Shape::Screen;
        (shape != Shape::Screen || !scene.plain()).then(|| Arc::new(scene))
    }
}

impl Studio {
    pub fn load() -> Studio {
        Studio::from_text(&STUDIO.read())
    }

    pub fn save(&self) -> io::Result<()> {
        STUDIO.write(&self.to_text())
    }

    /// The number of scene `n`, or of the last one.
    pub fn at(&self, n: u32) -> usize {
        (n as usize).min(self.scenes.len() - 1)
    }

    pub fn scene(&self, n: u32) -> &Scene {
        &self.scenes[self.at(n)]
    }

    /// How large the largest camera in any scene is, see `Item::size`.
    pub fn largest_camera(&self) -> f32 {
        let cameras = self.scenes.iter().flat_map(|s| &s.things).filter(|t| t.item.on && t.kind == Kind::Camera);
        cameras.map(|t| t.item.size).fold(0.0, f32::max)
    }

    pub fn to_text(&self) -> String {
        let mut s = String::new();
        for scene in &self.scenes {
            s += &format!("[Scene]\n{}", scene.look.to_text());
            for t in &scene.things {
                s += &format!("[{}]\n{}", t.kind.show(), t.item.to_text());
            }
        }
        s
    }

    /// A damaged line costs one setting; an unknown thing is left out.
    pub fn from_text(text: &str) -> Studio {
        enum At {
            Nowhere,
            Scene,
            Thing,
        }
        let (mut scenes, mut at) = (Vec::<Scene>::new(), At::Nowhere);
        for line in text.lines() {
            if let Some(name) = line.strip_prefix('[').and_then(|l| l.trim_end().strip_suffix(']')) {
                at = if name == "Scene" {
                    scenes.push(Scene::default());
                    At::Scene
                } else if let (Some(kind), Some(scene)) = (Kind::read(name), scenes.last_mut()) {
                    scene.things.push(Thing { kind, item: Item::default() });
                    At::Thing
                } else {
                    At::Nowhere
                };
            } else if line.starts_with('[') {
                // What comes now does not belong to the thing before.
                at = At::Nowhere;
            } else if let Some(scene) = scenes.last_mut() {
                match at {
                    At::Scene => scene.look.read(line),
                    At::Thing => scene.things.last_mut().unwrap().item.read(line),
                    At::Nowhere => {}
                }
            }
        }
        scenes.iter_mut().for_each(Scene::tidy);
        if scenes.is_empty() { Studio::default() } else { Studio { scenes } }
    }
}

impl Scene {
    fn tidy(&mut self) {
        let l = &mut self.look;
        l.mark_size = l.mark_size.clamp(30, 400);
        l.pointer = l.pointer.clamp(50, 400);
        l.zoom_by = l.zoom_by.clamp(125, 500);
        l.room = l.room.min(40);
        l.corners = l.corners.min(100);
        for i in self.things.iter_mut().map(|t| &mut t.item) {
            (i.x, i.y) = (i.x.clamp(-0.5, 1.5), i.y.clamp(-0.5, 1.5));
            (i.size, i.tall) = (i.size.clamp(0.01, 5.0), i.tall.clamp(0.02, 20.0));
            (i.solid, i.round) = (i.solid.min(100), i.round.min(100));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_studio_survives_a_round_trip() {
        let mut s = Studio::default();
        s.scenes[0].things = Kind::ALL.map(|k| Thing::new(k, (1080, 1920))).into();
        s.scenes[0].things[5].item.what = "two\nlines = [Scene]".into();
        s.scenes.push(Scene { look: Look { name: "Second".into(), zoom: Zoom::Click, ..Default::default() }, things: vec![] });
        assert_eq!(Studio::from_text(&s.to_text()), s);
        assert_eq!(s.largest_camera(), 0.5);
        s.scenes[1].things = vec![Thing { kind: Kind::Camera, item: Item { size: 1.5, ..Item::default() } }, Thing { kind: Kind::Film, item: Item { size: 3.0, ..Item::default() } }];
        assert_eq!(s.largest_camera(), 1.5);
        s.scenes[1].things[0].item.on = false;
        assert_eq!(s.largest_camera(), 0.5);
    }

    #[test]
    fn new_things_keep_their_distance_from_the_edge() {
        let at = |kind, video| [Thing::new(kind, video).item].map(|i| (i.x, i.y))[0];
        assert_eq!((at(Kind::Cat, (1920, 1080)), at(Kind::Text, (1280, 720))), ((0.86, 0.84), (0.5, 0.1)));
        // 269 and 173 pixels from the lower right corner in all of these.
        assert_eq!((at(Kind::Cat, (1080, 1920)), at(Kind::Cat, (1080, 1080)), at(Kind::Text, (1080, 1920))), ((0.7511, 0.91), (0.7511, 0.84), (0.5, 0.0563)));
        assert_eq!((at(Kind::Cover, (1080, 1920)), at(Kind::Text, (3440, 1440)).0), ((0.5, 0.5), 0.5));
    }

    #[test]
    fn one_damaged_line_costs_one_setting() {
        let s = Studio::from_text("x = 3\n[Cat]\n[Scene]\nname = A\nmark = Pink\n[Cat]\nx = nan\ny = 0.25\n[Dog]\ny = 0.75\n[Text]\nsize = 900\n[Clock\nsize = 1\n");
        assert_eq!(s.scenes.len(), 1);
        let kinds: Vec<_> = s.scenes[0].things.iter().map(|t| t.kind).collect();
        assert_eq!((s.scenes[0].look.name.as_str(), s.scenes[0].look.mark, kinds), ("A", Mark::Off, vec![Kind::Cat, Kind::Text]));
        let i = |n: usize| &s.scenes[0].things[n].item;
        assert_eq!((i(0).x, i(0).y, i(1).size), (0.5, 0.25, 5.0));
        assert_eq!(Studio::from_text(""), Studio::default());
    }

    #[test]
    fn the_list_does_not_show_what_is_secret_in_an_address() {
        let title = |what: &str| Thing { kind: Kind::Page, item: Item { what: what.into(), ..Item::default() } }.title();
        assert_eq!(title("https://me:word@example.com:80/chat?key=1"), "example.com:80");
        assert_eq!((title("example.com?key=1"), title("C:\\pages\\a.html"), title(" ")), ("example.com".into(), "a.html".into(), "Web page".into()));
    }

    #[test]
    fn the_screen_lies_where_it_should() {
        let screen = (1920.0, 1080.0);
        let l = Look::default();
        // Same shape: all of it, exactly.
        assert_eq!(l.frame(screen, screen, (0.0, 0.0)), (rect(0.0, 0.0, 1920.0, 1080.0), rect(0.0, 0.0, 1920.0, 1080.0)));
        // Upright: a strip around the mouse that stays on the screen.
        let (place, part) = l.frame(screen, (1080.0, 1920.0), (1900.0, 500.0));
        assert_eq!((place, part), (rect(0.0, 0.0, 1080.0, 1920.0), rect(1312.5, 0.0, 607.5, 1080.0)));
        // Upright with everything on it.
        let all = Look { follow: false, ..l.clone() };
        assert_eq!(all.frame(screen, (1080.0, 1920.0), (0.0, 0.0)).0, rect(0.0, 656.0, 1080.0, 608.0));
        // Space around it keeps the shape and never cuts anything off, even when it follows the mouse.
        let room = Look { room: 10, ..l };
        let (place, part) = room.frame(screen, screen, (0.0, 0.0));
        assert_eq!((place, part.w), (rect(192.0, 108.0, 1536.0, 864.0), 1920.0));
        // A window that has exactly the shape of what is left there, apart from rounding.
        assert_eq!(room.frame((504.0, 994.0), (1080.0, 1920.0), (500.0, 990.0)).1.x, 0.0);
    }
}
