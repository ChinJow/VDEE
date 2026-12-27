//! Videos cut together: which pieces of which files, how they sound, and saving them as a new file.
//!
//! Saving copies whatever can stay as it is. Only the few pictures between a cut and the next key picture, and what
//! was made faster or got another size, go through the graphics card again.

use crate::audio::{self, BLOCK, Frame, SILENCE, duration, frames, with_com};
use crate::clip::{Clip, Item};
use crate::config::{Codec, Config, Quality};
use crate::engine::{plain, spawn};
use crate::mp4::{AUDIO_RATE, Format, Mark, Mp4Writer};
use crate::play::{Decoder, Picture};
use crate::ring::{Packet, SEC};
use crate::video::{Buffers, Encoder, Gpu, Out, Painter, VIDEO, fit, now};
use std::mem::ManuallyDrop;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::time::{Duration, Instant};
use std::{ptr, slice};
use windows::Win32::Foundation::{E_FAIL, RECT};
use windows::Win32::Graphics::Direct3D11::{D3D11_BIND_RENDER_TARGET, D3D11_TEXTURE2D_DESC, ID3D11Texture2D};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_P010, DXGI_SAMPLE_DESC};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::Storage::FileSystem::{MOVE_FILE_FLAGS, MoveFileExW};
use windows::core::{HSTRING, Result};

/// A file and the part of its picture that is used: x, y, width and height in pixels, all even.
#[derive(Clone)]
pub struct Source {
    pub clip: Arc<Clip>,
    pub crop: [u32; 4],
    /// In order.
    pub marks: Vec<Mark>,
}

impl Source {
    pub fn new(clip: Arc<Clip>) -> Source {
        // Encoders want even sizes.
        let crop = [0, 0, clip.width & !1, clip.height & !1];
        Source { crop, marks: clip.marks.clone(), clip }
    }

    pub fn whole(&self) -> bool {
        self.crop == [0, 0, self.clip.width & !1, self.clip.height & !1]
    }

    /// The used part for the graphics card.
    pub fn part(&self) -> RECT {
        let [x, y, w, h] = self.crop.map(|v| v as i32);
        RECT { left: x, top: y, right: x + w, bottom: y + h }
    }
}

/// A stretch of a source. Times are in 100 ns of that source.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Piece {
    pub source: usize,
    pub from: i64,
    pub to: i64,
    /// Percent.
    pub speed: u32,
    pub volume: u32,
}

/// No piece gets shorter than this.
pub const SHORTEST: i64 = SEC / 10;
/// A cut goes to the beginning of a picture that is so near.
pub const NEAR: i64 = SEC / 20;

impl Piece {
    pub fn length(&self) -> i64 {
        (self.to - self.from) * 100 / self.speed as i64
    }

    /// Time in the source, `t` after the piece began.
    pub fn inside(&self, t: i64) -> i64 {
        self.from + t * self.speed as i64 / 100
    }

    /// The other way round.
    pub fn outside(&self, source: i64) -> i64 {
        (source - self.from) * 100 / self.speed as i64
    }
}

#[derive(Clone, Default)]
pub struct Project {
    pub sources: Vec<Source>,
    pub pieces: Vec<Piece>,
}

impl Project {
    pub fn add(&mut self, clip: Arc<Clip>) {
        let to = clip.length;
        let known = self.sources.iter().position(|s| s.clip.path == clip.path);
        let source = known.unwrap_or_else(|| {
            self.sources.push(Source::new(clip));
            self.sources.len() - 1
        });
        self.pieces.push(Piece { source, from: 0, to: to.min(self.sources[source].clip.length), speed: 100, volume: 100 });
    }

    pub fn length(&self) -> i64 {
        self.pieces.iter().map(Piece::length).sum()
    }

    /// When the piece begins.
    pub fn start(&self, piece: usize) -> i64 {
        self.pieces[..piece].iter().map(Piece::length).sum()
    }

    /// The piece at `t`, and how far into it that is. The end belongs to the last piece.
    pub fn find(&self, t: i64) -> (usize, i64) {
        let mut left = t.max(0);
        for (i, p) in self.pieces.iter().enumerate() {
            if left < p.length() {
                return (i, left);
            }
            left -= p.length();
        }
        let last = self.pieces.len() - 1;
        (last, self.pieces[last].length() - 1)
    }

    pub fn source(&self, piece: usize) -> &Source {
        &self.sources[self.pieces[piece].source]
    }

    /// Width and height of the finished video: those of its first piece.
    pub fn size(&self) -> (u32, u32) {
        let [_, _, w, h] = self.source(0).crop;
        (w, h)
    }

    /// Cuts at the picture shown at `t`. False when there is already a cut or too little left.
    pub fn split(&mut self, t: i64) -> bool {
        let (i, inside) = self.find(t);
        let p = self.pieces[i];
        let now = p.inside(inside);
        let picture = self.source(i).clip.times[self.source(i).clip.at(now)];
        // A picture that stands for long, because nothing moved, can be cut anywhere.
        let at = if now - picture < NEAR { picture } else { now };
        if at - p.from < SHORTEST || p.to - at < SHORTEST {
            return false;
        }
        self.pieces[i].to = at;
        self.pieces.insert(i + 1, Piece { from: at, ..p });
        true
    }

