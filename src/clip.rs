//! Reads MP4 files: what is in them, and where every picture and every bit of sound lies. Recordings that a crash
//! cut off have their index in pieces; those are read too. Nothing in a file is trusted: whatever does not fit is
//! left out, and a file that makes no sense is refused.

use crate::mp4::{Format, Mark};
use crate::ring::SEC;
use std::fs::File;
use std::io;
use std::os::windows::fs::FileExt;
use std::path::{Path, PathBuf};

/// One packet of a track.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Item {
    /// Where its bytes are in the file.
    pub at: u64,
    pub size: u32,
    /// Can be shown without any picture before it.
    pub key: bool,
    /// When it is shown, in 100 ns from the start of the video.
    pub time: i64,
}

#[derive(Debug)]
pub struct Sound {
    pub items: Vec<Item>,
    /// The decoder's own description of the sound.
    pub config: Vec<u8>,
    pub rate: u32,
    pub channels: u32,
    pub bitrate: u32,
}

#[derive(Debug)]
pub struct Clip {
    pub path: PathBuf,
    file: File,
    /// In 100 ns.
    pub length: i64,
    pub format: Format,
    pub width: u32,
    pub height: u32,
    /// In the order they are decoded.
    pub items: Vec<Item>,
    /// When each picture is shown, in order.
    pub times: Vec<i64>,
    /// Positions of the key pictures in `items`.
    pub keys: Vec<u32>,
    /// Pictures are not stored in the order they are shown.
    pub shuffled: bool,
    /// Its packets can go into a new file as they are.
    pub plain: bool,
    /// Bytes of the length in front of every part of a picture.
    prefix: usize,
    /// What the decoder has to know first, with start codes.
    pub head: Vec<u8>,
    pub sounds: Vec<Sound>,
    /// There is sound of a kind that cannot be used here.
    pub mute: bool,
    /// Chapters, in order.
    pub marks: Vec<Mark>,
}

const DAMAGED: &str = "This video is damaged or not finished";
const UNKNOWN: &str = "This kind of video cannot be opened here";
const TURNED: &str = "This video lies on its side, which cannot be opened here";
/// So much is read in one go while a video plays or is searched.
const BLOCK: u64 = 256 << 10;
/// No time in a real video is bigger: three and a half years.
const FAR: i64 = 1 << 50;

