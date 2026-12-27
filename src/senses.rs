//! What mouse, keyboard and microphone are doing right now, for the things on a video that react to them.
//! Nothing is written down or passed on: a key is a bit that is set while it is held, and of what was pressed only the
//! last few keys are known. Without such a thing in the video, or without a video, nobody listens at all.

use crate::audio;
use crate::config::key_name;
use crate::engine::spawn;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU8, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::thread::park_timeout;
use std::time::Duration;
use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{CLSCTX_ALL, CoTaskMemFree};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Input::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, Result};

/// Held keys by their number.
static KEYS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
/// How many keys were pressed so far, and the last ones.
static PRESSED: AtomicU32 = AtomicU32::new(0);
static LATEST: [AtomicU8; 16] = [const { AtomicU8::new(0) }; 16];
static LISTENING: AtomicBool = AtomicBool::new(false);

/// The picture is zoomed in by the shortcut.
pub static ZOOM: AtomicBool = AtomicBool::new(false);
/// The key that has to stay down for that, or 0.
pub static ZOOM_KEY: AtomicU8 = AtomicU8::new(0);
/// When the recording began, with every break since taken out, and since when it has been having one (0: not at all).
pub static SINCE: AtomicI64 = AtomicI64::new(0);
pub static BREAK: AtomicI64 = AtomicI64::new(0);
/// The microphone is switched off in the program.
pub static MUTED: AtomicBool = AtomicBool::new(false);

pub fn zoomed() -> bool {
    let key = ZOOM_KEY.load(Relaxed);
    if key != 0 && !down(VIRTUAL_KEY(key as u16)) {
        ZOOM.store(false, Relaxed);
    }
    ZOOM.load(Relaxed)
}

/// How long the recording is at the moment `t`.
pub fn recorded(t: i64) -> i64 {
    let (since, pause) = (SINCE.load(Relaxed), BREAK.load(Relaxed));
    if since == 0 { 0 } else { (if pause != 0 { t.min(pause) } else { t } - since).max(0) }
}

/// Begins or ends listening to the keyboard. Windows then tells `window` about keys whoever they are meant for, but
/// not those meant for programs that run as administrator.
pub fn listen(window: HWND, on: bool) {
    if LISTENING.swap(on, Relaxed) == on {
        return;
    }
    let keyboard = RAWINPUTDEVICE {
        usUsagePage: 1,
        usUsage: 6,
        dwFlags: if on { RIDEV_INPUTSINK } else { RIDEV_REMOVE },
        hwndTarget: if on { window } else { HWND::default() },
    };
    unsafe {
        let _ = RegisterRawInputDevices(&[keyboard], size_of::<RAWINPUTDEVICE>() as u32);
    }
    KEYS.iter().for_each(|k| k.store(0, Relaxed));
    LATEST.iter().for_each(|k| k.store(0, Relaxed));
}

/// Takes a WM_INPUT message.
pub fn hear(input: LPARAM) {
    let mut raw = RAWINPUT::default();
    let mut size = size_of::<RAWINPUT>() as u32;
    let key = unsafe {
        let got = GetRawInputData(HRAWINPUT(input.0 as _), RID_INPUT, Some(&mut raw as *mut _ as _), &mut size, size_of::<RAWINPUTHEADER>() as u32);
        if got == u32::MAX || raw.header.dwType != RIM_TYPEKEYBOARD.0 {
            return;
        }
        raw.data.keyboard
    };
    let (up, right) = (key.Flags as u32 & RI_KEY_BREAK != 0, key.Flags as u32 & RI_KEY_E0 != 0);
    // Windows does not tell left from right here.
    let side = match VIRTUAL_KEY(key.VKey) {
        VK_SHIFT => if key.MakeCode == 0x36 { VK_RSHIFT } else { VK_LSHIFT },
        VK_CONTROL => if right { VK_RCONTROL } else { VK_LCONTROL },
        VK_MENU => if right { VK_RMENU } else { VK_LMENU },
        k => k,
    };
    if side.0 < 255 {
        press(side.0 as u8, !up);
    }
}

pub fn press(key: u8, down: bool) {
    let (word, bit) = (&KEYS[key as usize / 64], 1u64 << (key % 64));
    if !down {
        word.fetch_and(!bit, Relaxed);
    } else if word.fetch_or(bit, Relaxed) & bit == 0 {
        // Not again and again while it is held.
        let n = PRESSED.load(Relaxed);
        LATEST[n as usize % LATEST.len()].store(key, Relaxed);
        PRESSED.store(n.wrapping_add(1), Relaxed);
    }
}

/// Number of keys pressed so far.
pub fn pressed() -> u32 {
    PRESSED.load(Relaxed)
}

/// The key that was pressed as number `n`; only the last few are known.
pub fn latest(n: u32) -> u8 {
    LATEST[n as usize % LATEST.len()].load(Relaxed)
}

/// Stands for the right Alt key where it is there for typing. No key has this number.
pub const ALT_GR: u8 = 255;

