//! Plays videos. The graphics card decodes, scales and shows the pictures; the processor only hands over packets.
//! What is heard is the clock: a picture is shown when the sound card has come to its moment.

use crate::app::Target;
use crate::audio::{SILENCE, limit, stereo};
use crate::chip::{Chip, Held, Pool, full_speed};
use crate::clip::Clip;
use crate::edit::{Piece, Project, Voice};
use crate::engine::spawn;
use crate::mp4::Format;
use crate::ring::SEC;
use crate::video::{Gpu, Painter, SCREEN, VIDEO, fit, moment, now, picture_of, picture_type, refresh_time};
use std::collections::VecDeque;
use std::mem::ManuallyDrop;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError, channel};
use std::sync::{Arc, Mutex};
use std::thread::Thread;
use std::{ptr, slice, time::Duration};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectComposition::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CLSCTX_ALL, CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
use windows::Win32::UI::WindowsAndMessaging::{GA_ROOT, GetAncestor, IsIconic, PostMessageW, SW_SHOWNA, ShowWindowAsync, WM_TIMER};
use windows::core::{Error, IUnknown, Interface, Owned, Result};

/// The card everything runs on that does not belong to a recording.
pub fn card() -> Result<Gpu> {
    let gpu = Gpu::for_target(Target::Screen(0))?;
    // Recordings go first.
    let _ = unsafe { gpu.device.cast::<IDXGIDevice>()?.SetGPUThreadPriority(0) };
    Ok(gpu)
}

// ---- decoding ----

/// A decoded picture on the graphics card. The decoder does not reuse its place before this is dropped, and waits
/// for ever when more than a few are kept.
#[derive(Clone)]
pub struct Picture {
    pub texture: ID3D11Texture2D,
    pub slice: u32,
    /// In 100 ns of its clip.
    pub time: i64,
    keep: Keep,
}

/// What holds a picture's place in the decoder.
#[derive(Clone)]
enum Keep {
    Nothing,
    Sample(#[allow(dead_code)] IMFSample),
    Chip(Held),
}

impl Picture {
    /// One that may stay for long.
    fn copy(&self, gpu: &Gpu) -> Result<Picture> {
        if let Keep::Chip(_) = self.keep {
            return Ok(self.clone());
        }
        let (mut desc, mut texture) = (D3D11_TEXTURE2D_DESC::default(), None);
        unsafe {
            self.texture.GetDesc(&mut desc);
            (desc.ArraySize, desc.BindFlags, desc.MiscFlags) = (1, D3D11_BIND_RENDER_TARGET.0 as u32, 0);
            gpu.device.CreateTexture2D(&desc, None, Some(&mut texture))?;
            let texture = texture.unwrap();
            gpu.context.CopySubresourceRegion(&texture, 0, 0, 0, 0, &self.texture, self.slice, None);
            Ok(Picture { texture, slice: 0, time: self.time, keep: Keep::Nothing })
        }
    }
}

pub enum Step {
    Shown(Picture),
    /// Only needed to get to the one that is wanted.
    Early(Picture),
    End,
}

enum Engine {
    Chip(Chip),
    Windows(IMFTransform),
}

pub struct Decoder {
    pub clip: Arc<Clip>,
    gpu: Gpu,
    engine: Engine,
    /// The packet that is next.
    next: usize,
    /// Pictures before this moment are not wanted.
    from: i64,
    /// The newest picture that came out.
    last: i64,
    drained: bool,
    /// A part of the file, and where in it that begins.
    block: (u64, Vec<u8>),
    raw: Vec<u8>,
    data: Vec<u8>,
}

impl Decoder {
    pub fn new(gpu: &Gpu, clip: Arc<Clip>) -> Result<Decoder> {
        Decoder::with(gpu, clip, &[], 4)
    }

    /// `pools`: places for pictures that may be shared, `room`: so many pictures will be held at the same time.
    fn with(gpu: &Gpu, clip: Arc<Clip>, pools: &[Rc<Pool>], room: usize) -> Result<Decoder> {
        let chip = match &clip.format {
            Format::H264 { sps, pps, .. } if clip.plain => Chip::new(gpu, sps, pps, pools, room),
            _ => None,
        };
        let engine = chip.map_or_else(|| Decoder::windows(gpu, &clip), |c| Ok(Engine::Chip(c)))?;
        Ok(Decoder { clip, gpu: gpu.clone(), engine, next: 0, from: i64::MIN, last: i64::MIN, drained: false, block: (0, vec![]), raw: vec![], data: vec![] })
    }

    fn windows(gpu: &Gpu, clip: &Clip) -> Result<Engine> {
        let hevc = matches!(clip.format, Format::Hevc { .. });
        let kind = if hevc { MFVideoFormat_HEVC } else { MFVideoFormat_H264 };
        unsafe {
            let mft: IMFTransform = if hevc {
                let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: kind };
                let (mut list, mut count) = (ptr::null_mut(), 0);
                let flags = MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER;
                MFTEnumEx(MFT_CATEGORY_VIDEO_DECODER, flags, Some(&input), None, &mut list, &mut count)?;
                let found: Vec<IMFActivate> = (0..count as usize).filter_map(|i| ptr::read(list.add(i))).collect();
                CoTaskMemFree(Some(list as _));
                found.first().ok_or(Error::from(MF_E_TOPO_CODEC_NOT_FOUND))?.ActivateObject()?
            } else {
                CoCreateInstance(&CLSID_MSH264DecoderMFT, None, CLSCTX_INPROC_SERVER)?
            };
            if !clip.shuffled {
                // Every picture comes out at once instead of waiting for others that might belong before it.
                let _ = mft.GetAttributes()?.SetUINT32(&MF_LOW_LATENCY, 1);
            }
            mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, gpu.manager.as_raw() as usize)?;
            mft.SetInputType(0, &picture_type(kind, clip.width, clip.height, clip.rate())?, 0)?;
            // One on screen, one waiting, and some being made.
            if let Ok(a) = mft.GetOutputStreamAttributes(0) {
                let _ = a.SetUINT32(&MF_SA_MINIMUM_OUTPUT_SAMPLE_COUNT, 6);
                let _ = a.SetUINT32(&MF_SA_MINIMUM_OUTPUT_SAMPLE_COUNT_PROGRESSIVE, 6);
            }
            mft.SetOutputType(0, &mft.GetOutputAvailableType(0, 0)?, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(Engine::Windows(mft))
        }
    }

    /// Goes on with another video, if it is so much like this one that no new decoder is needed.
    fn turn_to(&mut self, clip: &Arc<Clip>) -> bool {
        let kind = |c: &Clip| (c.width, c.height, c.shuffled);
        if Arc::ptr_eq(&self.clip, clip) {
            return true;
        }
        let same = match (&clip.format, &mut self.engine) {
            (Format::H264 { sps, pps, .. }, Engine::Chip(chip)) => clip.plain && chip.turn_to(sps, pps),
            (Format::H264 { .. }, Engine::Windows(_)) => matches!(self.clip.format, Format::H264 { .. }) && kind(clip) == kind(&self.clip),
            _ => false,
        };
        if same {
            (self.clip, self.drained, self.block.1) = (clip.clone(), true, vec![]);
        }
        same
    }

