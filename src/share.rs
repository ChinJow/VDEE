//! Sends a finished video to the user's webhook, and makes a smaller copy first when it is too big.
//!
//! The webhook address works like a password: it never appears in a file, a log or an error message.

use crate::audio::with_com;
use crate::config::Config;
use crate::video::LINGER;
use std::ffi::c_void;
use std::fs::{self, File};
use std::hash::{BuildHasher, Hasher, RandomState};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::Duration;
use std::{ptr, slice, thread};
use windows::Win32::Foundation::{E_ABORT, HMODULE};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::Networking::WinHttp::*;
use windows::core::{Error, GUID, HSTRING, Interface, PCWSTR, Result as Win, w};

pub struct Sent {
    pub bytes: u64,
    pub shrunk: bool,
}

const OFF: &str = "Sending was switched off.";
const SAFE: &str = "The video is still saved on this PC.";

/// Blocking; the caller runs it on its own thread. Errors are short plain-English sentences for the user.
/// Gives up as soon as `on` is false: the user switched sending off.
pub fn send(cfg: &Config, file: &Path, on: &AtomicBool) -> Result<Sent, String> {
    let to = Address::read(&cfg.webhook).ok_or("The webhook address is not valid. Check it in the settings.")?;
    let size = fs::metadata(file).map_err(|_| "The video file could not be found.")?.len();
    // Discord takes at most 2000 characters.
    let json = message(&cfg.share_text.chars().take(2000).collect::<String>());
    // The limit counts the whole request, not just the video.
    let room = (cfg.share_limit_mb as u64 * 1_000_000).saturating_sub(2048 + json.len() as u64);
    let mut copy = None;
    if size > room {
        if !cfg.share_shrink {
            return Err(format!("The video is bigger than {} MB, so it was not sent. {SAFE}", cfg.share_limit_mb));
        }
        copy = Some(shrink(file, &cfg.temp, room, on)?);
    }
    let (mut waits, mut failures, mut refused) = (3, 1, 1);
    loop {
        let path = copy.as_ref().map_or(file, |c: &Temp| &c.0);
        let video = File::open(path).map_err(|_| "The video file could not be opened.")?;
        let answer = upload(&to, &json, file, video, on).map_err(|e| format!("{e} {SAFE}"))?;
        match answer.status {
            200 | 204 => return Ok(Sent { bytes: answer.sent, shrunk: copy.is_some() }),
            413 if refused > 0 && cfg.share_shrink => {
                refused -= 1;
                copy = Some(shrink(file, &cfg.temp, answer.sent * 6 / 10, on)?);
            }
            429 if waits > 0 => {
                waits -= 1;
                thread::sleep(Duration::from_secs_f32(answer.wait));
            }
            500..=599 if failures > 0 => {
                failures -= 1;
                thread::sleep(Duration::from_secs(2));
            }
            other => return Err(format!("{} {SAFE}", refusal(other))),
        }
    }
}

/// Sends a short text message so the user can see the webhook works.
pub fn test(webhook: &str) -> Result<(), String> {
    let to = Address::read(webhook).ok_or("The webhook address is not valid.")?;
    let json = message("VDEE is connected. Your videos will show up here.");
    match post(&to, "application/json", json.as_bytes(), None, b"", &AtomicBool::new(true))?.status {
        200 | 204 => Ok(()),
        other => Err(refusal(other)),
    }
}

/// Quick check of the address while typing: https only (plain http allowed for this PC only).
pub fn looks_valid(webhook: &str) -> bool {
    Address::read(webhook).is_some()
}

fn refusal(status: u32) -> String {
    match status {
        300..=399 => "The webhook has moved to another address. Copy the new one into the settings.".into(),
        401 | 403 | 404 => "This webhook no longer exists. Copy a new address into the settings.".into(),
        413 => "The webhook says the video is too big.".into(),
        429 => "The webhook is getting too many messages right now. Try again later.".into(),
        500..=599 => "The webhook's server has a problem right now. Try again later.".into(),
        _ => format!("The webhook did not accept the message (answer {status})."),
    }
}

