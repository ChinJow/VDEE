//! Instant replay buffer: finished packets in memory, or in one fixed temp file that is written in circles.
//! It can never grow past its limit, whatever happens.

use std::collections::VecDeque;
use std::fs::File;
use std::io;
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::path::Path;
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_TEMPORARY, FILE_FLAG_DELETE_ON_CLOSE};

/// Time unit used everywhere in the recorder: 100 ns, on the system performance clock.
pub const SEC: i64 = 10_000_000;

pub struct Packet {
    /// 0 is video, 1.. are sound tracks.
    pub track: u8,
    pub key: bool,
    pub pts: i64,
    pub dts: i64,
    pub data: Vec<u8>,
}

impl Packet {
    /// A clip can start here.
    fn starts_clip(&self) -> bool {
        self.track == 0 && self.key
    }
}

struct Slot {
    /// With a temp file, its data is empty here and lies at `off` in the file.
    packet: Packet,
    off: usize,
    len: usize,
}

pub struct Ring {
    /// `None`: everything stays in memory.
    file: Option<File>,
    /// Most bytes it may hold; the file has this size from the start.
    cap: usize,
    /// Where the file is written next.
    head: usize,
    /// Bytes in all slots.
    used: usize,
    keep: i64,
    slots: VecDeque<Slot>,
}

impl Ring {
    /// `disk`: path of the temp file, or `None` to stay in memory.
    pub fn new(cap: usize, seconds: u32, disk: Option<&Path>) -> io::Result<Ring> {
        let file = match disk {
            None => None,
            Some(path) => {
                let f = File::options()
                    .read(true)
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .share_mode(0)
                    .attributes(FILE_ATTRIBUTE_TEMPORARY.0)
                    // Windows removes the file even if we crash.
                    .custom_flags(FILE_FLAG_DELETE_ON_CLOSE.0)
                    .open(path)?;
                f.set_len(cap as u64)?;
                Some(f)
            }
        };
        Ok(Ring { file, cap, head: 0, used: 0, keep: seconds as i64 * SEC, slots: VecDeque::new() })
    }

    pub fn push(&mut self, mut p: Packet) -> io::Result<()> {
        let len = p.data.len();
        if len > self.cap {
            return Ok(());
        }
        if self.file.is_none() {
            self.drop_while(|r, _| r.used + len > r.cap);
        } else {
            if self.head + len > self.cap {
                // No room before the end: whatever still lives there is the oldest data.
                self.drop_while(|r, s| s.off >= r.head);
                self.head = 0;
            }
            self.drop_while(|r, s| s.off < r.head + len && s.off + s.len > r.head);
        }
        let off = self.head;
        if let Some(f) = &self.file {
            write_at(f, &p.data, off as u64)?;
            p.data = Vec::new();
            self.head += len;
        }
        if p.starts_clip() {
            // Everything before the last start that still covers the wanted length is too old.
            let cut = self.start(p.pts).unwrap_or(0);
            self.used -= self.slots.drain(..cut).map(|s| s.len).sum::<usize>();
        }
        self.used += len;
        self.slots.push_back(Slot { packet: p, off, len });
        Ok(())
    }

    fn drop_while(&mut self, unwanted: impl Fn(&Ring, &Slot) -> bool) {
        while self.slots.front().is_some_and(|s| unwanted(self, s)) {
            self.used -= self.slots.pop_front().map_or(0, |s| s.len);
        }
    }

    /// The last start of a clip that covers the `keep` seconds before `now`.
    fn start(&self, now: i64) -> Option<usize> {
        self.slots.iter().rposition(|s| s.packet.starts_clip() && s.packet.pts <= now - self.keep)
    }

    /// Size of everything stored; 0 while there is no picture a clip could start with.
    pub fn bytes(&self) -> u64 {
        if self.slots.iter().any(|s| s.packet.starts_clip()) { self.used as u64 } else { 0 }
    }

    /// Hands out the stored packets covering the last `keep` seconds before `now`, oldest first,
    /// starting on a key picture.
    pub fn replay(&self, now: i64, mut each: impl FnMut(&Packet) -> io::Result<()>) -> io::Result<()> {
        let start = self.start(now).or_else(|| self.slots.iter().position(|s| s.packet.starts_clip()));
        for s in self.slots.range(start.unwrap_or(self.slots.len())..) {
            match &self.file {
                None => each(&s.packet)?,
                Some(f) => {
                    let mut data = vec![0; s.len];
                    read_at(f, &mut data, s.off as u64)?;
                    each(&Packet { data, ..s.packet })?;
                }
            }
        }
        Ok(())
    }
}

fn write_at(f: &File, mut buf: &[u8], mut off: u64) -> io::Result<()> {
    while !buf.is_empty() {
        let n = f.seek_write(buf, off)?;
        if n == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        buf = &buf[n..];
        off += n as u64;
    }
    Ok(())
}

fn read_at(f: &File, mut buf: &mut [u8], mut off: u64) -> io::Result<()> {
    while !buf.is_empty() {
        let n = f.seek_read(buf, off)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        buf = &mut buf[n..];
        off += n as u64;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 10 pictures a second, a key picture every second, contents derived from the index.
    fn fill(ring: &mut Ring, frames: i64) {
        for i in 0..frames {
            let len = 50 + (i as usize * 37) % 400;
            let t = i * SEC / 10;
            ring.push(Packet { track: 0, key: i % 10 == 0, pts: t, dts: t, data: vec![i as u8; len] }).unwrap();
            ring.push(Packet { track: 1, key: true, pts: t, dts: t, data: vec![!(i as u8); 30] }).unwrap();
            assert!(ring.used == ring.slots.iter().map(|s| s.len).sum() && ring.used <= ring.cap);
        }
    }

    fn check(ring: &Ring, frames: i64, want_first: i64) {
        let mut next = None;
        ring.replay((frames - 1) * SEC / 10, |p| {
            let i = p.pts * 10 / SEC;
            if p.track == 0 {
                assert_eq!(i, next.unwrap_or(want_first), "pictures must be continuous");
                assert!(next.is_some() || p.key, "must start on a key picture");
                next = Some(i + 1);
                assert!(p.data.iter().all(|&b| b == i as u8), "picture {i} was overwritten");
            } else {
                assert!(p.data.iter().all(|&b| b == !(i as u8)), "sound {i} was overwritten");
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(next, Some(frames));
    }

    #[test]
    fn keeps_only_the_wanted_seconds() {
        let mut r = Ring::new(1 << 20, 5, None).unwrap();
        fill(&mut r, 205); // newest = 20.4 s, so the clip starts at the key picture at 15 s
        check(&r, 205, 150);
    }

    #[test]
    fn a_full_ring_gives_up_the_oldest_without_corruption() {
        let path = std::env::temp_dir().join(format!("vdee-ring-test-{}", std::process::id()));
        for disk in [None, Some(path.as_path())] {
            let mut r = Ring::new(9000, 60, disk).unwrap();
            fill(&mut r, 503);
            let mut first = None;
            r.replay(503 * SEC / 10, |p| {
                first.get_or_insert(p.pts * 10 / SEC);
                Ok(())
            })
            .unwrap();
            check(&r, 503, first.unwrap());
            assert!(first.unwrap() > 450);
            // On the drive it is one file of fixed size, and nothing stays in memory.
            assert_eq!(r.file.as_ref().map(|f| f.metadata().unwrap().len()), disk.map(|_| 9000));
            assert!(r.slots.iter().all(|s| s.packet.data.is_empty() == disk.is_some()));
        }
        assert!(!path.exists());
    }
}
