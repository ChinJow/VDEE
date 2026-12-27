//! Runs recordings and the replay. Per captured screen or program there is one session of three threads:
//! picture, sound, and a writer that owns every file. A recording and the replay of the same screen share
//! one session, so using both costs no more than one.

use crate::app::Target;
use crate::audio;
use crate::config::{Codec, Config};
use crate::ink::Drawn;
use crate::mp4::{AUDIO_RATE, Format, Mark, Mp4Writer};
use crate::ring::{Packet, Ring, SEC};
use crate::senses;
use crate::studio::Scene;
use crate::video::{self, Control, End, Out, now};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Once};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoIncrementMTAUsage, CoInitializeEx, CoUninitialize};
use windows::Win32::System::SystemInformation::{GetLocalTime, GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PWSTR, w};

const GB: u64 = 1_000_000_000;
/// The writer looks for new packets this often.
const ROUND: Duration = Duration::from_millis(100);

/// Why a recording ended by itself; the only reason that is nothing to worry about.
pub const CLOSED: &str = "The program was closed";

pub enum Event {
    /// The first picture of a recording was taken at this moment. Comes again after every pause, later by all that
    /// was left out.
    Started(i64),
    Saved(Saved),
    /// Plain-language title and detail.
    Failed(String, String),
    /// The recording with this number is not running (any more).
    RecordFailed(u32, String, String),
    ReplayFailed(String, String),
    /// The replay ended without being asked to. `ran`: it was working until then.
    ReplayCut { ran: bool, detail: String },
    /// Something worth knowing that is not a failure.
    Note(String, String),
    /// A session is over (number of the session).
    Over(u32),
    Shared(Result<crate::share::Sent, String>),
    Tested(Result<(), String>),
}

pub struct Saved {
    /// Number of the recording; 0 for a replay.
    pub number: u32,
    pub path: PathBuf,
    /// 100 ns
    pub length: i64,
    pub bytes: u64,
    /// Set when the recording ended by itself.
    pub why: Option<&'static str>,
}

/// Sends events to the main thread and wakes it.
#[derive(Clone)]
pub struct Post {
    tx: Sender<Event>,
    window: isize,
}

impl Post {
    pub fn send(&self, e: Event) {
        let _ = self.tx.send(e);
        unsafe {
            let _ = PostMessageW(Some(HWND(self.window as _)), WM_APP, WPARAM(0), LPARAM(0));
        }
    }
}

enum Msg {
    Format(Format),
    Packet(Packet),
    /// Number, file, bytes to leave free on the drive, and when it was asked for.
    Record(u32, PathBuf, u64, i64),
    /// Finish the recording; it was stopped at this moment. The session goes on for the replay.
    StopRecord(i64),
    /// The session is being stopped; the recording ends at this moment.
    EndAt(i64),
    /// What happens from this moment on does not get into the recording ...
    Pause(i64),
    /// ... until this one.
    Continue(i64),
    /// Remember this moment of the recording.
    Mark(i64),
    Replay(bool),
    /// File and bytes to leave free on the drive.
    SaveReplay(PathBuf, u64),
    VideoOver(windows::core::Result<End>),
    SoundOver,
}

struct Session {
    id: u32,
    target: Target,
    /// The settings it was started with.
    cfg: Config,
    /// Program name for the file, asked early because the program may be gone at the end.
    name: Option<String>,
    ctl: Arc<Control>,
    tx: Sender<Msg>,
    /// Number of the running recording.
    recording: Option<u32>,
    /// It is about to record, see `Engine::prepare`.
    soon: bool,
    /// The recording stands still.
    paused: bool,
    replay: bool,
    writer: Option<JoinHandle<()>>,
}

impl Session {
    /// It has to stay as it is, and shows what recordings show.
    fn records(&self) -> bool {
        self.recording.is_some() || self.soon
    }

    fn pauses(&self) -> bool {
        self.recording.is_some() && self.paused
    }
}

pub struct Engine {
    pub post: Post,
    inbox: Receiver<Event>,
    live: Arc<audio::Live>,
    sessions: Vec<Session>,
    /// Sessions that film a whole screen, until their last picture was taken.
    filming: Vec<u32>,
    count: u32,
    /// Sessions told to stop whose files are still being finished.
    closing: Vec<JoinHandle<()>>,
    /// The scene in use; whether replays, recordings show it.
    scene: Scene,
    dressed: [bool; 2],
}

impl Engine {
    pub fn new(window: HWND) -> Engine {
        let (tx, inbox) = channel();
        Engine {
            post: Post { tx, window: window.0 as isize },
            inbox,
            live: Arc::default(),
            sessions: vec![],
            filming: vec![],
            count: 0,
            closing: vec![],
            scene: Scene::default(),
            dressed: [false; 2],
        }
    }

    pub fn events(&mut self) -> Vec<Event> {
        let events: Vec<_> = self.inbox.try_iter().collect();
        if events.is_empty() {
            return events;
        }
        for e in &events {
            match e {
                Event::Over(id) => {
                    self.sessions.retain(|s| s.id != *id);
                    self.filming.retain(|f| f != id);
                }
                Event::Saved(Saved { number, .. }) | Event::RecordFailed(number, ..) => {
                    self.sessions.iter_mut().filter(|s| s.recording == Some(*number)).for_each(|s| s.recording = None);
                }
                Event::ReplayFailed(..) | Event::ReplayCut { .. } => self.sessions.iter_mut().for_each(|s| s.replay = false),
                _ => {}
            }
        }
        self.stop_unused(); // a recording may have ended by itself
        self.closing.retain(|t| !t.is_finished());
        events
    }

    /// Takes over what may change while something is running.
    pub fn adjust(&mut self, cfg: &Config, scene: &Scene) {
        self.live.mic.store(cfg.mic, Relaxed);
        self.live.pc_volume.store(cfg.pc_volume, Relaxed);
        self.live.mic_volume.store(cfg.mic_volume, Relaxed);
        senses::MUTED.store(!cfg.mic, Relaxed);
        if self.scene.look.zoom != scene.look.zoom {
            senses::ZOOM.store(false, Relaxed); // the shortcut works in another way now
        }
        (self.scene, self.dressed) = (scene.clone(), [cfg.studio_replay, cfg.studio]);
        self.dress();
    }