fn message(text: &str) -> String {
    // Nobody gets pinged, whatever the text says.
    format!(r#"{{"content":"{}","allowed_mentions":{{"parse":[]}}}}"#, escape(text))
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '"' | '\\' => out.extend(['\\', c]),
            '\n' => out += "\\n",
            c if c < ' ' => out += &format!("\\u{:04x}", c as u32),
            c => out.push(c),
        }
    }
    out
}

// ---- address ----

#[derive(Debug, PartialEq)]
struct Address {
    secure: bool,
    host: String,
    port: u16,
    path: String,
}

impl Address {
    fn read(text: &str) -> Option<Address> {
        let text = text.trim();
        let (secure, rest) = match text.split_once("://")? {
            (s, rest) if s.eq_ignore_ascii_case("https") => (true, rest),
            (s, rest) if s.eq_ignore_ascii_case("http") => (false, rest),
            _ => return None,
        };
        let (server, path) = rest.split_at(rest.find('/')?);
        let (host, port) = match server.split_once(':') {
            Some((h, p)) => (h, p.parse().ok().filter(|&p| p > 0)?),
            None => (server, if secure { 443 } else { 80 }),
        };
        let here = host == "localhost" || host == "127.0.0.1";
        let named = host.split('.').count() > 1
            && host.split('.').all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'));
        let clean = path.len() > 1 && path.bytes().all(|b| b.is_ascii_graphic());
        ((here || secure && named) && clean).then(|| Address { secure, host: host.into(), port, path: path.into() })
    }
}

// ---- sending ----

struct Answer {
    status: u32,
    /// Seconds the server asks us to wait.
    wait: f32,
    sent: u64,
}

/// `name`: the file whose name is shown.
fn upload(to: &Address, json: &str, name: &Path, video: File, on: &AtomicBool) -> Result<Answer, String> {
    let line = format!("VDEE-{:016x}{:016x}", random(), random());
    let name = name.file_name().unwrap_or_default().to_string_lossy().replace('"', "'");
    let head = format!(
        "--{line}\r\nContent-Disposition: form-data; name=\"payload_json\"\r\nContent-Type: application/json\r\n\r\n\
         {json}\r\n--{line}\r\nContent-Disposition: form-data; name=\"files[0]\"; filename=\"{name}\"\r\n\
         Content-Type: video/mp4\r\n\r\n"
    );
    let tail = format!("\r\n--{line}--\r\n");
    let kind = format!("multipart/form-data; boundary={line}");
    post(to, &kind, head.as_bytes(), Some(video), tail.as_bytes(), on)
}

fn random() -> u64 {
    RandomState::new().build_hasher().finish()
}

struct Handle(*mut c_void);

impl Drop for Handle {
    fn drop(&mut self) {
        let _ = unsafe { WinHttpCloseHandle(self.0) };
    }
}

impl Handle {
    fn new(h: *mut c_void) -> Result<Handle, String> {
        if h.is_null() { Err(trouble(Error::from_thread())) } else { Ok(Handle(h)) }
    }
}

