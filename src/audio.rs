//! Sound: what the computer plays and the microphone, mixed on the recorder's clock and packed as AAC.
//!
//! The clock drives everything. A silent computer delivers no sound at all, devices come and go and each
//! runs at its own slightly wrong speed, so the mixer asks "which sounds belong to this moment?" and
//! fills whatever is missing with silence. The result can never drift away from the picture.

use crate::config::Config;
use crate::mp4::AUDIO_RATE;
use crate::ring::{Packet, SEC};
use crate::video::now;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::thread::{self, JoinHandle};
use std::{ptr, slice, time::Duration};
use windows::Win32::Devices::Properties::DEVPKEY_Device_FriendlyName;
use windows::Win32::Foundation::{E_FAIL, E_NOINTERFACE, PROPERTYKEY, S_OK};
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0};
use windows::Win32::System::Com::*;
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL};
use windows::Win32::System::Variant::VT_BLOB;
use windows::core::{GUID, HRESULT, HSTRING, IUnknown, IUnknown_Vtbl, Interface, PWSTR, Result};

/// Left and right.
pub type Frame = [f32; 2];
pub const SILENCE: Frame = [0.0; 2];
/// Frames in one AAC packet.
pub const BLOCK: usize = 1024;
/// The mix runs this far behind the clock so every device had time to deliver.
const LATENCY: i64 = SEC * 130 / 1000;
/// Windows stamps a single program's sound this much too late (measured).
const APP_LATE: i64 = SEC * 15 / 1000;
/// How often missing or changed devices are looked for.
const RETRY: i64 = 2 * SEC;
/// Looked for this often without success, a device counts as missing. Right after the PC started it may need a moment.
const MISSING: u32 = 3;

/// What may change while sound is being recorded.
#[derive(Default)]
pub struct Live {
    pub mic: AtomicBool,
    /// Percent.
    pub pc_volume: AtomicU32,
    pub mic_volume: AtomicU32,
}

/// Sound tracks in the file: 1 or 2.
pub fn tracks(cfg: &Config) -> usize {
    1 + cfg.mic_own_track as usize
}

/// (device id, friendly name) of the microphones.
pub fn microphones() -> Vec<(String, String)> {
    let name = PROPERTYKEY { fmtid: DEVPKEY_Device_FriendlyName.fmtid, pid: DEVPKEY_Device_FriendlyName.pid };
    let list = || unsafe {
        let all = devices()?.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE)?;
        (0..all.GetCount()?)
            .map(|i| {
                let d = all.Item(i)?;
                Ok((id(&d)?, d.OpenPropertyStore(STGM_READ)?.GetValue(&name)?.to_string()))
            })
            .collect::<Result<Vec<_>>>()
    };
    with_com(list).unwrap_or_default()
}

/// Runs until `stop`; sends finished AAC packets. Track 1 = computer sound (+ mic unless it has its own
/// track), track 2 = mic when it has its own track. `tell` gets title and detail of what the user should know.
pub fn run(
    cfg: &Config,
    app: Option<u32>,
    live: &Live,
    stop: &AtomicBool,
    tell: impl Fn(&str, &str),
    send: impl FnMut(Packet),
) -> Result<()> {
    with_com(|| record(cfg, app, live, stop, tell, send))
}

/// Runs `work` with COM ready on this thread.
pub fn with_com<T>(work: impl FnOnce() -> Result<T>) -> Result<T> {
    // Fails harmlessly on a window thread, where COM is already up in its other mode.
    let ours = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
    let out = work();
    if ours {
        unsafe { CoUninitialize() };
    }
    out
}