    fn pool(&self) -> Option<Rc<Pool>> {
        let Engine::Chip(chip) = &self.engine else { return None };
        Some(chip.pool.clone())
    }

    /// The next picture is the one on screen at `t`. True if that means starting again at a key picture.
    pub fn aim(&mut self, t: i64) -> bool {
        self.from = self.clip.times[self.clip.at(t)];
        let key = self.clip.key_before(self.from);
        // On the way there already? Not if it was sent somewhere else and has not even begun.
        let again = self.drained || self.last == i64::MIN || self.last >= self.from || self.next <= key;
        if again {
            match &mut self.engine {
                Engine::Windows(mft) => _ = unsafe { mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0) },
                Engine::Chip(chip) => chip.restart(),
            }
            (self.next, self.last, self.drained) = (key, i64::MIN, false);
        }
        again
    }

    /// So many pictures come before the wanted one.
    fn far(&self) -> usize {
        self.clip.at(self.from).saturating_sub(self.next)
    }

    pub fn next(&mut self) -> Result<Option<Picture>> {
        loop {
            match self.step()? {
                Step::Shown(p) => return Ok(Some(p)),
                Step::Early(_) => {}
                Step::End => return Ok(None),
            }
        }
    }

    /// Goes on until one picture has come out.
    pub fn step(&mut self) -> Result<Step> {
        loop {
            let mft = match &mut self.engine {
                Engine::Windows(mft) => mft.clone(),
                Engine::Chip(chip) => {
                    let Some(item) = self.clip.items.get(self.next) else {
                        self.drained = true;
                        return Ok(Step::End);
                    };
                    let inside = |b: &(u64, Vec<u8>)| item.at >= b.0 && item.at + item.size as u64 <= b.0 + b.1.len() as u64;
                    if !inside(&self.block) {
                        // Often only the first one is wanted.
                        if item.key && self.last == i64::MIN {
                            self.clip.read(item, &mut self.block.1)?;
                            self.block.0 = item.at;
                        } else {
                            self.block.0 = self.clip.block(self.next, &mut self.block.1)?;
                        }
                    }
                    let at = (item.at - self.block.0) as usize;
                    let Ok(held) = chip.decode(&self.block.1[at..at + item.size as usize], 4) else {
                        // Windows starts again where the last pictures came from.
                        self.engine = Decoder::windows(&self.gpu, &self.clip)?;
                        self.next = self.clip.key_before(item.time);
                        self.from = self.from.max(self.last + 1);
                        continue;
                    };
                    (self.next, self.last) = (self.next + 1, item.time);
                    return Ok(self.sort(Picture { texture: held.pool.texture.clone(), slice: held.place, time: item.time, keep: Keep::Chip(held) }));
                }
            };
            let mut out = [MFT_OUTPUT_DATA_BUFFER::default()];
            let got = unsafe { mft.ProcessOutput(0, &mut out, &mut 0) };
            let sample = unsafe {
                drop(ManuallyDrop::take(&mut out[0].pEvents));
                ManuallyDrop::take(&mut out[0].pSample)
            };
            match got {
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => {
                    if self.drained {
                        return Ok(Step::End);
                    }
                    self.feed(&mft)?;
                }
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => unsafe {
                    mft.SetOutputType(0, &mft.GetOutputAvailableType(0, 0)?, 0)?;
                },
                got => {
                    got?;
                    let Some(sample) = sample else { continue };
                    let time = unsafe { sample.GetSampleTime()? };
                    let (texture, slice) = picture_of(&sample)?;
                    self.last = time;
                    return Ok(self.sort(Picture { texture, slice, time, keep: Keep::Sample(sample) }));
                }
            }
        }
    }

    fn sort(&self, p: Picture) -> Step {
        if p.time < self.from { Step::Early(p) } else { Step::Shown(p) }
    }

    fn feed(&mut self, mft: &IMFTransform) -> Result<()> {
        unsafe {
            if self.next >= self.clip.items.len() {
                self.drained = true;
                return mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0);
            }
            self.clip.picture(self.next, &mut self.raw, &mut self.data)?;
            let buffer = MFCreateMemoryBuffer(self.data.len() as u32)?;
            let mut into = ptr::null_mut();
            buffer.Lock(&mut into, None, None)?;
            ptr::copy_nonoverlapping(self.data.as_ptr(), into, self.data.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(self.data.len() as u32)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(self.clip.items[self.next].time)?;
            self.next += 1;
            // A damaged picture is left out; the ones after it still come.
            let _ = mft.ProcessInput(0, &sample, 0);
            Ok(())
        }
    }
}

// ---- small pictures ----

pub struct Small {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

/// Makes small pictures for the list and the film strip.
pub struct Shrinker {
    gpu: Gpu,
    decoder: Option<Decoder>,
}

impl Shrinker {
    pub fn new(gpu: Gpu) -> Shrinker {
        Shrinker { gpu, decoder: None }
    }

    /// The last key picture before `t`, which needs no other to be decoded.
    pub fn picture(&mut self, clip: &Arc<Clip>, t: i64, height: u32) -> Result<Small> {
        if !self.decoder.as_mut().is_some_and(|d| d.turn_to(clip)) {
            self.decoder = Some(Decoder::new(&self.gpu, clip.clone())?);
        }
        let decoder = self.decoder.as_mut().unwrap();
        decoder.aim(clip.items[clip.key_before(t)].time);
        let picture = decoder.next()?.ok_or(MF_E_END_OF_STREAM)?;
        let width = (height * clip.width / clip.height).clamp(16, height * 4) & !1;
        let painter = Painter::new(&self.gpu, (clip.width, clip.height), (width, height), 60, [VIDEO, SCREEN])?;
        unsafe {
            let texture = |usage, bind: D3D11_BIND_FLAG, access: D3D11_CPU_ACCESS_FLAG| {
                let desc = D3D11_TEXTURE2D_DESC {
                    Width: width,
                    Height: height,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: usage,
                    BindFlags: bind.0 as u32,
                    CPUAccessFlags: access.0 as u32,
                    MiscFlags: 0,
                };
                let mut out = None;
                self.gpu.device.CreateTexture2D(&desc, None, Some(&mut out))?;
                Ok::<_, Error>(out.unwrap())
            };
            let made = texture(D3D11_USAGE_DEFAULT, D3D11_BIND_RENDER_TARGET, Default::default())?;
            let read = texture(D3D11_USAGE_STAGING, Default::default(), D3D11_CPU_ACCESS_READ)?;
            let all = RECT { left: 0, top: 0, right: clip.width as i32, bottom: clip.height as i32 };
            painter.paint(&picture.texture, picture.slice, all, &painter.output(&made, None)?)?;
            self.gpu.context.CopyResource(&read, &made);
            let mut map = D3D11_MAPPED_SUBRESOURCE::default();
            self.gpu.context.Map(&read, 0, D3D11_MAP_READ, 0, Some(&mut map))?;
            let mut bgra = Vec::with_capacity((width * height * 4) as usize);
            for y in 0..height as usize {
                bgra.extend_from_slice(slice::from_raw_parts((map.pData as *const u8).add(y * map.RowPitch as usize), width as usize * 4));
            }
            self.gpu.context.Unmap(&read, 0);
            Ok(Small { width, height, bgra })
        }
    }
}

// ---- sound ----

/// The sound of a project while it plays, and with it the clock.
struct Speaker {
    sound: Arc<Sound>,
    from: i64,
    thread: Option<Thread>,
}

struct Sound {
    stop: AtomicBool,
    project: Mutex<Arc<Project>>,
    /// What was heard when: performance clock and time in the project. Empty until the first sound.
    clock: Mutex<Option<(i64, i64)>>,
}

impl Speaker {
    fn new(project: &Arc<Project>, from: i64) -> Speaker {
        let sound = Arc::new(Sound { stop: AtomicBool::new(false), project: Mutex::new(project.clone()), clock: Mutex::new(None) });
        let silent = project.pieces.iter().all(|p| project.sources[p.source].clip.sounds.is_empty());
        if silent {
            *sound.clock.lock().unwrap() = Some((now(), from));
            return Speaker { sound, from, thread: None };
        }
        let s = sound.clone();
        let thread = spawn("playing sound", move || {
            let mut at = from;
            // Headphones pulled out: Windows has another device a moment later.
            let mut tries = 0;
            while speak(&s, at).is_err() {
                let mut clock = s.clock.lock().unwrap();
                let t = clock.map_or(from, |(when, t)| t + now() - when);
                tries = if t - at < SEC / 2 { tries + 1 } else { 0 };
                if clock.is_none() || tries > 10 {
                    // No device at all; the pictures go on alone.
                    *clock = Some((now(), t));
                    return;
                }
                at = t;
                drop(clock);
                std::thread::park_timeout(Duration::from_millis(100));
            }
        });
        Speaker { sound, from, thread: Some(thread.thread().clone()) }
    }

