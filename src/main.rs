//! VDEE: a background screen recorder. While nothing is open it is one sleeping thread, a tray icon and
//! five registered shortcuts; everything else is created when needed and given back afterwards.
#![windows_subsystem = "windows"]

mod app;
mod audio;
mod chip;
mod clip;
mod config;
mod count;
mod desk;
mod edit;
mod engine;
mod gfx;
mod hud;
mod ink;
mod logo;
mod menu;
mod mp4;
mod nvenc;
mod part;
mod play;
mod props;
mod reel;
mod ring;
mod senses;
mod settings;
mod share;
mod show;
mod stage;
mod studio;
mod toys;
mod video;
mod videos;
mod web;
mod win;

use app::{Action, Actions, Page, Run, Status, Target};
use config::{Config, Hotkey, Value};
use count::Count;
use engine::{Engine, Event, Saved, clock, size_text};
use gfx::Gfx;
use hud::{Hud, Note};
use ink::Ink;
use menu::Menu;
use part::Part;
use settings::Settings;
use studio::{Studio, Thing, Zoom};
use videos::Videos;
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use win::{Input, Window};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromPoint};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::*;
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
use windows::Win32::UI::Input::KeyboardAndMouse::{HOT_KEY_MODIFIERS, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, w};

/// Messages to our hidden window. `WM_APP` itself only wakes the loop.
const WM_TRAY: u32 = WM_APP + 1;
const WM_OPEN: u32 = WM_APP + 2;

/// After this long without anything on screen, drawing resources are given back.
const REST: Duration = Duration::from_secs(8);

fn main() -> windows::core::Result<()> {
    let quiet = std::env::args().any(|a| a == "--quiet");
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        // On time, also on a battery and with no window in front. Asking for the efficient cores saves nothing here: while nobody
        // records, nothing is done. And when others keep those cores busy, every thread of ours that may only use them waits.
        let full = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
            StateMask: 0,
        };
        let _ = SetProcessInformation(GetCurrentProcess(), ProcessPowerThrottling, &full as *const _ as _, size_of_val(&full) as u32);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        // Started twice: ask the running one to open its menu.
        let only = CreateMutexW(None, false, w!("Local\\VDEE"))?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            if let Ok(first) = FindWindowW(w!("VDEEWindow"), w!("VDEE background")) {
                let mut pid = 0;
                GetWindowThreadProcessId(first, Some(&mut pid));
                let _ = AllowSetForegroundWindow(pid);
                let _ = PostMessageW(Some(first), WM_OPEN, WPARAM(0), LPARAM(0));
            }
            return Ok(());
        }
        end_vdrelay();
        let mut app = App::new()?;
        app.start(quiet);
        app.run();
        let _ = CloseHandle(only);
        app.finish();
    }
    Ok(())
}

/// The program's name until December 2026. Both at once would fight over shortcuts, replay and settings, so that one ends first.
/// It finishes a video it is recording.
unsafe fn end_vdrelay() {
    unsafe {
        let Ok(window) = FindWindowW(w!("VDRelayWindow"), w!("VDRelay background")) else { return };
        let mut pid = 0;
        let thread = GetWindowThreadProcessId(window, Some(&mut pid));
        if let Ok(old) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            if PostThreadMessageW(thread, WM_QUIT, WPARAM(0), LPARAM(0)).is_ok() {
                WaitForSingleObject(old, 60_000);
            }
            let _ = CloseHandle(old);
        }
    }
}

struct App {
    cfg: Config,
    studio: Studio,
    status: Status,
    window: Window,
    engine: Rc<RefCell<Engine>>,
    gfx: Option<Rc<Gfx>>,
    menu: Option<Menu>,
    part: Option<Part>,
    settings: Option<Settings>,
    /// What can be taken back on its Studio page while it is closed.
    steps: settings::Steps,
    videos: Option<Videos>,
    hud: Option<Hud>,
    ink: Option<Ink>,
    count: Option<Count>,
    /// The countdown was called off when the recorder had been told already: it reports a recording without a picture.
    called_off: bool,
    actions: Actions,
    /// The shortcuts that work now, and the ones that should. None may while the settings window waits for a new one.
    keys: [Hotkey; 11],
    wanted: [Hotkey; 11],
    listening: bool,
    /// Shortcuts another program owns.
    taken: Vec<&'static str>,
    /// Those that a message told of. Once is enough: some are only wanted while something is recorded.
    told: Vec<Hotkey>,
    /// The screen the user wants a replay of. Stays set while the replay itself has to pause, for example
    /// because the PC sleeps; `mend_replay` then brings it back.
    keep: Option<isize>,
    /// How often in a row it was brought back, and when it last started.
    tries: u32,
    since: Instant,
    /// From the moment the PC goes to sleep until it is awake; nothing may be started in between.
    asleep: Rc<Cell<bool>>,
    sending: Vec<JoinHandle<()>>,
    /// Uploads under way stop when this turns false.
    share: Arc<AtomicBool>,
    explorer_restarted: u32,
    busy_until: Option<Instant>,
    /// Wants to quit, see `leave`.
    leaving: bool,
    quit: bool,
}

