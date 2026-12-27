//! Moving pictures that lie on the video: a camera or a video file. Windows reads and decodes them on the graphics
//! card, on a thread of their own; the newest picture waits in a texture for whoever draws.

use crate::engine::spawn;
use crate::ring::SEC;
use crate::stage;
use crate::video::{now, picture_of};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::*};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex, Weak};
use std::thread::{Thread, park_timeout};
use std::time::Duration;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::core::{Error, GUID, HSTRING, Interface, PWSTR, Result};

const PICTURES: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

/// Things that several may use at the same time, such as a camera. They end with their last user.
pub struct Shelf<T>(Mutex<Vec<(usize, String, Weak<T>)>>);

impl<T> Shelf<T> {
    pub const fn new() -> Shelf<T> {
        Shelf(Mutex::new(vec![]))
    }

    /// The one with this name in this place, made by `make` if there is none. `place`: the graphics device, for example.
    pub fn get(&self, place: usize, name: &str, make: impl FnOnce() -> Result<T>) -> Result<Arc<T>> {
        let mut all = self.0.lock().unwrap();
        all.retain(|o| o.2.strong_count() > 0);
        if let Some(known) = all.iter().find(|o| o.0 == place && o.1 == name).and_then(|o| o.2.upgrade()) {
            return Ok(known);
        }
        let new = Arc::new(make()?);
        all.push((place, name.into(), Arc::downgrade(&new)));
        Ok(new)
    }

    pub fn clear(&self) {
        self.0.lock().unwrap().clear();
    }
}

/// How large the largest camera of all scenes is, in thousandths of the shorter side of the video. One camera serves them all.
pub static LARGEST: AtomicU32 = AtomicU32::new(0);

pub struct Reel {
    shared: Arc<Shared>,
    thread: Thread,
}

#[derive(Default)]
struct Shared {
    /// Nothing before the first picture, and while a camera is unplugged.
    texture: Mutex<Option<ID3D11Texture2D>>,
    /// Of its pictures.
    size: Mutex<(u32, u32)>,
    version: AtomicU32,
    end: AtomicBool,
}

impl Reel {
    /// Opens a camera by its address (the first one, if that is empty) or, over and over, a video file. Whoever wants
    /// the same one on the same graphics device gets the same reel: another scene need not start the camera anew, and
    /// most cameras only serve one at a time.
    /// `device` must be told that several threads use it. `wide`: wider pictures would be for nothing.
    pub fn open(device: &ID3D11Device, what: &str, film: bool, wide: u32) -> Result<Arc<Reel>> {
        static OPEN: Shelf<Reel> = Shelf::new();
        // The first camera is the same one whether it is asked for by its address or not.
        let first = if film || !what.is_empty() { None } else { cameras().into_iter().next() };
        let name = first.as_ref().map_or(what, |c| &c.1);
        OPEN.get(device.as_raw() as usize, name, || Reel::new(device, what, film, wide))
    }

    fn new(device: &ID3D11Device, what: &str, film: bool, wide: u32) -> Result<Reel> {
        // Most cameras have this shape. It counts until they say so themselves.
        let shared = Arc::new(Shared { size: Mutex::new((16, 9)), ..Shared::default() });
        let (device, name) = (device.clone(), what.to_string());
        let (tell, opened) = channel();
        let theirs = shared.clone();
        let thread = spawn("reel", move || {
            let mut tell = Some(tell);
            while !theirs.end.load(Relaxed) {
                let done = reader(&device, &name, film, wide).and_then(|r| {
                    *theirs.size.lock().unwrap() = visible(&r)?;
                    if let Some(tell) = tell.take() {
                        let _ = tell.send(Ok(()));
                    }
                    run(&r, &device, film, &theirs)
                });
                *theirs.texture.lock().unwrap() = None;
                let told = match (tell.take(), done) {
                    (Some(tell), Err(e)) => tell.send(Err(e)).is_ok(),
                    _ => false,
                };
                // A file does not get better, but a camera may be plugged in again.
                if told || film {
                    return;
                }
                park_timeout(Duration::from_secs(2));
            }
        });
        let thread = thread.thread().clone();
        // Some cameras need a while, and no recording can wait for them. They are in the video as soon as they answer.
        opened.recv_timeout(Duration::from_secs(1)).unwrap_or(Ok(()))?;
        Ok(Reel { shared, thread })
    }

    /// Size of its pictures.
    pub fn size(&self) -> (u32, u32) {
        *self.shared.size.lock().unwrap()
    }