    fn started(&self) -> bool {
        self.sound.clock.lock().unwrap().is_some()
    }

    fn time(&self) -> i64 {
        self.sound.clock.lock().unwrap().map_or(self.from, |(when, t)| t + now() - when)
    }
}

impl Drop for Speaker {
    fn drop(&mut self) {
        self.sound.stop.store(true, Relaxed);
        if let Some(t) = &self.thread {
            t.unpark();
        }
    }
}

fn speak(s: &Sound, from: i64) -> Result<()> {
    let mut project = s.project.lock().unwrap().clone();
    let mut voice = Voice::new(project.clone(), from);
    unsafe {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let client: IAudioClient = devices.GetDefaultAudioEndpoint(eRender, eMultimedia)?.Activate(CLSCTX_ALL, None)?;
        let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, SEC / 5, 0, &stereo(), None)?;
        let (out, clock): (IAudioRenderClient, IAudioClock) = (client.GetService()?, client.GetService()?);
        let (room, rate) = (client.GetBufferSize()?, clock.GetFrequency()?);
        let mut started = false;
        let done = loop {
            if s.stop.load(Relaxed) {
                break Ok(());
            }
            let newest = s.project.lock().unwrap().clone();
            if !Arc::ptr_eq(&newest, &project) {
                project = newest;
                voice.change(project.clone());
            }
            let free = match client.GetCurrentPadding() {
                Ok(n) => room - n,
                Err(e) => break Err(e),
            };
            if free > 0 {
                let data = match out.GetBuffer(free) {
                    Ok(d) => slice::from_raw_parts_mut(d as *mut [f32; 2], free as usize),
                    Err(e) => break Err(e),
                };
                data.fill(SILENCE);
                voice.fill(data);
                data.as_flattened_mut().iter_mut().for_each(|x| *x = limit(*x));
                out.ReleaseBuffer(free, 0)?;
            }
            if !started {
                started = true;
                client.Start()?;
            }
            let (mut played, mut when) = (0, 0);
            if clock.GetPosition(&mut played, Some(&mut when)).is_ok() && played > 0 {
                let t = from + (played as i128 * SEC as i128 / rate as i128) as i64;
                let mut c = s.clock.lock().unwrap();
                // Reports jitter a little; pictures should not.
                let old = c.map(|(w, t)| t + when as i64 - w).filter(|old| (old - t).abs() < SEC * 3 / 100);
                *c = Some((when as i64, old.map_or(t, |old| old + (t - old) / 8)));
            }
            std::thread::park_timeout(Duration::from_millis(if s.clock.lock().unwrap().is_none() { 3 } else { 90 }));
        };
        let _ = client.Stop();
        done
    }
}

// ---- the player ----

/// What the window can read at any time.
#[derive(Default)]
pub struct State {
    time: AtomicI64,
    pub playing: AtomicBool,
    /// These pictures cannot be shown on this PC.
    pub failed: AtomicBool,
    /// It plays, but the window is minimised or completely covered.
    pub unseen: AtomicBool,
    /// While it plays: the time in the project minus the performance clock.
    ahead: AtomicI64,
}

impl State {
    pub fn time(&self) -> i64 {
        match self.ahead.load(Relaxed) {
            0 => self.time.load(Relaxed),
            ahead => ahead + now(),
        }
    }

    /// Stands still at `t`.
    fn stand(&self, t: i64) {
        self.ahead.store(0, Relaxed);
        self.time.store(t, Relaxed);
    }
}

enum Order {
    /// Another project, from this moment on.
    Show(Arc<Project>, i64),
    /// Only volumes changed.
    Volume(Arc<Project>),
    Seek(i64),
    Play(bool),
    Size(u32, u32),
    /// Show the whole picture with the used part marked.
    Crop(bool),
}

/// Plays a project in a window. All work happens on its own thread; dropping it ends the playing at once.
pub struct Player {
    orders: Sender<Order>,
    pub state: Arc<State>,
}

impl Player {
    /// `window` shows itself with the first picture; its owner `tell` gets a timer message when playing ends.
    pub fn new(gpu: impl FnOnce() -> Result<Gpu> + Send + 'static, window: HWND, tell: HWND, size: (u32, u32), project: Arc<Project>, t: i64) -> Player {
        let (orders, inbox) = channel();
        let state = Arc::new(State::default());
        state.stand(t);
        let _ = orders.send(Order::Show(project.clone(), t));
        let s = state.clone();
        let (window, tell) = (window.0 as isize, tell.0 as isize);
        spawn("player", move || {
            let film = gpu().and_then(|gpu| {
                let screen = Screen::new(gpu.clone(), HWND(window as _), size)?;
                let mut film = Film { gpu, screen, project, state: s.clone(), inbox, queue: VecDeque::new(), now: None, spare: None, current: None, speaker: None, crop: false, tell, hurried: false };
                let done = film.run();
                film.hurry(false);
                done
            });
            if film.is_err() {
                s.failed.store(true, Relaxed);
                s.playing.store(false, Relaxed);
            }
            poke(tell);
        });
        Player { orders, state }
    }

    pub fn show(&self, project: Arc<Project>, t: i64) {
        self.state.stand(t);
        let _ = self.orders.send(Order::Show(project, t));
    }

    pub fn volume(&self, project: Arc<Project>) {
        let _ = self.orders.send(Order::Volume(project));
    }

    pub fn seek(&self, t: i64) {
        self.state.stand(t);
        let _ = self.orders.send(Order::Seek(t));
    }

    pub fn play(&self, on: bool) {
        self.state.playing.store(on, Relaxed);
        let _ = self.orders.send(Order::Play(on));
    }