impl App {
    fn new() -> windows::core::Result<App> {
        let window = Window::new("VDEE background", WS_POPUP, WS_EX_TOOLWINDOW, 0, 0, 0, 0)?;
        let cfg = Config::load();
        let engine = Rc::new(RefCell::new(Engine::new(window.hwnd)));
        // Files have to be complete before the PC sleeps or shuts down.
        let (e, asleep) = (engine.clone(), Rc::new(Cell::new(false)));
        let sleep = asleep.clone();
        window.set_last_call(move || {
            sleep.set(true);
            if let Ok(mut e) = e.try_borrow_mut() {
                e.quit();
            }
        });
        unsafe {
            // Laptops that sleep lightly tell only programs that ask.
            let _ = RegisterSuspendResumeNotification(HANDLE(window.hwnd.0), DEVICE_NOTIFY_WINDOW_HANDLE);
        }
        Ok(App {
            status: Status { mic: cfg.mic, ..Default::default() },
            share: Arc::new(AtomicBool::new(cfg.share)),
            engine,
            window,
            cfg,
            studio: Studio::load(),
            gfx: None,
            menu: None,
            part: None,
            settings: None,
            steps: Default::default(),
            videos: None,
            hud: None,
            ink: None,
            count: None,
            called_off: false,
            actions: Rc::default(),
            keys: [Hotkey::NONE; 11],
            wanted: [Hotkey::NONE; 11],
            listening: true,
            taken: vec![],
            told: vec![],
            keep: None,
            tries: 0,
            since: Instant::now(),
            asleep,
            sending: vec![],
            explorer_restarted: unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) },
            busy_until: Some(Instant::now() + REST),
            leaving: false,
            quit: false,
        })
    }

    fn start(&mut self, quiet: bool) {
        self.tray(NIM_ADD);
        self.shortcuts();
        self.adjust();
        // On its own thread: a network folder that is gone takes Windows 20 seconds to give up on.
        let temp = self.cfg.temp.clone();
        let videos = self.cfg.videos.clone();
        std::thread::spawn(move || {
            remove_leftovers(&temp);
            remove_leftovers(&videos);
            for f in std::fs::read_dir(&videos).into_iter().flatten().flatten() {
                if f.file_type().is_ok_and(|t| t.is_dir()) {
                    remove_leftovers(&f.path());
                }
            }
        });
        if self.cfg.start_with_windows {
            start_with_windows(true); // the program may have been moved
        }
        if self.cfg.replay_auto {
            self.replay(true);
        }
        let (settings, scenes) = (config::SETTINGS.damaged(), config::STUDIO.damaged());
        if settings {
            let what = if scenes { "Some settings and scenes" } else { "Some settings" };
            self.notify(Note::Bad, &format!("{what} could not be read"), "Those are back to normal. Please check them in Settings");
        } else if scenes {
            self.notify(Note::Bad, "Some of your scenes could not be read", "Please check them in Settings, under Studio");
        } else if !self.cfg.welcomed && self.taken.is_empty() {
            self.notify(Note::Info, "VDEE is ready", &format!("Press {} at any time", self.cfg.key_menu.show()));
            self.cfg.welcomed = true;
            self.save();
        }
        if !quiet {
            self.open_menu();
        }
    }

    fn run(&mut self) {
        let mut m = MSG::default();
        let mut double = false; // the button going up belongs to the second press of a double click
        while !self.quit {
            unsafe {
                while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                    match m.message {
                        WM_QUIT => self.quit = true,
                        WM_TRAY if m.hwnd == self.window.hwnd => match m.lParam.0 as u32 & 0xFFFF {
                            WM_LBUTTONDOWN => double = false,
                            WM_LBUTTONDBLCLK => double = true,
                            WM_LBUTTONUP => match &mut self.menu {
                                Some(m) if double => m.stay(),
                                _ => self.open_menu(),
                            },
                            WM_RBUTTONUP => self.tray_menu(),
                            _ => {}
                        },
                        WM_OPEN if m.hwnd == self.window.hwnd => self.open_menu(),
                        _ => {
                            let _ = TranslateMessage(&m);
                            DispatchMessageW(&m);
                        }
                    }
                }
                let busy = self.tick();
                if self.quit {
                    break;
                }
                if busy {
                    // One frame per screen refresh.
                    if DwmFlush().is_err() {
                        Sleep(8);
                    }
                    continue;
                }
                let wait = self.busy_until.map_or(INFINITE, |t| t.saturating_duration_since(Instant::now()).as_millis() as u32 + 1);
                MsgWaitForMultipleObjectsEx(None, wait, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
            }
        }
    }

    /// One round of everything. True while something moves.
    fn tick(&mut self) -> bool {
        // First what the recorder reports: what falling asleep has saved comes before the waking up.
        let events = self.engine.borrow_mut().events();
        let mut busy = !events.is_empty();
        for e in events {
            self.event(e);
        }
        while let Some(i) = self.window.next() {
            match i {
                Input::Hotkey(number) => self.shortcut(number),
                Input::Timer if !self.asleep.get() => self.mend_replay(),
                Input::Wake => {
                    self.asleep.set(false);
                    self.call_off();
                    // With an empty battery Windows may not have told us before.
                    self.engine.borrow_mut().replay(&self.cfg, Target::Screen(0), false);
                    self.revive();
                }
                // Among others: a screen was plugged in or switched on.
                Input::Theme if !self.status.replay && !self.asleep.get() => self.revive(),
                Input::Named(n) if n == self.explorer_restarted => self.tray(NIM_ADD),
                _ => {}
            }
        }
        self.status.filmed = self.engine.borrow().films_screen() && !self.cfg.on_shared;
        // The last pictures of a recording are made after it was stopped: the time in them goes on until it is saved.
        if let Some(r) = self.status.recording.filter(|_| self.live()) {
            senses::SINCE.store(r.since, Relaxed);
            senses::BREAK.store(r.paused.unwrap_or(0), Relaxed);
        }
        self.shortcuts();
        if let Some(m) = &mut self.menu {
            busy |= m.tick(&self.status);
            if m.closed() {
                self.menu = None;
            }
        }
        if let Some(p) = &mut self.part {
            busy |= p.tick(&self.status);
            if p.closed() {
                self.part = None;
            }
        }
        if let Some(s) = &mut self.settings {
            busy |= s.tick();
            if s.closed() {
                self.steps = s.steps();
                self.settings = None;
            }
        }
        if let Some(v) = &mut self.videos {
            busy |= v.tick();
            if v.closed() {
                self.videos = None;
            }
        }
        if let Some(i) = &mut self.ink {
            busy |= i.tick(&self.status);
            if i.closed() {
                self.ink = None;
            }
        }
        self.engine.borrow().sketch(|| self.ink.as_ref().and_then(Ink::picture));
        if let Some(c) = &mut self.count {
            busy |= c.tick(&self.status);
            let target = c.target;
            if !video::exists(target) {
                let why = if matches!(target, Target::Program(_)) { engine::CLOSED } else { "The screen was turned off or unplugged" };
                self.call_off();
                self.called_off = true; // says it all
                self.notify(Note::Bad, "Recording could not start", why);
            } else if !c.told && c.due() && !self.asleep.get() {
                c.told = true;
                self.begin(target);
            }
        }
        if self.leaving {
            // Goes on when the open video is saved or given up, and is off when the user wants to stay.
            self.leaving = self.videos.as_ref().is_none_or(Videos::leaving);
            self.quit |= self.videos.is_none();
        }
        loop {
            let Some(a) = self.actions.borrow_mut().pop_front() else { break };
            self.act(a);
            busy = true;
        }
        // The status display only exists while it has something to say.
        if self.hud.is_none() && self.cfg.status && (self.status.recording.is_some() || self.status.replay) {
            self.hud();
        }
        if let Some(h) = &mut self.hud {
            busy |= h.tick(&self.cfg, &self.status);
        }
        self.sending.retain(|t| !t.is_finished());
        // Last, because a page may have been closed or its preview may have come back by now.
        senses::listen(self.window.hwnd, self.engine.borrow().listens() || self.settings.as_ref().is_some_and(Settings::listens));
        self.rest(busy);
        busy
    }

    /// Gives memory back once nothing has happened for a while: that of closed windows, and what only the start of a
    /// recording or replay needed (38 MB become 6).
    fn rest(&mut self, busy: bool) {
        if busy || self.menu.is_some() || self.part.is_some() || self.settings.is_some() || self.videos.is_some() {
            self.busy_until = Some(Instant::now() + REST);
        } else if self.busy_until.take_if(|t| Instant::now() >= *t).is_some() {
            if !(self.cfg.status && (self.status.recording.is_some() || self.status.replay)) {
                (self.hud, self.gfx) = (None, None);
            }
            // Windows packs what it is given, which takes 1 s for 85 MB. For a longer replay in memory that would be in vain.
            if !self.status.replay || self.cfg.replay_disk || self.since.elapsed() < REST * 4 {
                unsafe {
                    let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
                }
            }
        }
    }

    fn gfx(&mut self) -> Option<Rc<Gfx>> {
        if self.gfx.is_none() {
            self.gfx = Gfx::new().ok().map(Rc::new);
        }
        self.gfx.clone()
    }

    fn hud(&mut self) -> Option<&mut Hud> {
        if self.hud.is_none() {
            self.hud = self.gfx().map(Hud::new);
            self.busy_until = Some(Instant::now() + REST);
        }
        self.hud.as_mut()
    }

    fn notify(&mut self, kind: Note, title: &str, detail: &str) {
        if let Some(h) = self.hud() {
            h.notify(kind, title, detail);
        }
        self.busy_until = Some(Instant::now() + REST);
    }

    // ---- what the user does ----

    fn open_menu(&mut self) {
        if let Some(m) = &mut self.menu {
            return m.close();
        }
        if let Some(g) = self.gfx() {
            self.menu = Menu::open(g, &self.cfg, self.status, self.actions.clone()).ok();
        }
    }

    /// The window the user is working in; our own menu and what takes the mouse while drawing do not count.
    fn front(&self) -> HWND {
        let ours = self.part.as_ref().map(Part::before).or(self.menu.as_ref().map(Menu::before));
        let front = ours.unwrap_or_else(|| unsafe { GetForegroundWindow() });
        self.ink.as_ref().map_or(front, |i| i.front(front))
    }

    fn shortcut(&mut self, number: usize) {
        let action = match number {
            0 => return self.open_menu(),
            1 if self.status.recording.is_some() => Action::SaveRecording,
            1 => Action::Record(Target::Screen(screen_under_cursor())),
            2 => Action::SaveReplay,
            3 => Action::ReplayOnOff,
            4 => Action::MicOnOff,
            5 => Action::PauseOnOff,
            6 => Action::Mark,
            7 => Action::Draw,
            8 => return self.zoom(),
            9 => return self.next_scene(),
            _ => return self.count_up(),
        };
        self.act(action);
        let title = match number {
            4 if self.cfg.mic => "Microphone on",
            4 => "Microphone off",
            5 if self.status.paused() => "Recording paused",
            5 if self.status.recording.is_some() => "Recording continues",
            _ => return,
        };
        self.notify(Note::Info, title, "");
    }

    /// The shortcut for the zoom: in and out again, or in for as long as it is held.
    fn zoom(&self) {
        let hold = self.studio.scene(self.cfg.scene).look.zoom == Zoom::Hold;
        senses::ZOOM_KEY.store(if hold { self.cfg.key_zoom.key as u8 } else { 0 }, Relaxed);
        senses::ZOOM.store(hold || !senses::ZOOM.load(Relaxed), Relaxed);
    }

    fn next_scene(&mut self) {
        self.cfg.scene = (self.cfg.scene + 1) % self.studio.scenes.len() as u32;
        self.settle();
        let name = self.studio.scene(self.cfg.scene).look.name.clone();
        self.notify(Note::Info, &name, "");
    }

    /// Every counter that can be seen goes up by one.
    fn count_up(&mut self) {
        let n = self.studio.at(self.cfg.scene);
        self.studio.scenes[n].counters().for_each(|i| i.amount += 1);
        self.changed_studio();
        if let Some(s) = &mut self.settings {
            s.sync_studio(&self.studio);
        }
    }

    fn changed_studio(&mut self) {
        self.adjust();
        if let Err(e) = self.studio.save() {
            self.notify(Note::Bad, "Your scenes could not be saved", &e.to_string());
        }
    }

    fn act(&mut self, a: Action) {
        match a {
            Action::PickPart => {
                if let Some(g) = self.gfx() {
                    self.part = Part::open(g, &self.cfg, &self.status, screen_under_cursor(), self.front(), self.actions.clone()).ok();
                }
            }
            Action::Record(target) => {
                self.leaving = false;
                if self.status.recording.is_some() {
                    return;
                }
                if let Target::Part(_, part) = target
                    && self.cfg.part != part
                {
                    self.cfg.part = part;
                    self.settle();
                }
                let gfx = if self.cfg.countdown > 0 { self.gfx() } else { None };
                self.count = gfx.and_then(|g| Count::open(g, &self.cfg, &self.status, target).ok());
                match self.count.as_ref().map(|c| c.end) {
                    Some(end) => {
                        self.mend_replay();
                        self.engine.borrow_mut().prepare(&self.cfg, target);
                        // Counts as recording already, so the same button and the same shortcut call it off.
                        self.recording(Some(end));
                    }
                    None => self.begin(target),
                }
            }
            Action::SaveRecording => {
                if !self.call_off() {
                    self.engine.borrow_mut().stop_recording();
                    self.recording(None);
                }
            }
            Action::Draw | Action::PauseOnOff if !self.live() => {}
            Action::Draw => {
                let (screen, front) = (screen_under_cursor(), self.front());
                if !self.ink.as_mut().is_some_and(|i| i.screen == screen && i.switch(front))
                    && let Some(g) = self.gfx()
                {
                    self.ink = Ink::open(g, screen, front, &self.cfg, &self.status).ok();
                }
            }
            Action::PauseOnOff => {
                let Some(run) = &mut self.status.recording else { return };
                let (on, now) = (!self.engine.borrow().paused(), video::now());
                self.engine.borrow_mut().pause(on);
                // Shown at once; corrected when the first picture after it arrives.
                run.since += run.paused.map_or(0, |at| now - at);
                run.paused = on.then_some(now);
                self.tray(NIM_MODIFY);
            }
            Action::Mark => self.engine.borrow().mark(),
            Action::ReplayOnOff => {
                let on = !self.status.replay;
                self.replay(on);
                let length = clock(self.cfg.replay_secs as i64 * ring::SEC);
                let (title, detail) = if on {
                    ("Replay is on", format!("{} saves the last {length}", self.cfg.key_save_replay.show()))
                } else {
                    ("Replay is off", String::new())
                };
                let detail = if self.cfg.key_save_replay == Hotkey::NONE { String::new() } else { detail };
                self.notify(Note::Info, title, &detail);
            }
            Action::SaveReplay if self.status.replay => self.engine.borrow_mut().save_replay(&self.cfg, self.front()),
            Action::SaveReplay => self.notify(Note::Info, "Replay is off", "Turn it on in the menu first"),
            Action::MicOnOff => {
                self.cfg.mic = !self.cfg.mic;
                self.settle();
            }
            Action::OpenSettings(page) => {
                if let Some(s) = &mut self.settings {
                    return s.go(page);
                }
                if let Some(g) = self.gfx() {
                    self.settings = Settings::open(g, &self.cfg, &self.studio, page, audio::microphones(), self.actions.clone(), std::mem::take(&mut self.steps)).ok();
                    self.tell_taken();
                }
            }
            Action::Changed(new) => {
                let old = std::mem::replace(&mut self.cfg, *new);
                if old.start_with_windows != self.cfg.start_with_windows {
                    start_with_windows(self.cfg.start_with_windows);
                }
                self.settle();
                self.mend_soon(1500);
            }
            Action::ChangedStudio(new, scene) => {
                (self.studio, self.cfg.scene) = (*new, scene);
                self.changed_studio();
            }
            Action::PauseShortcuts(pause) => self.listening = !pause,
            Action::TestWebhook => {
                let (post, webhook) = (self.engine.borrow().post.clone(), self.cfg.webhook.clone());
                self.sending.push(engine::spawn("webhook test", move || post.send(Event::Tested(share::test(&webhook)))));
            }
            Action::OpenVideos => {
                if let Some(v) = &mut self.videos {
                    return v.front();
                }
                if let Some(g) = self.gfx() {
                    self.videos = Videos::open(g, &self.cfg, self.actions.clone()).ok();
                }
            }
            Action::Tell(good, title, detail) => self.notify(if good { Note::Good } else { Note::Bad }, &title, &detail),
        }
    }

    /// Brings everything in line with changed settings and saves them.
    fn settle(&mut self) {
        self.status.mic = self.cfg.mic;
        self.adjust();
        self.share.store(self.cfg.share, Relaxed);
        if let Some(s) = &mut self.settings {
            s.sync(&self.cfg);
        }
        if let Some(v) = &mut self.videos {
            v.sync(&self.cfg);
        }
        self.save();
    }

    /// Lets the recorder know of settings that work at once.
    fn adjust(&self) {
        reel::LARGEST.store((self.studio.largest_camera() * 1000.0) as u32, Relaxed);
        self.engine.borrow_mut().adjust(&self.cfg, self.studio.scene(self.cfg.scene));
    }

    fn save(&mut self) {
        if let Err(e) = self.cfg.save() {
            self.notify(Note::Bad, "Your settings could not be saved", &e.to_string());
        }
    }

    /// Has the recorder start. A countdown stays until the first picture is there.
    fn begin(&mut self, target: Target) {
        self.called_off = false;
        self.mend_replay(); // they may share one picture, so its settings have to be right
        self.engine.borrow_mut().record(&self.cfg, target, self.front());
        let since = self.count.as_ref().map_or_else(video::now, |c| c.end);
        self.recording(Some(since)); // shown at once; corrected when the first picture arrives
    }

    /// The recorder was told to record: more than a countdown runs.
    fn live(&self) -> bool {
        self.status.recording.is_some() && self.count.as_ref().is_none_or(|c| c.told)
    }

    /// Ends the countdown. False if there is none. In its very last moment the first picture may be on its way already;
    /// then there is a very short video.
    fn call_off(&mut self) -> bool {
        let Some(c) = self.count.take() else { return false };
        // Some time after its end, whoever stops believes that there is a video. They have to hear that nothing came.
        self.called_off = c.told && video::now() - c.end < 2 * ring::SEC;
        self.engine.borrow_mut().stop_recording();
        self.recording(None);
        true
    }

    fn recording(&mut self, since: Option<i64>) {
        self.status.recording = since.map(|since| Run { since, paused: None });
        self.tray(NIM_MODIFY);
        // Keep the screen on while recording it.
        let keep = if since.is_some() { ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED } else { EXECUTION_STATE(0) };
        unsafe { SetThreadExecutionState(ES_CONTINUOUS | keep) };
        if since.is_none() {
            self.mend_soon(1500);
            senses::ZOOM.store(false, Relaxed);
        }
    }

    fn replay(&mut self, on: bool) {
        (self.keep, self.tries) = (on.then(screen_under_cursor), 0);
        self.engine.borrow_mut().replay(&self.cfg, Target::Screen(0), false);
        self.status.replay = false;
        self.mend_replay();
    }

    /// Brings the replay back once screens and the graphics driver had a moment to get ready.
    fn revive(&mut self) {
        self.tries = 1;
        self.mend_soon(3000);
    }

    fn mend_soon(&self, ms: u32) {
        if self.keep.is_some() {
            unsafe { SetTimer(Some(self.window.hwnd), 1, ms, None) };
        }
    }

    /// Makes the replay be what it should be: running, on its screen, with the present settings.
    fn mend_replay(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.window.hwnd), 1);
        }
        let Some(screen) = self.keep else { return };
        let mut engine = self.engine.borrow_mut();
        if engine.replay_fits(&self.cfg) {
            return;
        }
        let screen = if video::exists(Target::Screen(screen)) { screen } else { screen_under_cursor() };
        let again = engine.replaying();
        engine.replay(&self.cfg, Target::Screen(screen), false);
        engine.replay(&self.cfg, Target::Screen(screen), true);
        drop(engine);
        (self.keep, self.since, self.status.replay) = (Some(screen), Instant::now(), true);
        if again {
            self.notify(Note::Info, "Replay started over", "The changed settings needed a fresh start");
        }
    }

    /// The replay ended by itself: the graphics driver restarted, a screen was unplugged.
    fn replay_cut(&mut self, ran: bool, detail: &str) {
        if self.keep.is_none() {
            return;
        }
        if ran && self.since.elapsed() > Duration::from_secs(60) {
            self.tries = 0;
        }
        // One that never worked is not tried again, unless it did work before.
        if ran || self.tries > 0 {
            self.tries += 1;
            // Waits 3 s, 6 s, 12 s ... a screen may be off for minutes.
            if self.tries <= 7 {
                return self.mend_soon(1500 << self.tries);
            }
            // `keep` stays: when a screen comes back, so does the replay.
        } else {
            self.keep = None;
        }
        self.notify(Note::Bad, if ran { "Replay stopped" } else { "Replay could not start" }, detail);
    }

    // ---- what the recorder reports ----

    fn event(&mut self, e: Event) {
        let over = matches!(e, Event::Saved(Saved { number: 1.., .. }) | Event::RecordFailed(..));
        match e {
            Event::Started(at) if self.live() => {
                self.count = None;
                if let Some(run) = &mut self.status.recording {
                    run.since = at;
                }
            }
            Event::Started(_) => {}
            Event::Saved(s) => self.saved(s),
            Event::ReplayCut { ran, detail } => self.replay_cut(ran, &detail),
            Event::RecordFailed(..) if self.called_off => {}
            Event::Failed(title, detail) | Event::RecordFailed(_, title, detail) => self.notify(Note::Bad, &title, &detail),
            Event::ReplayFailed(title, detail) => {
                self.keep = None;
                self.notify(Note::Bad, &title, &detail);
            }
            Event::Note(title, detail) => self.notify(Note::Info, &title, &detail),
            Event::Over(_) => {}
            Event::Shared(Ok(s)) => {
                let detail = if s.shrunk { format!("As a smaller copy, {}", size_text(s.bytes)) } else { size_text(s.bytes) };
                self.notify(Note::Good, "Sent to your webhook", &detail);
            }
            Event::Shared(Err(why)) => self.notify(Note::Bad, "Not sent to your webhook", &why),
            Event::Tested(result) => {
                if let Some(s) = &mut self.settings {
                    s.webhook_tested(result);
                }
            }
        }
        // The engine knows best whether something still runs.
        if self.live() && !self.engine.borrow().recording() {
            self.count = None;
            self.recording(None);
        }
        if over && !self.live() {
            senses::SINCE.store(0, Relaxed);
        }
        self.status.replay = self.engine.borrow().replaying();
    }

    fn saved(&mut self, s: Saved) {
        if let Some(v) = &self.videos {
            v.look();
        }
        let replay = s.number == 0;
        let title = if replay { "Replay saved" } else { "Recording saved" };
        let mut detail = format!("{}  ·  {}", clock(s.length), size_text(s.bytes));
        // Nobody stops a recording while the PC falls asleep.
        let why = s.why.or((self.asleep.get() && !replay).then_some("The PC went to sleep"));
        if let Some(why) = why {
            detail = format!("{why}  ·  {detail}");
        }
        let wanted = if replay { self.cfg.share_replays } else { self.cfg.share_recordings };
        if self.cfg.share && wanted && share::looks_valid(&self.cfg.webhook) {
            detail += "  ·  sending…";
            let (post, cfg, on) = (self.engine.borrow().post.clone(), self.cfg.clone(), self.share.clone());
            let asleep = self.asleep.get();
            self.sending.push(engine::spawn("webhook", move || {
                if asleep {
                    std::thread::sleep(Duration::from_secs(10)); // does not count while the PC sleeps, so: after waking
                }
                post.send(Event::Shared(share::send(&cfg, &s.path, &on)))
            }));
        }
        let kind = match why {
            None => Note::Good,
            Some(engine::CLOSED) => Note::Info,
            Some(_) => Note::Bad, // shown even when messages are off: the recording is not running any more
        };
        self.notify(kind, title, &detail);
    }

    // ---- Windows ----

    /// Brings the shortcuts in line with the settings and with what is going on. Other programs may have use for the
    /// ones that only make sense in a video the rest of the time.
    fn shortcuts(&mut self) {
        let (live, shown) = (self.live(), self.engine.borrow().shows());
        let scene = self.studio.scene(self.cfg.scene);
        let mut wanted = self.cfg.keys().map(|k| *k.1);
        for (i, key) in wanted.iter_mut().enumerate() {
            let used = match i {
                0..=4 => true,
                5..=7 => live,
                8 => shown && matches!(scene.look.zoom, Zoom::Switch | Zoom::Hold),
                9 => shown && self.studio.scenes.len() > 1,
                _ => shown && scene.things.iter().any(Thing::counts),
            };
            if !used || !self.listening {
                *key = Hotkey::NONE;
            }
        }
        if std::mem::replace(&mut self.wanted, wanted) == wanted {
            return;
        }
        self.taken.clear();
        for (i, name) in self.cfg.keys().map(|k| k.0).into_iter().enumerate() {
            // One that stays is left alone: it may be held down at the moment, and would count again.
            if self.keys[i] == wanted[i] {
                continue;
            }
            unsafe {
                let _ = UnregisterHotKey(Some(self.window.hwnd), i as i32);
                self.keys[i] = Hotkey::NONE;
                if wanted[i] != Hotkey::NONE {
                    let mods = HOT_KEY_MODIFIERS(wanted[i].mods) | MOD_NOREPEAT;
                    match RegisterHotKey(Some(self.window.hwnd), i as i32, mods, wanted[i].key) {
                        Ok(()) => self.keys[i] = wanted[i],
                        Err(_) => self.taken.push(name),
                    }
                }
            }
        }
        if self.listening {
            self.tell_taken();
        }
    }

    /// Says which shortcuts do not work: on the page or, without one, in a message.
    fn tell_taken(&mut self) {
        if let Some(s) = &mut self.settings {
            return s.shortcuts_taken(&self.taken);
        }
        let new: Vec<_> = self.cfg.keys().into_iter().filter(|k| self.taken.contains(&k.0) && !self.told.contains(k.1)).collect();
        let Some((name, key)) = new.first() else { return };
        self.told.extend(new.iter().map(|k| *k.1));
        let title = if new.len() > 1 { "Some shortcuts are".into() } else { format!("{} is", key.show()) };
        let detail = if *name == "key_menu" { "Pick another one in Settings, or click the tray icon" } else { "Pick another one in Settings, under Shortcuts" };
        self.notify(Note::Bad, &format!("{title} used by another program"), detail);
    }

    fn tray(&self, what: NOTIFY_ICON_MESSAGE) {
        let mut n = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.window.hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: WM_TRAY,
            ..Default::default()
        };
        let tip = match self.status.recording {
            Some(_) if self.status.paused() => "VDEE: recording paused",
            Some(_) => "VDEE: recording",
            None => "VDEE",
        };
        for (to, c) in n.szTip.iter_mut().zip(tip.encode_utf16()) {
            *to = c;
        }
        unsafe {
            let module = GetModuleHandleW(None).unwrap_or_default();
            let (w, h) = (GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON));
            let icon = LoadImageW(Some(module.into()), PCWSTR(1 as _), IMAGE_ICON, w, h, LR_SHARED);
            n.hIcon = HICON(icon.unwrap_or_default().0);
            let _ = Shell_NotifyIconW(what, &n);
        }
    }

    fn tray_menu(&mut self) {
        let counting = self.count.is_some();
        let record = match self.status.recording {
            None => "Record this screen",
            Some(_) if counting => "Cancel the countdown",
            Some(_) => "Stop and save",
        };
        let none = Hotkey::NONE;
        let mut items = vec![(1, "Open menu", self.keys[0]), (2, record, self.keys[1])];
        if self.status.recording.is_some() && !counting {
            let pause = if self.status.paused() { "Continue recording" } else { "Pause recording" };
            items.extend([(7, pause, self.keys[5]), (8, "Add a marker", self.keys[6]), (9, "Draw on the screen", self.keys[7])]);
        }
        items.extend([(3, "Videos", none), (10, "Studio", none), (4, "Settings", none), (5, "", none), (6, "Exit", none)]);
        let picked = unsafe {
            let Ok(menu) = CreatePopupMenu() else { return };
            for (id, label, key) in items {
                let kind = if label.is_empty() { MF_SEPARATOR } else { MF_STRING };
                // Windows puts what comes after a tab to the right.
                let text = if key == none { label.into() } else { format!("{label}\t{}", key.show()) };
                let _ = AppendMenuW(menu, kind, id, &HSTRING::from(text));
            }
            let mut p = POINT::default();
            let _ = GetCursorPos(&mut p);
            // Without this the menu would stay open when clicking elsewhere.
            let _ = SetForegroundWindow(self.window.hwnd);
            let picked = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY | TPM_BOTTOMALIGN, p.x, p.y, None, self.window.hwnd, None);
            let _ = DestroyMenu(menu);
            picked.0
        };
        match picked {
            1 => self.open_menu(),
            2 => self.shortcut(1),
            3 => self.act(Action::OpenVideos),
            4 => self.act(Action::OpenSettings(Page::Video)),
            10 => self.act(Action::OpenSettings(Page::Studio)),
            6 => self.leave(),
            7 => self.shortcut(5),
            8 => self.shortcut(6),
            9 => self.shortcut(7),
            _ => {}
        }
    }

    /// Ends the program, but not over the head of an open video.
    fn leave(&mut self) {
        self.leaving = true;
        if let Some(v) = &mut self.videos {
            v.close();
            if v.saving() {
                self.notify(Note::Good, "Finishing your video first", "VDEE closes as soon as it is saved");
            }
        }
    }

    /// Completes files and running uploads. Nothing is on screen any more.
    fn finish(mut self) {
        self.tray(NIM_DELETE);
        self.listening = false;
        self.shortcuts();
        senses::listen(self.window.hwnd, false);
        (self.menu, self.part, self.settings, self.videos) = (None, None, None, None);
        // The settings still tell what was being typed.
        for a in self.actions.take() {
            if matches!(a, Action::Changed(..) | Action::ChangedStudio(..)) {
                self.act(a);
            }
        }
        (self.hud, self.ink, self.count) = (None, None, None);
        self.engine.borrow_mut().quit();
        // Clips saved by quitting are sent like any other.
        let events = self.engine.borrow_mut().events();
        for e in events {
            if let Event::Saved(s) = e {
                self.saved(s);
            }
        }
        self.hud = None;
        for t in self.sending.drain(..) {
            let _ = t.join();
        }
        engine::wait_for_all(Duration::from_secs(2));
    }
}