    /// Everything that is filmed shows what it should show now.
    fn dress(&self) {
        for s in &self.sessions {
            s.ctl.show(self.scene.on_video(s.cfg.shape, self.dressed[s.records() as usize]));
        }
    }

    /// What the user has drawn on the screen: the pictures of a single program do not have it.
    pub fn sketch<'a>(&self, drawn: impl Fn() -> Option<Drawn<'a>>) {
        for s in self.sessions.iter().filter(|s| matches!(s.target, Target::Program(_))) {
            s.ctl.sketch(drawn().as_ref(), s.target);
        }
    }

    /// True while the scene is in a video.
    pub fn shows(&self) -> bool {
        self.sessions.iter().any(|s| self.dressed[s.records() as usize])
    }

    /// True while keys can be seen in a video. What is typed during a pause is nobody's business.
    pub fn listens(&self) -> bool {
        self.scene.listens() && self.sessions.iter().any(|s| self.dressed[s.records() as usize] && !s.pauses())
    }

    pub fn recording(&self) -> bool {
        self.sessions.iter().any(|s| s.recording.is_some())
    }

    /// True while whatever is on the screen ends up in a video.
    pub fn films_screen(&self) -> bool {
        let soon = |id: &u32| self.sessions.iter().any(|s| s.id == *id && s.soon && !s.replay);
        self.filming.iter().any(|id| !soon(id))
    }

    pub fn replaying(&self) -> bool {
        self.sessions.iter().any(|s| s.replay)
    }

    /// True while a replay runs that matches these settings. One that shares its pictures with a recording
    /// has to stay as it is until that is over.
    pub fn replay_fits(&self, cfg: &Config) -> bool {
        let matters = |c: &Config| {
            let c = c.clone();
            let picture = (c.quality, c.mbps, c.height, c.fps, c.codec, c.cursor, c.steady, c.shape);
            let sound = (c.pc_sound, c.mic_device, c.mic_own_track, c.mic_clean, c.sound_kbps);
            (picture, sound, (c.replay_secs, c.replay_disk.then_some(c.temp)))
        };
        self.sessions.iter().any(|s| s.replay && (s.records() || matters(&s.cfg) == matters(cfg)))
    }

    /// Gets everything ready for a recording that begins in a moment, so that its first picture is there at once. What
    /// is filmed until then is in no file.
    pub fn prepare(&mut self, cfg: &Config, target: Target) {
        let i = self.session(cfg, target, true);
        self.sessions[i].soon = true;
        self.dress();
    }

    /// `front`: the window the user is working in, which may give the file its name.
    pub fn record(&mut self, cfg: &Config, target: Target, front: HWND) {
        if self.recording() {
            return;
        }
        self.count += 1;
        let number = self.count;
        let i = self.session(cfg, target, true);
        self.sessions.iter_mut().for_each(|s| s.soon = false);
        (self.sessions[i].recording, self.sessions[i].paused) = (Some(number), false);
        self.dress();
        let s = &self.sessions[i];
        // Only from now on the pictures show what they should.
        let _ = s.tx.send(Msg::Record(number, s.file_path(cfg, false, front), cfg.min_free_gb as u64 * GB, now()));
        s.ctl.anew();
    }

    /// Also ends getting ready for one.
    pub fn stop_recording(&mut self) {
        self.sessions.iter_mut().for_each(|s| s.soon = false);
        if let Some(s) = self.sessions.iter_mut().find(|s| s.recording.is_some()) {
            s.recording = None;
            let _ = s.tx.send(if s.replay { Msg::StopRecord(now()) } else { Msg::EndAt(now()) });
            if s.replay {
                // The file waits for the next picture.
                s.ctl.key_now();
            }
        }
        self.stop_unused();
    }

    /// The recording stands still, or goes on in the same file.
    pub fn pause(&mut self, on: bool) {
        let Some(s) = self.sessions.iter_mut().find(|s| s.recording.is_some() && s.paused != on) else { return };
        s.paused = on;
        if !on {
            // What was taken until now is out of the way then, and the writer finds the next one sooner.
            s.ctl.anew();
        }
        let _ = s.tx.send(if on { Msg::Pause(now()) } else { Msg::Continue(now()) });
    }

    pub fn paused(&self) -> bool {
        self.sessions.iter().any(Session::pauses)
    }

    /// Remembers this moment of the recording.
    pub fn mark(&self) {
        if let Some(s) = self.sessions.iter().find(|s| s.recording.is_some()) {
            let _ = s.tx.send(Msg::Mark(now()));
        }
    }

    pub fn replay(&mut self, cfg: &Config, target: Target, on: bool) {
        if on == self.replaying() {
            return;
        }
        if on {
            let i = self.session(cfg, target, false);
            let s = &mut self.sessions[i];
            s.replay = true;
            let _ = s.tx.send(Msg::Replay(true));
            s.ctl.key_now();
        } else {
            for s in self.sessions.iter_mut().filter(|s| s.replay) {
                s.replay = false;
                let _ = s.tx.send(Msg::Replay(false));
            }
            self.stop_unused();
        }
    }

    pub fn save_replay(&mut self, cfg: &Config, front: HWND) {
        if let Some(s) = self.sessions.iter().find(|s| s.replay) {
            let _ = s.tx.send(Msg::SaveReplay(s.file_path(cfg, true, front), cfg.min_free_gb as u64 * GB));
        }
    }

    /// Stops everything and waits until the files are complete.
    pub fn quit(&mut self) {
        self.stop_recording();
        self.sessions.iter_mut().for_each(|s| s.replay = false);
        self.stop_unused();
        self.closing.drain(..).for_each(|t| {
            let _ = t.join();
        });
    }

    /// The others may have to show something else now. Those that stop do not: their last pictures are still to come.
    fn stop_unused(&mut self) {
        for mut s in self.sessions.extract_if(.., |s| !s.records() && !s.replay) {
            s.ctl.stop();
            self.closing.extend(s.writer.take());
        }
        self.dress();
    }

    /// The running session for this target, or a new one, which `records` or is only for a replay.
    fn session(&mut self, cfg: &Config, target: Target, records: bool) -> usize {
        if let Some(i) = self.sessions.iter().position(|s| s.target == target) {
            return i;
        }
        self.count += 1;
        let id = self.count;
        let (tx, rx) = channel();
        // Only fails when Windows is out of handles, and then nothing works anyway.
        let ctl = Arc::new(Control::new().expect("no event handle"));

        ctl.show(self.scene.on_video(cfg.shape, self.dressed[records as usize]));
        let (c, t, cfg1, post) = (ctl.clone(), tx.clone(), cfg.clone(), self.post.clone());
        let picture = spawn("picture", move || {
            let mut cfg = cfg1;
            let trouble = |what| post.send(Event::Note("Not everything in the scene can be shown".into(), what));
            let send = |o: Out| {
                let _ = t.send(match o {
                    Out::Format(f) => Msg::Format(f),
                    Out::Packet(p) => Msg::Packet(p),
                });
            };
            let mut end = video::run(&cfg, target, &c, trouble, send);
            // Older cards cannot make H.265: use the format every card knows.
            if cfg.codec == Codec::Hevc && end.as_ref().is_err_and(|e| e.code() == MF_E_TOPO_CODEC_NOT_FOUND) {
                cfg.codec = Codec::H264;
                end = video::run(&cfg, target, &c, trouble, send);
            }
            c.stop();
            let (end, encoder) = end.map_or_else(|e| (Err(e), None), |(end, encoder)| (Ok(end), Some(encoder)));
            let _ = t.send(Msg::VideoOver(end));
            drop(encoder); // takes a moment, and the file does not have to wait for it
        });

        let (c, t, cfg1, live, post) = (ctl.clone(), tx.clone(), cfg.clone(), self.live.clone(), self.post.clone());
        let program = match target {
            Target::Program(w) => Some(process_of(HWND(w as _))),
            Target::Screen(_) | Target::Part(..) => None,
        };
        let sound = spawn("sound", move || {
            let packets = t.clone();
            let tell = |title: &str, detail: &str| post.send(Event::Failed(title.into(), detail.into()));
            let end = audio::run(&cfg1, program, &live, &c.stop, tell, move |p| {
                let _ = packets.send(Msg::Packet(p));
            });
            if end.is_err() {
                tell("There is no sound right now", "The picture goes on. Starting again often helps.");
            }
            let _ = t.send(Msg::SoundOver);
        });
        let _ = ctl.sound.set(sound.thread().clone());

        let (c, cfg1, post) = (ctl.clone(), cfg.clone(), self.post.clone());
        let writer = spawn("writer", move || {
            let w = Writer {
                cfg: cfg1,
                target,
                post: post.clone(),
                ctl: c,
                formats: vec![],
                want: None,
                file: None,
                number: 0,
                leave: 0,
                stop_at: None,
                cuts: vec![],
                pause: None,
                heard: 0,
                want_ring: false,
                ring: None,
                end: None,
            };
            w.run(rx);
            // The program must not end while they still let go of the graphics driver.
            let _ = (picture.join(), sound.join());
            post.send(Event::Over(id));
        });
        let name = match target {
            Target::Program(w) => program_name(HWND(w as _)),
            Target::Screen(_) | Target::Part(..) => None,
        };
        if !matches!(target, Target::Program(_)) {
            self.filming.push(id);
        }
        self.sessions.push(Session { id, target, cfg: cfg.clone(), name, ctl, tx, recording: None, soon: false, paused: false, replay: false, writer: Some(writer) });
        self.sessions.len() - 1
    }
}

