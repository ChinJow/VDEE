//! MP4 writer that survives a crash and writes every byte once.
//!
//! While recording, the file is a fragmented MP4: whatever has been written so far plays.
//! `finish` appends a normal index and turns the 16-byte placeholder near the start into the header of
//! one big data box around all fragments, so the end result is an ordinary MP4 every player accepts.

use crate::ring::{Packet, SEC};
use std::fs::File;
use std::io::{self, Seek, SeekFrom, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use windows::Win32::Storage::FileSystem::FILE_SHARE_READ;

const VIDEO_SCALE: u32 = 90_000;
pub const AUDIO_RATE: u32 = 48_000;
/// Data is handed to the drive in blocks of about this length.
const FRAGMENT: i64 = 2 * SEC;

#[derive(Clone, PartialEq, Debug)]
pub enum Format {
    H264 { width: u32, height: u32, sps: Vec<u8>, pps: Vec<u8> },
    Hevc { width: u32, height: u32, vps: Vec<u8>, sps: Vec<u8>, pps: Vec<u8> },
    Aac { bitrate: u32 },
}

impl Format {
    fn scale(&self) -> u32 {
        if let Format::Aac { .. } = self { AUDIO_RATE } else { VIDEO_SCALE }
    }
}

/// A moment worth finding again: a chapter of the finished file.
#[derive(Clone, PartialEq, Debug)]
pub struct Mark {
    /// 100 ns from the start of the video.
    pub time: i64,
    pub name: String,
}

#[derive(Clone, Copy)]
struct Sample {
    size: u32,
    dur: u32,
    /// Shown this much later than decoded.
    late: u32,
    key: bool,
}

struct Track {
    format: Format,
    samples: Vec<Sample>,
    /// (file offset, samples in it)
    chunks: Vec<(u64, u32)>,
    /// Samples not yet on the drive. The last one waits for the next packet to know its length.
    waiting: Vec<Sample>,
    data: Vec<u8>,
    /// Decode time of the last waiting sample, in track units.
    last_dts: i64,
    /// Decode time of the first waiting sample.
    frag_start: i64,
    /// Decode time of the very first sample: slightly negative for reordered pictures,
    /// positive when the sound came up after the picture.
    start: i64,
}

pub struct Mp4Writer {
    file: File,
    pos: u64,
    placeholder: u64,
    tracks: Vec<Track>,
    /// Time of the first picture; everything is relative to it.
    pub zero: Option<i64>,
    /// Time that was left out before the packets that come now. What is pushed is so much earlier in the file.
    pub cut: i64,
    /// In order.
    // ponytail: they get into the file at the end, so a power cut costs them. A box after every block could save them.
    pub marks: Vec<Mark>,
    last_flush: i64,
    sequence: u32,
    /// Not even a power cut may cost the video. The drive takes its time for that.
    pub sure: bool,
}

impl Mp4Writer {
    /// The first format must be the video one.
    pub fn create(path: &Path, formats: Vec<Format>) -> io::Result<Mp4Writer> {
        let mut head = Vec::new();
        bx(&mut head, b"ftyp", |b| b.extend(b"isom\0\0\x02\0isomiso2iso6mp41"));
        let placeholder = head.len() as u64;
        bx(&mut head, b"free", |b| b.extend([0; 8]));
        let tracks: Vec<Track> = formats
            .into_iter()
            .map(|format| Track {
                format,
                samples: vec![],
                chunks: vec![],
                waiting: vec![],
                data: vec![],
                last_dts: 0,
                frag_start: 0,
                start: 0,
            })
            .collect();
        moov(&mut head, &tracks, &[], true);
        // Others may read along, but not delete or change it.
        let mut file = File::options().write(true).create_new(true).share_mode(FILE_SHARE_READ.0).open(path)?;
        file.write_all(&head)?;
        Ok(Mp4Writer { file, pos: head.len() as u64, placeholder, tracks, zero: None, cut: 0, marks: vec![], last_flush: 0, sequence: 0, sure: true })
    }

    /// Returns true when a block was written to the drive.
    pub fn push(&mut self, p: &Packet) -> io::Result<bool> {
        let (pts, dts) = (p.pts - self.cut, p.dts - self.cut);
        let zero = match self.zero {
            Some(z) => z,
            None if p.track == 0 && p.key => {
                self.zero = Some(pts);
                self.last_flush = pts;
                pts
            }
            None => return Ok(false),
        };
        let t = &mut self.tracks[p.track as usize];
        let first = t.waiting.is_empty() && t.samples.is_empty();
        // Sound starts on the block closest to the first picture (at most 11 ms off).
        if p.track > 0 && first && pts < zero - 106_667 {
            return Ok(false);
        }
        let scale = t.format.scale() as i128;
        let units = |time: i64| ((time - zero) as i128 * scale).div_euclid(SEC as i128) as i64;
        let (dts, shown) = (units(dts), units(pts));
        if let Some(prev) = t.waiting.last_mut() {
            // Never let time stand still or run backwards.
            let dts = dts.max(t.last_dts + 1);
            prev.dur = (dts - t.last_dts).min(u32::MAX as i64) as u32;
            t.last_dts = dts;
        } else {
            t.last_dts = dts;
            t.frag_start = dts;
            if first {
                t.start = dts;
            }
        }
        let late = (shown - t.last_dts).max(0) as u32;
        t.waiting.push(Sample { size: p.data.len() as u32, dur: 0, late, key: p.key });
        t.data.extend_from_slice(&p.data);
        if pts - self.last_flush >= FRAGMENT {
            self.last_flush = pts;
            self.flush(false)?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Writes one fragment. Unless `all`, the newest sample of each track stays behind.
    pub fn flush(&mut self, all: bool) -> io::Result<()> {
        struct Run {
            track: usize,
            count: usize,
            bytes: usize,
        }
        let runs: Vec<Run> = self
            .tracks
            .iter()
            .enumerate()
            .filter_map(|(track, t)| {
                let count = if all { t.waiting.len() } else { t.waiting.len().saturating_sub(1) };
                let bytes = t.waiting[..count].iter().map(|s| s.size as usize).sum();
                (count > 0).then_some(Run { track, count, bytes })
            })
            .collect();
        if runs.is_empty() {
            return Ok(());
        }
        self.sequence += 1;
        let mut out = Vec::new();
        let mut patches = Vec::new();
        bx(&mut out, b"moof", |b| {
            full(b, b"mfhd", 0, 0, |b| b.extend(self.sequence.to_be_bytes()));
            for r in &runs {
                let t = &self.tracks[r.track];
                bx(b, b"traf", |b| {
                    full(b, b"tfhd", 0, 0x020000, |b| u32s(b, &[r.track as u32 + 1]));
                    full(b, b"tfdt", 1, 0, |b| b.extend(((t.frag_start - t.start.min(0)).max(0) as u64).to_be_bytes()));
                    full(b, b"trun", 0, 0x000F01, |b| {
                        u32s(b, &[r.count as u32]);
                        patches.push(b.len());
                        u32s(b, &[0]);
                        for s in &t.waiting[..r.count] {
                            let flags = if s.key { 0x0200_0000 } else { 0x0101_0000 };
                            u32s(b, &[s.dur, s.size, flags, s.late]);
                        }
                    });
                });
            }
        });
        // `bx` builds in place, so the recorded positions are positions in `out`.
        let mut data_off = out.len() + 8;
        for (p, r) in patches.iter().zip(&runs) {
            out[*p..*p + 4].copy_from_slice(&(data_off as u32).to_be_bytes());
            data_off += r.bytes;
        }
        let total: usize = runs.iter().map(|r| r.bytes).sum();
        u32s(&mut out, &[total as u32 + 8]);
        out.extend(b"mdat");
        let data = runs.iter().map(|r| &self.tracks[r.track].data[..r.bytes]);
        let mut at = self.pos + out.len() as u64;
        append(&mut self.file, &mut self.pos, std::iter::once(&out[..]).chain(data))?;
        // Only what really is in the file may get into its index.
        for r in &runs {
            let t = &mut self.tracks[r.track];
            t.chunks.push((at, r.count as u32));
            at += r.bytes as u64;
            t.data.drain(..r.bytes);
            t.frag_start += t.waiting[..r.count].iter().map(|s| s.dur as i64).sum::<i64>();
            t.samples.extend(t.waiting.drain(..r.count));
        }
        Ok(())
    }

    /// `end`: when the recording stopped, less all that was cut. Returns length in 100 ns, file size, and what went
    /// wrong. Even then the file plays, up to the last block that could be written.
    pub fn finish(mut self, end: i64) -> (i64, u64, io::Result<()>) {
        let done = self.complete(end);
        let length = self.tracks[0].samples.iter().map(|s| s.dur as i64).sum::<i64>();
        (length * SEC / VIDEO_SCALE as i64, self.pos, done)
    }

    fn complete(&mut self, end: i64) -> io::Result<()> {
        let Some(zero) = self.zero else {
            return Err(io::Error::other("nothing was recorded"));
        };
        for t in &mut self.tracks {
            let scale = t.format.scale() as i128;
            let end = ((end - zero) as i128 * scale / SEC as i128) as i64;
            if let Some(s) = t.waiting.last_mut() {
                let normal = if scale == AUDIO_RATE as i128 { 1024 } else { VIDEO_SCALE as i64 / 60 };
                s.dur = if scale == AUDIO_RATE as i128 {
                    normal as u32
                } else {
                    (end - t.last_dts - s.late as i64).max(normal).min(u32::MAX as i64) as u32
                };
            }
        }
        self.flush(true)?;
        let fragments_end = self.pos;
        let mut out = Vec::new();
        moov(&mut out, &self.tracks, &self.marks, false);
        append(&mut self.file, &mut self.pos, std::iter::once(&out[..]))?;
        if self.sure {
            self.file.sync_data()?; // the index has to be there before the header relies on it
        }
        // From here the file has its full index; now hide the fragments inside one data box.
        let mut header = Vec::with_capacity(16);
        header.extend(1u32.to_be_bytes());
        header.extend(b"mdat");
        header.extend((fragments_end - self.placeholder).to_be_bytes());
        self.file.seek(SeekFrom::Start(self.placeholder))?;
        self.file.write_all(&header)
    }
}

/// Adds to the end of the file, which is at `pos`: all of it, or on an error nothing.
fn append<'a>(file: &mut File, pos: &mut u64, mut parts: impl Iterator<Item = &'a [u8]> + Clone) -> io::Result<()> {
    let length: usize = parts.clone().map(<[u8]>::len).sum();
    if let Err(e) = parts.try_for_each(|p| file.write_all(p)) {
        let _ = file.set_len(*pos);
        let _ = file.seek(SeekFrom::Start(*pos));
        return Err(e);
    }
    *pos += length as u64;
    Ok(())
}

// ---- boxes ----

fn bx(out: &mut Vec<u8>, kind: &[u8; 4], body: impl FnOnce(&mut Vec<u8>)) {
    let start = out.len();
    out.extend([0; 4]);
    out.extend(kind);
    body(out);
    let len = (out.len() - start) as u32;
    out[start..start + 4].copy_from_slice(&len.to_be_bytes());
}

fn full(out: &mut Vec<u8>, kind: &[u8; 4], version: u8, flags: u32, body: impl FnOnce(&mut Vec<u8>)) {
    bx(out, kind, |b| {
        b.extend(((version as u32) << 24 | flags).to_be_bytes());
        body(b);
    });
}

fn u32s(out: &mut Vec<u8>, v: &[u32]) {
    for x in v {
        out.extend(x.to_be_bytes());
    }
}

fn u16s(out: &mut Vec<u8>, v: &[u16]) {
    for x in v {
        out.extend(x.to_be_bytes());
    }
}

const MATRIX: [u32; 9] = [0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x4000_0000];
const MOVIE_SCALE: u64 = 1000;

/// `live`: the short index at the start of a file that is still being written.
fn moov(out: &mut Vec<u8>, tracks: &[Track], marks: &[Mark], live: bool) {
    let length = |t: &Track| t.samples.iter().map(|s| s.dur as u64).sum::<u64>();
    let movie_length = |t: &Track| (length(t) * MOVIE_SCALE / t.format.scale() as u64) as u32;
    let longest = tracks.iter().map(movie_length).max().unwrap_or(0);
    bx(out, b"moov", |b| {
        full(b, b"mvhd", 0, 0, |b| {
            u32s(b, &[0, 0, MOVIE_SCALE as u32, longest, 0x10000, 0x0100_0000, 0, 0]);
            u32s(b, &MATRIX);
            u32s(b, &[0, 0, 0, 0, 0, 0, tracks.len() as u32 + 1]);
        });
        for (i, t) in tracks.iter().enumerate() {
            let (width, height) = match t.format {
                Format::H264 { width, height, .. } | Format::Hevc { width, height, .. } => (width, height),
                Format::Aac { .. } => (0, 0),
            };
            let sound = width == 0;
            bx(b, b"trak", |b| {
                full(b, b"tkhd", 0, 7, |b| {
                    u32s(b, &[0, 0, i as u32 + 1, 0, movie_length(t), 0, 0]);
                    u16s(b, &[0, sound as u16, if sound { 0x100 } else { 0 }, 0]);
                    u32s(b, &MATRIX);
                    u32s(b, &[width << 16, height << 16]);
                });
                let skip = if sound { 0 } else { t.samples.first().map_or(0, |s| s.late) };
                let wait = if sound { t.start.max(0) as u64 * MOVIE_SCALE / t.format.scale() as u64 } else { 0 };
                if !live && (skip > 0 || wait > 0) {
                    bx(b, b"edts", |b| {
                        full(b, b"elst", 0, 0, |b| {
                            u32s(b, &[1 + (wait > 0) as u32]);
                            if wait > 0 {
                                u32s(b, &[wait as u32, u32::MAX, 0x10000]);
                            }
                            u32s(b, &[movie_length(t), skip, 0x10000]);
                        })
                    });
                }
                bx(b, b"mdia", |b| {
                    // Version 1: hours of video overflow 32 bits.
                    full(b, b"mdhd", 1, 0, |b| {
                        b.extend([0; 16]);
                        u32s(b, &[t.format.scale()]);
                        b.extend(length(t).to_be_bytes());
                        u16s(b, &[0x55C4, 0]);
                    });
                    full(b, b"hdlr", 0, 0, |b| {
                        b.extend([0; 4]);
                        b.extend(if sound { b"soun" } else { b"vide" });
                        b.extend([0; 12]);
                        b.extend(b"VDEE\0");
                    });
                    bx(b, b"minf", |b| {
                        if sound {
                            full(b, b"smhd", 0, 0, |b| b.extend([0; 4]));
                        } else {
                            full(b, b"vmhd", 0, 1, |b| b.extend([0; 8]));
                        }
                        bx(b, b"dinf", |b| {
                            full(b, b"dref", 0, 0, |b| {
                                u32s(b, &[1]);
                                full(b, b"url ", 0, 1, |_| {});
                            })
                        });
                        sample_table(b, t);
                    });
                });
            });
        }
        if live {
            bx(b, b"mvex", |b| {
                for i in 0..tracks.len() {
                    full(b, b"trex", 0, 0, |b| u32s(b, &[i as u32 + 1, 1, 0, 0, 0]));
                }
            });
        }
        if !marks.is_empty() {
            // Nero's list of chapters. VLC, mpv and ffmpeg read it.
            bx(b, b"udta", |b| {
                full(b, b"chpl", 1, 0, |b| {
                    let marks = &marks[..marks.len().min(255)]; // more do not fit
                    b.extend([0, 0, 0, 0, marks.len() as u8]);
                    for m in marks {
                        let name = &m.name[..m.name.floor_char_boundary(255)];
                        b.extend(m.time.to_be_bytes());
                        b.push(name.len() as u8);
                        b.extend(name.bytes());
                    }
                });
            });
        }
    });
}

/// Run-length encodes `values` as (count, value) pairs.
fn runs(out: &mut Vec<u8>, values: impl Iterator<Item = u32>) {
    let at = out.len();
    out.extend([0; 4]);
    let mut entries = 0u32;
    let mut current: Option<(u32, u32)> = None;
    for v in values {
        match &mut current {
            Some((n, x)) if *x == v => *n += 1,
            _ => {
                if let Some((n, x)) = current.replace((1, v)) {
                    u32s(out, &[n, x]);
                    entries += 1;
                }
            }
        }
    }
    if let Some((n, x)) = current {
        u32s(out, &[n, x]);
        entries += 1;
    }
    out[at..at + 4].copy_from_slice(&entries.to_be_bytes());
}

fn sample_table(b: &mut Vec<u8>, t: &Track) {
    bx(b, b"stbl", |b| {
        full(b, b"stsd", 0, 0, |b| {
            u32s(b, &[1]);
            sample_entry(b, &t.format);
        });
        full(b, b"stts", 0, 0, |b| runs(b, t.samples.iter().map(|s| s.dur)));
        if t.samples.iter().any(|s| s.late > 0) {
            full(b, b"ctts", 0, 0, |b| runs(b, t.samples.iter().map(|s| s.late)));
        }
        if !matches!(t.format, Format::Aac { .. }) {
            full(b, b"stss", 0, 0, |b| {
                let keys: Vec<u32> = (1..).zip(&t.samples).filter(|(_, s)| s.key).map(|(i, _)| i).collect();
                u32s(b, &[keys.len() as u32]);
                u32s(b, &keys);
            });
        }
        full(b, b"stsc", 0, 0, |b| {
            let mut last = 0;
            let mut entries = Vec::new();
            for (i, c) in (1..).zip(&t.chunks) {
                if c.1 != last {
                    entries.push([i, c.1, 1]);
                    last = c.1;
                }
            }
            u32s(b, &[entries.len() as u32]);
            entries.iter().for_each(|e| u32s(b, e));
        });
        full(b, b"stsz", 0, 0, |b| {
            u32s(b, &[0, t.samples.len() as u32]);
            t.samples.iter().for_each(|s| u32s(b, &[s.size]));
        });
        if t.chunks.last().is_some_and(|c| c.0 > u32::MAX as u64) {
            full(b, b"co64", 0, 0, |b| {
                u32s(b, &[t.chunks.len() as u32]);
                t.chunks.iter().for_each(|c| b.extend(c.0.to_be_bytes()));
            });
        } else {
            full(b, b"stco", 0, 0, |b| {
                u32s(b, &[t.chunks.len() as u32]);
                t.chunks.iter().for_each(|c| u32s(b, &[c.0 as u32]));
            });
        }
    });
}

fn sample_entry(b: &mut Vec<u8>, format: &Format) {
    let picture = |b: &mut Vec<u8>, w: u32, h: u32| {
        b.extend([0, 0, 0, 0, 0, 0, 0, 1]);
        b.extend([0; 16]);
        u16s(b, &[w as u16, h as u16]);
        u32s(b, &[0x48_0000, 0x48_0000, 0]);
        u16s(b, &[1]);
        b.extend([0; 32]);
        u16s(b, &[24, 0xFFFF]);
    };
    let colour = |b: &mut Vec<u8>| {
        // BT.709, limited range: the same as every HD video.
        bx(b, b"colr", |b| {
            b.extend(b"nclx");
            u16s(b, &[1, 1, 1]);
            b.push(0);
        })
    };
    match format {
        Format::H264 { width, height, sps, pps } => bx(b, b"avc1", |b| {
            picture(b, *width, *height);
            bx(b, b"avcC", |b| {
                b.extend([1, sps[1], sps[2], sps[3], 0xFF, 0xE1]);
                u16s(b, &[sps.len() as u16]);
                b.extend(sps);
                b.push(1);
                u16s(b, &[pps.len() as u16]);
                b.extend(pps);
                if sps[1] >= 100 {
                    b.extend([0xFD, 0xF8, 0xF8, 0]);
                }
            });
            colour(b);
        }),
        Format::Hevc { width, height, vps, sps, pps } => bx(b, b"hvc1", |b| {
            picture(b, *width, *height);
            bx(b, b"hvcC", |b| {
                // Profile, tier and level sit in the 12 bytes after the first 3 of the SPS.
                let raw = unescape(sps);
                b.push(1);
                b.extend(&raw[3..15]);
                b.extend([0xF0, 0, 0xFC, 0xFD, 0xF8, 0xF8, 0, 0, 0x0F, 3]);
                for (kind, nal) in [(32u8, vps), (33, sps), (34, pps)] {
                    b.push(0x80 | kind);
                    u16s(b, &[1, nal.len() as u16]);
                    b.extend(nal);
                }
            });
            colour(b);
        }),
        Format::Aac { bitrate } => bx(b, b"mp4a", |b| {
            b.extend([0, 0, 0, 0, 0, 0, 0, 1]);
            b.extend([0; 8]);
            u16s(b, &[2, 16, 0, 0]);
            u32s(b, &[AUDIO_RATE << 16]);
            full(b, b"esds", 0, 0, |b| {
                b.extend([3, 25, 0, 0, 0, 4, 17, 0x40, 0x15, 0, 0, 0]);
                u32s(b, &[*bitrate, *bitrate]);
                // AAC-LC, 48 kHz, stereo.
                b.extend([5, 2, 0x11, 0x90, 6, 1, 2]);
            });
        }),
    }
}

/// Removes the 03 bytes H.265 inserts after two zeros.
fn unescape(nal: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nal.len());
    let mut zeros = 0;
    for &b in nal {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        out.push(b);
    }
    out
}

/// Splits encoder output (start codes) into its parts. `last` tells from the first byte of a part that none follows.
pub fn nals(data: &[u8], last: impl Fn(u8) -> bool) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i + 2] > 1 {
            i += 3;
        } else if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            starts.push(i);
            i += 3;
            if data.get(i).is_some_and(|&first| last(first)) {
                break;
            }
        } else {
            i += 1;
        }
    }
    let mut out = Vec::with_capacity(starts.len());
    for (n, &s) in starts.iter().enumerate() {
        let mut end = starts.get(n + 1).copied().unwrap_or(data.len());
        while end > s + 3 && data[end - 1] == 0 {
            end -= 1;
        }
        out.push(&data[s + 3..end]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_start_codes() {
        let d = [0, 0, 0, 1, 0x67, 9, 0, 0, 1, 0x68, 7, 0, 0, 0, 1, 0x65, 0, 0, 3, 1];
        assert_eq!(nals(&d, |_| false), vec![&[0x67u8, 9][..], &[0x68, 7], &[0x65, 0, 0, 3, 1]]);
        assert_eq!(nals(&d, |first| first == 0x68), vec![&[0x67u8, 9][..], &d[9..]]);
    }

    fn boxes(d: &[u8]) -> Vec<(String, usize, usize)> {
        let (mut at, mut out) = (0, vec![]);
        while at < d.len() {
            let mut len = u32::from_be_bytes(d[at..at + 4].try_into().unwrap()) as usize;
            if len == 1 {
                len = u64::from_be_bytes(d[at + 8..at + 16].try_into().unwrap()) as usize;
            }
            out.push((String::from_utf8_lossy(&d[at + 4..at + 8]).into(), at, len));
            at += len;
        }
        assert_eq!(at, d.len(), "boxes must cover the file exactly");
        out
    }

    #[test]
    fn unfinished_file_is_fragmented_and_finished_file_is_plain() {
        let path = std::env::temp_dir().join(format!("vdee-mp4-test-{}.mp4", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let video = Format::H264 { width: 64, height: 64, sps: vec![0x67, 100, 0, 40, 1], pps: vec![0x68, 1] };
        let mut w = Mp4Writer::create(&path, vec![video, Format::Aac { bitrate: 160_000 }]).unwrap();
        let base = 77 * SEC;
        for i in 0..300i64 {
            let t = base + i * SEC / 60;
            w.push(&Packet { track: 0, key: i % 120 == 0, pts: t, dts: t, data: vec![1; 100] }).unwrap();
            w.push(&Packet { track: 1, key: true, pts: t, dts: t, data: vec![2; 10] }).unwrap();
        }
        let names = |d: &[u8]| boxes(d).iter().map(|b| b.0.clone()).collect::<Vec<_>>();
        let live = std::fs::read(&path).unwrap();
        assert_eq!(names(&live), ["ftyp", "free", "moov", "moof", "mdat", "moof", "mdat"]);

        let (length, size, done) = w.finish(base + 5 * SEC);
        done.unwrap();
        assert!((length - 5 * SEC).abs() < SEC / 100, "{length}");
        let done = std::fs::read(&path).unwrap();
        assert_eq!(names(&done), ["ftyp", "mdat", "moov"]);
        assert_eq!(size, done.len() as u64);
        assert!(done.windows(4).any(|w| w == b"stss"));
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_failed_write_leaves_what_was_there_playable() {
        let path = std::env::temp_dir().join(format!("vdee-mp4-fail-{}.mp4", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let video = Format::H264 { width: 64, height: 64, sps: vec![0x67, 100, 0, 40, 1], pps: vec![0x68, 1] };
        let mut w = Mp4Writer::create(&path, vec![video]).unwrap();
        let push = |w: &mut Mp4Writer, i: i64| w.push(&Packet { track: 0, key: i % 60 == 0, pts: i * SEC / 60, dts: i * SEC / 60, data: vec![1; 100] });
        (0..200).for_each(|i| assert!(push(&mut w, i).is_ok()));
        let before = std::fs::read(&path).unwrap();
        w.file = File::open(&path).unwrap(); // from now on nothing can be written
        assert!((200..400).any(|i| push(&mut w, i).is_err()));
        let (length, size, done) = w.finish(8 * SEC);
        assert!(done.is_err());
        assert!(length > SEC && length < 4 * SEC, "{length}");
        assert_eq!((size, &before), (before.len() as u64, &std::fs::read(&path).unwrap()));
        boxes(&before);
        std::fs::remove_file(&path).unwrap();
    }
}
