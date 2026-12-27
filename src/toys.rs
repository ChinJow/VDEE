//! The drawings of the Studio, made for this program: the cat, the keys and the mouse.

use crate::gfx::{BLUE, Canvas, Color, LILAC, MINT, Rect, alpha, mix, rect, rgb, style};
use windows::Win32::Graphics::Direct2D::*;
use windows_numerics::Matrix3x2;

const INK: Color = rgb(0x1F1B3A);
const WHITE: Color = rgb(0xFFFFFF);
const PINK: Color = rgb(0xFF8FA8);
/// The outline, and the white rim around it that sets the figure off from dark pictures.
const PEN: f32 = 5.2;
const RIM: f32 = 3.4;

/// Draws shapes given as SVG paths, or in the first round only their white rims.
struct Hand<'a> {
    c: &'a Canvas<'a>,
    brush: ID2D1SolidColorBrush,
    round: ID2D1StrokeStyle,
    rim: bool,
}

impl<'a> Hand<'a> {
    fn new(c: &'a Canvas<'a>, rim: bool) -> Option<Self> {
        let (cap, join) = (D2D1_CAP_STYLE_ROUND, D2D1_LINE_JOIN_ROUND);
        let look = D2D1_STROKE_STYLE_PROPERTIES { startCap: cap, endCap: cap, lineJoin: join, miterLimit: 1.0, ..Default::default() };
        let (brush, round) = unsafe { (c.rt.CreateSolidColorBrush(&INK, None).ok()?, c.gfx.d2d.CreateStrokeStyle(&look, None).ok()?) };
        Some(Hand { c, brush, round, rim })
    }

    fn pen(&self, path: &'static str, width: f32, c: Color) {
        if let Ok(g) = self.c.gfx.shape(path) {
            unsafe {
                self.brush.SetColor(&c);
                self.c.rt.DrawGeometry(&g, &self.brush, width, &self.round);
            }
        }
    }

    fn line(&self, path: &'static str, width: f32, c: Color) {
        if !self.rim {
            self.pen(path, width, c);
        }
    }

    fn fill(&self, path: &'static str, c: Color) {
        if let (false, Ok(g)) = (self.rim, self.c.gfx.shape(path)) {
            unsafe {
                self.brush.SetColor(&c);
                self.c.rt.FillGeometry(&g, &self.brush, None);
            }
        }
    }

    /// A shape with an outline. `on_it` is painted before the outline, which hides its ragged ends.
    fn part(&self, path: &'static str, c: Color, on_it: impl FnOnce()) {
        if self.rim {
            return self.pen(path, PEN + 2.0 * RIM, WHITE);
        }
        self.fill(path, c);
        on_it();
        self.pen(path, PEN, INK);
    }

    /// A thick line with an outline.
    fn band(&self, path: &'static str, width: f32, c: Color) {
        self.pen(path, width + 2.0 * PEN + if self.rim { 2.0 * RIM } else { 0.0 }, if self.rim { WHITE } else { INK });
        self.line(path, width, c);
    }

    fn at(&self, m: Matrix3x2, draw: impl FnOnce()) {
        unsafe {
            let mut old = Matrix3x2::default();
            self.c.rt.GetTransform(&mut old);
            self.c.rt.SetTransform(&(m * old));
            draw();
            self.c.rt.SetTransform(&old);
        }
    }

    /// Draws the left one of a pair, or the same mirrored to the right in a picture `w` wide.
    fn side(&self, right: bool, w: f32, draw: impl FnOnce()) {
        self.at(if right { Matrix3x2::scale(-1.0, 1.0) * Matrix3x2::translation(w, 0.0) } else { Matrix3x2::identity() }, draw);
    }
}

fn bright(c: Color) -> f32 {
    c.r * 0.3 + c.g * 0.6 + c.b * 0.1
}

/// A darker, richer shade: paint over paint instead of black over paint.
fn deep(c: Color, t: f32) -> Color {
    mix(c, Color { r: c.r * c.r * 0.8, g: c.g * c.g * 0.8, b: c.b * c.b * 0.8, a: c.a }, t)
}

/// A colour the user picked, kept off black and white: there the outline or the light parts would not show.
fn tame(c: Color) -> Color {
    let b = bright(c);
    if b < 0.4 { mix(c, rgb(0x8587A6), (0.4 - b) * 1.6) } else { deep(c, (b - 0.8).max(0.0) * 2.5) }
}