impl Clip {
    pub fn open(path: &Path) -> Result<Clip, &'static str> {
        let file = File::open(path).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => "This video is not there any more",
            _ => "Windows does not allow opening this video",
        })?;
        let bytes = file.metadata().map_err(|_| DAMAGED)?.len();
        let index = index(&file, bytes).ok_or(DAMAGED)?;
        let mut tracks: Vec<Track> = Vec::new();
        for trak in all(&index.moov, b"trak") {
            // Subtitles, chapters and the like are not for us.
            tracks.extend(Track::read(trak, index.movie_scale));
        }
        for t in &mut tracks {
            for moof in &index.moofs {
                if t.usable {
                    t.add_piece(moof.0, &moof.1, defaults(&index.moov, t.id));
                }
            }
            // The end of a file that was cut off.
            t.samples.retain(|s| s.size > 0 && s.at.checked_add(s.size as u64).is_some_and(|end| end <= bytes));
        }
        let at = tracks.iter().position(|t| t.picture).ok_or(UNKNOWN)?;
        let video = tracks.remove(at);
        if video.turned {
            return Err(TURNED);
        }
        let (format, plain, prefix, head) = picture_format(&video.entry).ok_or(UNKNOWN)?;
        let (mut items, end) = video.items();
        // Decoding can only start at a key picture.
        let first = items.iter().position(|i| i.key).ok_or(DAMAGED)?;
        items.drain(..first);
        let mut times: Vec<i64> = items.iter().map(|i| i.time).collect();
        let shuffled = !times.is_sorted();
        times.sort_unstable();
        let keys = (0..).zip(&items).filter(|(_, i)| i.key).map(|(n, _)| n).collect();
        let mute = tracks.iter().any(|t| !t.picture && !t.usable);
        let sounds: Vec<Sound> = tracks
            .iter()
            .filter(|t| !t.picture)
            .filter_map(|t| {
                let (config, rate, channels, bitrate) = sound_format(&t.entry)?;
                let (items, _) = t.items();
                (!items.is_empty()).then_some(Sound { items, config, rate, channels, bitrate })
            })
            .collect();
        let length = end.max(times.last().map_or(0, |t| t + 1));
        let (Format::H264 { width, height, .. } | Format::Hevc { width, height, .. }) = format else { return Err(UNKNOWN) };
        if width < 16 || height < 16 || width > 16384 || height > 16384 || length <= 0 {
            return Err(DAMAGED);
        }
        let marks = marks(&index.moov, length);
        Ok(Clip { path: path.into(), file, length, format, width, height, items, times, keys, shuffled, plain: plain && !shuffled, prefix, head, sounds, mute, marks })
    }

    /// Reads the packet into `out`.
    pub fn read(&self, item: &Item, out: &mut Vec<u8>) -> io::Result<()> {
        out.resize(item.size as usize, 0);
        let mut done = 0;
        while done < out.len() {
            match self.file.seek_read(&mut out[done..], item.at + done as u64)? {
                0 => return Err(io::ErrorKind::UnexpectedEof.into()),
                n => done += n,
            }
        }
        Ok(())
    }

    /// The packet of the picture `n` together with those behind it, as far as they lie close together in the file.
    /// Gives back where in the file that begins.
    pub fn block(&self, n: usize, out: &mut Vec<u8>) -> io::Result<u64> {
        let at = self.items[n].at;
        let end = |i: &Item| i.at + i.size as u64;
        // In a damaged file they may lie inside each other.
        let near = self.items[n + 1..].iter().take_while(|i| i.at >= at && end(i) <= at + BLOCK).map(end).max();
        let until = end(&self.items[n]).max(near.unwrap_or(0));
        self.read(&Item { size: (until - at) as u32, ..self.items[n] }, out)?;
        Ok(at)
    }

    /// The picture `n` the way decoders want it: start codes instead of lengths, and before a key picture everything
    /// needed to start there.
    pub fn picture(&self, n: usize, raw: &mut Vec<u8>, out: &mut Vec<u8>) -> io::Result<()> {
        let item = &self.items[n];
        self.read(item, raw)?;
        out.clear();
        if item.key {
            out.extend_from_slice(&self.head);
        }
        let mut rest = &raw[..];
        while rest.len() > self.prefix {
            let len = rest[..self.prefix].iter().fold(0usize, |n, &b| n << 8 | b as usize).min(rest.len() - self.prefix);
            out.extend_from_slice(&[0, 0, 0, 1]);
            out.extend_from_slice(&rest[self.prefix..self.prefix + len]);
            rest = &rest[self.prefix + len..];
        }
        Ok(())
    }

    /// Position in `times` of the picture that is on screen at `t`.
    pub fn at(&self, t: i64) -> usize {
        self.times.partition_point(|&x| x <= t).saturating_sub(1)
    }

    /// Position in `items` of the last key picture shown at `t` or before.
    pub fn key_before(&self, t: i64) -> usize {
        let n = self.keys.partition_point(|&k| self.items[k as usize].time <= t).saturating_sub(1);
        self.keys[n] as usize
    }

    /// Pictures per second while something moves.
    pub fn rate(&self) -> u32 {
        let mut gaps: Vec<i64> = self.times.windows(2).take(2000).map(|w| w[1].saturating_sub(w[0])).filter(|&g| g > 0).collect();
        gaps.sort_unstable();
        // Still scenes have long gaps, so not the middle one but an early one.
        gaps.get(gaps.len() / 4).map_or(60, |&g| ((SEC + g / 2) / g).clamp(10, 240) as u32)
    }

    /// Average bits per second of the pictures.
    pub fn bitrate(&self) -> u64 {
        let bytes: u64 = self.items.iter().map(|i| i.size as u64).sum();
        (bytes as i128 * 8 * SEC as i128 / self.length.max(1) as i128) as u64
    }
}

// ---- boxes ----