/// The held keys. Those that were let go while Windows did not tell us, for example on its lock screen, are taken out.
pub fn held() -> [u64; 4] {
    let mut keys = [0, 1, 2, 3].map(|i| KEYS[i].load(Relaxed));
    for (i, word) in keys.iter_mut().enumerate() {
        let mut left = *word;
        while left != 0 {
            let bit = left & left.wrapping_neg();
            if !cfg!(test) && !down(VIRTUAL_KEY((i * 64) as u16 + bit.trailing_zeros() as u16)) {
                *word &= !bit;
                KEYS[i].fetch_and(!bit, Relaxed);
            }
            left &= !bit;
        }
    }
    // On such keyboards Windows also holds down the left Ctrl key then.
    if is_held(&keys, VK_RMENU.0 as u8) && (is_held(&keys, VK_LCONTROL.0 as u8) || !cfg!(test) && down(VK_LCONTROL)) {
        keys[3] |= 1 << 63;
    }
    keys
}

/// The number of every held key.
pub fn each(keys: [u64; 4]) -> impl Iterator<Item = u8> {
    (0..=255u8).filter(move |&k| keys[k as usize / 64] >> (k % 64) & 1 == 1)
}

/// Left and right one of a key there are two of.
pub fn sides(key: u8) -> (u8, u8) {
    let (left, right) = match VIRTUAL_KEY(key as u16) {
        VK_SHIFT => (VK_LSHIFT, VK_RSHIFT),
        VK_CONTROL => (VK_LCONTROL, VK_RCONTROL),
        VK_MENU => (VK_LMENU, VK_RMENU),
        VK_LWIN => (VK_LWIN, VK_RWIN),
        k => (k, k),
    };
    (left.0 as u8, right.0 as u8)
}

/// Either one will do if there are two.
pub fn is_held(keys: &[u64; 4], key: u8) -> bool {
    let (left, right) = sides(key);
    [key, left, right].iter().any(|&k| keys[k as usize / 64] >> (k % 64) & 1 == 1)
}

fn down(key: VIRTUAL_KEY) -> bool {
    unsafe { GetAsyncKeyState(key.0 as i32) < 0 }
}

/// What stands on the cap of a key. `None` for keys that nobody would want to see.
pub fn cap(key: u8) -> Option<String> {
    let name = match VIRTUAL_KEY(key as u16) {
        VK_LCONTROL | VK_RCONTROL | VK_CONTROL => "Ctrl",
        VK_LSHIFT | VK_RSHIFT | VK_SHIFT => "Shift",
        VK_LMENU | VK_RMENU | VK_MENU => "Alt",
        VK_LWIN | VK_RWIN => "Win",
        VK_ESCAPE => "Esc",
        VK_CAPITAL => "Caps",
        VK_LEFT => "←",
        VK_UP => "↑",
        VK_RIGHT => "→",
        VK_DOWN => "↓",
        VK_SNAPSHOT => "Print",
        VK_DELETE => "Del",
        VK_INSERT => "Ins",
        _ => return key_name(key as u32),
    };
    Some(name.into())
}

/// Ctrl, Alt, Shift and the Windows key, left or right.
pub fn is_modifier(key: u8) -> bool {
    matches!(VIRTUAL_KEY(key as u16), VK_LCONTROL | VK_RCONTROL | VK_LSHIFT | VK_RSHIFT | VK_LMENU | VK_RMENU | VK_LWIN | VK_RWIN)
}

pub const LEFT: u8 = 1;
pub const RIGHT: u8 = 2;
pub const MIDDLE: u8 = 4;

#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Mouse {
    /// On the desktop, in pixels.
    pub x: i32,
    pub y: i32,
    /// `LEFT | ...`
    pub buttons: u8,
    /// How often each of them went down so far.
    clicks: [u8; 3],
    /// The present shape (HCURSOR); 0 while there is none.
    pub shape: isize,
}

impl Mouse {
    /// The buttons that went down since `before`, even if they are up again already.
    pub fn pressed(&self, before: &Mouse) -> u8 {
        let new = [LEFT, RIGHT, MIDDLE].iter().zip(self.clicks.iter().zip(before.clicks)).filter(|(_, (now, then))| **now != *then);
        new.fold(self.buttons & !before.buttons, |all, (bit, _)| all | bit)
    }
}

pub fn mouse() -> Mouse {
    // Windows tells only the first who asks that there was a click. Recording and preview both do.
    static CLICKS: Mutex<[u8; 3]> = Mutex::new([0; 3]);
    let mut clicks = CLICKS.lock().unwrap();
    unsafe {
        let mut c = CURSORINFO { cbSize: size_of::<CURSORINFO>() as u32, ..Default::default() };
        let _ = GetCursorInfo(&mut c);
        let states = [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON].map(|k| GetAsyncKeyState(k.0 as i32) as u16);
        let swapped = states[0] | states[1] != 0 && GetSystemMetrics(SM_SWAPBUTTON) != 0;
        let mut buttons = 0;
        for (i, state) in states.into_iter().enumerate() {
            let i = if swapped && i < 2 { 1 - i } else { i };
            // The lowest bit: it went down since the last look.
            clicks[i] = clicks[i].wrapping_add(state as u8 & 1);
            buttons |= ((state >> 15) as u8) << i;
        }
        let shape = if c.flags == CURSOR_SHOWING { c.hCursor.0 as isize } else { 0 };
        Mouse { x: c.ptScreenPos.x, y: c.ptScreenPos.y, buttons, clicks: *clicks, shape }
    }
}