fn record(
    cfg: &Config,
    app: Option<u32>,
    live: &Live,
    stop: &AtomicBool,
    tell: impl Fn(&str, &str),
    mut send: impl FnMut(Packet),
) -> Result<()> {
    let start = now();
    let devices = devices()?;
    let kind = match app {
        Some(pid) if cfg.app_sound_only => Kind::App(pid),
        _ => Kind::Computer,
    };
    if let Kind::App(_) = kind {
        // Windows keeps only the last 30 ms of a single program's sound, whatever we ask for, so this may not be late.
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL) };
    }
    let mut pc = Input::new(kind, &live.pc_volume);
    let mut mic = Input::new(Kind::Mic(cfg.mic_device.clone(), cfg.mic_clean), &live.mic_volume);
    let mut noisy = false;
    let mut encoders = (1..=tracks(cfg)).map(|t| Encoder::new(t as u8, cfg.sound_kbps)).collect::<Result<Vec<_>>>()?;
    let mut mixed = 0;
    loop {
        let end = stop.load(Relaxed).then(now);
        if end.is_some() {
            // The last sounds are still on their way from the devices.
            for _ in 0..2 {
                pc.poll(&devices, cfg.pc_sound, start);
                thread::sleep(Duration::from_millis(15));
            }
        }
        let alone = pc.is_app();
        pc.poll(&devices, cfg.pc_sound, start);
        if alone && !pc.is_app() {
            tell("All sound is being recorded", "Windows could not pick out this program's sound");
        }
        if mic.poll(&devices, live.mic.load(Relaxed), start) {
            tell("The microphone does not work", "Is it plugged in, and allowed in Windows' privacy settings?");
        }
        if !noisy && mic.tap.as_ref().is_some_and(|t| t.noisy) {
            noisy = true;
            tell("Noise is not taken out", "Windows has no filter for this microphone");
        }
        let ready = match end {
            Some(t) => frames(t - start) + BLOCK as i64 - 1,
            None => frames(now() - start - LATENCY),
        };
        while mixed + BLOCK as i64 <= ready {
            let mut mix = [[SILENCE; BLOCK]; 2];
            pc.mix(&live.pc_volume, &mut mix[0]);
            mic.mix(&live.mic_volume, &mut mix[encoders.len() - 1]);
            for (e, block) in encoders.iter_mut().zip(&mix) {
                e.encode(block, start, &mut send)?;
            }
            mixed += BLOCK as i64;
        }
        if let Some(t) = end {
            return encoders.iter_mut().try_for_each(|e| e.finish(start, t, &mut send));
        }
        if cfg.pc_sound && pc.is_app() {
            // In time for the 30 ms, see above.
            thread::sleep(Duration::from_millis(20));
        } else {
            // Same as sleeping, but the caller can `unpark` us to stop at once.
            thread::park_timeout(Duration::from_millis(100));
        }
    }
}

fn gain(percent: &AtomicU32) -> f32 {
    percent.load(Relaxed) as f32 / 100.0
}

pub fn frames(time: i64) -> i64 {
    (time as i128 * AUDIO_RATE as i128).div_euclid(SEC as i128) as i64
}

pub fn duration(frames: i64) -> i64 {
    (frames as i128 * SEC as i128).div_euclid(AUDIO_RATE as i128) as i64
}

// ---- one source on the clock ----

/// Further off than this and a source is put back in its place at once.
const JUMP: i64 = AUDIO_RATE as i64 * 20 / 1000;
/// A source this far off is running too fast or too slow and gets nudged one frame at a time.
const NUDGE: f32 = AUDIO_RATE as f32 * 2.0 / 1000.0;

/// Sound waiting to be mixed. The front of `queue` is always the next frame the mixer wants.
#[derive(Default)]
struct Timeline {
    pos: i64,
    queue: VecDeque<Frame>,
    /// Smoothed distance between where sound arrives and where it was put, in frames.
    off: f32,
}