    /// Every marker that is still in the video: when, and its name.
    pub fn marks(&self) -> impl Iterator<Item = (i64, &str)> {
        self.pieces.iter().enumerate().flat_map(|(i, p)| {
            let (start, marks) = (self.start(i), &self.sources[p.source].marks);
            marks.iter().filter(|m| m.time >= p.from && m.time < p.to).map(move |m| (start + p.outside(m.time), &m.name[..]))
        })
    }

    /// Takes the marker at `t` away, or puts one there.
    pub fn mark(&mut self, t: i64) {
        let (i, inside) = self.find(t);
        let p = self.pieces[i];
        let at = p.inside(inside);
        let new = |name: &String| self.sources.iter().all(|s| s.marks.iter().all(|m| m.name != *name));
        let name = (1..).map(|n| format!("Marker {n}")).find(new).unwrap_or_default();
        let marks = &mut self.sources[p.source].marks;
        let before = marks.len();
        marks.retain(|m| (m.time - at).abs() >= NEAR || m.time < p.from || m.time >= p.to);
        if marks.len() == before {
            marks.push(Mark { time: at, name });
            marks.sort_by_key(|m| m.time);
        }
    }

    /// Only the volume of some pieces differs.
    pub fn sounds_like(&self, other: &Project) -> bool {
        let same = |a: &Piece, b: &Piece| Piece { volume: b.volume, ..*a } == *b;
        self.pieces.len() == other.pieces.len() && self.pieces.iter().zip(&other.pieces).all(|(a, b)| same(a, b))
    }
}

// ---- sound ----

/// The sound of a project from some moment on, at 48 kHz. Never ends: silence follows.
pub struct Voice {
    project: Arc<Project>,
    piece: usize,
    /// Frames of the piece already given out, and all it has.
    at: i64,
    all: i64,
    reader: Option<Reader>,
    stretch: Option<Stretch>,
    gain: f32,
}

/// So long does sound fade at a cut; without it a click could be heard.
const FADE: i64 = 192;

impl Voice {
    pub fn new(project: Arc<Project>, t: i64) -> Voice {
        let (piece, inside) = project.find(t);
        let gain = project.pieces[piece].volume as f32 / 100.0;
        let mut v = Voice { project, piece, at: 0, all: 0, reader: None, stretch: None, gain };
        v.enter(piece, inside);
        if t >= v.project.length() {
            v.piece = v.project.pieces.len();
        }
        v
    }

    /// Other volumes, the same pieces.
    pub fn change(&mut self, project: Arc<Project>) {
        self.project = project;
    }

    fn enter(&mut self, piece: usize, inside: i64) {
        self.piece = piece;
        let Some(p) = self.project.pieces.get(piece) else { return };
        let start = self.project.start(piece);
        self.all = frames(start + p.length()) - frames(start);
        self.at = frames(start + inside) - frames(start);
        let from = p.inside(inside);
        self.reader = Some(Reader::new(&self.project.source(piece).clip, from));
        self.stretch = (p.speed != 100).then(|| Stretch::new(p.speed as f32 / 100.0));
    }

    pub fn fill(&mut self, mut out: &mut [Frame]) {
        while !out.is_empty() {
            let Some(p) = self.project.pieces.get(self.piece).copied() else { return out.fill(SILENCE) };
            let n = (self.all - self.at).clamp(0, out.len() as i64) as usize;
            let (now, later) = out.split_at_mut(n);
            if let Some(reader) = &mut self.reader {
                match &mut self.stretch {
                    None => reader.read(now),
                    Some(s) => s.read(reader, now),
                }
            }
            let goes_on = |a: usize, b: usize| {
                let (a, b) = (self.project.pieces.get(a), self.project.pieces.get(b));
                a.zip(b).is_some_and(|(a, b)| a.source == b.source && a.to == b.from && a.speed == b.speed)
            };
            let (soft_in, soft_out) = (self.piece > 0 && !goes_on(self.piece - 1, self.piece), !goes_on(self.piece, self.piece + 1));
            let wanted = p.volume as f32 / 100.0;
            for (i, f) in (self.at..).zip(now) {
                // A new volume is reached in 10 ms, without a jump.
                self.gain += (wanted - self.gain).clamp(-0.004, 0.004);
                let mut g = self.gain;
                if soft_in && i < FADE {
                    g *= i as f32 / FADE as f32;
                }
                if soft_out && self.all - i < FADE {
                    g *= (self.all - i) as f32 / FADE as f32;
                }
                *f = f.map(|x| x * g);
            }
            self.at += n as i64;
            if self.at >= self.all {
                self.enter(self.piece + 1, 0);
            }
            out = later;
        }
    }
}

/// All sound tracks of a clip together, one frame after the other.
struct Reader {
    tracks: Vec<Track>,
    /// The next frame, counted at 48 kHz from the start of the clip.
    pos: i64,
}

impl Reader {
    fn new(clip: &Arc<Clip>, from: i64) -> Reader {
        // Sound that cannot be decoded is left out.
        let tracks = (0..clip.sounds.len()).filter_map(|n| Track::new(clip.clone(), n, from).ok()).collect();
        Reader { tracks, pos: frames(from) }
    }

    fn read(&mut self, out: &mut [Frame]) {
        out.fill(SILENCE);
        for t in &mut self.tracks {
            let rate = t.clip.sounds[t.n].rate as i64;
            for (i, o) in (self.pos..).zip(&mut *out) {
                let f = if rate == AUDIO_RATE as i64 {
                    t.frame(i)
                } else {
                    // Between two frames of the slower or faster original.
                    let at = i * rate;
                    let (n, x) = (at.div_euclid(AUDIO_RATE as i64), at.rem_euclid(AUDIO_RATE as i64) as f32 / AUDIO_RATE as f32);
                    let (a, b) = (t.frame(n), t.frame(n + 1));
                    [0, 1].map(|c| a[c] + (b[c] - a[c]) * x)
                };
                *o = [o[0] + f[0], o[1] + f[1]];
            }
        }
        self.pos += out.len() as i64;
    }
}