struct Index {
    moov: Vec<u8>,
    movie_scale: u32,
    /// Index pieces with their place in the file.
    moofs: Vec<(u64, Vec<u8>)>,
}

/// Longest index that is believed. A day of video needs about 100 MB.
const MOST: u64 = 512 << 20;

fn index(file: &File, bytes: u64) -> Option<Index> {
    let (mut at, mut moov, mut moofs) = (0u64, None, Vec::new());
    let read = |at: u64, len: usize| {
        let mut data = vec![0; len];
        let mut done = 0;
        while done < len {
            match file.seek_read(&mut data[done..], at + done as u64) {
                Ok(0) | Err(_) => return None,
                Ok(n) => done += n,
            }
        }
        Some(data)
    };
    while at + 8 <= bytes {
        let head = read(at, 16.min(bytes - at) as usize)?;
        let (skip, len) = match be32(&head, 0)? as u64 {
            0 => (8, bytes - at),
            1 => (16, be64(&head, 8)?),
            n => (8, n),
        };
        if len < skip {
            break;
        }
        let kind = &head[4..8];
        if kind == b"moov" || kind == b"moof" {
            if len > MOST || at.checked_add(len)? > bytes {
                break;
            }
            let body = read(at + skip, (len - skip) as usize)?;
            if kind == b"moov" {
                moov = Some(body);
            } else {
                moofs.push((at, body));
            }
        }
        at = at.checked_add(len)?;
    }
    let moov = moov?;
    let head = find(&moov, b"mvhd")?;
    let movie_scale = be32(head, if *head.first()? == 1 { 20 } else { 12 })?.max(1);
    Some(Index { moov, movie_scale, moofs })
}

/// Nero's list of chapters, the way `mp4.rs` writes it.
fn marks(moov: &[u8], length: i64) -> Vec<Mark> {
    let Some(d) = find(moov, b"udta").and_then(|d| find(d, b"chpl")) else { return vec![] };
    // Version 0 lacks four bytes in front.
    let mut at = if d.first() == Some(&0) { 4 } else { 8 };
    let count = d.get(at).map_or(0, |&n| n as usize);
    at += 1;
    let next = || {
        let (time, size) = (be64(d, at)? as i64, *d.get(at + 8)? as usize);
        let name = String::from_utf8_lossy(d.get(at + 9..at + 9 + size)?);
        at += 9 + size;
        Some(Mark { time, name: name.replace(char::is_control, " ").trim().into() })
    };
    let mut marks: Vec<_> = std::iter::from_fn(next).take(count).filter(|m| (0..length).contains(&m.time)).collect();
    marks.sort_by_key(|m| m.time);
    for (i, m) in (1..).zip(&mut marks).filter(|(_, m)| m.name.is_empty()) {
        m.name = format!("Marker {i}");
    }
    marks
}

/// The boxes lying side by side in `d`.
fn boxes(mut d: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    std::iter::from_fn(move || {
        let len = match be32(d, 0)? as usize {
            0 => d.len(),
            n => n,
        };
        let (kind, body) = (d.get(4..8)?, d.get(8..len)?);
        d = &d[len..];
        Some((kind, body))
    })
}

fn all<'a>(d: &'a [u8], kind: &[u8; 4]) -> impl Iterator<Item = &'a [u8]> {
    boxes(d).filter(move |b| b.0 == kind).map(|b| b.1)
}

fn find<'a>(d: &'a [u8], kind: &[u8; 4]) -> Option<&'a [u8]> {
    all(d, kind).next()
}

fn be16(d: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(d.get(at..at.checked_add(2)?)?.try_into().ok()?))
}