impl Timeline {
    /// Adds `n` frames that were heard at frame `at` of the recording.
    fn push(&mut self, at: i64, n: usize, sound: impl Fn(usize) -> Frame) {
        let off = at - (self.pos + self.queue.len() as i64);
        let early = (-off).max(0) as usize;
        let quiet = |f: Frame| f[0].abs() + f[1].abs() < 1e-4;
        // While nothing can be heard, going back in place costs nothing.
        let unheard = || {
            off.abs() > NUDGE as i64
                && self.queue.iter().rev().take(48).all(|&f| quiet(f))
                && (0..early.min(n)).all(|i| quiet(sound(i)))
        };
        if self.queue.is_empty() || off.abs() > JUMP || unheard() {
            self.off = 0.0;
            // After a gap this long the clock jumped; the mixer gets there without a queue full of silence.
            self.queue.extend((0..off.min(10 * AUDIO_RATE as i64)).map(|_| SILENCE));
            self.queue.extend((early..n).map(sound));
            return;
        }
        self.off += (off as f32 - self.off) / 64.0;
        if self.off.abs() < NUDGE || n < 2 {
            self.queue.extend((0..n).map(sound));
        } else {
            // One frame more or less, spread over the whole piece, cannot be heard.
            let len = if self.off > 0.0 { n + 1 } else { n - 1 };
            let step = (n - 1) as f32 / (len - 1).max(1) as f32;
            self.queue.extend((0..len).map(|i| {
                let x = i as f32 * step;
                let (a, b) = (sound(x as usize), sound((x as usize + 1).min(n - 1)));
                [0, 1].map(|c| a[c] + (b[c] - a[c]) * x.fract())
            }));
        }
    }

    /// Adds the next frames to `out`; what has not arrived stays silent. The volume glides, or a change would click.
    fn mix(&mut self, from: f32, to: f32, out: &mut [Frame]) {
        let n = self.queue.len().min(out.len());
        let step = (to - from) / out.len() as f32;
        for ((o, s), i) in out.iter_mut().zip(self.queue.drain(..n)).zip(1..) {
            let volume = from + step * i as f32;
            o[0] += s[0] * volume;
            o[1] += s[1] * volume;
        }
        self.pos += out.len() as i64;
    }
}

/// Bends the loudest peaks instead of cutting them off.
pub fn limit(x: f32) -> f32 {
    const KNEE: f32 = 0.9;
    if x.abs() <= KNEE { x } else { x.signum() * (KNEE + (1.0 - KNEE) * ((x.abs() - KNEE) / (1.0 - KNEE)).tanh()) }
}

// ---- devices ----

#[derive(Clone)]
enum Kind {
    Computer,
    /// One program and the programs it started.
    App(u32),
    /// Device id; empty = whatever Windows uses. And whether noise is taken out.
    Mic(String, bool),
}

struct Input {
    kind: Kind,
    tap: Option<Tap>,
    /// Opening a device can take a second (Bluetooth), so it must not hold up the mixer.
    opening: Option<JoinHandle<Option<Tap>>>,
    look_again: i64,
    /// How often in a row it was looked for in vain.
    misses: u32,
    track: Timeline,
    volume: f32,
}

impl Drop for Input {
    fn drop(&mut self) {
        if let Some(o) = self.opening.take() {
            let _ = o.join();
        }
    }
}

impl Input {
    fn new(kind: Kind, percent: &AtomicU32) -> Self {
        let (track, volume) = (Timeline::default(), gain(percent));
        Input { kind, tap: None, opening: None, look_again: 0, misses: 0, track, volume }
    }

    fn is_app(&self) -> bool {
        matches!(self.kind, Kind::App(_))
    }

    fn mix(&mut self, percent: &AtomicU32, out: &mut [Frame]) {
        let volume = gain(percent);
        self.track.mix(std::mem::replace(&mut self.volume, volume), volume, out);
    }

    /// Opens, follows or closes the device and takes everything it has recorded. True, once, when it has been
    /// missing for some seconds.
    fn poll(&mut self, devices: &IMMDeviceEnumerator, on: bool, start: i64) -> bool {
        if let Some(o) = self.opening.take_if(|o| o.is_finished()) {
            self.tap = o.join().ok().flatten();
            if self.tap.is_none() && self.is_app() {
                // Older Windows: better all the sound than none.
                self.kind = Kind::Computer;
                self.look_again = 0;
            }
        }
        if !on {
            self.tap = None;
            (self.look_again, self.misses) = (0, 0);
            return false;
        }
        let look = self.opening.is_none() && now() >= self.look_again;
        if look {
            self.misses = if self.tap.is_some() { 0 } else { self.misses + 1 };
            self.look(devices);
            self.look_again = now() + RETRY;
        }
        if self.tap.as_ref().is_some_and(|t| t.take(&mut self.track, start).is_err()) {
            // Unplugged or changed; silence until the next look.
            self.tap = None;
        }
        look && self.misses == MISSING
    }