    pub fn size(&self, w: u32, h: u32) {
        let _ = self.orders.send(Order::Size(w, h));
    }

    pub fn crop(&self, on: bool) {
        let _ = self.orders.send(Order::Crop(on));
    }
}

fn poke(window: isize) {
    let _ = unsafe { PostMessageW(Some(HWND(window as _)), WM_TIMER, WPARAM(0), LPARAM(0)) };
}

/// So long before its moment a picture is handed to Windows if it cannot be told when to show it: about the time until
/// it is really seen.
const LEAD: i64 = SEC * 20 / 1000;
/// Otherwise they are handed over in groups, up to this far ahead, and the next group comes when only this is left.
const AHEAD: i64 = SEC * 11 / 100;
const REST: i64 = SEC * 32 / 1000;
/// A search that takes longer gives way to a newer one.
const PATIENCE: i64 = SEC / 10;
/// While the video stands still, this many pictures stay at hand: going back a picture otherwise means decoding
/// everything from the last key picture on.
const TRAIL: usize = 6;
/// No more pictures than this are on their way to the screen, together with the one that is there and the one before.
const LINE: usize = 9;

/// A decoder on its way through one piece.
struct Stream {
    piece: usize,
    decoder: Decoder,
    /// Decoded, but their moment has not come.
    held: VecDeque<Picture>,
    ended: bool,
    /// The last pictures that came out while searching, without gaps.
    trail: VecDeque<Picture>,
}

impl Stream {
    /// Its piece is left. The places for pictures are few, so none are kept.
    fn leave(&mut self) {
        self.piece = NOWHERE;
        self.held.clear();
        self.trail.clear();
    }

    /// The picture that comes right before the ones this will give next.
    fn before(&self) -> i64 {
        let clip = &self.decoder.clip;
        self.held.front().map_or(self.decoder.last, |h| clip.times[clip.at(h.time - 1)])
    }

    /// When the next picture of the piece `p` is due, which goes from `start` to `end`. After the last one: `end`.
    /// `None` if finding out takes longer than until `late`.
    fn due(&mut self, p: &Piece, start: i64, end: i64, late: i64) -> Result<Option<i64>> {
        while self.held.is_empty() && !self.ended {
            match self.decoder.step()? {
                Step::Shown(p) => self.held.push_back(p),
                Step::Early(_) if now() > late => return Ok(None),
                Step::Early(_) => {}
                Step::End => self.ended = true,
            }
        }
        Ok(Some(self.held.front().filter(|h| h.time < p.to).map_or(end, |h| start + p.outside(h.time.max(p.from)))))
    }
}

/// So many refreshes of the screen after a picture the next one takes its place. `gap`: the time between the two,
/// `left`: from the refresh the first one is for to the moment of the next, `step`: from one refresh to the next.
fn turns(gap: i64, left: i64, step: i64) -> i64 {
    let round = |v: i64| (v + step / 2).div_euclid(step);
    // A picture that is a little early or late is not noticed, but one that stays longer than the others is.
    let same = round(gap);
    if (left - same * step).abs() <= step * 4 / 5 { same } else { round(left) }.max(1)
}

struct Film {
    gpu: Gpu,
    screen: Screen,
    project: Arc<Project>,
    state: Arc<State>,
    inbox: Receiver<Order>,
    queue: VecDeque<Order>,
    now: Option<Stream>,
    /// Waits at the first picture of the next piece, so that a cut is not seen.
    spare: Option<Stream>,
    current: Option<(Arc<Clip>, Picture)>,
    speaker: Option<Speaker>,
    crop: bool,
    tell: isize,
    /// The card was asked for full speed.
    hurried: bool,
}

const NOWHERE: usize = usize::MAX;

impl Film {
    fn run(&mut self) -> Result<()> {
        loop {
            if self.queue.is_empty() && self.speaker.is_none() {
                // Who jumps once often does it again soon.
                let next = if self.hurried { self.inbox.recv_timeout(Duration::from_secs(1)) } else { self.inbox.recv().map_err(|e| e.into()) };
                match next {
                    Ok(o) => self.queue.push_back(o),
                    Err(RecvTimeoutError::Timeout) => self.hurry(false),
                    Err(_) => return Ok(()),
                }
            }
            if self.more().is_none() {
                return Ok(());
            }
            let (mut aim, mut again, mut play) = (None, false, self.speaker.is_some());
            if play && self.queue.iter().any(|o| !matches!(o, Order::Volume(_))) {
                self.halt();
                again = true;
            }
            while let Some(o) = self.queue.pop_front() {
                match o {
                    Order::Show(project, t) => {
                        self.project = project;
                        for s in self.now.iter_mut().chain(&mut self.spare) {
                            s.piece = NOWHERE;
                        }
                        aim = Some(t);
                    }
                    Order::Volume(project) => {
                        if let Some(s) = &self.speaker {
                            *s.sound.project.lock().unwrap() = project.clone();
                        }
                        self.project = project;
                    }
                    Order::Seek(t) => aim = Some(t),
                    Order::Play(on) => play = on,
                    Order::Size(w, h) => {
                        self.screen.resize(w, h)?;
                        again = true;
                    }
                    Order::Crop(on) => {
                        self.crop = on;
                        again = true;
                    }
                }
            }
            if !play && let Some(s) = self.speaker.take() {
                // What stays on screen is where playing goes on.
                aim = aim.or(Some(s.time().min(self.project.length())));
            }
            if let Some(t) = aim {
                self.speaker = None;
                self.seek(t)?;
            } else if again {
                self.still()?;
            }
            if play {
                if self.speaker.is_none() {
                    let t = self.state.time();
                    let t = if t >= self.project.length() - SEC / 50 { 0 } else { t };
                    // After steps back the decoder is further on than the picture that is seen.
                    self.forget();
                    self.seek(t)?;
                    self.forget();
                    self.prepare(i64::MAX)?;
                    self.hurry(false);
                    self.speaker = Some(Speaker::new(&self.project, t));
                }
                self.play()?;
            } else {
                self.prepare(i64::MAX)?;
            }
        }
    }

    fn hurry(&mut self, on: bool) {
        if self.hurried != on {
            self.hurried = on;
            full_speed(&self.gpu, on);
        }
    }

    /// Takes back what is on its way to the screen, as if it had only just been decoded.
    fn halt(&mut self) {
        let Some(Way::Line(line)) = &mut self.screen.way else { return };
        line.next();
        line.cancel = true;
        if let Some(s) = &mut self.now {
            for w in line.waiting.iter().rev() {
                if !Arc::ptr_eq(&w.clip, &s.decoder.clip) || w.picture.time != s.before() {
                    break;
                }
                s.held.push_front(w.picture.clone());
            }
        }
        if let Some(w) = line.waiting.iter().rfind(|w| w.after(line.seen) <= 0) {
            self.current = Some((w.clip.clone(), w.picture.clone()));
        }
    }

    fn forget(&mut self) {
        if let Some(s) = &mut self.now {
            s.trail.clear();
        }
    }

    /// Is another moment wanted by now, or nothing any more?
    fn elsewhere(&mut self) -> bool {
        self.more().is_none() || self.queue.iter().any(|o| matches!(o, Order::Show(..) | Order::Seek(_)))
    }

