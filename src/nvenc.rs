//! NVIDIA's encoder, driven directly. Media Foundation would lead to the same encoder, but wakes four threads for
//! every picture, which costs more than the encoding itself. Any trouble here and `video.rs` takes that way instead.
//!
//! The structures belong to interface 11.1 (every driver since 2021); newer drivers keep accepting it.

use crate::config::{Codec, Config};
use std::ffi::c_void;
use std::mem::zeroed;
use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::System::LibraryLoader::*;
use windows::core::{Error, GUID, Interface, Result, s, w};

type Ptr = *mut c_void;

const API: u32 = 11 | 1 << 24;
/// Structures carry their own version.
const fn version(v: u32) -> u32 {
    API | v << 16 | 7 << 28
}
const EXTENDED: u32 = 1 << 31;

const H264: GUID = GUID::from_u128(0x6bc82762_4e63_4ca4_aa85_1e50f321f6bf);
const HEVC: GUID = GUID::from_u128(0x790cdc88_4522_4d7b_9425_bda9975f7603);
const H264_HIGH: GUID = GUID::from_u128(0xe7cbc309_4f7a_4b89_af2a_d537c92be310);
const HEVC_MAIN: GUID = GUID::from_u128(0xb514c39a_b55b_40fa_878f_f1253b4dfdec);
/// "P4": the middle between fast and thorough. The others cost the processor the same.
const PRESET: GUID = GUID::from_u128(0x90a7b826_df06_4862_b9d2_cd6d73a08681);
const HIGH_QUALITY: u32 = 1;
const NV12: u32 = 1;

#[repr(C)]
#[derive(Clone, Copy)]
struct Qp {
    p: u32,
    b: u32,
    i: u32,
}

#[repr(C)]
struct Rate {
    version: u32,
    mode: u32,
    constant: Qp,
    average: u32,
    most: u32,
    buffer: u32,
    delay: u32,
    /// Bit 0: `finest` counts.
    flags: u32,
    finest: Qp,
    rest: [u32; 19],
}

#[repr(C)]
struct Settings {
    version: u32,
    profile: GUID,
    /// Pictures between key pictures; we ask for each one ourselves.
    group: u32,
    /// 1: no pictures that refer to later ones.
    interval: i32,
    mono: u32,
    field: u32,
    vectors: u32,
    rate: Rate,
    /// Depends on the codec, see `describe`.
    codec: [u32; 448],
    rest: [u32; 278],
    pointers: [Ptr; 64],
}

#[repr(C)]
struct Preset {
    version: u32,
    settings: Settings,
    rest: [u32; 255],
    pointers: [Ptr; 64],
}

#[repr(C)]
struct Init {
    version: u32,
    codec: GUID,
    preset: GUID,
    size: [u32; 2],
    shown: [u32; 2],
    rate: [u32; 2],
    later: u32,
    /// The encoder decides about the kind of each picture.
    decides: u32,
    flags: u32,
    private: u32,
    private_data: Ptr,
    settings: *mut Settings,
    largest: [u32; 2],
    hints: [u32; 8],
    tuning: u32,
    format: u32,
    rest: [u32; 287],
    pointers: [Ptr; 64],
}

#[repr(C)]
struct Open {
    version: u32,
    kind: u32,
    device: Ptr,
    unused: Ptr,
    api: u32,
    rest: [u32; 253],
    pointers: [Ptr; 64],
}

#[repr(C)]
struct NewOutput {
    version: u32,
    unused: [u32; 3],
    output: Ptr,
    data: Ptr,
    rest: [u32; 58],
    pointers: [Ptr; 64],
}

#[repr(C)]
struct Register {
    version: u32,
    kind: u32,
    size: [u32; 2],
    pitch: u32,
    slice: u32,
    what: Ptr,
    registered: Ptr,
    format: u32,
    usage: u32,
    fences: [Ptr; 2],
    rest: [u32; 247],
    pointers: [Ptr; 60],
}

#[repr(C)]
struct Map {
    version: u32,
    slice: u32,
    unused: Ptr,
    registered: Ptr,
    mapped: Ptr,
    format: u32,
    rest: [u32; 251],
    pointers: [Ptr; 63],
}

#[repr(C)]
struct Picture {
    version: u32,
    size: [u32; 2],
    pitch: u32,
    flags: u32,
    number: u32,
    time: u64,
    length: u64,
    input: Ptr,
    output: Ptr,
    event: Ptr,
    format: u32,
    structure: u32,
    rest: [u64; 409],
}