/// Sends `head`, the file and `tail` as one request, a small piece at a time.
fn post(to: &Address, kind: &str, head: &[u8], mut file: Option<File>, tail: &[u8], on: &AtomicBool) -> Result<Answer, String> {
    if !on.load(Relaxed) {
        return Err(OFF.into());
    }
    let unreadable = |_| "The video file could not be read.";
    let size = file.as_ref().map_or(Ok(0), |f| f.metadata().map(|m| m.len())).map_err(unreadable)?;
    let total =
        u32::try_from(head.len() as u64 + size + tail.len() as u64).map_err(|_| "The video is too big to send.")?;
    unsafe {
        let session =
            WinHttpOpen(w!("VDEE"), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0);
        let session = Handle::new(session)?;
        // Milliseconds to find, reach, send one piece and get an answer.
        WinHttpSetTimeouts(session.0, 15_000, 15_000, 60_000, 120_000).map_err(trouble)?;
        let server = Handle::new(WinHttpConnect(session.0, &HSTRING::from(&to.host), to.port, 0))?;
        let secure = if to.secure { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) };
        let path = HSTRING::from(&to.path);
        let none = PCWSTR::null();
        let request = Handle::new(WinHttpOpenRequest(server.0, w!("POST"), &path, none, none, ptr::null(), secure))?;
        // Never carry a clip or the secret address to a place the user did not choose.
        let never = WINHTTP_OPTION_REDIRECT_POLICY_NEVER.to_ne_bytes();
        WinHttpSetOption(Some(request.0), WINHTTP_OPTION_REDIRECT_POLICY, Some(&never)).map_err(trouble)?;
        let header: Vec<u16> = format!("Content-Type: {kind}").encode_utf16().collect();
        WinHttpSendRequest(request.0, Some(&header), None, 0, total, 0).map_err(trouble)?;

        let write = |data: &[u8]| -> Win<()> {
            let mut rest = data;
            while !rest.is_empty() {
                let mut n = 0;
                WinHttpWriteData(request.0, Some(rest.as_ptr() as _), rest.len() as u32, &mut n)?;
                rest = &rest[n as usize..];
            }
            Ok(())
        };
        let mut written = write(head);
        if let Some(file) = &mut file {
            let mut piece = vec![0; 64 * 1024];
            let mut left = size;
            while left > 0 && written.is_ok() {
                if !on.load(Relaxed) {
                    return Err(OFF.into());
                }
                let want = left.min(piece.len() as u64) as usize;
                file.read_exact(&mut piece[..want]).map_err(unreadable)?;
                written = write(&piece[..want]);
                left -= want as u64;
            }
        }
        let written = written.and_then(|_| write(tail));
        // A server may refuse before it has everything; its answer says more than "connection lost".
        if let Err(e) = WinHttpReceiveResponse(request.0, ptr::null_mut()) {
            return Err(trouble(written.err().unwrap_or(e)));
        }
        let (mut status, mut len) = (0u32, 4);
        let number = WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER;
        WinHttpQueryHeaders(request.0, number, none, Some(&raw mut status as _), &mut len, ptr::null_mut())
            .map_err(trouble)?;
        let wait = if status == 429 { wait(&body(&request)) } else { 0.0 };
        Ok(Answer { status, wait, sent: size })
    }
}

/// The first few KB of the answer.
unsafe fn body(request: &Handle) -> String {
    let (mut data, mut len) = (vec![0u8; 4096], 0);
    while len < data.len() {
        let (rest, mut n) = (&mut data[len..], 0);
        let got = unsafe { WinHttpReadData(request.0, rest.as_mut_ptr() as _, rest.len() as u32, &mut n) };
        if got.is_err() || n == 0 {
            break;
        }
        len += n as usize;
    }
    String::from_utf8_lossy(&data[..len]).into_owned()
}

/// Seconds to wait, from `{"retry_after": 1.5}`; never more than half a minute.
fn wait(answer: &str) -> f32 {
    let seconds = answer.split_once("\"retry_after\"").and_then(|(_, rest)| {
        let rest = rest.trim_start_matches([' ', ':']);
        rest[..rest.find(|c: char| c != '.' && !c.is_ascii_digit()).unwrap_or(rest.len())].parse::<f32>().ok()
    });
    seconds.unwrap_or(5.0).clamp(0.5, 30.0)
}

fn trouble(e: Error) -> String {
    let code = e.code().0 as u32 & 0xFFFF;
    match code {
        ERROR_WINHTTP_NAME_NOT_RESOLVED => "No internet connection, or the webhook address is wrong.".into(),
        ERROR_WINHTTP_CANNOT_CONNECT => {
            "The webhook's server cannot be reached. Check your internet connection.".into()
        }
        ERROR_WINHTTP_TIMEOUT => "The webhook took too long to answer.".into(),
        ERROR_WINHTTP_CONNECTION_ERROR | ERROR_WINHTTP_INVALID_SERVER_RESPONSE => {
            "The connection was lost while sending.".into()
        }
        ERROR_WINHTTP_SECURE_FAILURE => "The connection to the webhook is not secure, so nothing was sent.".into(),
        _ => format!("Sending failed (error {code})."),
    }
}

// ---- shrinking ----

/// Removed again whatever happens.
struct Temp(PathBuf);