/// One sound track being decoded.
struct Track {
    clip: Arc<Clip>,
    n: usize,
    mft: IMFTransform,
    out: IMFSample,
    next: usize,
    ended: bool,
    /// The decoded packet, and the number of its first frame. The one before it is kept for looking back one frame.
    ready: Vec<Frame>,
    start: i64,
    before: Frame,
    raw: Vec<u8>,
}

impl Track {
    fn new(clip: Arc<Clip>, n: usize, from: i64) -> Result<Track> {
        let s = &clip.sounds[n];
        unsafe {
            let mft: IMFTransform = CoCreateInstance(&CLSID_MSAACDecMFT, None, CLSCTX_INPROC_SERVER)?;
            let kind = MFCreateMediaType()?;
            kind.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            kind.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
            kind.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, s.rate)?;
            kind.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, s.channels)?;
            kind.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;
            // Windows wants the end of a HEAACWAVEINFO in front: all zero for bare packets.
            kind.SetBlob(&MF_MT_USER_DATA, &[&[0; 12][..], &s.config].concat())?;
            mft.SetInputType(0, &kind, 0)?;
            let floats = (0..)
                .map_while(|i| mft.GetOutputAvailableType(0, i).ok())
                .find(|t| t.GetGUID(&MF_MT_SUBTYPE).ok() == Some(MFAudioFormat_Float) && t.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS).ok() == Some(s.channels));
            mft.SetOutputType(0, &floats.ok_or(MF_E_INVALIDMEDIATYPE)?, 0)?;
            let out = MFCreateSample()?;
            out.AddBuffer(&MFCreateMemoryBuffer(mft.GetOutputStreamInfo(0)?.cbSize.max(32768))?)?;
            // Every packet needs the one before it, and the decoder needs a moment to settle.
            let next = s.items.partition_point(|i| i.time <= from).saturating_sub(3);
            Ok(Track { mft, out, next, ended: false, ready: vec![], start: i64::MIN / 2, before: SILENCE, raw: vec![], n, clip })
        }
    }

    /// Frame `n` of the track. Only ever asked for in order, or one back.
    fn frame(&mut self, n: i64) -> Frame {
        while n >= self.start + self.ready.len() as i64 {
            if !self.more() {
                return SILENCE;
            }
        }
        match n - self.start {
            -1 => self.before,
            i if i < 0 => SILENCE,
            i => self.ready[i as usize],
        }
    }

    /// Decodes on until some sound has come out. False at the end.
    fn more(&mut self) -> bool {
        let rate = self.clip.sounds[self.n].rate as i128;
        let end = self.start + self.ready.len() as i64;
        self.before = self.ready.last().copied().unwrap_or(SILENCE);
        self.ready.clear();
        while !self.ended {
            let item = self.clip.sounds[self.n].items.get(self.next).copied();
            self.next += 1;
            self.ended = item.is_none();
            // A damaged packet is left out; the rest still plays.
            let Ok(Some(time)) = self.decode(item) else { continue };
            let start = ((time as i128 * rate + SEC as i128 / 2) / SEC as i128) as i64;
            // Times are rounded; what follows closely belongs together.
            self.start = if (start - end).abs() < 64 { end } else { start };
            return true;
        }
        false
    }

    /// Hands over one packet (`None`: there are no more) and takes what is ready, and from when that is. Windows'
    /// decoder is always one packet behind.
    fn decode(&mut self, item: Option<Item>) -> Result<Option<i64>> {
        let stereo = self.clip.sounds[self.n].channels == 2;
        let mut time = None;
        unsafe {
            if let Some(item) = item {
                self.clip.read(&item, &mut self.raw)?;
                let buffer = MFCreateMemoryBuffer(self.raw.len() as u32)?;
                let mut data = ptr::null_mut();
                buffer.Lock(&mut data, None, None)?;
                ptr::copy_nonoverlapping(self.raw.as_ptr(), data, self.raw.len());
                buffer.Unlock()?;
                buffer.SetCurrentLength(self.raw.len() as u32)?;
                let sample = MFCreateSample()?;
                sample.AddBuffer(&buffer)?;
                sample.SetSampleTime(item.time)?;
                self.mft.ProcessInput(0, &sample, 0)?;
            } else {
                self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)?;
            }
            loop {
                let into = self.out.GetBufferByIndex(0)?;
                into.SetCurrentLength(0)?;
                let mut out = [MFT_OUTPUT_DATA_BUFFER { pSample: ManuallyDrop::new(Some(self.out.clone())), ..Default::default() }];
                let done = self.mft.ProcessOutput(0, &mut out, &mut 0);
                let [out] = out;
                drop((ManuallyDrop::into_inner(out.pSample), ManuallyDrop::into_inner(out.pEvents)));
                match done {
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(time),
                    done => done?,
                }
                time = time.or(self.out.GetSampleTime().ok());
                let (mut data, mut len) = (ptr::null_mut(), 0);
                into.Lock(&mut data, None, Some(&mut len))?;
                let floats = slice::from_raw_parts(data as *const f32, len as usize / 4);
                if stereo {
                    self.ready.extend(floats.as_chunks::<2>().0);
                } else {
                    self.ready.extend(floats.iter().map(|&x| [x; 2]));
                }
                into.Unlock()?;
            }
        }
    }
}