fn be32(d: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(d.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

fn be64(d: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(d.get(at..at.checked_add(8)?)?.try_into().ok()?))
}

// ---- tracks ----

struct Sample {
    at: u64,
    size: u32,
    key: bool,
    /// Decode time and how much later it is shown, in track units.
    dts: i64,
    late: i32,
}

struct Track {
    id: u32,
    picture: bool,
    /// Meant to be shown rotated, as phones do.
    turned: bool,
    /// Sound of a kind that is not known here is not read at all.
    usable: bool,
    scale: u32,
    /// The first sample entry with its kind.
    entry: (Vec<u8>, Vec<u8>),
    /// What the track's edit list says: units left out at the start, 100 ns of waiting before it.
    skip: i64,
    wait: i64,
    samples: Vec<Sample>,
    /// Decode time after the last sample.
    end: i64,
}

/// Usual length, size and flags of the samples of a track in pieces.
fn defaults(moov: &[u8], id: u32) -> [u32; 3] {
    let trex = find(moov, b"mvex").and_then(|m| all(m, b"trex").find(|t| be32(t, 4) == Some(id)));
    [12, 16, 20].map(|at| trex.and_then(|t| be32(t, at)).unwrap_or(0))
}

impl Track {
    fn read(trak: &[u8], movie_scale: u32) -> Option<Track> {
        let tkhd = find(trak, b"tkhd")?;
        let id = be32(tkhd, if *tkhd.first()? == 1 { 20 } else { 12 })?;
        let mdia = find(trak, b"mdia")?;
        let mdhd = find(mdia, b"mdhd")?;
        let scale = be32(mdhd, if *mdhd.first()? == 1 { 20 } else { 12 })?;
        let picture = match find(mdia, b"hdlr")?.get(8..12)? {
            b"vide" => true,
            b"soun" => false,
            _ => return None,
        };
        let stbl = find(find(mdia, b"minf")?, b"stbl")?;
        let entry = boxes(find(stbl, b"stsd")?.get(8..)?).next().map(|(k, b)| (k.to_vec(), b.to_vec()))?;
        if scale == 0 {
            return None;
        }
        let (mut skip, mut wait) = (0, 0);
        if let Some(list) = find(trak, b"edts").and_then(|e| find(e, b"elst")) {
            let wide = *list.first()? == 1;
            for n in 0..be32(list, 4)?.min(8) as usize {
                let (length, start) = if wide {
                    (be64(list, 8 + n * 20)?, be64(list, 16 + n * 20)? as i64)
                } else {
                    (be32(list, 8 + n * 12)? as u64, be32(list, 12 + n * 12)? as i32 as i64)
                };
                if start >= 0 {
                    skip = start;
                    break;
                }
                wait += (length.min(u32::MAX as u64) as i128 * SEC as i128 / movie_scale as i128) as i64;
            }
        }
        // The matrix of an upright picture begins with 1, 0.
        let matrix = if *tkhd.first()? == 1 { 52 } else { 40 };
        let turned = (be32(tkhd, matrix)? as i32) < 0 || be32(tkhd, matrix + 4)? != 0;
        let usable = picture || sound_format(&entry).is_some();
        let mut t = Track { id, picture, turned, usable, scale, entry, skip, wait, samples: vec![], end: 0 };
        if usable {
            t.table(stbl)?;
        }
        Some(t)
    }

    /// The normal index of a finished file.
    fn table(&mut self, stbl: &[u8]) -> Option<()> {
        let sizes = find(stbl, b"stsz")?;
        let (same, count) = (be32(sizes, 4)?, be32(sizes, 8)? as usize);
        if count == 0 {
            return Some(());
        }
        if same == 0 && sizes.len() < 12 + count.checked_mul(4)? || count > 10_000_000 {
            return None;
        }
        let far = find(stbl, b"co64");
        let near = find(stbl, b"stco");
        let chunks = be32(far.or(near)?, 4)?;
        let chunk = |n: u32| match (far, near) {
            (Some(d), _) => be64(d, 8 + n as usize * 8),
            (_, Some(d)) => be32(d, 8 + n as usize * 4).map(u64::from),
            _ => None,
        };
        self.samples = Vec::with_capacity(count);
        let stsc = find(stbl, b"stsc")?;
        let runs = be32(stsc, 4)? as usize;
        'all: for r in 0..runs {
            let (first, each) = (be32(stsc, 8 + r * 12)?, be32(stsc, 12 + r * 12)?);
            let next = if r + 1 < runs { be32(stsc, 20 + r * 12)? } else { chunks.saturating_add(1) };
            for c in first.max(1)..next {
                let mut at = chunk(c - 1)?;
                for _ in 0..each {
                    let n = self.samples.len();
                    if n == count {
                        break 'all;
                    }
                    let size = if same > 0 { same } else { be32(sizes, 12 + n * 4)? };
                    self.samples.push(Sample { at, size, key: true, dts: 0, late: 0 });
                    at = at.checked_add(size as u64)?;
                }
            }
        }
        let stts = find(stbl, b"stts")?;
        let (mut dts, mut each) = (0i64, runs_of(stts));
        for s in &mut self.samples {
            s.dts = dts;
            dts = dts.checked_add(each.next()? as i64)?;
        }
        self.end = dts;
        if let Some(ctts) = find(stbl, b"ctts") {
            for (s, late) in self.samples.iter_mut().zip(runs_of(ctts)) {
                s.late = late as i32;
            }
        }
        if let Some(stss) = find(stbl, b"stss") {
            self.samples.iter_mut().for_each(|s| s.key = false);
            for n in 0..be32(stss, 4)? as usize {
                if let Some(s) = self.samples.get_mut((be32(stss, 8 + n * 4)? as usize).wrapping_sub(1)) {
                    s.key = true;
                }
            }
        }
        Some(())
    }

    /// Index piece at `at` in the file.
    fn add_piece(&mut self, at: u64, moof: &[u8], defaults: [u32; 3]) -> Option<()> {
        for traf in all(moof, b"traf") {
            let tfhd = find(traf, b"tfhd")?;
            if be32(tfhd, 4)? != self.id {
                continue;
            }
            let flags = be32(tfhd, 0)?;
            let mut pos = 8;
            let mut base = at;
            if flags & 1 != 0 {
                base = be64(tfhd, pos)?;
                pos += 8;
            }
            if flags & 2 != 0 {
                pos += 4;
            }
            let mut usual = defaults;
            for (bit, value) in [8, 16, 32].into_iter().zip(&mut usual) {
                if flags & bit != 0 {
                    *value = be32(tfhd, pos)?;
                    pos += 4;
                }
            }
            let mut dts = match find(traf, b"tfdt") {
                Some(t) if *t.first()? == 1 => be64(t, 4)? as i64,
                Some(t) => be32(t, 4)? as i64,
                None => self.end,
            };
            let mut data = base;
            for trun in all(traf, b"trun") {
                let flags = be32(trun, 0)?;
                let count = be32(trun, 4)?;
                let mut pos = 8;
                let mut take = |wanted: bool| {
                    if !wanted {
                        return Some(None);
                    }
                    pos += 4;
                    be32(trun, pos - 4).map(Some)
                };
                if let Some(off) = take(flags & 1 != 0)? {
                    data = base.checked_add_signed(off as i32 as i64)?;
                }
                let first = take(flags & 4 != 0)?;
                for n in 0..count {
                    let length = take(flags & 0x100 != 0)?.unwrap_or(usual[0]);
                    let size = take(flags & 0x200 != 0)?.unwrap_or(usual[1]);
                    let own = take(flags & 0x400 != 0)?;
                    let late = take(flags & 0x800 != 0)?.unwrap_or(0) as i32;
                    let marks = own.or(first.filter(|_| n == 0)).unwrap_or(usual[2]);
                    // Without any data per sample the count proves nothing.
                    if self.samples.len() > 50_000_000 {
                        return None;
                    }
                    self.samples.push(Sample { at: data, size, key: marks & 0x1_0000 == 0, dts, late });
                    data = data.checked_add(size as u64)?;
                    dts = dts.checked_add(length as i64)?;
                }
            }
            self.end = dts;
        }
        Some(())
    }

    /// Everything on the clock of the video, and when it ends.
    fn items(&self) -> (Vec<Item>, i64) {
        let time = |units: i64| {
            let t = (units as i128 - self.skip as i128) * SEC as i128 / self.scale as i128 + self.wait as i128;
            t.clamp(-FAR as i128, FAR as i128) as i64
        };
        let items = self.samples.iter().map(|s| Item { at: s.at, size: s.size, key: s.key, time: time(s.dts.saturating_add(s.late as i64)) });
        // A damaged index may claim anything.
        (items.filter(|i| i.time.abs() < FAR).collect(), Some(time(self.end)).filter(|&t| t < FAR).unwrap_or(0))
    }
}

