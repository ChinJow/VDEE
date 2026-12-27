//! Types shared by the windows, the recorder and the main loop.

use crate::config::Config;
use crate::studio::Studio;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

/// What to record. The number is a Windows handle (HMONITOR or HWND).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Target {
    Screen(isize),
    Program(isize),
    /// Left, top, width and height of a part of a screen, in its pixels.
    Part(isize, [i32; 4]),
}

/// What the user asked for. Windows push these; the main loop carries them out.
#[derive(Debug)]
pub enum Action {
    Record(Target),
    /// Let the user draw a box around a part of the screen to record.
    PickPart,
    /// Stop recording and save, or call off the countdown before it.
    SaveRecording,
    /// The recording stands still, or goes on in the same file.
    PauseOnOff,
    /// Remember this moment of the recording.
    Mark,
    /// Start drawing on the screen the mouse is on, or finish it. Only while a recording runs.
    Draw,
    ReplayOnOff,
    SaveReplay,
    MicOnOff,
    OpenSettings(Page),
    /// The settings window changed something: apply and save.
    Changed(Box<Config>),
    /// Scenes were changed on the Studio page: use and save them.
    ChangedStudio(Box<Studio>, u32),
    /// The settings window is waiting for a new shortcut, so pause the working ones.
    PauseShortcuts(bool),
    TestWebhook,
    /// The window with everything recorded so far.
    OpenVideos,
    /// A message for the user from a window that is closed already: good or bad, title, detail.
    Tell(bool, String, String),
}

pub type Actions = Rc<RefCell<VecDeque<Action>>>;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Page {
    Video,
    Studio,
    Replay,
    Sound,
    Shortcuts,
    Folders,
    Webhook,
    General,
}

/// The recording that is running.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Run {
    /// When it began (100 ns, performance clock), moved forward by every pause since.
    pub since: i64,
    /// It stands still since this moment.
    pub paused: Option<i64>,
}

/// What the menu and the status show.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Status {
    /// Set as soon as the user asked for it: `since` lies in the future while the countdown runs.
    pub recording: Option<Run>,
    pub replay: bool,
    pub mic: bool,
    /// The whole screen is being filmed, so menu and status have to stay out of pictures of it.
    pub filmed: bool,
}

impl Status {
    pub fn paused(&self) -> bool {
        self.recording.is_some_and(|r| r.paused.is_some())
    }
}