fn screen_under_cursor() -> isize {
    let mut p = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut p);
        MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST).0 as isize
    }
}

fn start_with_windows(on: bool) {
    let run = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
    let name = w!("VDEE");
    unsafe {
        let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, run, w!("VDRelay")); // the name until December 2026
        if !on {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, run, name);
        } else if let Ok(exe) = std::env::current_exe() {
            let command: Vec<u16> = format!("\"{}\" --quiet\0", exe.display()).encode_utf16().collect();
            let _ = RegSetKeyValueW(HKEY_CURRENT_USER, run, name, REG_SZ.0, Some(command.as_ptr() as _), command.len() as u32 * 2);
        }
    }
}

/// Shows a folder.
fn open_folder(folder: PathBuf) {
    shell(move || {
        let _ = std::fs::create_dir_all(&folder);
        (folder.as_os_str().into(), HSTRING::new())
    });
}

/// Opens a file in the program Windows has for it.
fn open_file(file: PathBuf) {
    shell(move || (file.as_os_str().into(), HSTRING::new()));
}

/// Shows the folder of a file with the file selected.
fn show_file(file: PathBuf) {
    // A file name cannot contain quotes.
    shell(move || ("explorer.exe".into(), format!("/select,\"{}\"", file.display()).into()));
}