impl Drop for Temp {
    fn drop(&mut self) {
        // Windows' video threads or a virus scanner may hold on to it for a moment.
        for _ in 0..40 {
            match fs::remove_file(&self.0) {
                Err(e) if e.kind() != ErrorKind::NotFound => thread::sleep(Duration::from_millis(50)),
                _ => break,
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Clip {
    seconds: f64,
    width: u32,
    height: u32,
    /// On average; a still screen gives fewer pictures.
    fps: f64,
    /// Stream numbers of the sound tracks.
    sounds: Vec<u32>,
}

#[derive(Debug, PartialEq)]
struct Plan {
    width: u32,
    height: u32,
    /// Pictures closer together than this many per second are left out.
    cap: f64,
    /// Pictures per second on average.
    fps: f64,
    video_bits: u32,
    sound_bits: u32,
}

/// The best picture that fits in `bytes`, or `None` when it would not be worth watching.
fn plan(clip: &Clip, bytes: u64) -> Option<Plan> {
    let total = bytes as f64 * 8.0 / clip.seconds.max(0.1);
    let sound = if clip.sounds.is_empty() {
        0.0
    } else if total > 1.2e6 {
        128e3
    } else {
        96e3
    };
    // The file's own index, and an encoder that does not hit its target exactly. Aiming too high costs a second pass.
    let video = total * 0.9 - sound - 10e3;
    if video < 181e3 {
        return None;
    }
    let steps = [(1080, 60.0), (1080, 30.0), (720, 60.0), (720, 30.0), (480, 30.0), (360, 30.0)];
    let mut best = None;
    for (side, cap) in steps {
        let (w, h) = (clip.width as f64, clip.height as f64);
        // "1080" is the shorter side; graphics cards stop at 4096 for the longer one.
        let scale = (side as f64 / w.min(h)).min(4096.0 / w.max(h)).min(1.0);
        let even = |x: f64| ((x * scale / 2.0).round() as u32 * 2).max(2);
        let (width, height, fps) = (even(w), even(h), clip.fps.min(cap));
        let bits = width as f64 * height as f64 * fps * 0.0375;
        best = Some(Plan { width, height, cap, fps, video_bits: video.min(50e6) as u32, sound_bits: sound as u32 });
        if video >= bits {
            break;
        }
    }
    best
}

/// Makes a copy of at most `room` bytes in `folder`.
fn shrink(file: &Path, folder: &Path, room: u64, on: &AtomicBool) -> Result<Temp, String> {
    let failed = |e: Error| match e.code() {
        MF_E_TOPO_CODEC_NOT_FOUND => format!("This PC cannot make H.265 videos smaller. H.264 would work. {SAFE}"),
        E_ABORT => format!("{OFF} {SAFE}"),
        code => format!("The video could not be made smaller (error {:08X}). {SAFE}", code.0),
    };
    fs::create_dir_all(folder).map_err(|_| format!("The temp folder cannot be used. {SAFE}"))?;
    // main.rs removes leftovers with this name when the program starts.
    let copy = Temp(folder.join(format!("vdee-share-{:016x}.mp4", random())));
    let work = || -> Win<Option<bool>> {
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL)? };
        let done = fit(file, &copy.0, room, on);
        let _ = unsafe { MFShutdown() };
        done
    };
    match with_com(work).map_err(failed)? {
        Some(true) => Ok(copy),
        _ => Err(format!("This clip is too long to fit in {} MB. {SAFE}", room.div_ceil(1_000_000))),
    }
}

/// `None`: too long; `Some(false)`: still too big after a second try.
fn fit(from: &Path, to: &Path, room: u64, on: &AtomicBool) -> Win<Option<bool>> {
    let gpu = graphics()?;
    let mut goal = room;
    for _ in 0..2 {
        let (reader, clip) = open(from, &gpu)?;
        let Some(plan) = plan(&clip, goal) else { return Ok(None) };
        convert(&reader, &clip, &plan, to, &gpu, on)?;
        let size = fs::metadata(to).map_or(u64::MAX, |m| m.len());
        if size <= room {
            return Ok(Some(true));
        }
        goal = (goal as f64 * room as f64 / size as f64 * 0.95) as u64;
    }
    Ok(Some(false))
}

/// The graphics card, shared by decoder, scaler and encoder so pictures never leave it.
fn graphics() -> Win<IMFDXGIDeviceManager> {
    unsafe {
        let mut device = None;
        let flags = D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT;
        let none = HMODULE::default();
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            none,
            flags,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )?;
        let device = device.unwrap();
        let _ = device.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
        let (mut token, mut manager) = (0, None);
        MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
        let manager = manager.unwrap();
        manager.ResetDevice(&device, token)?;
        Ok(manager)
    }
}

const PICTURE: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

fn attributes(gpu: &IMFDXGIDeviceManager) -> Win<IMFAttributes> {
    let mut a = None;
    unsafe {
        MFCreateAttributes(&mut a, 4)?;
        let a = a.unwrap();
        a.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
        a.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)?;
        // Reader and writer use the same key for this.
        a.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, gpu)?;
        Ok(a)
    }
}