    /// Is anything waiting to be done? `None` when nobody is left to ask for it.
    fn more(&mut self) -> Option<bool> {
        loop {
            match self.inbox.try_recv() {
                Ok(o) => self.queue.push_back(o),
                Err(TryRecvError::Empty) => return Some(!self.queue.is_empty()),
                Err(TryRecvError::Disconnected) => return None,
            }
        }
    }

    fn stream(&mut self, clip: Arc<Clip>, piece: usize) -> Result<Stream> {
        let pools: Vec<_> = [&self.now, &self.spare].into_iter().flatten().filter_map(|s| s.decoder.pool()).chain(self.screen.pools()).collect();
        // Also the first pictures of this piece and the next, one that was taken back, and one that is just being made.
        Ok(Stream { piece, decoder: Decoder::with(&self.gpu, clip, &pools, LINE + 4)?, held: VecDeque::new(), ended: false, trail: VecDeque::new() })
    }

    /// Makes `now` a decoder for this piece. What it holds is of no use afterwards.
    fn open(&mut self, piece: usize) -> Result<&mut Stream> {
        let clip = self.project.source(piece).clip.clone();
        let fits = |s: &Option<Stream>| s.as_ref().is_some_and(|s| Arc::ptr_eq(&s.decoder.clip, &clip));
        if !fits(&self.now) {
            self.now.iter_mut().for_each(Stream::leave);
            std::mem::swap(&mut self.now, &mut self.spare);
            if !fits(&self.now) {
                // Letting go first keeps no more than two alive.
                self.now = None;
                self.now = Some(self.stream(clip, piece)?);
            }
        }
        let s = self.now.as_mut().unwrap();
        s.piece = piece;
        Ok(s)
    }

    fn seek(&mut self, t: i64) -> Result<()> {
        let t = t.clamp(0, self.project.length());
        self.state.stand(t);
        let (i, inside) = self.project.find(t);
        let p = self.project.pieces[i];
        let at = p.inside(inside).min(p.to - 1);
        let shown = self.current.as_ref().map(|(c, p)| (Arc::as_ptr(c), p.time));
        let s = self.open(i)?;
        let clip = s.decoder.clip.clone();
        let wanted = clip.times[clip.at(at)];
        // The same picture again, as after a cut: the decoder already stands right behind it.
        if shown == Some((Arc::as_ptr(&clip), wanted)) && s.before() == wanted {
            return self.still();
        }
        while s.held.pop_front_if(|h| h.time < wanted).is_some() {}
        if let Some(h) = s.held.pop_front_if(|h| h.time == wanted) {
            self.current = Some((clip, h));
            return self.still();
        }
        s.held.clear();
        s.ended = false;
        if let Some(p) = s.trail.iter().find(|p| p.time == wanted) {
            self.current = Some((clip, p.clone()));
            return self.still();
        }
        // Playing until just now: the search needs the places of what is still on its way to the screen.
        if let Some(Way::Line(line)) = &mut self.screen.way
            && line.cancel
        {
            line.empty()?;
        }
        let s = self.now.as_mut().unwrap();
        if s.decoder.aim(at) {
            s.trail.clear();
        }
        if s.decoder.far() > 10 {
            self.hurry(true);
        }
        let (begun, near, mut newest) = (now(), clip.times[clip.at(at).saturating_sub(TRAIL)], None);
        loop {
            let s = self.now.as_mut().unwrap();
            let (picture, found) = match s.decoder.step()? {
                Step::Shown(p) => (p, true),
                Step::Early(p) => (p, false),
                Step::End => break,
            };
            if picture.time >= near {
                if s.trail.len() > TRAIL {
                    s.trail.pop_front();
                }
                // Without one, going back only takes longer.
                s.trail.extend(picture.copy(&self.gpu));
            }
            newest = Some(picture);
            if found || (now() - begun > PATIENCE && self.elsewhere()) {
                break;
            }
        }
        if let Some(p) = newest {
            self.current = Some((clip, p));
        }
        self.still()
    }

    /// Two pieces that were one before: the pictures simply go on.
    fn goes_on(&self, piece: usize) -> bool {
        let p = &self.project.pieces;
        p[piece].source == p[piece + 1].source && p[piece].to == p[piece + 1].from
    }

    /// Gets the first picture of the next piece ready, as far as it gets until `until`.
    fn prepare(&mut self, until: i64) -> Result<()> {
        let Some(next) = self.now.as_ref().filter(|s| s.piece != NOWHERE).map(|s| s.piece + 1) else { return Ok(()) };
        if next >= self.project.pieces.len() || self.goes_on(next - 1) {
            return Ok(());
        }
        let clip = self.project.source(next).clip.clone();
        if !self.spare.as_ref().is_some_and(|s| Arc::ptr_eq(&s.decoder.clip, &clip)) {
            self.spare = None;
            self.spare = Some(self.stream(clip, NOWHERE)?);
        }
        let from = self.project.pieces[next].from;
        let s = self.spare.as_mut().unwrap();
        if s.piece != next {
            s.decoder.aim(from);
            s.held.clear();
            (s.piece, s.ended) = (next, false);
        }
        loop {
            let wanted_elsewhere = if until == i64::MAX { self.more() != Some(false) } else { now() >= until };
            let s = self.spare.as_mut().unwrap();
            if !s.held.is_empty() || s.ended || wanted_elsewhere {
                return Ok(());
            }
            match s.decoder.step()? {
                Step::Shown(p) => s.held.push_back(p),
                Step::Early(_) => {}
                Step::End => s.ended = true,
            }
        }
    }