/// Unpacks a table of (count, value).
fn runs_of(d: &[u8]) -> impl Iterator<Item = u32> {
    let entries = be32(d, 4).unwrap_or(0) as usize;
    (0..entries).map_while(|n| Some((be32(d, 8 + n * 8)?, be32(d, 12 + n * 8)?))).flat_map(|(count, value)| std::iter::repeat_n(value, count as usize))
}

// ---- formats ----

/// The format, whether the writer can copy it, the length bytes per part, and the start of the stream.
fn picture_format((kind, body): &(Vec<u8>, Vec<u8>)) -> Option<(Format, bool, usize, Vec<u8>)> {
    let (width, height) = (be16(body, 24)? as u32, be16(body, 26)? as u32);
    let inner = body.get(78..)?;
    let mut head = Vec::new();
    let mut parts = |d: &[u8], at: &mut usize, count: usize| -> Option<Vec<Vec<u8>>> {
        let mut out = Vec::new();
        for _ in 0..count {
            let len = be16(d, *at)? as usize;
            let part = d.get(*at + 2..*at + 2 + len)?.to_vec();
            *at += 2 + len;
            head.extend([0, 0, 0, 1]);
            head.extend_from_slice(&part);
            out.push(part);
        }
        Some(out)
    };
    match &kind[..] {
        b"avc1" | b"avc3" => {
            let d = find(inner, b"avcC")?;
            let mut at = 6;
            let mut sps = parts(d, &mut at, (*d.get(5)? & 31) as usize)?;
            let count = *d.get(at)? as usize;
            at += 1;
            let mut pps = parts(d, &mut at, count)?;
            let prefix = (*d.get(4)? & 3) as usize + 1;
            let plain = sps.len() == 1 && pps.len() == 1 && prefix == 4 && kind == b"avc1" && sps[0].len() >= 4;
            let format = Format::H264 { width, height, sps: sps.pop().unwrap_or_default(), pps: pps.pop().unwrap_or_default() };
            Some((format, plain, prefix, head))
        }
        b"hvc1" | b"hev1" => {
            let d = find(inner, b"hvcC")?;
            let (mut at, mut sets) = (23, [None, None, None]);
            let mut plain = kind == b"hvc1";
            for _ in 0..*d.get(22)? {
                let (kind, count) = (*d.get(at)? & 63, be16(d, at + 1)? as usize);
                at += 3;
                let mut found = parts(d, &mut at, count)?;
                if let Some(slot) = sets.get_mut((kind as usize).wrapping_sub(32)) {
                    plain &= count == 1 && slot.is_none();
                    *slot = found.pop();
                }
            }
            let prefix = (*d.get(21)? & 3) as usize + 1;
            let [vps, sps, pps] = sets;
            // Finer colours than 8 bits are described in a way the writer does not know.
            plain &= prefix == 4 && sps.as_ref().is_some_and(|s| s.len() > 15 && s[3] & 31 == 1);
            Some((Format::Hevc { width, height, vps: vps?, sps: sps?, pps: pps? }, plain, prefix, head))
        }
        _ => None,
    }
}

