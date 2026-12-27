//! The countdown before a recording: a big number in the middle of what will be recorded, in a ring that runs out.
//! It lets clicks through, goes when the recorder has its first picture, and is never in the video.

use crate::app::{Status, Target};
use crate::config::{Config, Theme};
use crate::gfx::*;
use crate::hud::{PACE, animations, plate};
use crate::ink::path;
use crate::ring::SEC;
use crate::video::now;
use crate::win::{Input, Layer, Window, screen};
use std::f32::consts::TAU;
use std::rc::Rc;
use std::time::Instant;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{HMONITOR, IntersectRect, MONITOR_DEFAULTTONEAREST, MonitorFromWindow};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::Result;

/// Radius of the disc, and the room around it for its shadow.
const DISC: f32 = 78.0;
const PAD: f32 = 14.0;
const NUMBER: Style = style(76.0, 600).center().clock();

pub struct Count {
    gfx: Rc<Gfx>,
    theme: Theme,
    calm: bool,
    pub target: Target,
    /// When the recording is to begin (100 ns, performance clock).
    pub end: i64,
    length: i64,
    /// The recorder was told. The number stays until its first picture is there: whoever sees it go can begin.
    pub told: bool,
    /// Since when no picture of the screen shows the number any more ...
    secret: Option<i64>,
    /// ... and how long that must be so. The recorder runs already, and its last few pictures get into the video too.
    quiet: i64,
    window: Window,
    layer: Layer,
    drawn: Instant,
}

impl Count {
    pub fn open(gfx: Rc<Gfx>, cfg: &Config, status: &Status, target: Target) -> Result<Count> {
        let ex = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_TOOLWINDOW;
        let ((x, y), scale) = middle(target);
        let window = Window::new("VDEE countdown", WS_POPUP, ex, x, y, 1, 1)?;
        window.hide_from_capture(status.filmed);
        // ponytail: keeps this size if the program is moved to a screen with another scale meanwhile.
        window.set_scale(scale);
        let side = ((DISC + PAD) * 2.0 * scale).ceil() as i32;
        let length = cfg.countdown as i64 * SEC;
        let mut count = Count {
            layer: Layer::new(&gfx, side, side)?,
            gfx,
            theme: cfg.theme,
            calm: !animations(cfg),
            target,
            end: now() + length,
            length,
            told: false,
            secret: None,
            quiet: (SEC / 10).max(SEC * 5 / cfg.fps as i64),
            window,
            drawn: Instant::now(),
        };
        count.draw(length);
        count.window.show(false);
        Ok(count)
    }

    /// True while it needs every refresh of the screen.
    pub fn tick(&mut self, status: &Status) -> bool {
        let left = self.end - now();
        if left <= self.quiet {
            self.secret.get_or_insert_with(now);
        }
        // A single program is filmed without what lies above it.
        let filmed = self.secret.is_some() && !matches!(self.target, Target::Program(_));
        self.window.hide_from_capture(status.filmed || filmed);
        let mut stale = false;
        while let Some(i) = self.window.next() {
            stale |= matches!(i, Input::Timer | Input::Paint | Input::Theme);
        }
        if stale || (!self.calm && self.drawn.elapsed() >= PACE) {
            self.draw(left);
        }
        !self.calm || self.secret.is_some()
    }

    /// Time to tell the recorder.
    pub fn due(&self) -> bool {
        let t = now();
        self.secret.is_some_and(|since| t - since >= self.quiet) && t >= self.end
    }

    fn draw(&mut self, left: i64) {
        let ((x, y), side) = (middle(self.target).0, self.layer.width / 2);
        let (pal, calm, f) = (Palette::of(self.theme), self.calm, face(left, self.length));
        // It fades in, and every number comes a little bigger than it stays.
        let on = |t: f32| if calm { 1.0 } else { ease_out(t) };
        let (a, new) = (on(f.since / 0.3), on(f.age / 0.4));
        let _ = self.layer.draw(&self.gfx, &self.window, x - side, y - side, |c| {
            let (m, r) = (DISC + PAD, DISC - 13.0);
            plate(c, pal, rect(PAD, PAD, DISC * 2.0, DISC * 2.0), DISC, a);
            c.ring(m, m, r, 6.0, alpha(pal.text, 0.07 * a));
            let dot = |i: i32| ((1.0 - f.ring * i as f32 / 60.0 - 0.25) * TAU).sin_cos();
            let line: Vec<_> = (0..=60).map(dot).map(|(sin, cos)| (m + r * cos, m + r * sin)).collect();
            let colors = [(0.0, BLUE), (0.5, LILAC), (1.0, MINT)].map(|(at, c)| (at, alpha(c, a)));
            if let (Ok(g), Ok(brush)) = (path(c.gfx, &line, false), c.blend((m - r, m - r), (m + r, m + r), &colors)) {
                unsafe { c.rt.DrawGeometry(&g, &brush, 6.0, &c.gfx.round) };
            }
            // Digits stand higher than the middle of their line.
            let place = rect(m - DISC, m - DISC - 4.5, DISC * 2.0, DISC * 2.0);
            c.scaled(m, m, 1.25 - 0.25 * new, || c.text(&f.number.to_string(), place, NUMBER, alpha(pal.text, (0.3 + 0.7 * new) * a)));
        });
        self.drawn = Instant::now();
        if calm {
            // Until the next number, or until `tick` has to look at the time.
            let wait = ((left - 1) % SEC).min(left - self.quiet);
            let wait = if wait > 0 { wait } else { SEC };
            unsafe { SetTimer(Some(self.window.hwnd), 1, (wait / 10_000) as u32 + 2, None) };
        }
    }
}