    /// Starts opening the device we want, unless we already have it.
    fn look(&mut self, devices: &IMMDeviceEnumerator) {
        let default = |flow, role| unsafe { devices.GetDefaultAudioEndpoint(flow, role) }.and_then(|d| id(&d));
        let wanted = match &self.kind {
            Kind::App(_) => Ok(String::new()),
            Kind::Mic(id, _) if !id.is_empty() => Ok(id.clone()),
            Kind::Mic(..) => default(eCapture, eCommunications),
            Kind::Computer => default(eRender, eConsole),
        };
        if self.tap.as_ref().is_some_and(|t| wanted.as_ref() == Ok(&t.id)) {
            return;
        }
        self.tap = None;
        let (Ok(id), kind) = (wanted, self.kind.clone()) else { return };
        let open = move || match kind {
            Kind::App(pid) => Tap::app(pid),
            Kind::Mic(_, true) => Tap::clean(id),
            Kind::Mic(..) => Tap::device(id, 0),
            Kind::Computer => Tap::device(id, AUDCLNT_STREAMFLAGS_LOOPBACK),
        };
        self.opening = thread::Builder::new().spawn(|| with_com(open).ok()).ok();
    }
}

/// An open device.
struct Tap {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    /// Empty for the sound of one program.
    id: String,
    /// Noise should be taken out, but Windows cannot do it here.
    noisy: bool,
}

// Windows' sound objects may be used from any thread that runs COM the way ours do.
unsafe impl Send for Tap {}

impl Drop for Tap {
    fn drop(&mut self) {
        let _ = unsafe { self.client.Stop() };
    }
}

impl Tap {
    fn device(id: String, flags: u32) -> Result<Tap> {
        let client = unsafe { devices()?.GetDevice(&HSTRING::from(&id))?.Activate(CLSCTX_ALL, None)? };
        Tap::open(client, flags, id)
    }

    /// A microphone with Windows' own filter against noise. It works in Windows' sound service, so it costs us nothing.
    fn clean(id: String) -> Result<Tap> {
        let mut tap = Tap::device(id.clone(), 0)?;
        if tap.filter(true) {
            return Ok(tap);
        }
        // Some drivers only filter what they are told is speech.
        let client: IAudioClient2 = unsafe { devices()?.GetDevice(&HSTRING::from(&id))?.Activate(CLSCTX_ALL, None)? };
        let kind = AudioClientProperties { cbSize: size_of::<AudioClientProperties>() as u32, eCategory: AudioCategory_Speech, ..Default::default() };
        let speech = unsafe { client.SetClientProperties(&kind) }.and_then(|()| Tap::open(client.cast()?, 0, id));
        match speech {
            Ok(speech) if speech.filter(false) => Ok(speech),
            _ => {
                tap.noisy = true;
                Ok(tap)
            }
        }
    }