/// Fur, patch and belly of a cat.
fn coat(fur: Color) -> [Color; 3] {
    let (fur, patch) = (tame(fur), bright(fur).clamp(0.25, 0.62));
    [fur, deep(fur, patch), mix(fur, WHITE, 0.82)]
}

// ---- the head, 0,0 between the eyes ----

const HEAD: &str = "M0 -50H28C36 -61 45 -70 54 -76L78 -72C81 -50 82 -30 81 -14C86 -4 89 10 89 24C89 48 54 60 0 60\
    C-54 60 -89 48 -89 24C-89 10 -86 -4 -81 -14C-82 -38 -80 -62 -75 -80C-73 -85 -68 -86 -64 -83C-50 -74 -37 -62 -28 -50z";
const HEAD_SHADE: &str = "M89 18C91 48 54 60 0 60C-16 60 -32 59 -46 56C12 55 64 46 76 10z";
const EARS: &str = "M-38 -46C-46 -58 -56 -68 -66 -73C-70 -58 -72 -44 -71 -28zM40 -46C46 -56 52 -63 59 -68C64 -60 70 -55 76 -51L73 -28z";
const FLAP: &str = "M49 -77C58 -82 70 -82 79 -77C87 -72.5 94 -58 97 -46C97 -42 94 -40 90 -41C74 -48 60 -61 49 -77z";
const PATCH: &str = "M20 -50C2 -34 2 -6 14 9C27 25 52 24 66 15C74 10 82 8 88 8C86 0 84 -7 81 -14C82 -30 81 -50 78 -72L54 -76L28 -50z";
const MUZZLE: &str = "M-2 -22C4 -8 11 8 24 15C42 24 40 60 0 60C-40 60 -42 24 -24 15C-13 8 -7 -8 -2 -22z";
const BLUSH: &str = "M-68 28A10.5 6.5 0 1 1 -47 28A10.5 6.5 0 1 1 -68 28zM47 28A10.5 6.5 0 1 1 68 28A10.5 6.5 0 1 1 47 28z";
const EYES: &str = "M-48 5A12.5 15 0 1 1 -23 5A12.5 15 0 1 1 -48 5zM23 5A12.5 15 0 1 1 48 5A12.5 15 0 1 1 23 5z";
const SHINE: &str = "M-44.5 11A9 7 0 0 0 -26.5 11A12 12 0 0 1 -44.5 11zM26.5 11A9 7 0 0 0 44.5 11A12 12 0 0 1 26.5 11z";
const NOSE: &str = "M-7 20C-7 16.5 7 16.5 7 20C7 24 3 27 0 27C-3 27 -7 24 -7 20z";
const TONGUE: &str = "M2 36C-2.5 56 18.5 56 14 36C10 40 6 40 2 36z";
const MOUTH: &str = "M-18 31C-8 35 8 35 18 31C19 47 11 52 0 52C-11 52 -19 47 -18 31z";
const CUSHIONS: &str = "M76 -15H80V27H76A8 8 0 0 1 68 19V-7A8 8 0 0 1 76 -15zM-76 -15H-80V27H-76A8 8 0 0 0 -68 19V-7A8 8 0 0 0 -76 -15z";
const CUPS: &str = "M80 -19H86A14 14 0 0 1 100 -5V17A14 14 0 0 1 86 31H80zM-80 -19H-86A14 14 0 0 0 -100 -5V17A14 14 0 0 0 -86 31H-80z";

fn head(h: &Hand, [fur, patch, belly]: [Color; 3], open: bool, tongue: bool, blink: bool, accent: Color) {
    let cushion = deep(accent, 0.75);
    h.part(HEAD, fur, || {
        h.fill(PATCH, patch);
        h.fill(EARS, mix(fur, PINK, 0.75));
        h.line("M-13 -41L-11 -29M-28 -39L-24 -25M-42 -33L-36 -21", 5.5, patch);
        h.fill(MUZZLE, belly);
        h.fill(HEAD_SHADE, alpha(INK, 0.1));
        h.fill(BLUSH, alpha(PINK, 0.6));
        if blink {
            h.line("M-48 7C-43 16 -28 16 -23 7M23 7C28 16 43 16 48 7", 4.5, INK);
        } else {
            h.fill(EYES, INK);
            h.fill(SHINE, mix(accent, WHITE, 0.2));
            h.line("M-39.5 -1.5h.01M31.5 -1.5h.01", 10.0, WHITE);
            h.line("M-30 5h.01M41 5h.01", 4.4, WHITE);
        }
        h.fill(NOSE, rgb(0xE8607F));
        if open {
            h.fill(MOUTH, rgb(0x6B1D3F));
            h.fill("M-12 50C-10 40 10 40 12 50C4 53 -4 53 -12 50z", PINK);
            h.fill("M-15 31L-10 41L-6 33zM15 31L10 41L6 33z", WHITE);
            h.line(MOUTH, 4.0, INK);
        } else {
            if tongue {
                h.fill(TONGUE, rgb(0xFF7C9C));
                h.line(TONGUE, 3.2, INK);
            }
            h.line("M-16 31C-14 41 -2 41 0 31C2 41 14 41 16 31", 4.0, INK);
        }
        // The microphone.
        h.line("M-77 18C-75 36 -62 44 -46 43", 3.5, INK);
        h.part("M-47 36H-41A7 7 0 0 1 -41 50H-47A7 7 0 0 1 -47 36z", cushion, || {});
    });
    h.band("M-86 2C-86 -74 86 -74 86 2", 10.0, accent);
    h.part(CUSHIONS, cushion, || {});
    h.line("M-62 -36C-48 -48 -30 -53 -12 -54.5", 2.6, alpha(WHITE, 0.55));
    h.part(FLAP, patch, || {});
    h.part(CUPS, accent, || {});
}