/// Threads of `spawn` that are not done yet.
static RUNNING: AtomicU32 = AtomicU32::new(0);

/// The program must not end while threads still let go of the graphics driver.
pub fn wait_for_all(most: Duration) {
    let begun = Instant::now();
    while RUNNING.load(Relaxed) > 0 && begun.elapsed() < most {
        thread::sleep(Duration::from_millis(5));
    }
}

/// A thread with COM and Media Foundation ready.
pub fn spawn(name: &str, work: impl FnOnce() + Send + 'static) -> JoinHandle<()> {
    RUNNING.fetch_add(1, Relaxed);
    // Windows' capture has threads of its own that may outlive ours, so once used, COM stays.
    static STAY: Once = Once::new();
    STAY.call_once(|| {
        let _ = unsafe { CoIncrementMTAUsage() };
    });
    let body = move || unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _ = MFStartup(MF_VERSION, MFSTARTUP_LITE);
        work();
        let _ = MFShutdown();
        CoUninitialize();
        RUNNING.fetch_sub(1, Relaxed);
    };
    thread::Builder::new().name(name.into()).spawn(body).expect("no thread")
}

/// Time that is not in the file: whole packets of sound, so that picture and sound move by exactly the same.
struct Cut {
    from: i64,
    to: i64,
    /// So many packets were left out up to here.
    packets: i64,
}

/// The recording stands still.
struct Pause {
    from: i64,
    /// Since then it may go on, with the next picture that needs none before it.
    over: Option<i64>,
    /// What was heard since then. With some encoders the sound is here before the picture.
    sound: Vec<Packet>,
}

/// Sound comes in packets of so many frames ...
const BLOCK: i64 = audio::BLOCK as i64;
/// ... and each lasts so long.
const PACKET: i64 = SEC * BLOCK / AUDIO_RATE as i64;

/// Owns the recording file and the replay ring of one session.
struct Writer {
    cfg: Config,
    target: Target,
    post: Post,
    ctl: Arc<Control>,
    /// Picture first, then sound tracks. Empty until the first picture is ready.
    formats: Vec<Format>,
    /// Start recording here with the first key picture from after this moment.
    want: Option<(u32, PathBuf, i64)>,
    file: Option<(Mp4Writer, PathBuf)>,
    /// Number of the recording in `file`.
    number: u32,
    /// Bytes to leave free on its drive.
    leave: u64,
    /// The recording was stopped at this moment; its last bit of sound is still on the way.
    stop_at: Option<i64>,
    /// What is not in `file`, in order.
    cuts: Vec<Cut>,
    pause: Option<Pause>,
    /// When the newest packet of sound begins. They follow each other without a gap, so it tells where all others do.
    heard: i64,
    want_ring: bool,
    ring: Option<Ring>,
    end: Option<i64>,
}