    /// True if Windows' filter runs. `ask`: it may have to be switched on first.
    fn filter(&self, ask: bool) -> bool {
        const NOISE: GUID = GUID::from_u128(0x6f64adbf_8211_11e2_8c70_2c27d7f001fa);
        const DEEP_NOISE: GUID = GUID::from_u128(0x6f64add0_8211_11e2_8c70_2c27d7f001fa);
        let look = || unsafe {
            let all: IAudioEffectsManager = self.client.GetService()?;
            let (mut list, mut n) = (ptr::null_mut(), 0);
            all.GetAudioEffects(&mut list, &mut n)?;
            // The plain filter counts as little as the driver makes of it, so it is only taken for want of a better one.
            let runs = (0..n as usize).map(|i| &*list.add(i)).any(|e| match e.id {
                DEEP_NOISE if ask && e.canSetState.as_bool() => all.SetAudioEffectState(e.id, AUDIO_EFFECT_STATE_ON).is_ok(),
                DEEP_NOISE => e.state == AUDIO_EFFECT_STATE_ON,
                NOISE => !ask && e.state == AUDIO_EFFECT_STATE_ON,
                _ => false,
            });
            CoTaskMemFree(Some(list as _));
            Ok::<_, windows::core::Error>(runs)
        };
        look().unwrap_or(false)
    }

    fn open(client: IAudioClient, flags: u32, id: String) -> Result<Tap> {
        let flags = flags | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        unsafe {
            // Room for half a second, so a busy computer costs nothing.
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, SEC / 2, 0, &stereo(), None)?;
            let capture = client.GetService()?;
            client.Start()?;
            Ok(Tap { client, capture, id, noisy: false })
        }
    }

    fn app(pid: u32) -> Result<Tap> {
        let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
            ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
            Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                    TargetProcessId: pid,
                    ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
                },
            },
        };
        let blob = BLOB { cbSize: size_of_val(&params) as u32, pBlobData: &raw mut params as _ };
        // Never dropped: Windows would try to free `params`.
        let params = ManuallyDrop::new(PROPVARIANT {
            Anonymous: PROPVARIANT_0 {
                Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                    vt: VT_BLOB,
                    wReserved1: 0,
                    wReserved2: 0,
                    wReserved3: 0,
                    Anonymous: PROPVARIANT_0_0_0 { blob },
                }),
            },
        });
        unsafe {
            let handler = &raw const NOTIFIER as *mut c_void;
            let opening = ActivateAudioInterfaceAsync(
                VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
                &IAudioClient::IID,
                Some(&*params),
                IActivateAudioInterfaceCompletionHandler::from_raw_borrowed(&handler),
            )?;
            for _ in 0..200 {
                let (mut result, mut client) = (E_FAIL, None);
                // Fails while Windows is still busy.
                if opening.GetActivateResult(&mut result, &mut client).is_ok() {
                    result.ok()?;
                    let client = client.ok_or(E_FAIL)?.cast()?;
                    return Tap::open(client, AUDCLNT_STREAMFLAGS_LOOPBACK, String::new());
                }
                thread::sleep(Duration::from_millis(5));
            }
        }
        Err(E_FAIL.into())
    }

    /// Moves everything recorded so far to `track`.
    fn take(&self, track: &mut Timeline, start: i64) -> Result<()> {
        unsafe {
            while self.capture.GetNextPacketSize()? > 0 {
                let (mut data, mut n, mut flags, mut heard) = (ptr::null_mut(), 0, 0, 0);
                self.capture.GetBuffer(&mut data, &mut n, &mut flags, None, Some(&mut heard))?;
                let flag = |f: _AUDCLNT_BUFFERFLAGS| flags & f.0 as u32 != 0;
                // Usually a little in the past; computer sound can be a few ms ahead, it is not played yet.
                let (now, mut heard) = (now(), heard as i64);
                if flag(AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR) || heard.abs_diff(now) > 10 * SEC as u64 {
                    // Some virtual devices make up their times. Go by how much is still in line.
                    heard = now - duration(self.client.GetCurrentPadding()? as i64);
                }
                let late = if self.id.is_empty() { APP_LATE } else { 0 };
                let at = frames(heard - late - start);
                if flag(AUDCLNT_BUFFERFLAGS_SILENT) || data.is_null() {
                    track.push(at, n as usize, |_| SILENCE);
                } else {
                    let sound = slice::from_raw_parts(data as *const Frame, n as usize);
                    track.push(at, n as usize, |i| sound[i]);
                }
                self.capture.ReleaseBuffer(n)?;
            }
        }
        Ok(())
    }
}