/// Faster or slower sound of the same pitch: short overlapping bits, each taken where it fits its neighbour best.
struct Stretch {
    speed: f64,
    /// Sound read so far and not dropped yet; the first frame has the number `start`.
    input: Vec<Frame>,
    start: i64,
    /// How many bits were made, and where the last one ended.
    made: i64,
    end: i64,
    ready: Vec<Frame>,
    given: usize,
}

const HOP: usize = 960;
const REACH: i64 = 480;

impl Stretch {
    fn new(speed: f32) -> Stretch {
        Stretch { speed: speed as f64, input: vec![], start: 0, made: 0, end: 0, ready: vec![], given: 0 }
    }

    fn read(&mut self, from: &mut Reader, out: &mut [Frame]) {
        for o in out {
            if self.given == self.ready.len() {
                self.bit(from);
            }
            *o = self.ready[self.given];
            self.given += 1;
        }
    }

    fn bit(&mut self, from: &mut Reader) {
        let ideal = (self.made as f64 * HOP as f64 * self.speed) as i64;
        let need = (ideal + REACH).max(self.end) + 2 * HOP as i64;
        let have = self.start + self.input.len() as i64;
        if need > have {
            let old = self.input.len();
            self.input.resize(old + (need - have) as usize, SILENCE);
            from.read(&mut self.input[old..]);
        }
        let mono = |n: i64| self.input.get((n - self.start) as usize).map_or(0.0, |f| f[0] + f[1]);
        // What would come next naturally, against what could be taken instead.
        let fits = |at: i64, step: usize| -> f32 {
            let (mut both, mut power) = (0.0, 1e-3);
            for i in (0..HOP as i64).step_by(step) {
                let (a, b) = (mono(self.end + i), mono(at + i));
                both += a * b;
                power += b * b;
            }
            both / f32::sqrt(power)
        };
        let best = |from: i64, to: i64, by: usize, step: usize| {
            (from.max(self.start)..=to).step_by(by).map(|at| (at, fits(at, step))).fold((ideal, f32::MIN), |a, b| if b.1 > a.1 { b } else { a }).0
        };
        let at = if self.made == 0 {
            0
        } else {
            let rough = best(ideal - REACH, ideal + REACH, 8, 8);
            best(rough - 7, rough + 7, 1, 4)
        };
        let get = |n: i64| self.input.get((n - self.start) as usize).copied().unwrap_or(SILENCE);
        let first = self.made == 0;
        let ready: Vec<Frame> = (0..HOP as i64)
            .map(|i| {
                let x = if first { 1.0 } else { (i as f32 + 0.5) / HOP as f32 };
                let (a, b) = (get(self.end + i), get(at + i));
                [0, 1].map(|c| a[c] + (b[c] - a[c]) * x)
            })
            .collect();
        (self.ready, self.given) = (ready, 0);
        self.end = at + HOP as i64;
        self.made += 1;
        // Nothing before the next search is needed again.
        let next = (self.made as f64 * HOP as f64 * self.speed) as i64 - REACH;
        let drop = (next.min(self.end) - self.start).clamp(0, self.input.len() as i64);
        self.input.drain(..drop as usize);
        self.start += drop;
    }
}

// ---- saving ----

/// Watched and stopped from outside while a file is being saved.
#[derive(Default)]
pub struct Job {
    /// Tenths of a percent.
    pub done: AtomicU32,
    pub stop: AtomicBool,
}

/// "Name edited.mp4" next to the first video, or the first free "Name edited 2.mp4", ...
pub fn free_name(first: &Path) -> PathBuf {
    let name = first.file_stem().unwrap_or_default().to_string_lossy();
    // Edited again: still the same name.
    let name = match name.rsplit_once(" edited") {
        Some((n, rest)) if rest.trim().bytes().all(|b| b.is_ascii_digit()) => n,
        _ => &name,
    };
    (1..).map(|n| first.with_file_name(if n == 1 { format!("{name} edited.mp4") } else { format!("{name} edited {n}.mp4") })).find(|p| !p.exists()).unwrap()
}

/// Gives a finished file its name.
fn give_name(file: &Path, first: &Path) -> std::io::Result<PathBuf> {
    let begun = Instant::now();
    loop {
        let path = free_name(first);
        // Unlike Rust's own way, this never replaces a file that is there.
        match unsafe { MoveFileExW(&HSTRING::from(file), &HSTRING::from(&*path), MOVE_FILE_FLAGS(0)) } {
            Ok(()) => return Ok(path),
            Err(_) if path.exists() => {}
            // A virus scanner may be looking at it just now.
            Err(_) if begun.elapsed() < Duration::from_secs(2) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(e.into()),
        }
    }
}

/// Saves the project as a new file and gives back its size and name. Whatever goes wrong, no half file stays behind.
/// An error without a reason means that it was stopped.
/// Runs on a thread of its own with Media Foundation ready.
pub fn save(project: &Arc<Project>, cfg: &Config, job: &Job) -> std::result::Result<(u64, PathBuf), String> {
    let first = &project.source(0).clip.path;
    // Until it is complete it has a name that the list leaves out and the next start of the program cleans up.
    let path = first.with_file_name(format!("vdee-edit-{:016x}.mp4", now()));
    let done = Saving::new(project, cfg, job).run(&path);
    let done = done.and_then(|bytes| Ok((bytes, give_name(&path, first).map_err(|e| plain(&e))?)));
    match &done {
        // Safely on the drive a little later. Nobody has to wait for that: the original is still there.
        Ok((_, path)) => {
            if let Ok(file) = std::fs::File::options().write(true).open(path) {
                std::thread::spawn(move || file.sync_data());
            }
        }
        Err(_) => {
            let _ = std::fs::remove_file(&path);
        }
    }
    done
}