// ---- the cat and its toys ----

/// Size of the cat's picture in units.
pub const CAT: (f32, f32) = (372.0, 256.0);

/// What the cat plays on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Toy {
    Bongos,
    Keys,
}

const BODY: &str = "M116 128C77 137 56 170 58 212H314C316 170 295 137 256 128z";
const BELLY: &str = "M144 144C130 170 133 198 140 216H232C239 198 242 170 228 144z";
const SHADE: &str = "M107 137C128 174 244 174 265 137z";
// The left arm, paw up.
const RAISED: &str = "M130 146.5C114 139.5 88 130 74 110.5C80 98.7 78 87 70.5 82.3A10 10 0 0 0 58.3 71.6A10 10 0 0 0 41.5 70.3\
    A10 10 0 0 0 28.6 81.3A10 10 0 0 0 25 97C21.7 105.5 27 116 38.7 122C46.5 142 58 170 58 210";
const PAD: &str = "M47 88C53 86 58 90 63 94C68.5 99 65 106 59 105.6C55 105.6 51 107 48 109C43 113 36.5 109 38.3 102C40 96 41 90 47 88z";
// Paw down, 0,0 in its middle.
const LOWERED: &str = "M-20 -63C-21 -35 -29 -12 -27 2C-24.5 16 -13 20 0 20C13 20 24.5 16 27 2C29 -12 22 -35 21 -63";
const LOWERED_SOCK: &str = "M-28 -9C-14 -15 14 -15 28 -9C29 16 13 20 0 20C-13 20 -29 16 -28 -9z";
const TABLE: &str = "M39.5 200H332.5L363 237A12.5 12.5 0 0 1 350.5 249.5H21.5A12.5 12.5 0 0 1 9 237z";

/// The cat behind its toy; `left`, `right`: that paw is down (left/right as the viewer sees it). `fur` tints the cat,
/// `accent` colours the toy and the headset.
pub fn cat(c: &Canvas, toy: Toy, left: bool, right: bool, fur: Color, accent: Color) {
    let accent = tame(accent);
    let coat @ [fur, _, belly] = coat(fur);
    let arms = [(false, left), (true, right)];
    for h in [true, false].into_iter().filter_map(|rim| Hand::new(c, rim)) {
        h.part(BODY, fur, || h.fill(BELLY, belly));
        for (mirrored, _) in arms.into_iter().filter(|a| !a.1) {
            h.side(mirrored, CAT.0, || {
                h.part(RAISED, fur, || {
                    c.circle(49.5, 95.0, 26.8, belly);
                    h.fill(PAD, PINK);
                    h.line("M31.4 92h.01M38.6 81.6h.01M50.3 77.9h.01M62.3 81.9h.01", 8.6, PINK);
                })
            });
        }
        h.fill(SHADE, alpha(INK, 0.18));
        h.part(TABLE, rgb(0x4B4F7B), || {
            h.fill("M9 237H363A12.5 12.5 0 0 1 350.5 249.5H21.5A12.5 12.5 0 0 1 9 237z", rgb(0x34375A));
            c.fill_blend(rect(24.0, 240.4, 164.0, 3.4), 1.7, BLUE, LILAC);
            c.fill_blend(rect(184.0, 240.4, 164.0, 3.4), 1.7, LILAC, MINT);
        });
        let paw = if toy == Toy::Bongos { bongos(&h, accent) } else { keyboard(&h, accent) };
        for (mirrored, _) in arms.into_iter().filter(|a| a.1) {
            h.side(mirrored, CAT.0, || {
                h.at(Matrix3x2::rotation(6.0) * Matrix3x2::translation(118.0, paw), || {
                    h.part(LOWERED, fur, || {
                        h.fill(LOWERED_SOCK, belly);
                        h.line("M-8.5 8V17.5M8.5 8V17.5", 4.0, INK);
                    })
                });
                h.part("M52 172L37 166.5M61.5 156L50 144M50 189.5L35 190.7", INK, || {});
            });
        }
        // The head leans to the paw that is down.
        let lean = Matrix3x2::rotation((right as i32 - left as i32) as f32 * 3.0);
        let place = Matrix3x2::translation(186.0, if left || right { 99.0 } else { 95.5 });
        h.at(lean * place, || head(&h, coat, left && right, true, false, accent));
    }
}