    /// The newest picture and its number.
    pub fn picture(&self) -> Option<(ID3D11Texture2D, u32)> {
        let texture = self.shared.texture.lock().unwrap().clone()?;
        Some((texture, self.shared.version.load(Relaxed)))
    }
}

impl Drop for Reel {
    // ponytail: the thread lets go of the camera after its next picture. One that hangs without saying so stays open.
    fn drop(&mut self) {
        self.shared.end.store(true, Relaxed);
        self.thread.unpark();
    }
}

/// Takes one picture after the other until the end.
fn run(reader: &IMFSourceReader, device: &ID3D11Device, film: bool, shared: &Shared) -> Result<()> {
    let mut begun = None;
    while !shared.end.load(Relaxed) {
        let (mut flags, mut time, mut sample) = (0, 0, None);
        unsafe { reader.ReadSample(PICTURES, 0, None, Some(&mut flags), Some(&mut time), Some(&mut sample))? };
        if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
            // A file without a single picture would go round and round here.
            if !film || begun.take().is_none() {
                return Err(MF_E_END_OF_STREAM.into());
            }
            unsafe { reader.SetCurrentPosition(&GUID::zeroed(), &PROPVARIANT::from(0i64))? };
        }
        if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
            *shared.size.lock().unwrap() = visible(reader)?;
        }
        let Some(sample) = sample else { continue };
        if film {
            let start = *begun.get_or_insert(now() - time);
            // Whoever is far behind does not hurry through everything that was missed.
            if now() - start - time > SEC / 2 {
                begun = Some(now() - time);
            }
            while !shared.end.load(Relaxed)
                && let left @ 1.. = start + time - now()
            {
                park_timeout(Duration::from_nanos(left as u64 * 100));
            }
        }
        show(&sample, device, shared)?;
    }
    Ok(())
}

/// Copies the picture into a texture of our own: Windows needs the one it came in again.
fn show(sample: &IMFSample, device: &ID3D11Device, shared: &Shared) -> Result<()> {
    let (from, slice) = picture_of(sample)?;
    let mut texture = shared.texture.lock().unwrap();
    unsafe {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        from.GetDesc(&mut desc);
        // Some change their size on the way.
        let mut have = D3D11_TEXTURE2D_DESC::default();
        if let Some(t) = &*texture {
            t.GetDesc(&mut have);
        }
        if (have.Width, have.Height, have.Format) != (desc.Width, desc.Height, desc.Format) {
            *texture = Some(stage::picture(device, (desc.Width, desc.Height), desc.Format, D3D11_BIND_SHADER_RESOURCE, None)?);
        }
        device.GetImmediateContext()?.CopySubresourceRegion(texture.as_ref().unwrap(), 0, 0, 0, 0, &from, slice, None);
    }
    shared.version.fetch_add(1, Relaxed);
    Ok(())
}

fn attributes(room: u32) -> Result<IMFAttributes> {
    let mut a = None;
    unsafe { MFCreateAttributes(&mut a, room)? };
    Ok(a.unwrap())
}

/// Somebody who reads `what` and hands out pictures in RGB on the graphics card.
fn reader(device: &ID3D11Device, what: &str, film: bool, wide: u32) -> Result<IMFSourceReader> {
    unsafe {
        let (mut token, mut manager) = (0, None);
        MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
        let manager = manager.unwrap();
        manager.ResetDevice(device, token)?;
        let wishes = attributes(3)?;
        wishes.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, &manager)?;
        wishes.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)?;
        wishes.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
        let reader = if film { MFCreateSourceReaderFromURL(&HSTRING::from(what), &wishes)? } else { MFCreateSourceReaderFromMediaSource(&camera(what)?, &wishes)? };
        reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
        reader.SetStreamSelection(PICTURES, true)?;
        if !film {
            let kinds: Vec<_> = (0..).map_while(|n| reader.GetNativeMediaType(PICTURES, n).ok()).collect();
            let known: Vec<_> = kinds.iter().map(|k| kind(k).unwrap_or_default()).collect();
            if let Some(n) = best(&known, wide) {
                reader.SetCurrentMediaType(PICTURES, None, &kinds[n])?;
            }
        }
        let rgb = MFCreateMediaType()?;
        rgb.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        rgb.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_ARGB32)?;
        reader.SetCurrentMediaType(PICTURES, None, &rgb)?;
        // A 4K picture has 33 MB.
        let (w, h) = visible(&reader)?;
        let k = wide as f32 / w.max(h) as f32;
        if film && k < 1.0 {
            let even = |v: u32| ((v as f32 * k / 2.0).round() as u64 * 2).max(2);
            rgb.SetUINT64(&MF_MT_FRAME_SIZE, even(w) << 32 | even(h))?;
            if reader.SetCurrentMediaType(PICTURES, None, &rgb).is_err() {
                rgb.DeleteItem(&MF_MT_FRAME_SIZE)?;
                reader.SetCurrentMediaType(PICTURES, None, &rgb)?;
            }
        }
        Ok(reader)
    }
}