impl Writer {
    fn run(mut self, rx: Receiver<Msg>) {
        let (mut video_over, mut sound_over, mut why) = (false, false, None);
        while !(video_over && sound_over) {
            let next = rx.try_recv().or_else(|_| {
                // Collect a round of packets, so that the processor can rest in between. Not while somebody waits.
                let goes_on = self.pause.as_ref().is_some_and(|p| p.over.is_some());
                if !self.ctl.stop.load(Relaxed) && self.want.is_none() && self.stop_at.is_none() && !goes_on {
                    thread::sleep(ROUND);
                }
                rx.recv()
            });
            let Ok(msg) = next else { break };
            match msg {
                Msg::Format(f) => {
                    if matches!(f, Format::H264 { .. }) {
                        self.cfg.codec = Codec::H264; // the card may not know H.265, and the replay needs more room then
                    }
                    let sound = Format::Aac { bitrate: self.cfg.sound_kbps * 1000 };
                    self.formats = vec![f];
                    self.formats.resize(1 + audio::tracks(&self.cfg), sound);
                    self.open_ring();
                }
                Msg::Packet(p) => {
                    self.packet(&p);
                    self.keep(p);
                }
                Msg::Record(number, path, leave, asked) => (self.want, self.leave, self.pause) = (Some((number, path, asked)), leave, None),
                Msg::StopRecord(_) if self.want.is_some() => self.cancel(None),
                Msg::StopRecord(at) => self.stop_at = Some(self.pause.take().map_or(at, |p| p.from)),
                Msg::EndAt(at) => self.end = Some(at),
                Msg::Pause(at) => self.pause(at),
                Msg::Continue(at) => {
                    if let Some(p) = &mut self.pause {
                        p.over = Some(at);
                    }
                    self.ctl.rest.store(false, Relaxed);
                    self.ctl.key_now();
                }
                Msg::Mark(at) => self.mark(at),
                Msg::Replay(on) => {
                    self.want_ring = on;
                    if on {
                        self.ctl.rest.store(false, Relaxed);
                    }
                    self.ring = None;
                    self.open_ring();
                }
                Msg::SaveReplay(path, leave) => self.save_replay(path, leave),
                Msg::SoundOver => sound_over = true,
                Msg::VideoOver(end) => {
                    video_over = true;
                    self.end.get_or_insert_with(now);
                    match end {
                        Ok(End::Stopped) => {}
                        Ok(End::TargetGone) => {
                            why = Some(if matches!(self.target, Target::Program(_)) { CLOSED } else { "The screen was turned off or unplugged" })
                        }
                        Err(e) if self.formats.is_empty() => self.cannot_start(e),
                        Err(_) => why = Some("The graphics card stopped responding"),
                    }
                }
            }
        }
        let at = self.stop_at.or(self.end).unwrap_or_else(now);
        self.cancel(why);
        self.finish(at, why);
        if let Some(why) = why.filter(|_| self.want_ring) {
            self.post.send(Event::ReplayCut { ran: true, detail: format!("{why}.") });
        }
    }

    /// Over before the first picture came.
    fn cancel(&mut self, why: Option<&str>) {
        if let Some((number, ..)) = self.want.take() {
            let why = why.unwrap_or(match self.target {
                Target::Program(_) => "It was too short, or the window was minimised",
                _ => "No picture had come yet",
            });
            self.post.send(Event::RecordFailed(number, "Nothing was recorded".into(), format!("{why}.")));
        }
    }

    fn fail(&self, title: &str, detail: impl Into<String>) {
        self.post.send(Event::Failed(title.into(), detail.into()));
    }

    fn cannot_start(&mut self, e: windows::core::Error) {
        let detail: String = match e.code() {
            MF_E_TOPO_CODEC_NOT_FOUND => "This graphics card has no video recorder built in.".into(),
            E_INVALIDARG => "That program or screen cannot be recorded.".into(),
            code => format!("Windows refused (code {:08X}). Updating the graphics driver often helps.", code.0),
        };
        if let Some((number, ..)) = self.want.take() {
            self.post.send(Event::RecordFailed(number, "Recording could not start".into(), detail.clone()));
        }
        if self.want_ring {
            self.post.send(Event::ReplayCut { ran: false, detail });
        }
    }

    /// Puts it into the replay.
    fn keep(&mut self, p: Packet) {
        if let Some(ring) = &mut self.ring
            && let Err(e) = ring.push(p)
        {
            self.ring = None;
            self.post.send(Event::ReplayFailed("Replay stopped".into(), plain(&e)));
        }
    }

    fn pause(&mut self, at: i64) {
        if let Some(p) = &mut self.pause {
            // It had not gone on yet.
            (p.over, p.sound) = (None, vec![]);
            return;
        }
        // In the middle of the packet of sound that is heard now, so that each one is clearly before or after it.
        let from = self.heard + audio::duration(audio::frames(at - self.heard).div_euclid(BLOCK) * BLOCK + BLOCK / 2);
        self.pause = Some(Pause { from, over: None, sound: vec![] });
        // This may take long, and the power can fail meanwhile. What cannot be written now is tried again later.
        if let Some((file, _)) = &mut self.file {
            let _ = file.flush(false);
        }
    }

    /// The pause is over: `p` is the first picture after it.
    fn go_on(&mut self, p: &Packet) {
        let Some(pause) = self.pause.take() else { return };
        // Before the start of a recording nothing has to be left out.
        let Some((file, _)) = self.file.as_ref().filter(|_| self.want.is_none()) else { return };
        let packets = audio::frames(p.pts - pause.from).max(0) / BLOCK;
        let to = pause.from + audio::duration(packets * BLOCK);
        let packets = packets + self.cuts.last().map_or(0, |c| c.packets);
        self.post.send(Event::Started(file.zero.unwrap_or(0) + audio::duration(packets * BLOCK)));
        self.cuts.push(Cut { from: pause.from, to, packets });
        pause.sound.iter().for_each(|p| self.packet(p));
    }