struct Saving<'a> {
    project: &'a Arc<Project>,
    job: &'a Job,
    cfg: Config,
    size: (u32, u32),
    codec: Codec,
    fps: u32,
    /// Copied and new pictures come together in one file.
    mixed: bool,
}

/// From here on the pictures of a piece are copied.
fn copied_from(project: &Project, i: usize, size: (u32, u32), codec: Codec) -> Option<usize> {
    let (p, s) = (&project.pieces[i], project.source(i));
    let fits = s.clip.plain && s.whole() && (s.clip.width, s.clip.height) == size && codec_of(&s.clip.format) == codec && p.speed <= 100;
    let first = s.clip.at(p.from);
    let key = (first..s.clip.items.len()).find(|&n| s.clip.items[n].key)?;
    (fits && (key == first || s.clip.items[key].time < p.to)).then_some(key)
}

fn codec_of(format: &Format) -> Codec {
    if matches!(format, Format::Hevc { .. }) { Codec::Hevc } else { Codec::H264 }
}

/// What a decoder has to know about the pictures, as parts of a packet.
fn sets(format: &Format) -> Vec<u8> {
    let parts: &[&Vec<u8>] = match format {
        Format::H264 { sps, pps, .. } => &[sps, pps],
        Format::Hevc { vps, sps, pps, .. } => &[vps, sps, pps],
        Format::Aac { .. } => &[],
    };
    parts.iter().flat_map(|p| (p.len() as u32).to_be_bytes().into_iter().chain(p.iter().copied())).collect()
}

const PATIENCE: Duration = Duration::from_secs(10);
const CARD: &str = "The graphics card could not do it. If a recording is running, try again after it";