    /// One round of playing: hands over the pictures that are due soon, then waits a little.
    fn play(&mut self) -> Result<()> {
        let speaker = self.speaker.as_ref().unwrap();
        if !speaker.started() {
            self.wait(now() + SEC / 200);
            return Ok(());
        }
        let (begun, t, length) = (now(), speaker.time(), self.project.length());
        if t >= length {
            self.speaker = None;
            self.state.stand(length);
            self.state.playing.store(false, Relaxed);
            poke(self.tell);
            // Not always has the last picture been shown by now.
            return self.seek(length);
        }
        self.state.ahead.store(t - begun, Relaxed);
        let (mut seen, step) = self.screen.next();
        let minimised = unsafe { IsIconic(GetAncestor(self.screen.window, GA_ROOT)) }.as_bool();
        let unseen = minimised || self.screen.covered();
        self.state.unseen.store(unseen, Relaxed);
        if unseen {
            // Nobody sees the pictures, so only the sound goes on. The decoder starts again at the right place later.
            self.now.iter_mut().for_each(Stream::leave);
            if !minimised {
                self.screen.nudge()?;
            }
            self.wait(begun + SEC / 10);
            return Ok(());
        }
        let until = loop {
            if step > 0 && (seen - begun > AHEAD || self.screen.full()) {
                break (seen - step - REST).max(begun + step);
            }
            // This will be the time in the project when the next picture is seen.
            let at = t + seen - begun;
            let (mut i, _) = self.project.find(at);
            let piece = self.now.as_ref().map_or(NOWHERE, |s| s.piece);
            // The clock is not exact. That is no reason to go back over a cut.
            if i + 1 == piece && self.project.start(piece) - at < SEC / 20 {
                i = piece;
            }
            let p = self.project.pieces[i];
            let start = self.project.start(i);
            let end = start + p.length();
            if piece != i {
                if piece != NOWHERE && piece + 1 == i && self.goes_on(piece) {
                    self.now.as_mut().unwrap().piece = i;
                } else if self.spare.as_ref().is_some_and(|s| s.piece == i) {
                    self.now.iter_mut().for_each(Stream::leave);
                    std::mem::swap(&mut self.now, &mut self.spare);
                } else {
                    let s = self.open(i)?;
                    s.decoder.aim(p.inside(at - start));
                    s.held.clear();
                    s.ended = false;
                }
            }
            let s = self.now.as_mut().unwrap();
            let (late, mut show) = (now() + SEC / 25, None);
            let due = loop {
                let Some(due) = s.due(&p, start, end, late)? else { return Ok(()) };
                // Behind? Then only the newest counts, but something has to be seen now and then.
                let from = if show.is_none() { due - step * 17 / 20 } else { due - step / 10 };
                if due >= end || from > at || (show.is_some() && now() > late) {
                    break due;
                }
                show = s.held.pop_front().map(|p| (p, due));
            };
            let clip = s.decoder.clip.clone();
            let Some((picture, moment)) = show else {
                if step == 0 {
                    break begun + due - at;
                }
                // In the middle of the refresh before the one it has to be ready for.
                break seen + turns(due - at, due - at, step) * step - step * 3 / 2;
            };
            if step > 0 && seen - begun > 2 * step && !self.screen.fits(&picture) {
                // Everything before it has to be seen first.
                s.held.push_front(picture);
                break seen - step * 3 / 2;
            }
            self.current = Some((clip, picture));
            if step == 0 {
                return self.paint(1, seen);
            }
            let turns = turns(due - moment, due - at, step);
            // Windows does not count further than this.
            let known = turns <= 4;
            self.paint(if known { turns as u32 } else { 1 }, seen)?;
            seen += turns * step;
            if !known {
                break seen - step * 3 / 2;
            }
        };
        self.prepare(until - SEC / 500)?;
        self.wait(until);
        Ok(())
    }

    /// Until that moment, or until there is something to do.
    fn wait(&mut self, until: i64) {
        let left = (until - now()).clamp(SEC / 2000, SEC / 4);
        if let Ok(o) = self.inbox.recv_timeout(Duration::from_nanos(left as u64 * 100)) {
            self.queue.push_back(o);
        }
    }

    /// Shows the present picture at once, whatever else is on its way.
    fn still(&mut self) -> Result<()> {
        if let Some(Way::Line(line)) = &mut self.screen.way {
            line.cancel = true;
        }
        self.paint(1, now())
    }

    /// `turns`: so many refreshes of the screen it stays at least, `seen`: when it should be seen.
    fn paint(&mut self, turns: u32, seen: i64) -> Result<()> {
        let Some((clip, picture)) = &self.current else { return Ok(()) };
        let Some(s) = self.project.sources.iter().find(|s| Arc::ptr_eq(&s.clip, clip)) else { return Ok(()) };
        self.screen.show(clip, picture, s.crop, self.crop, turns, seen)
    }
}

/// The window the pictures go to.
struct Screen {
    gpu: Gpu,
    window: HWND,
    size: (u32, u32),
    /// Windows shows here whatever comes from one of the two ways.
    stage: IDCompositionDevice,
    _target: IDCompositionTarget,
    visual: IDCompositionVisual,
    way: Option<Way>,
    /// Lines that are not seen now. The same pictures cannot get another one.
    aside: Vec<Line>,
    /// This PC has no line.
    plain: bool,
    visible: bool,
}

enum Way {
    Line(Line),
    Easel(Easel),
}

/// So many pictures may be on their way to the screen.
fn latency(gpu: &Gpu, pictures: u32) -> Result<()> {
    unsafe { gpu.device.cast::<IDXGIDevice1>()?.SetMaximumFrameLatency(pictures) }
}

impl Screen {
    fn new(gpu: Gpu, window: HWND, size: (u32, u32)) -> Result<Screen> {
        let (stage, target, visual) = curtain(&gpu.device, window)?;
        Ok(Screen { gpu, window, size: (size.0.max(8), size.1.max(8)), stage, _target: target, visual, way: None, aside: vec![], plain: false, visible: false })
    }

    fn resize(&mut self, w: u32, h: u32) -> Result<()> {
        let size = (w.max(8), h.max(8));
        if size != self.size {
            self.size = size;
            if let Some(Way::Easel(e)) = &mut self.way {
                e.painter = None;
                unsafe { e.chain.ResizeBuffers(0, size.0, size.1, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0))? };
            }
        }
        Ok(())
    }

    /// The places for pictures that have a line already.
    fn pools(&mut self) -> impl Iterator<Item = Rc<Pool>> {
        self.aside.retain(Line::needed);
        let line = if let Some(Way::Line(l)) = &self.way { Some(l) } else { None };
        line.into_iter().chain(&self.aside).map(|l| l.pool.clone())
    }

    /// Can this one follow the last one without a pause?
    fn fits(&self, picture: &Picture) -> bool {
        matches!((&self.way, &picture.keep), (Some(Way::Line(l)), Keep::Chip(h)) if Rc::ptr_eq(&l.pool, &h.pool))
    }

    fn full(&self) -> bool {
        matches!(&self.way, Some(Way::Line(l)) if l.waiting.len() >= LINE)
    }

    /// Is something lying over the whole window? Then Windows leaves the pictures where they are.
    fn covered(&self) -> bool {
        let late = now() - SEC / 5;
        matches!(&self.way, Some(Way::Line(l)) if l.refresh.1 > 0 && l.waiting.iter().any(|w| w.after(l.seen) > 0 && w.moment < late))
    }

    /// Windows only looks again whether the window is seen when another picture comes. The last two take turns.
    fn nudge(&mut self) -> Result<()> {
        let Some(Way::Line(line)) = &mut self.way else { return Ok(()) };
        let Some(w) = line.waiting.get(line.waiting.len().saturating_sub(2)) else { return Ok(()) };
        let (clip, picture) = (w.clip.clone(), w.picture.clone());
        line.hand(&clip, &picture, 1, now())
    }

    /// When a picture handed over now will be seen, and the time from one refresh to the next. That is 0 if every
    /// picture has to be handed over at its own moment.
    fn next(&mut self) -> (i64, i64) {
        if let Some(Way::Line(line)) = &mut self.way
            && let Some(seen) = line.next()
        {
            return (seen, line.step);
        }
        (now() + LEAD, 0)
    }

    fn show(&mut self, clip: &Arc<Clip>, picture: &Picture, crop: [u32; 4], choosing: bool, turns: u32, seen: i64) -> Result<()> {
        // What the window has shown so far, if that changes.
        let mut old = None;
        if let Keep::Chip(held) = &picture.keep
            && !choosing
            && !self.plain
        {
            let done = (|| {
                if !self.fits(picture) {
                    let known = self.aside.iter().position(|l| Rc::ptr_eq(&l.pool, &held.pool)).map(|i| self.aside.remove(i));
                    let mut line = known.map_or_else(|| Line::new(&self.gpu, &self.stage, &held.pool), Ok)?;
                    line.cancel = true;
                    latency(&self.gpu, LINE as u32 + 1)?;
                    old = Some(self.way.replace(Way::Line(line)));
                }
                let Some(Way::Line(line)) = &mut self.way else { unreachable!() };
                line.place(crop, self.size)?;
                line.hand(clip, picture, turns, seen)
            })();
            if done.is_ok() {
                return self.turn(old);
            }
            self.plain = true;
        }
        if !matches!(self.way, Some(Way::Easel(_))) {
            latency(&self.gpu, 1)?;
            let easel = Easel::new(&self.gpu, self.size)?;
            let before = self.way.replace(Way::Easel(easel));
            old = old.or(Some(before));
        }
        let Some(Way::Easel(easel)) = &mut self.way else { unreachable!() };
        easel.paint(&self.gpu, picture, (clip.width, clip.height), self.size, crop, choosing)?;
        self.turn(old)
    }

    /// Lets the window show what comes the new way, once there is something.
    fn turn(&mut self, old: Option<Option<Way>>) -> Result<()> {
        if let Some(old) = old {
            self.gpu.finish()?;
            unsafe {
                match self.way.as_ref().unwrap() {
                    Way::Line(l) => self.visual.SetContent(&l.content)?,
                    Way::Easel(e) => self.visual.SetContent(&e.chain)?,
                }
                self.stage.Commit()?;
            }
            if let Some(Way::Line(mut line)) = old {
                // One that is broken stays as it is.
                let _ = line.empty();
                self.aside.push(line);
            }
        }
        if !self.visible {
            self.visible = true;
            let _ = unsafe { ShowWindowAsync(self.window, SW_SHOWNA) };
        }
        Ok(())
    }
}