    /// The moment `t` without all that was left out before it, and whether it is in the file itself.
    fn place(&self, t: i64) -> (i64, bool) {
        let paused = self.pause.as_ref().map(|p| p.from).filter(|&from| t >= from);
        let t = paused.unwrap_or(t);
        match self.cuts.iter().rfind(|c| t >= c.from) {
            Some(c) => (t.max(c.to) - audio::duration(c.packets * BLOCK), t >= c.to && paused.is_none()),
            None => (t, paused.is_none()),
        }
    }

    fn mark(&mut self, at: i64) {
        let (at, _) = self.place(at);
        let Some((file, _)) = self.file.as_mut().filter(|_| self.want.is_none()) else { return };
        let time = (at - file.zero.unwrap_or(at)).max(0);
        // In a pause every moment is the same.
        if file.marks.last().is_none_or(|m| m.time < time) {
            file.marks.push(Mark { time, name: format!("Marker {}", file.marks.len() + 1) });
        }
        self.post.send(Event::Note(format!("Marker {} at {}", file.marks.len(), clock(time / SEC * SEC)), String::new()));
    }

    /// Puts it into the recording.
    fn packet(&mut self, p: &Packet) {
        if p.track > 0 {
            self.heard = p.pts;
        } else if let Some(pause) = &self.pause {
            match pause.over {
                // All from before the pause are here. From now on only the replay needs pictures.
                None if p.pts >= pause.from => self.ctl.rest.store(!self.want_ring, Relaxed),
                // The one that was on the screen at that moment was taken a little earlier.
                Some(over) if p.key && p.pts > over - PACKET => self.go_on(p),
                // Taken during the pause and only made now.
                Some(_) if p.key => self.ctl.key_now(),
                _ => {}
            }
        }
        if p.track == 0 && p.key && self.want.as_ref().is_some_and(|w| p.pts < w.2) {
            // Still from before: the replay may show what this recording has to cover.
            self.ctl.key_now();
        } else if p.track == 0
            && p.key
            && self.pause.is_none()
            && let Some((number, path, _)) = self.want.take()
        {
            // The one before may still be waiting for its last sound.
            self.finish(self.stop_at.unwrap_or(p.pts), None);
            match self.create(&path, self.leave) {
                Ok(file) => {
                    self.file = Some(file);
                    self.number = number;
                    self.post.send(Event::Started(p.pts));
                }
                Err(e) => self.post.send(Event::RecordFailed(number, "Recording could not start".into(), plain(&e))),
            }
        }
        let (time, inside) = self.place(p.pts);
        let Some((file, path)) = &mut self.file else { return };
        if let Some(at) = self.stop_at.filter(|&at| p.pts >= at) {
            // Sound arrives a moment after the picture. Without sound, stop waiting.
            if p.track > 0 || p.pts > at + SEC / 2 || self.formats.len() == 1 {
                self.finish(at, None);
            }
            return;
        }
        if !inside {
            if let Some(pause) = self.pause.as_mut().filter(|w| w.over.is_some() && p.track > 0) {
                pause.sound.push(Packet { data: p.data.clone(), ..*p });
            }
            return;
        }
        file.cut = p.pts - time;
        match file.push(p) {
            Ok(false) => {}
            // A block just went to the drive: a good moment to look at the room left.
            Ok(true) => {
                if free_space(path).is_some_and(|f| f < self.leave) {
                    self.finish(p.pts, Some("The drive is almost full"));
                }
            }
            Err(e) => {
                // What is on the drive already plays; the index may still fit.
                self.finish(p.pts, Some(drive_trouble(&e)));
            }
        }
    }

    /// A new file with this name, or with a number added if that name is taken. `room`: bytes that must be free.
    fn create(&self, path: &Path, room: u64) -> io::Result<(Mp4Writer, PathBuf)> {
        std::fs::create_dir_all(path.parent().unwrap_or(path))?;
        if free_space(path).is_some_and(|f| f < room) {
            return Err(io::ErrorKind::StorageFull.into());
        }
        let name = path.file_stem().unwrap_or_default().to_string_lossy();
        let mut n = 1;
        loop {
            let path = if n == 1 { path.into() } else { path.with_file_name(format!("{name} ({n}).mp4")) };
            match Mp4Writer::create(&path, self.formats.clone()) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => n += 1,
                made => return Ok((made?, path)),
            }
        }
    }

    fn finish(&mut self, at: i64, why: Option<&'static str>) {
        self.stop_at = None;
        let (at, _) = self.place(at);
        self.cuts.clear();
        let Some((file, path)) = self.file.take() else { return };
        let (length, bytes, done) = file.finish(at);
        let why = why.or(done.err().map(|e| drive_trouble(&e)));
        self.post.send(Event::Saved(Saved { number: self.number, path, length, bytes, why }));
    }

    fn open_ring(&mut self) {
        let Some(Format::H264 { width, height, .. } | Format::Hevc { width, height, .. }) = self.formats.first() else { return };
        if !self.want_ring || self.ring.is_some() {
            return;
        }
        let per_second = replay_bytes_per_second(&self.cfg, *width, *height);
        let mut bytes = (per_second * (self.cfg.replay_secs as u64 + 3)) as usize;
        let made = if self.cfg.replay_disk {
            std::fs::create_dir_all(&self.cfg.temp)
                .and_then(|()| Ring::new(bytes, self.cfg.replay_secs, Some(&self.cfg.temp.join(format!("vdee-replay-{:016x}.tmp", now())))))
        } else {
            // Never push other programs out of memory.
            let most = free_memory() / 2;
            if bytes > most {
                bytes = most;
                let length = clock((bytes as u64 / per_second).saturating_sub(3) as i64 * SEC);
                self.post.send(Event::Note("Not much memory is free".into(), format!("Replay keeps about {length} instead")));
            }
            Ring::new(bytes, self.cfg.replay_secs, None)
        };
        match made {
            Ok(r) => {
                self.ring = Some(r);
                self.ctl.key_now();
            }
            Err(e) => self.post.send(Event::ReplayFailed("Replay could not start".into(), plain(&e))),
        }
    }

    fn save_replay(&mut self, path: PathBuf, leave: u64) {
        let Some(ring) = self.ring.as_ref().filter(|r| r.bytes() > 0) else { return self.fail("Nothing to save yet", "Replay has only just started.") };
        let at = now();
        let (mut file, path) = match self.create(&path, leave + ring.bytes()) {
            Ok(made) => made,
            Err(e) => return self.fail("The replay could not be saved", plain(&e)),
        };
        let copied = ring.replay(at, |p| file.push(p).map(drop));
        let (length, bytes, done) = file.finish(at);
        if let Err(e) = copied.and(done) {
            // Half a clip is no use while the ring still has all of it.
            let _ = std::fs::remove_file(path);
            return self.fail("The replay could not be saved", plain(&e));
        }
        self.post.send(Event::Saved(Saved { number: 0, path, length, bytes, why: None }));
    }
}