/// Decoder description, rate, channels and bits per second.
fn sound_format((kind, body): &(Vec<u8>, Vec<u8>)) -> Option<(Vec<u8>, u32, u32, u32)> {
    if &kind[..] != b"mp4a" {
        return None;
    }
    // Apple's older form of the entry is longer.
    let inner = body.get(if be16(body, 8)? == 1 { 44 } else { 28 }..)?;
    let d = find(inner, b"esds")?.get(4..)?;
    let mut at = 0;
    // Tag, then a length of one to four bytes.
    let open = |tag: u8, at: &mut usize| {
        if *d.get(*at)? != tag {
            return None;
        }
        *at += 1;
        let mut len = 0usize;
        for _ in 0..4 {
            let b = *d.get(*at)?;
            *at += 1;
            len = len << 7 | (b & 127) as usize;
            if b < 128 {
                break;
            }
        }
        Some(len)
    };
    open(3, &mut at)?;
    let flags = *d.get(at + 2)?;
    at += 3;
    if flags & 0x80 != 0 {
        at += 2;
    }
    if flags & 0x40 != 0 {
        at += 1 + *d.get(at)? as usize;
    }
    if flags & 0x20 != 0 {
        at += 2;
    }
    open(4, &mut at)?;
    let (what, bitrate) = (*d.get(at)?, be32(d, at + 9)?);
    at += 13;
    let len = open(5, &mut at)?;
    let config = d.get(at..at + len)?.to_vec();
    let bits = |from: usize, n: usize| (from..from + n).try_fold(0u32, |v, i| Some(v << 1 | (*config.get(i / 8)? >> (7 - i % 8) & 1) as u32));
    const RATES: [u32; 13] = [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350];
    let (rate, next) = match bits(5, 4)? {
        15 => (bits(9, 24)?, 33),
        n => (*RATES.get(n as usize)?, 9),
    };
    let channels = bits(next, 4)?;
    // Plain AAC in mono or stereo is what recorders write.
    (what == 0x40 && bits(0, 5)? == 2 && (1..=2).contains(&channels) && (8000..=96000).contains(&rate)).then_some((config, rate, channels, bitrate))
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::mp4::Mp4Writer;
    use crate::ring::Packet;

    const BASE: i64 = 77 * SEC;

    /// 5 seconds, 60 pictures each, a key picture every 2 seconds, sound from 0.5 s on.
    fn write(name: &str) -> (PathBuf, Mp4Writer) {
        let path = std::env::temp_dir().join(format!("vdee-clip-{name}-{}.mp4", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let video = Format::H264 { width: 640, height: 360, sps: vec![0x67, 100, 0, 40, 1], pps: vec![0x68, 1] };
        let mut w = Mp4Writer::create(&path, vec![video, Format::Aac { bitrate: 160_000 }]).unwrap();
        let mut sounds = (0..211i64).map(|i| (BASE + SEC / 2 + i * 1024 * SEC / 48_000, i as u8)).peekable();
        for i in 0..300i64 {
            let t = BASE + i * SEC / 60;
            let data = [&5u32.to_be_bytes()[..], &[0x65, i as u8, (i >> 8) as u8, 7, 7]].concat();
            w.push(&Packet { track: 0, key: i % 120 == 0, pts: t, dts: t, data }).unwrap();
            while let Some((t, n)) = sounds.next_if(|s| s.0 < t + SEC / 60) {
                w.push(&Packet { track: 1, key: true, pts: t, dts: t, data: vec![2, n] }).unwrap();
            }
        }
        (path, w)
    }

    /// The same as an open clip.
    pub fn sample(name: &str) -> Clip {
        let (path, w) = write(name);
        w.finish(BASE + 5 * SEC).2.unwrap();
        let clip = Clip::open(&path).unwrap();
        let _ = std::fs::remove_file(path);
        clip
    }

    fn check(c: &Clip, pictures: usize) {
        assert_eq!((c.width, c.height, c.shuffled, c.plain, c.rate()), (640, 360, false, true, 60));
        assert_eq!(c.items.len(), pictures);
        for (i, item) in c.items.iter().enumerate() {
            assert!((item.time - i as i64 * SEC / 60).abs() < 200, "{i}: {}", item.time);
            assert_eq!(item.key, i % 120 == 0);
        }
        let (mut raw, mut out) = (vec![], vec![]);
        c.picture(120, &mut raw, &mut out).unwrap();
        assert_eq!(out, [&[0, 0, 0, 1, 0x67, 100, 0, 40, 1, 0, 0, 0, 1, 0x68, 1][..], &[0, 0, 0, 1, 0x65, 120, 0, 7, 7]].concat());
        c.picture(121, &mut raw, &mut out).unwrap();
        assert_eq!(out, [0, 0, 0, 1, 0x65, 121, 0, 7, 7]);
        assert_eq!((c.at(-5), c.at(SEC + 100), c.at(99 * SEC)), (0, 60, pictures - 1));
        assert_eq!((c.key_before(0), c.key_before(2 * SEC - 500), c.key_before(2 * SEC + 200)), (0, 0, 120));
        let s = &c.sounds[0];
        assert_eq!((s.rate, s.channels, s.bitrate, &s.config[..]), (48_000, 2, 160_000, &[0x11, 0x90][..]));
        assert!((s.items[0].time - SEC / 2).abs() < SEC / 900, "{}", s.items[0].time);
    }

    #[test]
    fn reads_what_the_writer_wrote_finished_or_cut_off() {
        let (path, w) = write("both");
        // Still being written: only what already reached the drive.
        let live = Clip::open(&path).unwrap();
        check(&live, live.items.len());
        assert!(live.items.len() > 200);
        w.finish(BASE + 5 * SEC).2.unwrap();
        let done = Clip::open(&path).unwrap();
        check(&done, 300);
        assert!((done.length - 5 * SEC).abs() < SEC / 100, "{}", done.length);
        assert_eq!(done.sounds[0].items.len(), 211);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn chapters_are_read_but_not_trusted() {
        let mark = |time: i64, name: &str| Mark { time, name: name.into() };
        let (path, mut w) = write("chapters");
        w.marks = vec![mark(0, "Начало"), mark(SEC, "Marker 2"), mark(3 * SEC + 7, ""), mark(9 * SEC, "Behind the end")];
        w.finish(BASE + 5 * SEC).2.unwrap();
        let clip = Clip::open(&path).unwrap();
        assert_eq!(clip.marks, [mark(0, "Начало"), mark(SEC, "Marker 2"), mark(3 * SEC + 7, "Marker 3")]);
        let d = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        let udta = &d[d.windows(4).position(|w| w == b"udta").unwrap() - 4..];
        assert_eq!(marks(udta, 5 * SEC), clip.marks);
        for (i, x) in (0..udta.len()).flat_map(|i| [0, 1, 10, 200, 255].map(|x| (i, x))) {
            let mut d = udta.to_vec();
            d[i] = x;
            for d in [&d[..], &d[..i], &d[8..]] {
                let m = marks(d, 5 * SEC);
                let fits = |m: &Mark| (0..5 * SEC).contains(&m.time) && !m.name.is_empty();
                assert!(m.len() <= 255 && m.is_sorted_by_key(|m| m.time) && m.iter().all(fits));
            }
        }
    }

    #[test]
    fn nonsense_never_crashes() {
        let (path, w) = write("nonsense");
        let live = std::fs::read(&path).unwrap();
        w.finish(BASE + 5 * SEC).2.unwrap();
        let done = std::fs::read(&path).unwrap();
        let (mut raw, mut out) = (vec![], vec![]);
        let mut x = 1u32;
        let mut next = |n: usize| {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (x >> 8) as usize % n
        };
        for round in 0..1500 {
            let mut d = if round % 2 == 0 { done.clone() } else { live.clone() };
            // Mostly in the index, where it hurts.
            let from = d.windows(4).position(|w| w == b"moov").unwrap();
            for _ in 0..1 + next(4) {
                let at = from + next(if round % 3 == 0 { 700 } else { d.len() - from });
                d[at.min(live.len() - 1)] = [0, 1, 255, 128, next(256) as u8][next(5)];
            }
            if round % 5 == 0 {
                d.truncate(next(d.len()));
            }
            std::fs::write(&path, &d).unwrap();
            if let Ok(c) = Clip::open(&path) {
                for n in [0, c.items.len() / 2, c.items.len() - 1] {
                    let _ = c.picture(n, &mut raw, &mut out);
                    let at = c.block(n, &mut raw).unwrap();
                    assert!(at == c.items[n].at && raw.len() >= c.items[n].size as usize);
                }
                (c.at(SEC), c.key_before(SEC), c.rate(), c.bitrate());
                let mut p = crate::edit::Project::default();
                p.add(std::sync::Arc::new(c));
                assert!(p.length() > 0);
                p.find(p.length() / 2);
            }
        }
        std::fs::remove_file(&path).unwrap();
    }
}