/// The encoder is let go last and slowly, see `LINGER`; nothing has to wait for that.
struct Keep(#[allow(dead_code)] Option<Encoder>);
unsafe impl Send for Keep {}

impl<'a> Saving<'a> {
    fn new(project: &'a Arc<Project>, cfg: &Config, job: &'a Job) -> Saving<'a> {
        let (size, codec) = (project.size(), codec_of(&project.source(0).clip.format));
        let fps = (0..project.pieces.len()).map(|i| project.source(i).clip.rate()).max().unwrap_or(60);
        // As sharp as the originals, and never worse than what the user records with.
        let (w, h) = size;
        let mut cfg = Config { fps, codec, ..cfg.clone() };
        let share = |i: usize| {
            let s = project.source(i);
            s.clip.bitrate() as f32 / 1e6 * ((w * h) as f32 / (s.clip.width * s.clip.height) as f32).powf(0.85)
        };
        let mbps = (0..project.pieces.len()).map(share).fold(cfg.video_mbps(w, h), f32::max);
        (cfg.quality, cfg.mbps) = (Quality::Custom, (mbps.ceil() as u32).clamp(1, 150));
        let plans: Vec<_> = (0..project.pieces.len()).map(|i| copied_from(project, i, size, codec)).collect();
        let copies = plans.iter().any(Option::is_some);
        let formats = (0..project.pieces.len()).map(|i| &project.source(i).clip.format);
        let whole = |i: usize| plans[i] == Some(project.source(i).clip.at(project.pieces[i].from));
        let mixed = copies && !((0..project.pieces.len()).all(whole) && formats.clone().all(|f| *f == project.source(0).clip.format));
        Saving { project, job, cfg, size, codec, fps, mixed }
    }

    fn run(&self, path: &Path) -> std::result::Result<u64, String> {
        let length = self.project.length();
        let with_sound = self.project.pieces.iter().any(|p| !self.project.sources[p.source].clip.sounds.is_empty());
        let bitrate = self.project.sources.iter().flat_map(|s| &s.clip.sounds).map(|s| s.bitrate).max().unwrap_or(160_000);
        // What Windows' encoder can do.
        let kbps = [96, 128, 160, 192].into_iter().find(|k| k * 1000 >= bitrate).unwrap_or(192);
        std::thread::scope(|threads| {
            let (send, video) = sync_channel::<Out>(120);
            let film = threads.spawn(move || {
                let mut kept = Keep(None);
                let done = with_com(|| self.film(&send, &mut kept));
                drop(send);
                (done, kept)
            });
            let (send, sound) = sync_channel::<Packet>(400);
            let voice = if with_sound {
                Some(threads.spawn(move || with_com(|| self.sound(&send, kbps))))
            } else {
                drop(send);
                None
            };
            let written = self.write(path, &video, &sound, with_sound.then_some(kbps * 1000), length);
            // Whoever still makes packets now finds nobody taking them, and stops.
            drop((video, sound));
            let (filmed, kept) = film.join().unwrap_or((Ok(()), Keep(None)));
            let voiced = voice.map_or(Ok(()), |v| v.join().unwrap_or(Ok(())));
            spawn("encoder", move || drop::<Keep>(kept));
            match (written, filmed) {
                (Err(why), _) if why.is_empty() => Err(why),
                // A problem with the pictures explains what is missing in the file.
                (_, Err(_)) => Err(CARD.into()),
                (Ok(_), _) if voiced.is_err() => Err("The sound could not be read or made".into()),
                (written, _) => written,
            }
        })
    }

    fn write(&self, path: &Path, video: &Receiver<Out>, sound: &Receiver<Packet>, bitrate: Option<u32>, length: i64) -> std::result::Result<u64, String> {
        let stopped = || self.job.stop.load(Relaxed);
        let Ok(Out::Format(format)) = video.recv() else {
            return Err(if stopped() { String::new() } else { CARD.into() });
        };
        let formats = std::iter::once(format).chain(bitrate.map(|bitrate| Format::Aac { bitrate })).collect();
        let mut w = Mp4Writer::create(path, formats).map_err(|e| plain(&e))?;
        w.sure = false;
        w.marks = self.project.marks().map(|(time, name)| Mark { time, name: name.into() }).collect();
        let picture = || loop {
            match video.recv() {
                Ok(Out::Packet(p)) => return Some(p),
                Ok(Out::Format(_)) => {}
                Err(_) => return None,
            }
        };
        let (mut p, mut s) = (picture(), sound.recv().ok());
        while (p.is_some() || s.is_some()) && !stopped() {
            // Side by side in the file, so that a player never has to jump. The first picture comes first.
            let turn = p.as_ref().is_some_and(|p| s.as_ref().is_none_or(|s| p.pts <= s.pts));
            let packet = if turn { std::mem::replace(&mut p, picture()) } else { std::mem::replace(&mut s, sound.recv().ok()) }.unwrap();
            if packet.track == 0 {
                self.job.done.store((packet.pts * 1000 / length.max(1)) as u32, Relaxed);
            }
            w.push(&packet).map_err(|e| plain(&e))?;
        }
        if stopped() {
            return Err(String::new());
        }
        let (_, bytes, done) = w.finish(length);
        done.map_err(|e| plain(&e))?;
        Ok(bytes)
    }

    // ---- pictures ----

    /// Sends all pictures in order. An error of `send` means nobody wants them any more.
    fn film(&self, send: &SyncSender<Out>, kept: &mut Keep) -> Result<()> {
        let plans: Vec<_> = (0..self.project.pieces.len()).map(|i| copied_from(self.project, i, self.size, self.codec)).collect();
        // The file is described by what is copied into it, if anything is.
        if let Some(i) = plans.iter().position(Option::is_some) {
            let _ = send.send(Out::Format(self.project.source(i).clip.format.clone()));
        }
        let mut lab = None;
        let mut start = 0;
        let mut raw = Vec::new();
        for (i, p) in self.project.pieces.iter().enumerate() {
            let clip = &self.project.source(i).clip;
            let first = clip.at(p.from);
            if plans[i] != Some(first) {
                if lab.is_none() {
                    lab = Some(Lab::new(self, send)?);
                }
                let to = plans[i].map_or(p.to, |key| clip.items[key].time);
                if !lab.as_mut().unwrap().piece(i, to, start, &mut kept.0)? {
                    return Ok(());
                }
            }
            if let Some(key) = plans[i] {
                let head = sets(&clip.format);
                for item in clip.items[key..].iter().take_while(|n| n.time < p.to) {
                    clip.read(item, &mut raw)?;
                    let mut data = Vec::with_capacity(raw.len() + head.len());
                    if self.mixed && item.key {
                        data.extend_from_slice(&head);
                    }
                    data.extend_from_slice(&raw);
                    let pts = start + p.outside(item.time.max(p.from));
                    if send.send(Out::Packet(Packet { track: 0, key: item.key, pts, dts: pts, data })).is_err() {
                        return Ok(());
                    }
                }
            }
            start += p.length();
        }
        if let Some(e) = &mut kept.0 {
            e.finish(&mut |_| {})?;
        }
        Ok(())
    }

    // ---- sound ----

    /// Sends the sound in blocks of 1024 frames. Pieces that sound as they did are copied.
    fn sound(&self, send: &SyncSender<Packet>, kbps: u32) -> Result<()> {
        let project = self.project;
        let time = |n: i64| duration(n * BLOCK as i64);
        let middle = |n: i64| time(n) + duration(BLOCK as i64 / 2);
        let blocks = (frames(project.length()) + BLOCK as i64 - 1) / BLOCK as i64;
        let copied = |i: usize| {
            let (p, sounds) = (&project.pieces[i], &project.source(i).clip.sounds);
            // Exactly what the writer writes.
            p.speed == 100 && p.volume == 100 && sounds.len() == 1 && sounds[0].config == [0x11, 0x90]
        };
        let mut n = 0;
        let mut raw = Vec::new();
        while n < blocks {
            let (first, _) = project.find(middle(n));
            let copy = copied(first);
            let last = (first..project.pieces.len()).take_while(|&i| copied(i) == copy && (!copy || i == first)).last().unwrap();
            let end = project.start(last + 1);
            let end = (n + 1..blocks).find(|&n| middle(n) >= end).unwrap_or(blocks);
            if copy {
                let clip = &project.source(first).clip;
                let (items, shift) = (&clip.sounds[0].items, project.pieces[first].from - project.start(first));
                let nearest = |t: i64| items.partition_point(|i| i.time <= t + duration(BLOCK as i64 / 2)).saturating_sub(1);
                let mut at = nearest(time(n) + shift);
                for n in n..end {
                    let wanted = time(n) + shift;
                    // One after the other; only a hole in the original breaks that.
                    if items.get(at).is_none_or(|i| i.time.abs_diff(wanted) > duration(800) as u64) {
                        at = nearest(wanted);
                    }
                    let there = items.get(at).filter(|i| i.time.abs_diff(wanted) <= duration(BLOCK as i64) as u64);
                    let data = match there {
                        Some(item) => {
                            clip.read(item, &mut raw)?;
                            raw.clone()
                        }
                        None => audio::QUIET_PACKET.into(),
                    };
                    at += 1;
                    if send.send(Packet { track: 1, key: true, pts: time(n), dts: time(n), data }).is_err() {
                        return Ok(());
                    }
                }
            } else {
                // Two blocks ahead, so that the encoder is settled when it counts.
                let lead = n.min(2);
                let mut voice = Voice::new(project.clone(), time(n - lead));
                let mut encoder = audio::Encoder::new(1, kbps)?;
                let (mut at, mut gone) = (n - lead, false);
                let mut pass = |p: Packet| {
                    if at >= n && at < end {
                        gone |= send.send(Packet { pts: time(at), dts: time(at), ..p }).is_err();
                    }
                    at += 1;
                };
                for _ in n - lead..end {
                    let mut block = [SILENCE; BLOCK];
                    voice.fill(&mut block);
                    encoder.encode(&block, 0, &mut pass)?;
                }
                encoder.finish(0, i64::MAX, &mut pass)?;
                if gone {
                    return Ok(());
                }
            }
            n = end;
        }
        Ok(())
    }
}