/// How we exchange sound with Windows, whatever the device itself does.
pub fn stereo() -> WAVEFORMATEX {
    WAVEFORMATEX {
        wFormatTag: 3, // 32-bit float
        nChannels: 2,
        nSamplesPerSec: AUDIO_RATE,
        nAvgBytesPerSec: AUDIO_RATE * 8,
        nBlockAlign: 8,
        wBitsPerSample: 32,
        cbSize: 0,
    }
}

pub fn devices() -> Result<IMMDeviceEnumerator> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}

pub fn id(device: &IMMDevice) -> Result<String> {
    unsafe {
        let id: PWSTR = device.GetId()?;
        let text = id.to_string();
        CoTaskMemFree(Some(id.0 as _));
        Ok(text?)
    }
}

/// Windows insists on an object to call when the program's sound is open. We look ourselves,
/// so this one does nothing and lives forever.
#[repr(transparent)]
struct Notifier(&'static IActivateAudioInterfaceCompletionHandler_Vtbl);

static NOTIFIER: Notifier = Notifier(&IActivateAudioInterfaceCompletionHandler_Vtbl {
    base__: IUnknown_Vtbl { QueryInterface: same_object, AddRef: one, Release: one },
    ActivateCompleted: nothing,
});

unsafe extern "system" fn same_object(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    let known = [IUnknown::IID, IAgileObject::IID, IActivateAudioInterfaceCompletionHandler::IID];
    unsafe {
        let ok = known.contains(&*iid);
        *out = if ok { this } else { ptr::null_mut() };
        if ok { S_OK } else { E_NOINTERFACE }
    }
}

unsafe extern "system" fn one(_: *mut c_void) -> u32 {
    1
}

unsafe extern "system" fn nothing(_: *mut c_void, _: *mut c_void) -> HRESULT {
    S_OK
}

// ---- AAC ----

const CLSID_AAC_ENCODER: GUID = GUID::from_u128(0x93af0c51_2275_45d2_a35b_f2ba21caed00);

/// One packet of perfect silence.
pub const QUIET_PACKET: [u8; 9] = [0x21, 0x00, 0x49, 0x90, 0x02, 0x19, 0x00, 0x23, 0x80];
/// After this many silent blocks the encoder holds nothing but silence.
const SETTLED: u32 = 4;

pub struct Encoder {
    mft: IMFTransform,
    out: IMFSample,
    track: u8,
    /// Silent blocks in a row.
    quiet: u32,
    fed: i64,
    sent: i64,
}

impl Encoder {
    pub fn new(track: u8, kbps: u32) -> Result<Encoder> {
        unsafe {
            let mft: IMFTransform = CoCreateInstance(&CLSID_AAC_ENCODER, None, CLSCTX_INPROC_SERVER)?;
            let kind = |format: &GUID, bytes: u32| -> Result<IMFMediaType> {
                let t = MFCreateMediaType()?;
                t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
                t.SetGUID(&MF_MT_SUBTYPE, format)?;
                t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
                t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, AUDIO_RATE)?;
                t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
                t.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bytes)?;
                Ok(t)
            };
            let pcm = kind(&MFAudioFormat_PCM, AUDIO_RATE * 4)?;
            pcm.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4)?;
            mft.SetInputType(0, &pcm, 0)?;
            mft.SetOutputType(0, &kind(&MFAudioFormat_AAC, kbps * 1000 / 8)?, 0)?;
            let out = MFCreateSample()?;
            out.AddBuffer(&MFCreateMemoryBuffer(mft.GetOutputStreamInfo(0)?.cbSize.max(8192))?)?;
            Ok(Encoder { mft, out, track, quiet: 0, fed: 0, sent: 0 })
        }
    }

    pub fn encode(&mut self, sound: &[Frame; BLOCK], start: i64, send: &mut impl FnMut(Packet)) -> Result<()> {
        let quiet = sound.iter().flatten().all(|x| x.abs() < 1.0 / 32767.0);
        self.quiet = if quiet { self.quiet + 1 } else { 0 };
        if self.quiet > SETTLED {
            // Costs no work and almost no space, and the encoder picks up again as if it had been fed.
            self.send(start, i64::MAX, QUIET_PACKET.into(), send);
            return Ok(());
        }
        unsafe {
            let bytes = (BLOCK * 4) as u32;
            let buffer = MFCreateMemoryBuffer(bytes)?;
            let mut data = ptr::null_mut();
            buffer.Lock(&mut data, None, None)?;
            let pcm = slice::from_raw_parts_mut(data as *mut [i16; 2], BLOCK);
            for (p, s) in pcm.iter_mut().zip(sound) {
                *p = s.map(|x| (limit(x) * 32767.0) as i16);
            }
            buffer.Unlock()?;
            buffer.SetCurrentLength(bytes)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            // It insists on times, but ours are counted in `send`.
            sample.SetSampleTime(duration(self.fed))?;
            sample.SetSampleDuration(duration(BLOCK as i64))?;
            self.fed += BLOCK as i64;
            self.mft.ProcessInput(0, &sample, 0)?;
        }
        self.collect(start, i64::MAX, send)
    }

    /// Sends what is ready, up to the time `end`.
    fn collect(&mut self, start: i64, end: i64, send: &mut impl FnMut(Packet)) -> Result<()> {
        loop {
            let mut out =
                [MFT_OUTPUT_DATA_BUFFER { pSample: ManuallyDrop::new(Some(self.out.clone())), ..Default::default() }];
            let data = unsafe {
                let buffer = self.out.GetBufferByIndex(0)?;
                buffer.SetCurrentLength(0)?;
                let done = self.mft.ProcessOutput(0, &mut out, &mut 0);
                let [out] = out;
                drop((ManuallyDrop::into_inner(out.pSample), ManuallyDrop::into_inner(out.pEvents)));
                match done {
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                    done => done?,
                }
                let (mut data, mut len) = (ptr::null_mut(), 0);
                buffer.Lock(&mut data, None, Some(&mut len))?;
                let copy = slice::from_raw_parts(data, len as usize).to_vec();
                buffer.Unlock()?;
                copy
            };
            self.send(start, end, data, send);
        }
    }

    fn send(&mut self, start: i64, end: i64, data: Vec<u8>, send: &mut impl FnMut(Packet)) {
        // Measured: this encoder adds no delay, packet n holds exactly the n-th block.
        let pts = start + duration(self.sent);
        self.sent += BLOCK as i64;
        if pts < end {
            send(Packet { track: self.track, key: true, pts, dts: pts, data });
        }
    }

    pub fn finish(&mut self, start: i64, end: i64, send: &mut impl FnMut(Packet)) -> Result<()> {
        // The encoder is still holding back the last sounds.
        unsafe { self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)? };
        self.collect(start, end, send)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: Frame = [1.0, -1.0];

    fn mixed(t: &mut Timeline, n: usize) -> Vec<f32> {
        let mut out = vec![SILENCE; n];
        t.mix(1.0, 1.0, &mut out);
        out.iter().map(|f| f[0]).collect()
    }

    #[test]
    fn hours_of_sleep_do_not_fill_the_memory() {
        let mut t = Timeline::default();
        t.push(8 * 3600 * AUDIO_RATE as i64, 480, |_| [0.5; 2]);
        assert!(t.queue.len() <= 11 * AUDIO_RATE as usize);
    }

    #[test]
    fn missing_sound_becomes_silence_and_time_goes_on() {
        let mut t = Timeline::default();
        assert_eq!(mixed(&mut t, 100), [0.0; 100]);
        t.push(150, 100, |_| ONE);
        let out = mixed(&mut t, 200);
        assert!(out[..50].iter().all(|&x| x == 0.0) && out[50..150].iter().all(|&x| x == 1.0));
        assert!(out[150..].iter().all(|&x| x == 0.0));
        // Sound from before the point already mixed is too late and is dropped.
        t.push(250, 100, |i| [i as f32; 2]);
        assert_eq!(mixed(&mut t, 50)[..2], [50.0, 51.0]);
        assert_eq!(t.pos, 350);
    }

    #[test]
    fn small_jitter_leaves_no_seam_and_a_big_jump_is_put_right() {
        let mut t = Timeline::default();
        for i in 0..10i64 {
            let jitter = if i % 2 == 0 { 40 } else { -40 };
            t.push(i * 480 + jitter * (i > 0) as i64, 480, |n| [(i * 480 + n as i64) as f32; 2]);
        }
        let out = mixed(&mut t, 4800);
        assert!(out.iter().enumerate().all(|(i, &x)| x == i as f32));
        t.push(4800, 480, |_| ONE);
        t.push(4800 + 480 + 2000, 480, |_| ONE);
        let out = mixed(&mut t, 480 + 2000 + 480);
        assert_eq!(out.iter().filter(|&&x| x == 0.0).count(), 2000);
        t.push(7760, 480, |_| ONE);
        t.push(7760 - 2000, 480, |_| ONE); // way too early: already heard
        assert_eq!(t.queue.len(), 480);
    }

    #[test]
    fn a_device_with_a_wrong_clock_stays_in_place() {
        for speed in [0.9995, 1.0005] {
            let mut t = Timeline::default();
            // An hour of packets from a device that is 500 ppm off.
            for i in 0..360_000i64 {
                t.push((i as f64 * 480.0 * speed) as i64, 480, |_| ONE);
                let end = t.pos + t.queue.len() as i64;
                assert!((end - (i as f64 * 480.0 * speed) as i64 - 480).abs() < 300, "packet {i}: {end}");
                if t.queue.len() > 2000 {
                    assert!(mixed(&mut t, BLOCK).iter().all(|&x| x == 1.0));
                }
            }
        }
    }

    #[test]
    fn volume_and_limit() {
        let mut t = Timeline::default();
        t.push(0, 2, |_| [0.5, 0.25]);
        let mut out = [[0.25; 2]; 2];
        t.mix(2.0, 2.0, &mut out);
        assert_eq!(out, [[1.25, 0.75]; 2]);
        // A new volume is reached at the end of the block, without a jump.
        t.push(2, 4, |_| ONE);
        let mut out = [SILENCE; 4];
        t.mix(1.0, 0.0, &mut out);
        assert_eq!(out.map(|f| f[0]), [0.75, 0.5, 0.25, 0.0]);
        assert_eq!(limit(0.5), 0.5);
        assert!(limit(1.25) > limit(1.0) && limit(5.0) <= 1.0 && limit(-5.0) >= -1.0);
        assert_eq!((limit(f32::INFINITY) * 32767.0) as i16, 32767);
    }

    #[test]
    fn every_block_gives_one_packet_and_silence_is_tiny() {
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL) }.unwrap();
        let mut packets = Vec::new();
        with_com(|| {
            let mut e = Encoder::new(1, 160)?;
            let mut send = |p: Packet| packets.push(p);
            for n in 0..200usize {
                let level = if (50..150).contains(&n) { 0.0 } else { 0.1 };
                let block = std::array::from_fn(|i| [level * ((n * BLOCK + i) as f32 * 0.13).sin(); 2]);
                e.encode(&block, 0, &mut send)?;
            }
            e.finish(0, i64::MAX, &mut send)
        })
        .unwrap();
        assert_eq!(packets.len(), 200);
        assert!((0..).zip(&packets).all(|(n, p)| p.pts == duration(n * BLOCK as i64)));
        assert_eq!(packets.iter().filter(|p| p.data == QUIET_PACKET).count(), 100 - SETTLED as usize);
    }

    #[test]
    fn hours_do_not_overflow_or_drift() {
        let day = 24 * 3600 * SEC;
        assert_eq!(frames(day), 24 * 3600 * 48_000);
        assert_eq!(duration(frames(day)), day);
        assert_eq!(frames(-1), -1);
    }
}