/// The decoder's own pictures on their way to the screen. Nothing is painted: Windows scales them when it puts the
/// screen together. It takes several at once and shows each at its refresh, so that we can sleep in between.
struct Line {
    pool: Rc<Pool>,
    chain: IDXGIDecodeSwapChain,
    count: IDXGISwapChain,
    clock: IDXGISwapChainMedia,
    _surface: Owned<HANDLE>,
    content: IUnknown,
    /// Which part of the pictures goes where.
    place: Option<([u32; 4], (u32, u32))>,
    /// Those that have not been seen, after the one on the screen and the one before, which may still be read.
    waiting: VecDeque<Waiting>,
    /// The number of the picture on the screen.
    seen: u32,
    /// From one refresh to the next, and when a certain one was.
    step: i64,
    refresh: (u32, i64),
    /// The next picture comes instead of those that are waiting.
    cancel: bool,
}

struct Waiting {
    number: u32,
    clip: Arc<Clip>,
    picture: Picture,
    turns: u32,
    /// When it should be seen.
    moment: i64,
}

impl Waiting {
    /// So many pictures after the one with this number.
    fn after(&self, number: u32) -> i32 {
        self.number.wrapping_sub(number) as i32
    }
}

impl Line {
    fn new(gpu: &Gpu, stage: &IDCompositionDevice, pool: &Rc<Pool>) -> Result<Line> {
        unsafe {
            let dxgi: IDXGIDevice1 = gpu.device.cast()?;
            let factory: IDXGIFactoryMedia = dxgi.GetAdapter()?.GetParent()?;
            let all = 3;
            let surface = Owned::new(DCompositionCreateSurfaceHandle(all, None)?);
            let desc = DXGI_DECODE_SWAP_CHAIN_DESC { Flags: 0 };
            let chain = factory.CreateDecodeSwapChainForCompositionSurfaceHandle(&gpu.device, Some(*surface), &desc, &pool.texture.cast::<IDXGIResource>()?, None)?;
            chain.SetColorSpace(DXGI_MULTIPLANE_OVERLAY_YCbCr_FLAG_NOMINAL_RANGE | DXGI_MULTIPLANE_OVERLAY_YCbCr_FLAG_BT709)?;
            Ok(Line {
                pool: pool.clone(),
                count: chain.cast()?,
                clock: chain.cast()?,
                chain,
                content: stage.CreateSurfaceFromHandle(*surface)?,
                _surface: surface,
                place: None,
                waiting: VecDeque::new(),
                seen: 0,
                step: refresh_time(),
                refresh: (0, 0),
                cancel: false,
            })
        }
    }

    /// Takes back everything that has not been seen, so that its places are free again.
    fn empty(&mut self) -> Result<()> {
        self.next();
        let Some(w) = self.waiting.iter().rfind(|w| w.after(self.seen) <= 0) else { return Ok(()) };
        let (clip, picture) = (w.clip.clone(), w.picture.clone());
        self.cancel = true;
        self.hand(&clip, &picture, 1, 0)
    }

    /// Does anybody else use its pictures?
    fn needed(&self) -> bool {
        Rc::strong_count(&self.pool) > 1 + self.waiting.len()
    }

    fn place(&mut self, crop: [u32; 4], size: (u32, u32)) -> Result<()> {
        if self.place != Some((crop, size)) {
            let [x, y, w, h] = crop.map(|v| v as i32);
            unsafe {
                self.chain.SetSourceRect(&RECT { left: x, top: y, right: x + w, bottom: y + h })?;
                self.chain.SetDestSize(size.0, size.1)?;
                self.chain.SetTargetRect(&fit((w as u32, h as u32), size))?;
            }
            self.place = Some((crop, size));
        }
        Ok(())
    }

    /// Looks what is on the screen. Gives back when a picture handed over now will be seen; `None` if nobody knows.
    fn next(&mut self) -> Option<i64> {
        let mut s = DXGI_FRAME_STATISTICS_MEDIA::default();
        unsafe { self.clock.GetFrameStatisticsMedia(&mut s).ok()? };
        if s.PresentCount == 0 || s.SyncQPCTime == 0 {
            return None;
        }
        let time = moment(s.SyncQPCTime);
        let (old, then) = std::mem::replace(&mut self.refresh, (s.SyncRefreshCount, time));
        let turns = s.SyncRefreshCount.wrapping_sub(old);
        if (1..1000).contains(&turns) {
            self.step = ((time - then) / turns as i64).clamp(SEC / 1000, SEC / 20);
        }
        self.seen = s.PresentCount;
        while self.waiting.get(1).is_some_and(|w| w.after(self.seen) < 0) {
            self.waiting.pop_front();
        }
        let mut next = i64::MIN;
        for w in &self.waiting {
            let stays = w.turns as i64 * self.step;
            match w.after(self.seen) {
                0 => next = time - s.SyncRefreshCount.wrapping_sub(s.PresentRefreshCount) as i64 * self.step + stays,
                1.. => next = next.max(w.moment) + stays,
                _ => {}
            }
        }
        // Windows takes what is there at one refresh and shows it at the one after.
        let soon = time + ((now() - time).div_euclid(self.step) + 2) * self.step;
        Some(next.max(soon))
    }