/// What makes new pictures out of old ones. The encoder itself lives in `Keep`.
struct Lab<'a> {
    of: &'a Saving<'a>,
    send: &'a SyncSender<Out>,
    gpu: Gpu,
    buffers: Buffers,
    /// Goes in front of key pictures when the file is mixed.
    head: Vec<u8>,
}

impl<'a> Lab<'a> {
    fn new(of: &'a Saving<'a>, send: &'a SyncSender<Out>) -> Result<Lab<'a>> {
        let gpu = crate::play::card()?;
        let buffers = Buffers::new(&gpu, of.size.0, of.size.1, of.fps)?;
        Ok(Lab { of, send, gpu, buffers, head: vec![] })
    }

    /// Makes the pictures of piece `i` up to `to` (a time in its source). It begins at `start` in the new video.
    /// False when nobody wants them any more.
    fn piece(&mut self, i: usize, to: i64, start: i64, encoder: &mut Option<Encoder>) -> Result<bool> {
        let (p, source) = (&self.of.project.pieces[i], self.of.project.source(i));
        let size = self.of.size;
        let mut e = match encoder.take() {
            Some(mut e) => {
                e.again()?;
                e
            }
            None => {
                // Finer than what was recorded brings nothing back.
                Encoder::new(&self.gpu, &self.of.cfg, size.0, size.1, 18)?
            }
        };
        let painter = Painter::new(&self.gpu, (source.clip.width, source.clip.height), size, self.of.fps, [VIDEO, VIDEO])?;
        let [_, _, w, h] = source.crop;
        painter.place(fit((w, h), size));
        // NVIDIA's encoder waits for ever for a picture that is a plain copy of a part of another one. A stop in a
        // finer format in between changes no colour and makes it a drawing instead of a copy.
        let stop = if source.whole() { None } else { Some(self.stop(size)?) };
        let mut decoder = Decoder::new(&self.gpu, source.clip.clone())?;
        decoder.aim(p.from);
        // Faster pieces have more pictures than anybody can see.
        let gap = SEC / self.of.fps.max(60) as i64 * 3 / 4;
        let (mut held, mut wanted) = (None::<Picture>, true);
        let (mut last, mut last_key) = (i64::MIN / 2, i64::MIN / 2);
        loop {
            let next = decoder.next()?.filter(|n| n.time < to);
            // The picture that is on screen when the piece begins is its first.
            if let Some(picture) = held.take()
                && next.as_ref().is_none_or(|n| n.time > p.from)
            {
                let time = start + p.outside(picture.time.max(p.from));
                // One that stays on screen is never left out.
                let stays = time > last && next.as_ref().is_none_or(|n| start + p.outside(n.time) - time >= gap);
                if time - last >= gap || stays {
                    let asked = Instant::now();
                    let (sample, texture, slice) = loop {
                        e.pump(&mut |o| wanted &= self.pass(o))?;
                        if !wanted || self.of.job.stop.load(Relaxed) {
                            *encoder = Some(e);
                            return Ok(false);
                        }
                        // A driver that hangs must not leave the user waiting for ever.
                        if asked.elapsed() > PATIENCE {
                            return Err(E_FAIL.into());
                        }
                        if e.wants == 0 {
                            e.wait(PATIENCE, &mut |o| wanted &= self.pass(o))?;
                            continue;
                        }
                        if let Some(free) = self.buffers.next()? {
                            break free;
                        }
                        std::thread::sleep(Duration::from_micros(200));
                    };
                    if let Some((between, second)) = &stop {
                        painter.paint(&picture.texture, picture.slice, source.part(), &painter.output(between, None)?)?;
                        let all = RECT { left: 0, top: 0, right: size.0 as i32, bottom: size.1 as i32 };
                        second.paint(between, 0, all, &second.output(&texture, Some(slice))?)?;
                    } else {
                        painter.paint(&picture.texture, picture.slice, source.part(), &painter.output(&texture, Some(slice))?)?;
                    }
                    // Starting points close together, so that jumping around in the new video is quick.
                    let key = time - last_key >= 2 * SEC;
                    if key {
                        last_key = time;
                    }
                    e.encode(&sample, time, key)?;
                    last = time;
                }
            }
            if next.is_none() || !wanted {
                break;
            }
            held = next;
        }
        e.drain(&mut |o| wanted &= self.pass(o))?;
        *encoder = Some(e);
        Ok(wanted)
    }

    /// A picture of our own, and what paints it on the encoder's.
    fn stop(&self, size: (u32, u32)) -> Result<(ID3D11Texture2D, Painter)> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: size.0,
            Height: size.1,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_P010,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            ..Default::default()
        };
        let mut texture = None;
        unsafe { self.gpu.device.CreateTexture2D(&desc, None, Some(&mut texture))? };
        let second = Painter::new(&self.gpu, size, size, self.of.fps, [VIDEO, VIDEO])?;
        second.place(RECT { left: 0, top: 0, right: size.0 as i32, bottom: size.1 as i32 });
        Ok((texture.unwrap(), second))
    }

    fn pass(&mut self, o: Out) -> bool {
        match o {
            Out::Format(f) => {
                self.head = sets(&f);
                // Only the first description counts.
                self.send.send(Out::Format(f)).is_ok()
            }
            Out::Packet(mut p) => {
                if self.of.mixed && p.key {
                    p.data.splice(..0, self.head.iter().copied());
                }
                p.dts = p.pts;
                self.send.send(Out::Packet(p)).is_ok()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clip::tests::sample;

    #[test]
    fn cutting_keeps_every_picture_once() {
        let mut p = Project::default();
        p.add(Arc::new(sample("cut")));
        let (length, times) = (p.length(), p.source(0).clip.times.clone());
        assert!(!p.split(0) && !p.split(length));
        // Between two pictures: the cut goes to the beginning of the one on screen.
        assert!(p.split(times[130] + 1234));
        assert!(!p.split(times[130] + 5));
        assert_eq!((p.pieces[0].to, p.pieces[1].from, p.length()), (times[130], times[130], length));
        assert_eq!(p.find(times[130] - 1), (0, times[130] - 1));
        assert_eq!(p.find(times[130]), (1, 0));
        assert_eq!(p.find(length), (1, p.pieces[1].length() - 1));

        p.pieces[0].speed = 200;
        assert_eq!(p.start(1), times[130] / 2);
        assert!(p.split(times[60] / 2) && p.pieces[0].to == times[60] && p.pieces[1].speed == 200);
        let mut louder = p.clone();
        louder.pieces[2].volume = 150;
        assert!(p.sounds_like(&louder) && p.pieces != louder.pieces);
        louder.pieces[2].speed = 50;
        assert!(!p.sounds_like(&louder));

        // Nothing moved for a while.
        let mut still = sample("still");
        still.times.drain(61..200);
        let mut p = Project::default();
        p.add(Arc::new(still));
        assert!(p.split(2 * SEC) && p.pieces[0].to == 2 * SEC && p.pieces[1].from == 2 * SEC);
    }

    #[test]
    fn markers_stay_with_their_pictures() {
        let mark = |s: i64| Mark { time: s * SEC, name: format!("At {s}") };
        let mut clip = sample("marks");
        clip.marks = vec![mark(1), mark(3), mark(4)];
        let mut p = Project::default();
        p.add(Arc::new(clip));
        assert!(p.split(2 * SEC));
        let times = |p: &Project| p.marks().map(|(t, name)| (t * 10 / SEC, name.to_owned())).collect::<Vec<_>>();
        let at = |t: i64, name: &str| (t, name.to_owned());
        // The second half first, and twice as fast.
        p.pieces.swap(0, 1);
        p.pieces[0].speed = 200;
        assert_eq!(times(&p), [at(5, "At 3"), at(10, "At 4"), at(25, "At 1")]);
        // What is cut away takes its markers along.
        p.pieces[0].to = 7 * SEC / 2;
        assert_eq!(times(&p), [at(5, "At 3"), at(17, "At 1")]);
        // A new one in the fast piece, and gone again from the same place.
        p.mark(SEC / 5);
        assert_eq!(times(&p), [at(2, "Marker 1"), at(5, "At 3"), at(17, "At 1")]);
        let flag = p.marks().nth(1).unwrap().0;
        p.mark(flag);
        assert_eq!(times(&p), [at(2, "Marker 1"), at(17, "At 1")]);
        p.mark(p.length());
        assert_eq!(p.marks().last().unwrap().1, "Marker 2");
    }

    #[test]
    fn a_new_name_never_meets_an_old_file() {
        let dir = std::env::temp_dir().join(format!("vdee-names-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut name = dir.join("Game 2026.mp4");
        for want in ["Game 2026 edited.mp4", "Game 2026 edited 2.mp4", "Game 2026 edited 3.mp4"] {
            name = free_name(&name);
            assert_eq!(name, dir.join(want));
            std::fs::write(&name, "").unwrap();
        }
        assert_eq!(free_name(&dir.join("Best edited moments.mp4")), dir.join("Best edited moments edited.mp4"));
        let half = dir.join("half.mp4");
        std::fs::write(&half, "new").unwrap();
        assert_eq!(give_name(&half, &name).unwrap(), dir.join("Game 2026 edited 4.mp4"));
        assert!(!half.exists() && std::fs::read(&name).unwrap().is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