#[repr(C)]
struct Lock {
    version: u32,
    flags: u32,
    output: Ptr,
    offsets: Ptr,
    number: [u32; 3],
    bytes: u32,
    time: u64,
    length: u64,
    data: *const u8,
    kind: u32,
    rest: [u32; 241],
    pointers: [Ptr; 64],
}

#[repr(C)]
struct Functions {
    version: u32,
    unused: u32,
    list: [Ptr; 41],
    pointers: [Ptr; 277],
}

// What the header adds up to. A wrong size would be answered with "invalid version" anyway.
const _: () = assert!(size_of::<Rate>() == 128 && size_of::<Settings>() == 3584 && size_of::<Picture>() == 3344);
const _: () = assert!(size_of::<Preset>() == 5128 && size_of::<Init>() == 1808 && size_of::<Lock>() == 1544);
const _: () = assert!(size_of::<Register>() == 1536 && size_of::<Map>() == 1544 && size_of::<NewOutput>() == 776 && size_of::<Open>() == 1552);

/// Kinds of finished pictures a file can start with: I and IDR.
const KEYS: [u32; 2] = [2, 3];

pub struct Nvenc {
    list: [Ptr; 41],
    encoder: Ptr,
    /// One per picture that can be on its way.
    places: Vec<Place>,
    size: [u32; 2],
    number: u32,
}

struct Place {
    output: Ptr,
    registered: Ptr,
    mapped: Ptr,
    // Must stay as long as it is registered.
    _texture: ID3D11Texture2D,
}

// Used by one thread at a time.
unsafe impl Send for Nvenc {}

/// Calls number `$i` of the driver's list for this encoder.
macro_rules! call {
    ($me:expr, $i:literal $(, $arg:expr => $t:ty)*) => {{
        let f: unsafe extern "system" fn(Ptr $(, $t)*) -> i32 = std::mem::transmute($me.list[$i]);
        match f($me.encoder $(, $arg)*) {
            0 => Ok(()),
            // Shows up in messages as 8004xxxx with the driver's own number.
            n => Err(Error::new(windows::core::HRESULT(0x80040200u32 as i32 | n), "NVENC")),
        }
    }};
}