/// Both toys tell how high a paw lies on them.
fn bongos(h: &Hand, accent: Color) -> f32 {
    let (light, dark) = (mix(accent, WHITE, 0.72), deep(accent, 0.75));
    let drums = "M77 190C78 205 80 217 84 225C91 237 151 237 158 225C162 217 164 205 165 190z\
        M207 190C208 205 210 217 214 225C221 237 281 237 288 225C292 217 294 205 295 190z";
    let shade = "M139 190C139 209 137 227 132 235C146 235 155 231 158 225C162 217 164 205 165 190z\
        M269 190C269 209 267 227 262 235C276 235 285 231 288 225C292 217 294 205 295 190z";
    let zigzag = "M83 210L92 222L106 211L121 226L136 211L150 222L159 210M213 210L222 222L236 211L251 226L266 211L280 222L289 210";
    let hoops = "M72 181.5V189.5A49 15 0 0 0 170 189.5V181.5zM202 181.5V189.5A49 15 0 0 0 300 189.5V181.5z";
    let skins = "M72 181.5A49 15 0 1 1 170 181.5A49 15 0 1 1 72 181.5zM202 181.5A49 15 0 1 1 300 181.5A49 15 0 1 1 202 181.5z";
    h.part("M160.5 204H211.5V219H160.5z", dark, || {});
    h.part(drums, accent, || {
        h.fill(shade, dark);
        h.line(zigzag, 5.0, light);
    });
    h.part(hoops, light, || {});
    h.part(skins, mix(accent, WHITE, 0.9), || {});
    168.0
}

fn keyboard(h: &Hand, accent: Color) -> f32 {
    let board = "M71 184H301A8 8 0 0 1 308 188.5L326.5 224.5A7 7 0 0 1 320 235H52A7 7 0 0 1 45.5 224.5L64 188.5A8 8 0 0 1 71 184z";
    // Every key is a short thick line.
    let keys = "M96 195h8.5m10.5 0h8.5m10.5 0h8.5m10.5 0h8.5m10.5 0h8.5m10.5 0h8.5m10.5 0h8.5m10.5 0h8.5m10.5 0h8.5m10.5 0h8.5m10.5 0h8.5\
        M71 205h10m10 0h10m10 0h10m10 0h10m10 0h10m10 0h10m10 0h10m10 0h10m10 0h10m10 0h10m10 0h10m10 0h10\
        M66 215h21m10 0h10.6m10.4 0h10.6m10.4 0h10.6m10.4 0h10.6m10.4 0h10.6m10.4 0h10.6m10.4 0h10.6m10.4 0h10.6m10.4 0h10.6\
        M60.5 225h11.5m10 0h11.5m10.5 0h11.5m10.5 0h120m10.5 0h11.5m10.5 0h11.5m10 0h11.5";
    h.part(board, deep(accent, 0.6), || {
        h.line(keys, 7.8, mix(accent, WHITE, 0.82));
        h.line("M77 195h8.5M285 215h21", 7.8, mix(accent, WHITE, 0.3));
    });
    196.5
}

// ---- the head that talks ----

/// Size of the talking head's picture in units.
pub const FACE: (f32, f32) = (216.0, 216.0);

