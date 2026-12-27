//! Settings: one small text file, `name = value` per line, written only when something changed.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::Duration;
use std::{env, fs, io, thread};

/// How a setting is written to and read from the file.
pub trait Value: Sized {
    fn show(&self) -> String;
    fn read(s: &str) -> Option<Self>;
}

macro_rules! plain_value {
    ($($t:ty),*) => {$(impl Value for $t {
        fn show(&self) -> String { self.to_string() }
        fn read(s: &str) -> Option<Self> { s.parse().ok() }
    })*};
}
plain_value!(bool, u32);

impl Value for f32 {
    fn show(&self) -> String {
        format!("{self:.4}")
    }
    fn read(s: &str) -> Option<Self> {
        s.parse().ok().filter(|v: &f32| v.is_finite())
    }
}

/// A colour as 0xRRGGBB, written "#RRGGBB".
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub struct Rgb(pub u32);

impl Value for Rgb {
    fn show(&self) -> String {
        format!("#{:06X}", self.0)
    }
    fn read(s: &str) -> Option<Self> {
        let digits = s.strip_prefix('#').filter(|d| d.len() == 6)?;
        u32::from_str_radix(digits, 16).ok().map(Rgb)
    }
}

impl Value for String {
    fn show(&self) -> String {
        self.replace('\\', "\\\\").replace('\r', "").replace('\n', "\\n")
    }
    fn read(s: &str) -> Option<Self> {
        let mut out = String::new();
        let mut it = s.chars();
        while let Some(c) = it.next() {
            match c {
                '\\' => match it.next()? {
                    'n' => out.push('\n'),
                    c => out.push(c),
                },
                c => out.push(c),
            }
        }
        Some(out)
    }
}

impl Value for [i32; 4] {
    fn show(&self) -> String {
        self.map(|v| v.to_string()).join(" ")
    }
    fn read(s: &str) -> Option<Self> {
        s.split(' ').filter_map(|v| v.parse().ok()).collect::<Vec<_>>().try_into().ok()
    }
}

impl Value for PathBuf {
    fn show(&self) -> String {
        self.display().to_string()
    }
    fn read(s: &str) -> Option<Self> {
        (!s.is_empty()).then(|| s.into())
    }
}