fn drive_trouble(e: &io::Error) -> &'static str {
    if e.kind() == io::ErrorKind::StorageFull { "The drive is full" } else { "The drive stopped responding" }
}

/// Room the replay needs per second of video, with some slack for busy scenes.
pub fn replay_bytes_per_second(cfg: &Config, width: u32, height: u32) -> u64 {
    (cfg.video_mbps(width, height) as f64 * 1e6 / 8.0 * 1.15) as u64 + cfg.sound_kbps as u64 * 125 * audio::tracks(cfg) as u64
}

pub fn plain(e: &io::Error) -> String {
    match e.kind() {
        io::ErrorKind::StorageFull => "There is not enough room left on the drive.".into(),
        io::ErrorKind::PermissionDenied => "Windows does not allow writing to that folder.".into(),
        io::ErrorKind::NotFound => "The folder was not found. Is the drive plugged in?".into(),
        _ => format!("The drive reported a problem ({e})."),
    }
}

/// Free bytes on the drive that holds `path` (which need not exist yet).
pub fn free_space(path: &Path) -> Option<u64> {
    let there = path.ancestors().find(|p| p.is_dir())?; // Windows wants a folder, not a file
    let mut free = 0;
    unsafe { GetDiskFreeSpaceExW(&HSTRING::from(there), Some(&mut free), None, None).ok()? };
    Some(free)
}

fn free_memory() -> usize {
    let mut m = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    unsafe {
        let _ = GlobalMemoryStatusEx(&mut m);
    }
    // Windows also refuses once its page file is used up.
    m.ullAvailPhys.min(m.ullAvailPageFile) as usize
}

fn process_of(window: HWND) -> u32 {
    let mut pid = 0;
    unsafe {
        // Store apps sit inside a frame that belongs to Windows.
        let app = FindWindowExW(Some(window), None, w!("Windows.UI.Core.CoreWindow"), None);
        GetWindowThreadProcessId(app.unwrap_or(window), Some(&mut pid));
    }
    pid
}

/// Name of the program a window belongs to, fit for a file name.
fn program_name(window: HWND) -> Option<String> {
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_of(window)).ok()?;
        let (mut name, mut len) = ([0u16; 1024], 1024);
        let got = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(name.as_mut_ptr()), &mut len);
        let _ = CloseHandle(process);
        got.ok()?;
        let path = PathBuf::from(String::from_utf16_lossy(&name[..len as usize]));
        Some(path.file_stem()?.to_string_lossy().into_owned())
    }
}

/// The program of this window if it fills the screen (a game, a film).
fn full_screen_program(window: HWND, screen: isize) -> Option<String> {
    use windows::Win32::Graphics::Gdi::*;
    unsafe {
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let mut r = RECT::default();
        GetMonitorInfoW(HMONITOR(screen as _), &mut info).ok().ok()?;
        GetWindowRect(window, &mut r).ok()?;
        let m = info.rcMonitor;
        let covers = r.left <= m.left && r.top <= m.top && r.right >= m.right && r.bottom >= m.bottom;
        program_name(window).filter(|n| covers && !n.eq_ignore_ascii_case("explorer"))
    }
}

impl Session {
    fn file_path(&self, cfg: &Config, replay: bool, front: HWND) -> PathBuf {
        let name = match self.target {
            Target::Program(_) => self.name.clone(),
            Target::Screen(m) | Target::Part(m, _) => full_screen_program(front, m),
        };
        let name = name.unwrap_or_else(|| "Screen".into());
        let t = unsafe { GetLocalTime() };
        let kind = if replay { " replay" } else { "" };
        let base = format!(
            "{name}{kind} {:04}-{:02}-{:02} {:02}-{:02}-{:02}",
            t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
        );
        let dir = if cfg.app_folders { cfg.videos.join(name) } else { cfg.videos.clone() };
        dir.join(format!("{base}.mp4"))
    }
}