fn pair(t: &IMFAttributes, key: &GUID) -> Result<(u32, u32)> {
    let v = unsafe { t.GetUINT64(key)? };
    Ok(((v >> 32) as u32, v as u32))
}

fn visible(reader: &IMFSourceReader) -> Result<(u32, u32)> {
    pair(&unsafe { reader.GetCurrentMediaType(PICTURES)? }.into(), &MF_MT_FRAME_SIZE)
}

/// Width, height, pictures per second, and whether the pictures come uncompressed.
type Looks = (u32, u32, u32, bool);

fn kind(t: &IMFMediaType) -> Result<Looks> {
    let ((w, h), (n, d)) = (pair(t, &MF_MT_FRAME_SIZE)?, pair(t, &MF_MT_FRAME_RATE)?);
    let coding = unsafe { t.GetGUID(&MF_MT_SUBTYPE)? };
    let easy = [MFVideoFormat_NV12, MFVideoFormat_YUY2, MFVideoFormat_UYVY, MFVideoFormat_I420, MFVideoFormat_RGB32, MFVideoFormat_RGB24].contains(&coding);
    Ok((w, h, (n + d / 2) / d.max(1), easy))
}

/// Which of a camera's kinds of pictures to take: smooth ones, just large enough, and with as little work as possible.
fn best(kinds: &[Looks], wide: u32) -> Option<usize> {
    // Without any that are so large rather the usual ones than the tallest.
    let wide = if wide > 1280 && kinds.iter().any(|k| k.0 >= 1920 && k.2 >= 24) { 1920 } else { 1280 };
    let rank = |&(w, h, fps, easy): &Looks| {
        let area = (w * h) as i64;
        (fps < 24, w < wide, if w < wide { -area } else { area }, !easy, fps.abs_diff(30))
    };
    (0..kinds.len()).filter(|&n| kinds[n].0 > 0).min_by_key(|&n| rank(&kinds[n]))
}

// ---- which cameras there are ----

fn found() -> Result<Vec<IMFActivate>> {
    unsafe {
        let kind = attributes(1)?;
        kind.SetGUID(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID)?;
        let (mut list, mut count) = (std::ptr::null_mut(), 0);
        MFEnumDeviceSources(&kind, &mut list, &mut count)?;
        let all = (0..count as usize).filter_map(|i| std::ptr::read(list.add(i))).collect();
        CoTaskMemFree(Some(list as _));
        Ok(all)
    }
}

fn text(a: &IMFActivate, key: &GUID) -> String {
    unsafe {
        let (mut s, mut n) = (PWSTR::null(), 0);
        if a.GetAllocatedString(key, &mut s, &mut n).is_err() {
            return String::new();
        }
        let text = s.to_string().unwrap_or_default();
        CoTaskMemFree(Some(s.0 as _));
        text
    }
}

/// Name and address of every camera. Media Foundation must be started.
pub fn cameras() -> Vec<(String, String)> {
    let of = |a: &IMFActivate| (text(a, &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME), text(a, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK));
    found().unwrap_or_default().iter().map(of).collect()
}

fn camera(address: &str) -> Result<IMFMediaSource> {
    let all = found()?;
    let wanted = all.iter().find(|a| address.is_empty() || text(a, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK) == address);
    unsafe { wanted.ok_or(Error::from(MF_E_NOT_FOUND))?.ActivateObject() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_camera_shows_smooth_pictures_that_are_large_enough() {
        // What a common webcam offers: large pictures without compression only slowly.
        let common = [(640, 480, 30, true), (1280, 720, 10, true), (1280, 720, 30, false), (1920, 1080, 5, true), (1920, 1080, 30, false), (1280, 720, 60, false)];
        assert_eq!((best(&common, 500), best(&common, 1500)), (Some(2), Some(4)));
        assert_eq!(best(&[(640, 480, 30, false), (640, 480, 30, true), (320, 240, 30, true)], 500), Some(1));
        assert_eq!(best(&[(1920, 1080, 30, true), (3840, 2160, 30, true)], 500), Some(0));
        // Nothing wider than usual: the same shape as ever.
        assert_eq!(best(&[(1280, 960, 30, false), (1280, 720, 30, false), (640, 480, 30, true)], 1500), Some(1));
        assert_eq!((best(&[], 500), best(&[Looks::default()], 500)), (None, None));
    }
}