fn open(file: &Path, gpu: &IMFDXGIDeviceManager) -> Win<(IMFSourceReader, Clip)> {
    unsafe {
        let reader = MFCreateSourceReaderFromURL(&HSTRING::from(file), &attributes(gpu)?)?;
        reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, true)?;
        let video = reader.GetNativeMediaType(PICTURE, 0)?;
        let is_sound = |t: IMFMediaType| t.GetGUID(&MF_MT_MAJOR_TYPE).is_ok_and(|g| g == MFMediaType_Audio);
        let kinds = (0..).map_while(|i| reader.GetNativeMediaType(i, 0).ok());
        let sounds: Vec<u32> = (0..).zip(kinds).filter_map(|(i, t)| is_sound(t).then_some(i)).collect();
        let length = reader.GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)?;
        let pair = |key: &GUID| video.GetUINT64(key).map(|v| ((v >> 32) as u32, v as u32));
        let (mut width, mut height) = pair(&MF_MT_FRAME_SIZE)?;
        // H.265 pictures are stored in blocks of 8 lines; this is the part that is shown.
        let mut shown = [0; size_of::<MFVideoArea>()];
        if video.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &mut shown, None).is_ok() {
            let shown: MFVideoArea = std::mem::transmute(shown);
            (width, height) = (shown.Area.cx as u32, shown.Area.cy as u32);
        }
        let (pictures, seconds) = pair(&MF_MT_FRAME_RATE).unwrap_or((60, 1));
        let clip = Clip {
            seconds: u64::try_from(&length)? as f64 / 1e7,
            width,
            height,
            fps: (pictures as f64 / seconds.max(1) as f64).clamp(1.0, 240.0),
            sounds,
        };
        Ok((reader, clip))
    }
}

fn media(major: &GUID, format: &GUID, numbers: &[(&GUID, u32)]) -> Win<IMFMediaType> {
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, major)?;
        t.SetGUID(&MF_MT_SUBTYPE, format)?;
        numbers.iter().try_for_each(|(key, n)| t.SetUINT32(*key, *n))?;
        Ok(t)
    }
}

/// Our pictures come when something moved. Stops the scaler from spreading them out evenly.
fn keep_times(reader: &IMFSourceReader) {
    let Ok(reader) = reader.cast::<IMFSourceReaderEx>() else { return };
    for i in 0.. {
        let mut step = None;
        if unsafe { reader.GetTransformForStream(PICTURE, i, None, &mut step) }.is_err() {
            return;
        }
        let Some(step) = step else { return };
        // Only the scaler knows this setting.
        let _ = unsafe { step.GetAttributes().and_then(|a| a.SetUINT32(&MF_XVP_DISABLE_FRC, 1)) };
    }
}

/// Adds the sound of `other` to `sample`; both hold the same moment.
fn mix(sample: &IMFSample, other: &IMFSample) -> Win<()> {
    unsafe {
        let (a, b) = (sample.ConvertToContiguousBuffer()?, other.ConvertToContiguousBuffer()?);
        let (mut to, mut from, mut n, mut m) = (ptr::null_mut(), ptr::null_mut(), 0, 0);
        a.Lock(&mut to, None, Some(&mut n))?;
        b.Lock(&mut from, None, Some(&mut m))?;
        let count = n.min(m) as usize / 2;
        let from = slice::from_raw_parts(from as *const i16, count);
        for (x, y) in slice::from_raw_parts_mut(to as *mut i16, count).iter_mut().zip(from) {
            *x = x.saturating_add(*y);
        }
        b.Unlock()?;
        a.Unlock()
    }
}

/// Encoders that must outlive the writer they worked for; see `LINGER`.
#[derive(Default)]
struct Linger(Vec<IMFTransform>);