impl Nvenc {
    /// `textures`: the pictures it will read (NV12), used in any order. `finest`: how fine it may get (0 = no limit).
    pub fn new(device: &ID3D11Device, cfg: &Config, (width, height): (u32, u32), finest: u32, textures: Vec<ID3D11Texture2D>) -> Result<Nvenc> {
        unsafe {
            // Stays loaded: it starts threads of its own.
            let dll = LoadLibraryExW(w!("nvEncodeAPI64.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)?;
            let find = |name| GetProcAddress(dll, name).ok_or(Error::from(E_FAIL));
            let newest: unsafe extern "system" fn(*mut u32) -> i32 = std::mem::transmute(find(s!("NvEncodeAPIGetMaxSupportedVersion"))?);
            let make: unsafe extern "system" fn(*mut Functions) -> i32 = std::mem::transmute(find(s!("NvEncodeAPICreateInstance"))?);
            let (mut knows, mut functions) = (0, zeroed::<Functions>());
            functions.version = version(2);
            if newest(&mut knows) != 0 || knows < (11 << 4 | 1) || make(&mut functions) != 0 {
                return Err(E_FAIL.into());
            }
            let mut me = Nvenc { list: functions.list, encoder: std::ptr::null_mut(), places: vec![], size: [width, height], number: 0 };
            let mut open = Open { version: version(1), device: device.as_raw(), api: API, ..zeroed() };
            let start: unsafe extern "system" fn(*mut Open, *mut Ptr) -> i32 = std::mem::transmute(me.list[29]);
            if start(&mut open, &mut me.encoder) != 0 {
                return Err(E_FAIL.into()); // another maker's card, or too many recordings at once
            }

            let hevc = cfg.codec == Codec::Hevc;
            let codec = if hevc { HEVC } else { H264 };
            let mut preset: Box<Preset> = Box::new(zeroed());
            (preset.version, preset.settings.version) = (version(4) | EXTENDED, version(7) | EXTENDED);
            call!(me, 39, codec => GUID, PRESET => GUID, HIGH_QUALITY => u32, &mut *preset => *mut Preset)?;
            let settings = &mut preset.settings;
            settings.profile = if hevc { HEVC_MAIN } else { H264_HIGH };
            (settings.group, settings.interval) = (u32::MAX, 1);
            let mean = (cfg.video_mbps(width, height) * 1e6) as u32;
            let rate = &mut settings.rate;
            (rate.mode, rate.average, rate.most) = (1, mean, mean.saturating_mul(3) / 2); // changing, up to a limit
            if finest > 0 {
                rate.flags |= 1;
                rate.finest = Qp { p: finest, b: finest, i: finest };
            }
            describe(&mut settings.codec, hevc);
            let mut init = Init {
                version: version(5) | EXTENDED,
                codec,
                preset: PRESET,
                size: me.size,
                shown: me.size,
                rate: [cfg.fps, 1],
                decides: 1,
                settings,
                largest: me.size,
                tuning: HIGH_QUALITY,
                ..zeroed()
            };
            call!(me, 11, &mut init => *mut Init)?;
            for texture in textures {
                let mut output = NewOutput { version: version(1), ..zeroed() };
                call!(me, 14, &mut output => *mut NewOutput)?;
                let mut place = Place { output: output.output, registered: std::ptr::null_mut(), mapped: std::ptr::null_mut(), _texture: texture };
                let mut register = Register { version: version(3), size: me.size, what: place._texture.as_raw(), format: NV12, ..zeroed() };
                let done = call!(me, 30, &mut register => *mut Register);
                place.registered = register.registered;
                me.places.push(place);
                done?;
            }
            Ok(me)
        }
    }

    /// Hands over the picture at `place`. The card works on it by itself, after all that was drawn before.
    pub fn encode(&mut self, place: usize, time: i64, key: bool) -> Result<()> {
        unsafe {
            let mut map = Map { version: version(4), registered: self.places[place].registered, ..zeroed() };
            call!(self, 25, &mut map => *mut Map)?;
            self.places[place].mapped = map.mapped;
            let mut picture = Picture {
                version: version(4) | EXTENDED,
                size: self.size,
                pitch: self.size[0],
                flags: if key { 2 | 4 } else { 0 }, // a new start, with the stream's description
                number: self.number,
                time: time as u64,
                input: map.mapped,
                output: self.places[place].output,
                format: map.format,
                structure: 1,
                ..zeroed()
            };
            self.number += 1;
            call!(self, 16, &mut picture => *mut Picture)
        }
    }

    /// Waits until the picture at `place` is finished; `take` gets the data, the picture's time and whether a file can
    /// start with it.
    pub fn fetch(&mut self, place: usize, take: impl FnOnce(&[u8], i64, bool)) -> Result<()> {
        unsafe {
            let p = &self.places[place];
            let (output, mapped) = (p.output, p.mapped);
            let mut lock = Lock { version: version(1), output, ..zeroed() };
            call!(self, 17, &mut lock => *mut Lock)?;
            take(std::slice::from_raw_parts(lock.data, lock.bytes as usize), lock.time as i64, KEYS.contains(&lock.kind));
            call!(self, 18, output => Ptr)?;
            self.places[place].mapped = std::ptr::null_mut();
            call!(self, 26, mapped => Ptr)
        }
    }
}

/// What depends on the codec, by position in its list: no key pictures of its own, the description in front of every
/// key picture, and which colours these are (BT.709, limited range).
fn describe(list: &mut [u32; 448], hevc: bool) {
    let (repeat, every, colours) = if hevc { ((4, 1 << 7), 5, 16) } else { ((0, 1 << 12), 2, 18) };
    list[repeat.0] |= repeat.1;
    list[every] = u32::MAX;
    // signal present, format unknown, limited range, colours present, primaries, curve, matrix
    list[colours + 2..colours + 9].copy_from_slice(&[1, 5, 0, 1, 1, 1, 1]);
}

impl Drop for Nvenc {
    fn drop(&mut self) {
        unsafe {
            for p in &self.places {
                if !p.mapped.is_null() {
                    let _ = call!(self, 26, p.mapped => Ptr);
                }
                if !p.registered.is_null() {
                    let _ = call!(self, 31, p.registered => Ptr);
                }
                let _ = call!(self, 15, p.output => Ptr);
            }
            if !self.encoder.is_null() {
                let _ = call!(self, 27);
            }
        }
    }
}