/// A short list to pick from; written by name.
macro_rules! choice {
    ($(#[$doc:meta])* $name:ident { $($v:ident),* }) => {
        $(#[$doc])*
        #[derive(Clone, Copy, PartialEq, Eq, Debug)]
        pub enum $name { $($v),* }
        impl Value for $name {
            fn show(&self) -> String { format!("{self:?}") }
            fn read(s: &str) -> Option<Self> { $(if s == stringify!($v) { return Some(Self::$v); })* None }
        }
    };
}
pub(crate) use choice;

choice!(Quality { Small, Balanced, High, Custom });
choice!(Codec { H264, Hevc });
choice!(Theme { Auto, Dark, Light });
choice!(
    /// Shape of the video: like the screen, 9:16 or 1:1.
    Shape { Screen, Upright, Square }
);
choice!(Corner { TopLeft, TopRight, BottomLeft, BottomRight });

/// A set of settings: one line of text each.
macro_rules! settings {
    ($(#[$about:meta])* $set:ident { $($(#[$doc:meta])* $name:ident: $t:ty = $default:expr;)* }) => {
        $(#[$about])*
        #[derive(Clone, PartialEq, Debug)]
        pub struct $set { $($(#[$doc])* pub $name: $t),* }
        impl Default for $set {
            fn default() -> Self { $set { $($name: $default),* } }
        }
        impl $set {
            pub fn to_text(&self) -> String {
                let mut s = String::new();
                $(s += &format!("{} = {}\n", stringify!($name), $crate::config::Value::show(&self.$name));)*
                s
            }
            /// Unknown or damaged lines change nothing.
            pub fn read(&mut self, line: &str) {
                let Some((k, v)) = line.split_once('=') else { return };
                let (k, v) = (k.trim(), v.strip_prefix(' ').unwrap_or(v));
                $(if k == stringify!($name) {
                    if let Some(v) = <$t as $crate::config::Value>::read(v) { self.$name = v; }
                })*
            }
        }
    };
}
pub(crate) use settings;

settings!(Config {
    // ---- picture ----
    quality: Quality = Quality::Balanced;
    /// Megabits per second, used when `quality` is `Custom`.
    mbps: u32 = 20;
    /// Picture height; 0 = same as the screen.
    height: u32 = 0;
    fps: u32 = 60;
    codec: Codec = Codec::H264;
    cursor: bool = true;
    /// Write every picture even when nothing moves (some video editors want this).
    steady: bool = false;
    shape: Shape = Shape::Screen;
    /// The part of a screen that was recorded last: left, top, width and height in pixels.
    part: [i32; 4] = [0; 4];

    // ---- studio ----
    /// Recordings show what was set up on the Studio page.
    studio: bool = true;
    /// Replays as well.
    studio_replay: bool = false;
    /// Number of the scene that is in use.
    scene: u32 = 0;
    /// Seconds before a recording begins.
    countdown: u32 = 3;

    // ---- instant replay ----
    replay_secs: u32 = 120;
    replay_auto: bool = false;
    /// Keep the replay in the temp folder instead of memory.
    replay_disk: bool = false;

    // ---- sound ----
    pc_sound: bool = true;
    /// Percent, 0-200.
    pc_volume: u32 = 100;
    /// When recording one program, leave out the sound of all others.
    app_sound_only: bool = false;
    mic: bool = false;
    mic_volume: u32 = 100;
    /// Device id; empty = whatever Windows uses.
    mic_device: String = String::new();
    mic_own_track: bool = false;
    /// Take out steady noise.
    mic_clean: bool = false;
    sound_kbps: u32 = 160;

    // ---- shortcuts ----
    // ponytail: AltGr counts as Ctrl+Alt, so Polish keyboards need others for z, x and s; pick per layout if asked.
    key_menu: Hotkey = Hotkey::new(CTRL | ALT, b'Z');
    key_record: Hotkey = Hotkey::new(CTRL | ALT, b'X');
    key_save_replay: Hotkey = Hotkey::new(CTRL | ALT, b'S');
    key_replay: Hotkey = Hotkey::new(CTRL | ALT, b'D');
    key_mic: Hotkey = Hotkey::new(CTRL | ALT, b'V');
    // These only exist while a recording runs.
    key_pause: Hotkey = Hotkey::new(CTRL | ALT, b'P');
    /// Not M: NVIDIA's overlay uses that for the microphone.
    key_mark: Hotkey = Hotkey::new(CTRL | ALT, b'B');
    key_draw: Hotkey = Hotkey::new(CTRL | ALT, b'W');
    key_zoom: Hotkey = Hotkey::new(CTRL | ALT, b'A');
    key_scene: Hotkey = Hotkey::new(CTRL | ALT, b'N');
    key_count: Hotkey = Hotkey::new(CTRL | ALT, b'C');

    // ---- folders ----
    videos: PathBuf = default_videos();
    temp: PathBuf = env::temp_dir().join("VDEE");
    /// Sort videos into one folder per program.
    app_folders: bool = false;
    /// Stop recording when the drive has less than this many GB left.
    min_free_gb: u32 = 2;

    // ---- webhook ----
    share: bool = false;
    webhook: String = String::new();
    share_text: String = String::new();
    share_replays: bool = true;
    share_recordings: bool = true;
    share_limit_mb: u32 = 10;
    /// Too big for the webhook: send a smaller copy (true) or don't send (false).
    share_shrink: bool = true;

    // ---- look ----
    theme: Theme = Theme::Auto;
    status: bool = true;
    status_corner: Corner = Corner::BottomRight;
    notices: bool = true;
    /// Menu, status and messages can be seen through Parsec and the like even while the whole screen is recorded.
    /// They are in the video then.
    on_shared: bool = false;
    animate: bool = true;
    start_with_windows: bool = false;
    /// False until the welcome notice was shown.
    welcomed: bool = false;
});

/// One of our text files.
pub struct Paper {
    name: &'static str,
    /// Something in it was lost while reading. The next `write` keeps a copy of it.
    damaged: AtomicBool,
}

pub static SETTINGS: Paper = Paper { name: "settings.txt", damaged: AtomicBool::new(false) };
pub static STUDIO: Paper = Paper { name: "studio.txt", damaged: AtomicBool::new(false) };

impl Paper {
    pub fn damaged(&self) -> bool {
        self.damaged.load(Relaxed)
    }

    /// Nothing if there is no such file yet.
    pub fn read(&self) -> String {
        // A virus scanner or a backup may hold on to the file for a moment.
        for _ in 0..30 {
            match fs::read(Config::home().join(self.name)) {
                Ok(bytes) => {
                    let (text, all) = readable(&bytes);
                    self.damaged.store(!all, Relaxed);
                    return text;
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => return String::new(),
                Err(_) => thread::sleep(Duration::from_millis(100)),
            }
        }
        self.damaged.store(true, Relaxed);
        String::new()
    }

    /// Only when that would change something.
    pub fn write(&self, text: &str) -> io::Result<()> {
        let path = Config::home().join(self.name);
        if fs::read(&path).is_ok_and(|t| t == text.as_bytes()) {
            return Ok(());
        }
        if self.damaged() {
            match fs::copy(&path, path.with_extension("old")) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
            self.damaged.store(false, Relaxed);
        }
        write_safely(&path, text)
    }
}

/// The lines that are text, and whether that was all of them.
fn readable(bytes: &[u8]) -> (String, bool) {
    let lines = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes).split(|&b| b == b'\n').map(str::from_utf8);
    let all = lines.clone().all(|l| l.is_ok());
    (lines.flatten().collect::<Vec<_>>().join("\n"), all)
}

impl Config {
    pub fn from_text(text: &str) -> Self {
        let mut c = Self::default();
        text.lines().for_each(|l| c.read(l));
        c.tidy();
        c
    }

    /// All shortcuts with the names of their settings. The last six only work during a recording, and the last three of
    /// those only while a scene of the Studio is in a video.
    pub fn keys(&mut self) -> [(&'static str, &mut Hotkey); 11] {
        [
            ("key_menu", &mut self.key_menu),
            ("key_record", &mut self.key_record),
            ("key_save_replay", &mut self.key_save_replay),
            ("key_replay", &mut self.key_replay),
            ("key_mic", &mut self.key_mic),
            ("key_pause", &mut self.key_pause),
            ("key_mark", &mut self.key_mark),
            ("key_draw", &mut self.key_draw),
            ("key_zoom", &mut self.key_zoom),
            ("key_scene", &mut self.key_scene),
            ("key_count", &mut self.key_count),
        ]
    }

    fn tidy(&mut self) {
        self.countdown = self.countdown.min(10);
        self.mbps = self.mbps.clamp(1, 150);
        self.fps = self.fps.clamp(10, 240);
        self.replay_secs = self.replay_secs.clamp(10, 1800);
        self.pc_volume = self.pc_volume.min(200);
        self.mic_volume = self.mic_volume.min(200);
        if ![96, 128, 160, 192].contains(&self.sound_kbps) {
            self.sound_kbps = 160;
        }
        self.share_limit_mb = self.share_limit_mb.clamp(1, 500);
        self.min_free_gb = self.min_free_gb.clamp(1, 1000);
    }

    /// `%APPDATA%\VDEE`, or the folder named by `VDEE_HOME`.
    pub fn home() -> PathBuf {
        static HOME: OnceLock<PathBuf> = OnceLock::new();
        HOME.get_or_init(|| match env::var_os("VDEE_HOME") {
            Some(folder) => folder.into(),
            None => taken_over(Path::new(&env::var_os("APPDATA").unwrap_or_default())),
        })
        .clone()
    }

    pub fn load() -> Self {
        Self::from_text(&SETTINGS.read())
    }

    pub fn save(&self) -> io::Result<()> {
        SETTINGS.write(&self.to_text())
    }

    /// Average megabits per second for a picture of this size.
    pub fn video_mbps(&self, width: u32, height: u32) -> f32 {
        // Bits per pixel; 1080p60 gives 6 / 12 / 25 Mbps.
        let bits = match self.quality {
            Quality::Custom => return self.mbps as f32,
            Quality::Small => 0.048,
            Quality::Balanced => 0.096,
            Quality::High => 0.2,
        };
        let pixels = (width * height) as f32;
        // Bigger pictures and higher frame rates need fewer bits per pixel.
        let size = (pixels / 2_073_600.0).powf(0.85) * 2_073_600.0;
        let rate = (self.fps as f32 / 60.0).powf(0.7) * 60.0;
        let codec = if self.codec == Codec::Hevc { 0.65 } else { 1.0 };
        (size * rate * bits * codec / 1e6).clamp(0.5, 150.0)
    }
}

/// The program was called VDRelay until December 2026, and its folders move on with it. While something holds on to one it is used
/// where it is, and the next start tries again.
pub fn taken_over(data: &Path) -> PathBuf {
    let (now, before) = (data.join("VDEE"), data.join("VDRelay"));
    if !now.exists() && before.exists() && fs::rename(&before, &now).is_err() { before } else { now }
}

/// Replaces a small text file in one go, so that there is always either the old or the new one.
fn write_safely(path: &Path, text: &str) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let fresh = path.with_extension("new");
    let mut file = fs::File::create(&fresh)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()?; // or a power cut could leave an empty file under the real name
    drop(file);
    fs::rename(fresh, path)
}

fn default_videos() -> PathBuf {
    use windows::Win32::UI::Shell::{FOLDERID_Videos, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
    let videos = unsafe {
        SHGetKnownFolderPath(&FOLDERID_Videos, KF_FLAG_DEFAULT, None).ok().and_then(|p| {
            let s = p.to_string().ok();
            windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as _));
            s
        })
    };
    videos.map(PathBuf::from).unwrap_or_else(|| Path::new("C:\\Videos").into()).join("VDEE")
}

// ---- shortcuts ----

// Same values as Windows' MOD_* flags.
pub const ALT: u32 = 1;
pub const CTRL: u32 = 2;
pub const SHIFT: u32 = 4;
pub const WIN: u32 = 8;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Hotkey {
    pub mods: u32,
    /// Windows virtual key; 0 = no shortcut.
    pub key: u32,
}

impl Hotkey {
    pub const NONE: Hotkey = Hotkey { mods: 0, key: 0 };

    pub const fn new(mods: u32, key: u8) -> Self {
        Hotkey { mods, key: key as u32 }
    }

    /// A shortcut must not swallow normal typing.
    pub fn usable(&self) -> bool {
        let stands_alone = (0x70..=0x87).contains(&self.key) || [0x13, 0x2C, 0x91].contains(&self.key);
        key_name(self.key).is_some() && (self.mods & !SHIFT != 0 || stands_alone)
    }

    /// The parts to show on key caps: `["Ctrl", "Shift", "Z"]`.
    pub fn parts(&self) -> Vec<String> {
        let Some(key) = key_name(self.key) else { return vec![] };
        [(WIN, "Win"), (CTRL, "Ctrl"), (ALT, "Alt"), (SHIFT, "Shift")]
            .iter()
            .filter(|(m, _)| self.mods & m != 0)
            .map(|(_, n)| n.to_string())
            .chain([key])
            .collect()
    }
}

impl Value for Hotkey {
    fn show(&self) -> String {
        self.parts().join(" + ")
    }
    fn read(s: &str) -> Option<Self> {
        let mut h = Hotkey::NONE;
        if s.trim().is_empty() {
            return Some(h);
        }
        for part in s.split(" + ").map(str::trim) {
            match part {
                "Win" => h.mods |= WIN,
                "Ctrl" => h.mods |= CTRL,
                "Alt" => h.mods |= ALT,
                "Shift" => h.mods |= SHIFT,
                k => h.key = (1..255).find(|&v| key_name(v).as_deref() == Some(k))?,
            }
        }
        h.usable().then_some(h)
    }
}

/// Name printed on the key, or `None` for keys that cannot be a shortcut.
pub fn key_name(key: u32) -> Option<String> {
    let fixed = match key {
        0x30..=0x39 | 0x41..=0x5A => return Some((key as u8 as char).to_string()),
        0x60..=0x69 => return Some(format!("Num {}", key - 0x60)),
        0x70..=0x87 => return Some(format!("F{}", key - 0x6F)),
        0x08 => "Backspace",
        0x09 => "Tab",
        0x0D => "Enter",
        0x13 => "Pause",
        0x20 => "Space",
        0x21 => "Page Up",
        0x22 => "Page Down",
        0x23 => "End",
        0x24 => "Home",
        0x25 => "Left",
        0x26 => "Up",
        0x27 => "Right",
        0x28 => "Down",
        0x2C => "Print Screen",
        0x2D => "Insert",
        0x2E => "Delete",
        0x6A => "Num *",
        0x6B => "Num +",
        0x6D => "Num -",
        0x6E => "Num .",
        0x6F => "Num /",
        0x91 => "Scroll Lock",
        0xBA => ";",
        0xBB => "=",
        0xBC => ",",
        0xBD => "-",
        0xBE => ".",
        0xBF => "/",
        0xC0 => "`",
        0xDB => "[",
        0xDC => "\\",
        0xDD => "]",
        0xDE => "'",
        _ => return None,
    };
    Some(fixed.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn survives_a_round_trip() {
        let c = Config {
            share_text: "line one\nC:\\new = 5".into(),
            key_menu: Hotkey::new(CTRL | SHIFT, b'Z'),
            key_mic: Hotkey::NONE,
            key_record: Hotkey { mods: CTRL, key: 0x6B },
            videos: "D:\\My clips".into(),
            theme: Theme::Light,
            part: [-20, 40, 1280, 720],
            ..Default::default()
        };
        assert_eq!(Config::from_text(&c.to_text()), c);
    }

    #[test]
    fn settings_move_on_with_the_new_name() {
        use std::os::windows::fs::OpenOptionsExt;
        let data = env::temp_dir().join(format!("vdee-renamed-{}", std::process::id()));
        let (now, before) = (data.join("VDEE"), data.join("VDRelay"));
        fs::create_dir_all(&before).unwrap();
        fs::write(before.join("settings.txt"), "fps = 30").unwrap();
        let held = fs::OpenOptions::new().read(true).share_mode(0).open(before.join("settings.txt")).unwrap();
        assert_eq!(taken_over(&data), before, "somebody holds on to them");
        drop(held);
        assert_eq!(taken_over(&data), now);
        assert_eq!(fs::read_to_string(now.join("settings.txt")).unwrap(), "fps = 30");
        assert!(!before.exists());
        fs::create_dir_all(&before).unwrap();
        assert_eq!(taken_over(&data), now, "the old program was started once more");
        assert!(now.join("settings.txt").exists() && before.exists());
        fs::remove_dir_all(&data).unwrap();
        assert_eq!(taken_over(&data), now, "a new user");
    }

    #[test]
    fn damaged_file_falls_back_to_defaults() {
        let c = Config::from_text("fps = lots\nmbps = 900\nnonsense\nkey_menu = Shift + A\ntheme = Pink");
        assert_eq!(c, Config { mbps: 150, ..Default::default() });
        // One bad byte costs one setting, not all of them.
        let (text, all) = readable(b"\xEF\xBB\xBFfps = 30\r\nvideos = D:\\\xFF\nmbps = 7");
        assert_eq!((Config::from_text(&text), all), (Config { fps: 30, mbps: 7, ..Default::default() }, false));
        assert!(readable("webhook = \u{FFFD}\u{0E01}\n".as_bytes()).1);
    }

    #[test]
    fn shortcuts_never_take_plain_typing() {
        assert!(!Hotkey::new(0, b'A').usable());
        assert!(!Hotkey::new(SHIFT, b'A').usable());
        assert!(Hotkey::new(CTRL | SHIFT, b'Z').usable());
        assert!(Hotkey { mods: 0, key: 0x78 }.usable());
        assert_eq!(Hotkey::new(CTRL | SHIFT, b'Z').show(), "Ctrl + Shift + Z");
    }
}