impl Drop for Linger {
    fn drop(&mut self) {
        thread::sleep(LINGER);
    }
}

fn convert(reader: &IMFSourceReader, clip: &Clip, plan: &Plan, to: &Path, gpu: &IMFDXGIDeviceManager, on: &AtomicBool) -> Win<()> {
    let size = (plan.width as u64) << 32 | plan.height as u64;
    let rate = ((plan.fps * 1000.0) as u64) << 32 | 1000;
    // Every HD video uses these colours; the encoder would guess others for small pictures.
    let colours = [
        (&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32),
        (&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32),
        (&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32),
        (&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32),
        (&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32),
    ];
    let mut linger = Linger::default();
    unsafe {
        let writer = MFCreateSinkWriterFromURL(&HSTRING::from(to), None, &attributes(gpu)?)?;

        let raw = media(&MFMediaType_Video, &MFVideoFormat_NV12, &colours)?;
        raw.SetUINT64(&MF_MT_FRAME_SIZE, size)?;
        reader.SetCurrentMediaType(PICTURE, None, &raw)?;
        keep_times(reader);
        let small = media(&MFMediaType_Video, &MFVideoFormat_H264, &colours)?;
        small.SetUINT32(&MF_MT_AVG_BITRATE, plan.video_bits)?;
        small.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
        small.SetUINT64(&MF_MT_FRAME_SIZE, size)?;
        small.SetUINT64(&MF_MT_FRAME_RATE, rate)?;
        small.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, 1 << 32 | 1)?;
        let picture = writer.AddStream(&small)?;
        let mut how = None;
        MFCreateAttributes(&mut how, 4)?;
        let how = how.unwrap();
        how.SetUINT32(&CODECAPI_AVEncCommonRateControlMode, eAVEncCommonRateControlMode_PeakConstrainedVBR.0 as u32)?;
        how.SetUINT32(&CODECAPI_AVEncCommonMeanBitRate, plan.video_bits)?;
        how.SetUINT32(&CODECAPI_AVEncCommonMaxBitRate, plan.video_bits)?;
        how.SetUINT32(&CODECAPI_AVEncMPVGOPSize, (plan.fps * 4.0) as u32)?;
        let scaled = reader.GetCurrentMediaType(PICTURE)?;
        // Otherwise the writer sees two different rates and starts converting, one picture off.
        scaled.SetUINT64(&MF_MT_FRAME_RATE, rate)?;
        writer.SetInputMediaType(picture, &scaled, &how)?;

        // (stream to read, stream to write, time reached)
        let mut streams = vec![(PICTURE, picture, 0i64)];
        let track = clip.sounds.first().copied();
        if let Some(track) = track {
            let pcm = media(&MFMediaType_Audio, &MFAudioFormat_PCM, &[(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)])?;
            clip.sounds.iter().try_for_each(|&s| reader.SetCurrentMediaType(s, None, &pcm))?;
            let pcm = reader.GetCurrentMediaType(track)?;
            let aac = media(
                &MFMediaType_Audio,
                &MFAudioFormat_AAC,
                &[
                    (&MF_MT_AUDIO_BITS_PER_SAMPLE, 16),
                    (&MF_MT_AUDIO_SAMPLES_PER_SECOND, pcm.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)?),
                    (&MF_MT_AUDIO_NUM_CHANNELS, pcm.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)?),
                    (&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, plan.sound_bits / 8),
                ],
            )?;
            let sound = writer.AddStream(&aac)?;
            writer.SetInputMediaType(sound, &pcm, None)?;
            streams.push((track, sound, 0));
        }

        writer.BeginWriting()?;
        let inside = writer.cast::<IMFSinkWriterEx>()?;
        linger.0.extend((0..).map_while(|i| {
            let mut step = None;
            inside.GetTransformForStream(picture, i, None, &mut step).ok()?;
            step
        }));
        let step = (1e7 / plan.cap) as i64;
        let mut due = 0;
        // Always continue with the stream that is furthest behind, so neither has to wait in memory.
        while let Some(at) = (0..streams.len()).min_by_key(|&i| streams[i].2) {
            if !on.load(Relaxed) {
                return Err(E_ABORT.into());
            }
            let (from, into, reached) = &mut streams[at];
            let (mut flags, mut time, mut sample) = (0, 0, None);
            reader.ReadSample(*from, 0, None, Some(&mut flags), Some(&mut time), Some(&mut sample))?;
            if let Some(sample) = sample {
                *reached = time;
                if Some(*from) == track {
                    // The recorder's sound tracks run in step, piece by piece.
                    for &other in &clip.sounds[1..] {
                        let mut more = None;
                        reader.ReadSample(other, 0, None, Some(&mut 0), None, Some(&mut more))?;
                        more.map_or(Ok(()), |m| mix(&sample, &m))?;
                    }
                }
                let extra = *from == PICTURE && time < due - step / 4;
                if !extra {
                    writer.WriteSample(*into, &sample)?;
                    if *from == PICTURE {
                        due = if time > due + step { time + step } else { due + step };
                    }
                }
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                streams.remove(at);
            }
        }
        writer.Finalize()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        for good in [
            "https://discord.com/api/webhooks/1/abc-DEF_9",
            " HTTPS://ptb.discord.com/api/webhooks/1/x?wait=true\n",
            "http://localhost:8080/hook",
            "http://127.0.0.1/hook",
        ] {
            assert!(looks_valid(good), "{good}");
        }
        for bad in [
            "",
            "discord.com/api",
            "https://",
            "https://discord.com",
            "https://discord.com/",
            "http://discord.com/api/webhooks/1/x",
            "https://discord.com@evil.example/x",
            "https://discord.com:0/x",
            "https://discord.com:x/x",
            "https://dis cord.com/x",
            "https://discord.com/a b",
            "https://discord.com/x\r\nHost: evil",
            "https://localhost.evil",
            "http://localhost.evil.com/x",
            "ftp://discord.com/x",
        ] {
            assert!(!looks_valid(bad), "{bad}");
        }
        let a = Address::read("https://a.b:444/c?d=e").unwrap();
        assert_eq!(a, Address { secure: true, host: "a.b".into(), port: 444, path: "/c?d=e".into() });
    }

    #[test]
    fn json_is_escaped() {
        assert_eq!(escape("สวัสดี \"hi\" \\ a\nb\t\r\u{1}"), "สวัสดี \\\"hi\\\" \\\\ a\\nb\\u0009\\u000d\\u0001");
    }

    #[test]
    fn waiting_time() {
        assert_eq!(wait(r#"{"message": "slow", "retry_after": 1.25, "global": false}"#), 1.25);
        assert_eq!(wait(r#"{"retry_after":900}"#), 30.0);
        assert_eq!(wait("nonsense"), 5.0);
        assert_eq!(wait(r#"{"retry_after": -1}"#), 5.0);
    }

    #[test]
    fn picture_shrinks_with_the_budget() {
        let clip = |seconds| Clip { seconds, width: 1920, height: 1080, fps: 60.0, sounds: vec![0] };
        let pick = |s| plan(&clip(s), 10_000_000).map(|p| (p.height, p.fps));
        assert_eq!(pick(10.0), Some((1080, 60.0)));
        assert_eq!(pick(25.0), Some((1080, 30.0)));
        assert_eq!(pick(60.0), Some((720, 30.0)));
        assert_eq!(pick(120.0), Some((480, 30.0)));
        assert_eq!(pick(200.0), Some((360, 30.0)));
        assert_eq!(pick(600.0), None);
        for s in [10.0, 60.0, 200.0] {
            let p = plan(&clip(s), 10_000_000).unwrap();
            assert!((p.video_bits + p.sound_bits) as f64 * s / 8.0 < 9_100_000.0);
        }
        // Small windows are not blown up, tall and very wide ones keep their shape.
        let p = plan(&Clip { seconds: 60.0, width: 301, height: 200, fps: 20.0, sounds: vec![] }, 10_000_000).unwrap();
        assert_eq!((p.width, p.height, p.fps), (302, 200, 20.0));
        let p = plan(&Clip { seconds: 5.0, width: 5760, height: 1080, fps: 144.0, sounds: vec![0, 1] }, 25_000_000)
            .unwrap();
        assert_eq!((p.width, p.height, p.fps), (4096, 768, 60.0));
    }
}