    fn hand(&mut self, clip: &Arc<Clip>, picture: &Picture, turns: u32, moment: i64) -> Result<()> {
        let mut flags = DXGI_PRESENT(0);
        if std::mem::take(&mut self.cancel) {
            self.next();
            let seen = self.seen;
            // Windows may have taken the next one already, for the next refresh.
            self.waiting.retain(|w| w.after(seen) <= 1);
            flags = DXGI_PRESENT_RESTART;
        }
        unsafe {
            self.chain.PresentBuffer(picture.slice, turns, flags).ok()?;
            let number = self.count.GetLastPresentCount()?;
            self.waiting.push_back(Waiting { number, clip: clip.clone(), picture: picture.clone(), turns, moment });
        }
        if self.waiting.len() > LINE {
            self.waiting.pop_front();
        }
        Ok(())
    }
}

/// Pictures painted one by one, for everything that does not come from the card's own decoder.
struct Easel {
    chain: IDXGISwapChain1,
    painter: Option<((u32, u32), Painter, ID3D11VideoProcessorOutputView)>,
}

/// Lets Windows show in `window` whatever the visual is given.
pub fn curtain(device: &ID3D11Device, window: HWND) -> Result<(IDCompositionDevice, IDCompositionTarget, IDCompositionVisual)> {
    unsafe {
        let stage: IDCompositionDevice = DCompositionCreateDevice(&device.cast::<IDXGIDevice>()?)?;
        let target = stage.CreateTargetForHwnd(window, true)?;
        let visual = stage.CreateVisual()?;
        target.SetRoot(&visual)?;
        Ok((stage, target, visual))
    }
}

/// Two pictures for a `curtain`: one is seen while the other is painted.
pub fn canvases(device: &ID3D11Device, size: (u32, u32)) -> Result<IDXGISwapChain1> {
    unsafe {
        let factory: IDXGIFactory2 = device.cast::<IDXGIDevice1>()?.GetAdapter()?.GetParent()?;
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: size.0,
            Height: size.1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            ..Default::default()
        };
        factory.CreateSwapChainForComposition(device, &desc, None)
    }
}

impl Easel {
    fn new(gpu: &Gpu, size: (u32, u32)) -> Result<Easel> {
        Ok(Easel { chain: canvases(&gpu.device, size)?, painter: None })
    }

    fn paint(&mut self, gpu: &Gpu, picture: &Picture, from: (u32, u32), size: (u32, u32), crop: [u32; 4], choosing: bool) -> Result<()> {
        unsafe {
            let back: ID3D11Texture2D = self.chain.GetBuffer(0)?;
            if self.painter.as_ref().is_none_or(|p| p.0 != from) {
                let painter = Painter::new(gpu, from, size, 60, [VIDEO, SCREEN])?;
                let view = painter.output(&back, None)?;
                self.painter = Some((from, painter, view));
            }
            let (_, painter, view) = self.painter.as_ref().unwrap();
            let [x, y, w, h] = crop.map(|v| v as i32);
            let part = RECT { left: x, top: y, right: x + w, bottom: y + h };
            let set = |target: Option<RECT>, bright: f32| {
                let r = target.unwrap_or_default();
                painter.context.VideoProcessorSetOutputTargetRect(&painter.processor, target.is_some(), Some(&r));
                painter.context.VideoProcessorSetStreamAlpha(&painter.processor, 0, bright < 1.0, bright);
            };
            if choosing {
                let all = RECT { left: 0, top: 0, right: from.0 as i32, bottom: from.1 as i32 };
                let to = RECT { left: 0, top: 0, right: size.0 as i32, bottom: size.1 as i32 };
                painter.place(to);
                set(None, 0.35);
                painter.paint(&picture.texture, picture.slice, all, view)?;
                let scale = |v: i32, to: u32, from: u32| (v as i64 * to as i64 / from as i64) as i32;
                let kept = RECT {
                    left: scale(part.left, size.0, from.0),
                    top: scale(part.top, size.1, from.1),
                    right: scale(part.right, size.0, from.0).max(scale(part.left, size.0, from.0) + 2),
                    bottom: scale(part.bottom, size.1, from.1).max(scale(part.top, size.1, from.1) + 2),
                };
                painter.place(kept);
                set(Some(kept), 1.0);
                painter.paint(&picture.texture, picture.slice, part, view)?;
                set(None, 1.0);
                marks(gpu, &back, size, kept)?;
            } else {
                painter.place(fit((w as u32, h as u32), size));
                painter.paint(&picture.texture, picture.slice, part, view)?;
            }
            self.chain.Present(1, DXGI_PRESENT(0)).ok()
        }
    }
}

/// The frame around the kept part, with corners and edges to hold on to.
fn marks(gpu: &Gpu, back: &ID3D11Texture2D, size: (u32, u32), r: RECT) -> Result<()> {
    let mut rects = Vec::new();
    let mut bar = |x: i32, y: i32, w: i32, h: i32| {
        let r = RECT { left: x.max(0), top: y.max(0), right: (x + w).min(size.0 as i32), bottom: (y + h).min(size.1 as i32) };
        if r.right > r.left && r.bottom > r.top {
            rects.push(r);
        }
    };
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    for (x, y, w, h) in [(r.left, r.top, w, 1), (r.left, r.bottom - 1, w, 1), (r.left, r.top, 1, h), (r.right - 1, r.top, 1, h)] {
        bar(x, y, w, h);
    }
    let (long, thick) = (22.min(w / 3), 4);
    let tall = 22.min(h / 3);
    for x in [r.left, r.right - long] {
        for y in [r.top, r.bottom - thick] {
            bar(x, y, long, thick);
        }
    }
    for x in [r.left, r.right - thick] {
        for y in [r.top, r.bottom - tall] {
            bar(x, y, thick, tall);
        }
        bar(x, r.top + h / 2 - tall / 2, thick, tall);
    }
    for y in [r.top, r.bottom - thick] {
        bar(r.left + w / 2 - long / 2, y, long, thick);
    }
    unsafe {
        let mut view = None;
        gpu.device.CreateRenderTargetView(back, None, Some(&mut view))?;
        gpu.context.cast::<ID3D11DeviceContext1>()?.ClearView(&view.unwrap(), &[1.0; 4], Some(&rects));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Shows the pictures of a video on a screen like `Film::play`. Gives back for each how many refreshes it stays, or
    /// 0 if it was left out.
    fn stays(gap: f64, step: i64, late: i64) -> Vec<i64> {
        let due = |n: usize| (n as f64 * gap) as i64;
        let (mut seen, mut all) = (late, vec![]);
        for n in 0..600 {
            let behind = due(n + 1) - step / 10 <= seen;
            all.push(if behind { 0 } else { turns(due(n + 1) - due(n), due(n + 1) - seen, step) });
            seen += all[n] * step;
            assert!((seen - due(n + 1)).abs() <= step, "picture {n} ends {} off", seen - due(n + 1));
        }
        all
    }

    #[test]
    fn pictures_stay_evenly() {
        let second = SEC as f64;
        // 60 a second on a screen that is a little slower or faster: one refresh each, with hardly an exception.
        for step in [166_900, 166_667, 166_400] {
            for late in [-80_000, 0, 80_000] {
                assert!(stays(second / 60.0, step, late).iter().filter(|t| **t != 1).count() <= 2);
            }
        }
        assert!(stays(second / 30.0, 166_667, 0).iter().all(|t| *t == 2));
        assert!(stays(second / 60.0, 69_444, 0).iter().all(|t| (2..=3).contains(t)));
    }
}