/// 100 ns as "0:07", "12:34" or "1:02:03".
pub fn clock(length: i64) -> String {
    let s = (length + SEC / 2) / SEC;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

pub fn size_text(bytes: u64) -> String {
    match bytes {
        0..1_000_000 => format!("{} KB", bytes.div_ceil(1000)),
        1_000_000..10_000_000 => format!("{:.1} MB", bytes as f64 / 1e6),
        10_000_000..GB => format!("{} MB", bytes / 1_000_000),
        _ => format!("{:.1} GB", bytes as f64 / 1e9),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clip::Clip;

    const BEGIN: i64 = 4000 * SEC + 1_234_567;
    const L: i64 = PACKET;

    struct Break {
        from: i64,
        to: i64,
        /// Pictures arrive this much later after it, as with encoders that hold them back.
        lag: i64,
    }

    /// What the threads of a session send, in the order it arrives, and what else is sent when. Each packet carries the
    /// moment it was taken.
    fn session(breaks: &[Break], end: i64, mut all: Vec<(i64, Msg)>) -> Vec<Msg> {
        let mut packet = |track, key, t: i64, arrives: i64| {
            let pts = BEGIN + t;
            all.push((arrives, Msg::Packet(Packet { track, key, pts, dts: pts, data: pts.to_be_bytes().to_vec() })));
        };
        // Sound never stops, and comes in lots of five.
        for i in 0.. {
            let t = audio::duration(i * BLOCK) - SEC / 3;
            if t >= end {
                break;
            }
            packet(1, true, t, t + SEC / 6 + (5 - i % 5) * L);
        }
        // Pictures come irregularly, and during a break only until nobody wants them any more. What was waiting when it
        // ends is older than that.
        let mut ahead = breaks.iter().peekable();
        let (mut t, mut i, mut key, mut ago, mut here) = (0, 0i64, true, 0, 0);
        while t < end {
            let lag = breaks.iter().rfind(|b| t >= b.to - SEC / 25).map_or(0, |b| b.lag);
            here = here.max(t + SEC / 40 + lag);
            packet(0, key || i % 100 == 0, t, here);
            (key, i, ago) = (false, i + 1, ago + 1);
            let next = t + SEC / 60 + i * 7919 % (SEC / 100) + (i % 41 == 0) as i64 * SEC;
            t = match ahead.next_if(|b| next >= b.from) {
                Some(b) => {
                    if b.to - b.from > SEC / 5 {
                        here = here.max(b.from + SEC / 30) + SEC / 40;
                        packet(0, i % 2 == 0, b.from + SEC / 30, here);
                    }
                    (key, ago) = (true, 0);
                    (b.to - SEC / 30).max(t + SEC / 1000)
                }
                None => next,
            };
            // The writer has asked for another one.
            key |= ago == 5;
        }
        for b in breaks {
            all.extend([(b.from, Msg::Pause(BEGIN + b.from)), (b.to, Msg::Continue(BEGIN + b.to))]);
        }
        all.sort_by_key(|m| m.0);
        all.into_iter().map(|m| m.1).collect()
    }

    fn file(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("vdee-engine-{name}-{}.mp4", std::process::id()))
    }

    fn writer() -> (Writer, Receiver<Event>) {
        let (tx, events) = channel();
        let video = Format::H264 { width: 640, height: 360, sps: vec![0x67, 100, 0, 40, 1], pps: vec![0x68, 1] };
        let writer = Writer {
            cfg: Config::default(),
            target: Target::Screen(0),
            post: Post { tx, window: 0 },
            ctl: Arc::new(Control::new().unwrap()),
            formats: vec![video, Format::Aac { bitrate: 160_000 }],
            want: None,
            file: None,
            number: 0,
            leave: 0,
            stop_at: None,
            cuts: vec![],
            pause: None,
            heard: 0,
            want_ring: false,
            ring: None,
            end: None,
        };
        (writer, events)
    }

    /// (time in the file, when it was taken, key) of every packet.
    fn packets(c: &Clip, items: &[crate::clip::Item]) -> Vec<(i64, i64, bool)> {
        let mut data = vec![];
        let taken = |i| {
            c.read(i, &mut data).unwrap();
            i64::from_be_bytes(data[..].try_into().unwrap()) - BEGIN
        };
        let taken: Vec<_> = items.iter().map(taken).collect();
        items.iter().zip(taken).map(|(i, t)| (i.time, t, i.key)).collect()
    }

    /// Whatever was taken during the breaks is not in there, and nothing else is missing or out of step. Returns the
    /// number of places where something was left out.
    fn check(c: &Clip, breaks: &[Break]) -> usize {
        let (pictures, sounds) = (packets(c, &c.items), packets(c, &c.sounds[0].items));
        let mut cuts = 0;
        for w in sounds.windows(2) {
            assert!((w[1].0 - w[0].0 - L).abs() < 500, "sound without a seam: {w:?}");
        }
        for p in pictures.windows(2) {
            assert!(p[1].0 > p[0].0, "{p:?}");
            let gap = (p[1].1 - p[1].0) - (p[0].1 - p[0].0);
            // The first one after a break needs none before it, and the one before stays until the break.
            if gap > 500 {
                cuts += 1;
                let b = breaks.iter().find(|b| b.from + L > p[0].1).unwrap();
                assert!(p[1].2 && p[1].1 > b.to - L, "{p:?}");
                let stays = p[0].1 + p[1].0 - p[0].0;
                assert!((stays - b.from).abs() <= L * 3 / 2, "{stays} {}", b.from);
            }
        }
        // A file begins with half a packet of sound too much or too little. From then on, the sound at the same place in
        // the file was heard when the picture was taken.
        let late = |p: &(i64, i64, bool)| p.1 - p.0;
        let apart = late(&sounds[0]) - late(&pictures[0]);
        assert!(apart.abs() <= L / 2 + 500, "{apart}");
        for p in &pictures {
            let near = |s: &&(i64, i64, bool)| (s.0 - p.0).abs() <= L;
            assert!(sounds.iter().filter(near).any(|s| (late(s) - late(p) - apart).abs() < 500), "{p:?}");
        }
        for (_, t, _) in pictures.iter().chain(&sounds) {
            assert!(!breaks.iter().any(|b| *t > b.from + L && *t < b.to - L), "{t} was left out");
        }
        cuts
    }

    /// In milliseconds.
    fn b(from: i64, to: i64, lag: i64) -> Break {
        Break { from: from * SEC / 1000, to: to * SEC / 1000, lag: lag * SEC / 1000 }
    }

    /// Lets a writer work through all of that, and returns what it reports.
    fn run(writer: (Writer, Receiver<Event>), all: Vec<Msg>) -> Vec<Event> {
        let (tx, rx) = channel();
        all.into_iter().for_each(|m| tx.send(m).unwrap());
        drop(tx);
        writer.0.run(rx);
        writer.1.try_iter().collect()
    }

    /// The video that was reported as saved, and why it ended.
    fn saved(e: &Event, number: u32) -> (Clip, Option<&'static str>) {
        let Event::Saved(s) = e else { panic!("not saved") };
        let clip = Clip::open(&s.path).unwrap();
        std::fs::remove_file(&s.path).unwrap();
        assert!(s.number == number && (s.length - clip.length).abs() < 500);
        (clip, s.why)
    }

    #[test]
    fn pauses_leave_no_gap_and_nothing_out_of_step() {
        let mut breaks = vec![b(1700, 4200, 0), b(6333, 6391, 0), b(9001, 19_500, 1900), b(24_000, 24_007, 0)];
        breaks.extend((0..60).map(|i| b(26_000 + i * 701, 26_120 + i * 709, 0)));
        let end = 75 * SEC;
        let ((writer, events), (tx, rx), path) = (writer(), channel(), file("pause"));
        let _ = std::fs::remove_file(&path);
        let mut all = session(&breaks, end, vec![(0, Msg::Record(1, path.clone(), 0, 0))]);
        let rest = all.split_off(all.len() * 2 / 3);
        let work = thread::spawn(move || writer.run(rx));
        all.into_iter().for_each(|m| tx.send(m).unwrap());
        // What the drive has when the power fails.
        let live = (0..99).find_map(|_| {
            thread::sleep(ROUND);
            Clip::open(&path).ok().filter(|c| c.length > 20 * SEC)
        });
        check(&live.unwrap(), &breaks);
        rest.into_iter().for_each(|m| tx.send(m).unwrap());
        [Msg::EndAt(BEGIN + end), Msg::VideoOver(Ok(End::Stopped)), Msg::SoundOver].into_iter().for_each(|m| tx.send(m).unwrap());
        work.join().unwrap();
        let mut events: Vec<_> = events.try_iter().collect();
        let (done, why) = saved(&events.pop().unwrap(), 1);
        assert!(why.is_none() && check(&done, &breaks) > 50);
        // Picture and sound are equally long, and that is also what the user was told.
        let sound = done.sounds[0].items.last().unwrap().time + L;
        assert!((done.length - sound).abs() <= L, "{} {sound}", done.length);
        let Some(Event::Started(begun)) = events.pop() else { panic!() };
        assert!((BEGIN + end - begun - done.length).abs() < L, "{begun} {}", done.length);
    }

    #[test]
    fn markers_and_stops_in_a_pause_belong_to_its_beginning() {
        let at = |ms: i64, m: fn(i64) -> Msg| (ms * SEC / 1000, m(BEGIN + ms * SEC / 1000));
        let record = |ms: i64, number, asked: i64| (ms * SEC / 1000, Msg::Record(number, file("stops"), 0, BEGIN + asked * SEC / 1000));
        // Paused at 2 s, marked and stopped while the replay goes on. The next recording has nothing to do with that, nor
        // with pictures from before it was asked for: they came with another scene.
        let mut more = vec![record(0, 1, 0), at(4000, Msg::StopRecord), record(6000, 2, 6200)];
        more.extend([at(8000, Msg::Pause), at(8200, Msg::Pause), at(8300, Msg::EndAt)]);
        more.extend([1000, 3000, 3500, 8100].map(|ms| at(ms, Msg::Mark)));
        let mut events = run(writer(), session(&[b(2000, 5000, 0)], 9 * SEC, more));
        let (second, _) = saved(&events.pop().unwrap(), 2);
        let start = packets(&second, &second.items)[0].1;
        assert!(start >= 62 * SEC / 10 && (start + second.length - 8 * SEC).abs() <= L && check(&second, &[]) == 0);
        let told = |e: &Event| if let Event::Note(title, _) = e { Some(title.clone()) } else { None };
        let told: Vec<_> = events.iter().filter_map(told).collect();
        assert_eq!(told, ["Marker 1 at 0:01", "Marker 2 at 0:02", "Marker 2 at 0:02", "Marker 1 at 0:00"]);
        let first = events.iter().position(|e| matches!(e, Event::Saved(_))).unwrap();
        let (first, _) = saved(&events[first], 1);
        assert!((first.length - 2 * SEC).abs() <= L && check(&first, &[b(2000, 9999, 0)]) == 0);
        // Those at the very end mark nothing.
        assert!(first.marks == [Mark { time: SEC, name: "Marker 1".into() }] && second.marks.is_empty());

        // Paused before the first picture came: it begins when it goes on. Then markers in another pause and after it, and
        // the program is closed in a third one.
        let breaks = [b(10, 1000, 0), b(3000, 4000, 0), b(6000, 9999, 0)];
        let more = [at(500, Msg::Continue), at(700, Msg::Pause), at(3300, Msg::Mark), at(3600, Msg::Mark), at(5000, Msg::Mark)];
        let more = more.into_iter().chain([record(0, 3, 0)]).collect();
        let mut all = session(&breaks, 7 * SEC, more);
        all.extend([Msg::VideoOver(Ok(End::TargetGone)), Msg::SoundOver]);
        all.retain(|m| !matches!(m, Msg::Continue(t) if *t > BEGIN + 9 * SEC));
        let mut writer = writer();
        writer.0.target = Target::Program(0);
        let ctl = writer.0.ctl.clone();
        let mut events = run(writer, all);
        assert!(ctl.rest.load(Relaxed), "nobody needs pictures in a pause");
        let (third, why) = saved(&events.pop().unwrap(), 3);
        let pictures = packets(&third, &third.items);
        assert!(why == Some(CLOSED) && pictures[0].1 >= SEC && check(&third, &breaks) == 1);
        let last = pictures.last().unwrap();
        assert!((last.1 + third.length - last.0 - 6 * SEC).abs() <= L);
        assert!((third.marks[0].time - 3 * SEC + pictures[0].1).abs() <= L && third.marks.len() == 2);
        assert!((third.marks[1].time - 5 * SEC + last.1 - last.0).abs() < 500);
    }

    #[test]
    fn free_space_is_known_for_files_folders_and_names_to_be() {
        let exe = std::env::current_exe().unwrap();
        for p in [exe.clone(), exe.parent().unwrap().into(), exe.with_file_name("not there").join("yet.mp4")] {
            assert!(free_space(&p).is_some_and(|f| f > 0), "{p:?}");
        }
    }
}