/// A head that talks, for people who have no pictures of their own. `open`: the mouth is open. `blink`: eyes closed.
pub fn face(c: &Canvas, open: bool, blink: bool, fur: Color, accent: Color) {
    let accent = tame(accent);
    let coat @ [fur, _, belly] = coat(fur);
    for h in [true, false].into_iter().filter_map(|rim| Hand::new(c, rim)) {
        h.part("M64 149C37 158 28 184 26 210H190C188 184 179 158 152 149z", fur, || {
            h.fill("M83 144C74 170 76 193 81 210H135C140 193 142 170 133 144z", belly);
        });
        h.band("M72 146C88 168 128 168 144 146", 10.0, accent);
        h.part("M98 173A10 10 0 1 1 118 173A10 10 0 1 1 98 173z", rgb(0xFFD166), || h.fill("M105 167.5V178.5L114 173z", INK));
        h.at(Matrix3x2::translation(108.0, 95.0), || head(&h, coat, open, false, blink, accent));
    }
}

// ---- keys and mouse ----

const WELL: Color = alpha(rgb(0x0B0C13), 0.62);
const CAP: Color = alpha(rgb(0x26293A), 0.74);
const EDGE: Color = alpha(WHITE, 0.3);

/// One key cap filling `r`. `down`: pressed (accent coloured, a little lower), with a glow that reaches a quarter of
/// the height out of `r`.
pub fn key(c: &Canvas, r: Rect, name: &str, down: bool, accent: Color) {
    let accent = tame(accent);
    let s = r.w.min(r.h);
    let (radius, low, edge) = (s * 0.22, s * 0.09, (s * 0.025).max(1.0));
    if down {
        c.shadow(r, radius, s * 0.25, alpha(accent, 0.4));
    }
    c.fill(r, radius, WELL);
    c.outline(r, radius, edge, alpha(WHITE, 0.14));
    let cap = rect(r.x, r.y + if down { low } else { 0.0 }, r.w, r.h - low).inset(edge * 0.6);
    c.fill(cap, radius, if down { accent } else { CAP });
    c.outline(cap, radius, edge, if down { mix(accent, WHITE, 0.45) } else { EDGE });
    // Always the same letter size, enlarged: every other size would stay in memory for good.
    let st = style(40.0, 600).center();
    let (w, _) = c.gfx.measure(name, st, 1e4);
    let size = if name.chars().count() == 1 { 0.46 } else { 0.36 };
    // Fonts draw arrows small.
    let size = if "←↑→↓".contains(name) { 0.7 } else { size };
    let k = (s * size / 40.0).min(r.w * 0.8 / w.max(1.0));
    let ink = if down && bright(accent) > 0.42 { INK } else { rgb(0xF4F5FC) };
    c.shifted(cap.x + cap.w / 2.0, cap.y + cap.h / 2.0, k, || c.text(name, rect(-w, -30.0, 2.0 * w, 60.0), st, ink));
}

// 100 x 150, seen from above.
const SHELL: &str = "M50 1C80 1 96 15 98 46C99 70 99 84 98 102C95.5 133 78 149 50 149C22 149 4.5 133 2 102C1 84 1 70 2 46C4 15 20 1 50 1z";
const BUTTON: &str = "M47 6V62C32 62 18 64 6 69C5.5 62 6 54 6.5 46C8 20 21 7 47 6z";
const PALM: &str = "M50 67C32 67 18 69 6 74C5 84 5 93 6 102C9 129 25 144 50 144C75 144 91 129 94 102C95 93 95 84 94 74C82 69 68 67 50 67z";

/// A mouse filling `r` (made for 2 wide, 3 high). Which of left, middle, right button is pressed. The glow of a pressed
/// button reaches a tenth of the width out of `r`.
pub fn mouse(c: &Canvas, r: Rect, left: bool, middle: bool, right: bool, accent: Color) {
    let Some(h) = Hand::new(c, false) else { return };
    let accent = tame(accent);
    let k = (r.w / 100.0).min(r.h / 150.0);
    c.shifted(r.x + r.w / 2.0 - 50.0 * k, r.y + r.h / 2.0 - 75.0 * k, k, || {
        h.fill(SHELL, WELL);
        h.line(SHELL, 1.4, alpha(WHITE, 0.14));
        h.fill(PALM, CAP);
        h.line(PALM, 1.4, EDGE);
        for (mirrored, down) in [(false, left), (true, right)] {
            h.side(mirrored, 100.0, || {
                if down {
                    (1..9).for_each(|i| h.line(BUTTON, 3.8 * i as f32, alpha(accent, 0.08)));
                }
                h.fill(BUTTON, if down { accent } else { CAP });
                h.line(BUTTON, 1.4, if down { mix(accent, WHITE, 0.45) } else { EDGE });
            });
        }
        let roll = rect(43.0, 20.0, 14.0, 32.0);
        c.fill(roll.inset(-4.0), 11.0, WELL);
        c.fill(roll, 7.0, if middle { accent } else { alpha(WHITE, 0.55) });
    });
}