/// What there is to see.
struct Face {
    number: i64,
    /// Seconds since this number came, and since the first one came.
    age: f32,
    since: f32,
    /// How much of the ring is left, 1..0.
    ring: f32,
}

fn face(left: i64, length: i64) -> Face {
    let secs = |t: i64| t as f32 / SEC as f32;
    // The last one stays when the recorder needs longer than usual.
    let number = ((left + SEC - 1) / SEC).max(1);
    Face { number, age: secs(number * SEC - left), since: secs(length - left), ring: (secs(left) / secs(length)).clamp(0.0, 1.0) }
}

/// The middle of what will be recorded, in pixels of the desktop, and the scale there.
fn middle(target: Target) -> ((i32, i32), f32) {
    let mut r = RECT::default();
    let monitor = match target {
        Target::Screen(m) => HMONITOR(m as _),
        Target::Program(w) => unsafe {
            let _ = GetWindowRect(HWND(w as _), &mut r);
            MonitorFromWindow(HWND(w as _), MONITOR_DEFAULTTONEAREST)
        },
        Target::Part(m, [x, y, w, h]) => {
            let s = screen(HMONITOR(m as _)).0;
            r = RECT { left: s.left + x, top: s.top + y, right: s.left + x + w, bottom: s.top + y + h };
            HMONITOR(m as _)
        }
    };
    let (all, _, k) = screen(monitor);
    // Only what can be seen of a window counts; of a minimised one that is nothing.
    let mut seen = RECT::default();
    if !unsafe { IntersectRect(&mut seen, &r, &all) }.as_bool() {
        seen = all;
    }
    (((seen.left + seen.right) / 2, (seen.top + seen.bottom) / 2), k)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_down() {
        let at = |tenths: i64| face(3 * SEC - tenths * SEC / 10, 3 * SEC);
        assert_eq!([0, 1, 9, 10, 19, 20, 29, 30, 45].map(|t| at(t).number), [3, 3, 3, 2, 2, 1, 1, 1, 1]);
        assert_eq!([0, 15, 30, 45].map(|t| at(t).ring), [1.0, 0.5, 0.0, 0.0]);
        assert!((at(12).age - 0.2).abs() < 1e-5 && (at(12).since - 1.2).abs() < 1e-5);
    }

    #[test]
    fn nobody_can_film_the_number_when_the_recorder_starts() {
        let gfx = Rc::new(Gfx::new().unwrap());
        for (target, filmed) in [(Target::Screen(0), WDA_EXCLUDEFROMCAPTURE), (Target::Program(0), WDA_NONE)] {
            let mut c = Count {
                gfx: gfx.clone(),
                theme: Theme::Auto,
                calm: false,
                target,
                end: now() + 2 * SEC,
                length: 3 * SEC,
                told: false,
                secret: None,
                quiet: SEC / 10,
                window: Window::new("test", WS_POPUP, WS_EX_LAYERED, 0, 0, 1, 1).unwrap(),
                layer: Layer::new(&gfx, 8, 8).unwrap(),
                drawn: Instant::now(),
            };
            let seen = |c: &mut Count| {
                assert!(c.tick(&Status::default()));
                let mut how = 0;
                unsafe { GetWindowDisplayAffinity(c.window.hwnd, &mut how).unwrap() };
                (WINDOW_DISPLAY_AFFINITY(how), c.due())
            };
            assert_eq!(seen(&mut c), (WDA_NONE, false));
            // The PC was busy, and suddenly it is over: hidden first, and told only when that is so for a while.
            c.end = now() - SEC;
            assert_eq!(seen(&mut c), (filmed, false));
            c.secret = Some(now() - c.quiet);
            assert_eq!(seen(&mut c), (filmed, true));
            // Never before its time.
            c.end = now() + c.quiet / 2;
            assert_eq!(seen(&mut c), (filmed, false));
        }
    }
}