/// How loud the microphone is. A thread keeps to the one that recordings use, also when Windows changes to another one
/// or somebody plugs it in, and lets go of it while it is switched off in the program.
pub struct Ear(Arc<Mutex<Option<Mic>>>);

/// Windows measures how loud it is as long as somebody uses it.
struct Mic {
    id: String,
    meter: IAudioMeterInformation,
    /// Uses it without ever taking a sound out.
    client: IAudioClient,
}

// Windows' sound objects may be used from any thread that runs COM the way ours do.
unsafe impl Send for Mic {}

impl Ear {
    /// `device`: as in the settings; empty = whatever Windows uses.
    pub fn new(device: &str) -> Ear {
        let muted = || MUTED.load(Relaxed);
        let first = if muted() { None } else { Mic::open(device, None) };
        let (ear, device) = (Ear(Arc::new(Mutex::new(first))), device.to_string());
        let theirs = Arc::downgrade(&ear.0);
        spawn("ear", move || {
            let mut was = muted();
            for n in 1u32.. {
                park_timeout(Duration::from_millis(250));
                let Some(ear) = theirs.upgrade() else { return };
                let off = muted();
                if off {
                    *ear.lock().unwrap() = None;
                } else if was || n % 8 == 0 {
                    let present = ear.lock().unwrap().as_ref().filter(|m| m.level().is_ok()).map(|m| m.id.clone());
                    if let Some(new) = Mic::open(&device, present.as_deref()) {
                        *ear.lock().unwrap() = Some(new);
                    }
                }
                was = off;
            }
        });
        ear
    }

    /// 0 to 1.
    pub fn level(&self) -> f32 {
        self.0.lock().unwrap().as_ref().and_then(|m| m.level().ok()).unwrap_or(0.0)
    }

    /// It is switched on, but there is none.
    pub fn missing(&self) -> bool {
        !MUTED.load(Relaxed) && self.0.lock().unwrap().is_none()
    }
}

impl Mic {
    /// The one that a recording takes, unless that is `present`.
    fn open(device: &str, present: Option<&str>) -> Option<Mic> {
        let open = || unsafe {
            let all = audio::devices()?;
            let mic = if device.is_empty() { all.GetDefaultAudioEndpoint(eCapture, eCommunications)? } else { all.GetDevice(&HSTRING::from(device))? };
            let id = audio::id(&mic)?;
            if present == Some(&id) {
                return Ok(None);
            }
            let client: IAudioClient = mic.Activate(CLSCTX_ALL, None)?;
            let format = client.GetMixFormat()?;
            let ready = client.Initialize(AUDCLNT_SHAREMODE_SHARED, 0, 1_000_000, 0, format, None);
            CoTaskMemFree(Some(format as _));
            ready?;
            client.Start()?;
            Ok::<_, windows::core::Error>(Some(Mic { id, meter: mic.Activate(CLSCTX_ALL, None)?, client }))
        };
        open().ok().flatten()
    }

    fn level(&self) -> Result<f32> {
        unsafe { self.meter.GetPeakValue() }
    }
}

impl Drop for Mic {
    fn drop(&mut self) {
        let _ = unsafe { self.client.Stop() };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_click_is_not_missed() {
        let before = Mouse { buttons: RIGHT, clicks: [255, 3, 7], ..Default::default() };
        assert_eq!(before.pressed(&before), 0);
        // Left went down and up again, right is still down, the middle one was pressed and nobody counted it.
        let now = Mouse { buttons: RIGHT | MIDDLE, clicks: [0, 3, 7], ..before };
        assert_eq!((now.pressed(&before), now.pressed(&now)), (LEFT | MIDDLE, 0));
    }

    #[test]
    fn keys_count_once_while_they_are_held() {
        let n = pressed();
        press(b'A', true);
        press(b'A', true);
        press(VK_RCONTROL.0 as u8, true);
        assert_eq!((pressed() - n, latest(n), latest(n + 1)), (2, b'A', VK_RCONTROL.0 as u8));
        assert!(is_held(&held(), b'A') && is_held(&held(), VK_RCONTROL.0 as u8) && !is_held(&held(), b'B'));
        // Right Alt together with left Ctrl is one key, for typing.
        press(VK_RMENU.0 as u8, true);
        assert!(!is_held(&held(), ALT_GR));
        press(VK_LCONTROL.0 as u8, true);
        assert!(is_held(&held(), ALT_GR));
        [b'A', VK_RCONTROL.0 as u8, VK_RMENU.0 as u8, VK_LCONTROL.0 as u8].into_iter().for_each(|k| press(k, false));
        assert_eq!(held(), [0; 4]);
        assert_eq!((cap(b'A').as_deref(), cap(VK_LSHIFT.0 as u8).as_deref(), cap(VK_LEFT.0 as u8).as_deref()), (Some("A"), Some("Shift"), Some("←")));
    }
}