/// Has Windows open something. On its own thread, for the same reason as in `start`.
fn shell(what: impl FnOnce() -> (HSTRING, HSTRING) + Send + 'static) {
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let (file, parameters) = what();
        let _ = ShellExecuteExW(&mut SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOASYNC, // this thread ends right after
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: PCWSTR(parameters.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        });
        CoUninitialize();
    });
}

/// Our own temporary files that a power cut may have left behind.
fn remove_leftovers(temp: &Path) {
    for f in std::fs::read_dir(temp).into_iter().flatten().flatten() {
        if ours(&f.file_name().to_string_lossy()) {
            let _ = std::fs::remove_file(f.path());
        }
    }
}

/// The user may have picked a folder with files of their own, so only names nobody else would give.
fn ours(name: &str) -> bool {
    let Some(name) = name.strip_prefix("vdee-").or(name.strip_prefix("vdrelay-")) else { return false }; // the name until December 2026
    // Earlier versions gave the replay a shorter name when the PC had only just started.
    [("replay-", ".tmp", 7), ("share-", ".mp4", 16), ("edit-", ".mp4", 16)].iter().any(|(start, end, least)| {
        let middle = name.strip_prefix(start).and_then(|n| n.strip_suffix(end));
        middle.is_some_and(|m| m.len() >= *least && m.bytes().all(|b| b.is_ascii_hexdigit()))
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_our_own_leftovers_are_removed() {
        for ours in ["vdrelay-replay-17d78400.tmp", "vdrelay-replay-0000037cccf19bbc.tmp", "vdee-replay-0000037cccf19bbc.tmp", "vdee-share-0123456789abcdef.mp4", "vdee-edit-0000000012345678.mp4"] {
            assert!(super::ours(ours), "{ours}");
        }
        for theirs in ["vdee-setup.exe", "vdee-notes.txt", "vdee-share-holiday.mp4", "vdee-replay-2024.tmp", "Screen.mp4"] {
            assert!(!super::ours(theirs), "{theirs}");
        }
    }
}
