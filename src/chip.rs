//! Talks to the graphics card's own decoder, without the decoder of Windows and its threads in between. Only for
//! H.264 the way recorders write it: whole pictures, stored in the order they are shown, each made from the last few
//! before it. For everything else `play::Decoder` asks Windows.

use crate::video::Gpu;
use std::cell::Cell;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::mem::transmute;
use std::rc::Rc;
use std::sync::OnceLock;
use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows::core::{GUID, HRESULT, Interface, Result, s, w};

/// Reads the bits of a part of the video, without the bytes that only keep start codes unique.
struct Bits<'a> {
    data: &'a [u8],
    at: usize,
    zeros: u8,
    bit: u32,
}

impl<'a> Bits<'a> {
    /// `data`: behind the first byte, which tells the kind.
    fn new(data: &'a [u8]) -> Bits<'a> {
        Bits { data, at: 0, zeros: 0, bit: 0 }
    }

    fn flag(&mut self) -> Option<bool> {
        let byte = *self.data.get(self.at)?;
        let v = byte >> (7 - self.bit) & 1 == 1;
        self.bit += 1;
        if self.bit == 8 {
            (self.bit, self.at) = (0, self.at + 1);
            self.zeros = if byte == 0 { self.zeros + 1 } else { 0 };
            if self.zeros >= 2 && self.data.get(self.at) == Some(&3) {
                (self.at, self.zeros) = (self.at + 1, 0);
            }
        }
        Some(v)
    }

    fn bits(&mut self, n: u32) -> Option<u32> {
        (0..n).try_fold(0, |v, _| Some(v << 1 | self.flag()? as u32))
    }

    /// A number whose length is written in zeros before it.
    fn number(&mut self) -> Option<u32> {
        let mut n = 0;
        while !self.flag()? {
            n += 1;
            if n > 31 {
                return None;
            }
        }
        Some((1 << n) - 1 + self.bits(n)?)
    }

    fn signed(&mut self) -> Option<i32> {
        let v = self.number()?;
        Some(if v % 2 == 1 { v.div_ceil(2) as i32 } else { -((v / 2) as i32) })
    }
}

/// What the head of the video says.
#[derive(Clone, Debug, PartialEq)]
struct Head {
    /// In blocks of 16 pixels.
    width: u32,
    height: u32,
    level: u8,
    /// So many pictures are kept to make the next ones from.
    refs: usize,
    number_bits: u32,
    direct_8x8: bool,
    cabac: bool,
    order_in_slices: bool,
    ref_counts: [u8; 2],
    qp: i8,
    qs: i8,
    chroma: [i8; 2],
    deblocking: bool,
    constrained: bool,
    redundant: bool,
    big_blocks: bool,
}

impl Head {
    /// `None`: nothing for this decoder.
    fn read(sps: &[u8], pps: &[u8]) -> Option<Head> {
        let mut s = Bits::new(sps.get(1..)?);
        let (profile, _, level) = (s.bits(8)?, s.bits(8)?, s.bits(8)? as u8);
        s.number()?;
        match profile {
            77 => {}
            // Colours in half the size, 8 bits, no tables of its own.
            100 => {
                if s.number()? != 1 || s.number()? != 0 || s.number()? != 0 || s.flag()? || s.flag()? {
                    return None;
                }
            }
            _ => return None,
        }
        let number_bits = s.number().filter(|n| *n <= 12)? + 4;
        // Kind 2: shown in the order they are stored.
        if s.number()? != 2 {
            return None;
        }
        let refs = s.number()? as usize;
        let gaps = s.flag()?;
        let [width, height] = [s.number()?, s.number()?].map(|n| n.min(256) + 1);
        let whole = s.flag()?;
        let direct_8x8 = s.flag()?;
        if gaps || !whole || !(1..=16).contains(&refs) || width > 256 || height > 256 {
            return None;
        }
        // Only the right and the lower edge may be cut off.
        if s.flag()? {
            let (left, _, top) = (s.number()?, s.number()?, s.number()?);
            if left != 0 || top != 0 {
                return None;
            }
        }
        let mut p = Bits::new(pps.get(1..)?);
        (p.number()?, p.number()?);
        let (cabac, order_in_slices) = (p.flag()?, p.flag()?);
        let one_group = p.number()? == 0;
        let ref_counts = [p.number()?, p.number()?].map(|n| n.min(31) as u8);
        let weighted = p.bits(3)? != 0;
        let [qp, qs, first] = [p.signed()?, p.signed()?, p.signed()?].map(|v| v.clamp(-26, 25) as i8);
        let (deblocking, constrained, redundant) = (p.flag()?, p.flag()?, p.flag()?);
        // The rest is only there when something follows before the last set bit.
        let last = pps.iter().rposition(|&b| b != 0)?;
        let more = (1 + p.at, p.bit) < (last, 7 - pps[last].trailing_zeros());
        let (big_blocks, tables, second) = if more { (p.flag()?, p.flag()?, p.signed()?.clamp(-12, 12) as i8) } else { (false, false, first) };
        if !one_group || weighted || tables {
            return None;
        }
        let chroma = [first, second];
        Some(Head { width, height, level, refs, number_bits, direct_8x8, cabac, order_in_slices, ref_counts, qp, qs, chroma, deblocking, constrained, redundant, big_blocks })
    }
}

/// The start of a slice, as far as it matters here.
struct Slice {
    number: u32,
    intra: bool,
    ref_counts: [u8; 2],
}

impl Slice {
    fn read(nal: &[u8], h: &Head) -> Option<Slice> {
        let (used, start) = (nal[0] >> 5 & 3 != 0, nal[0] & 31 == 5);
        let mut b = Bits::new(&nal[1..]);
        b.number()?;
        let kind = b.number()? % 5;
        // One head for all pictures.
        if b.number()? != 0 || !matches!(kind, 0 | 2) {
            return None;
        }
        let number = b.bits(h.number_bits)?;
        if start {
            b.number()?;
        }
        if h.redundant {
            b.number()?;
        }
        let mut ref_counts = h.ref_counts;
        if kind == 0 {
            if b.flag()? {
                ref_counts[0] = b.number()?.min(31) as u8;
            }
            if b.flag()? {
                while b.number()? != 3 {
                    b.number()?;
                }
            }
        }
        // Pictures that are kept longer than usual are left to Windows.
        if used && ((start && b.bits(2)? != 0) || (!start && b.flag()?)) {
            return None;
        }
        Some(Slice { number, intra: kind == 2, ref_counts })
    }
}

/// What the card wants to know about a picture (DXVA_PicParams_H264).
#[repr(C, packed)]
#[derive(Clone, Copy)]
struct About {
    width: u16,
    height: u16,
    current: u8,
    refs: u8,
    flags: u16,
    depths: [u8; 2],
    reserved: u16,
    report: u32,
    list: [u8; 16],
    order: [i32; 2],
    orders: [[i32; 2]; 16],
    qs: i8,
    chroma: [i8; 2],
    complete: u8,
    qp: i8,
    ref_counts: [u8; 2],
    reserved_a: u8,
    numbers: [u16; 16],
    used: u32,
    missing: u16,
    number: u16,
    number_bits: u8,
    order_kind: u8,
    order_bits: u8,
    order_zero: u8,
    direct_8x8: u8,
    cabac: u8,
    order_in_slices: u8,
    groups: u8,
    group_kind: u8,
    deblocking: u8,
    redundant: u8,
    reserved_b: u8,
    group_change: u16,
    group_map: [u8; 810],
}

const _: () = assert!(size_of::<About>() == 1040 && size_of::<Place>() == 10);

/// Where a slice lies in the data (DXVA_Slice_H264_Short).
#[repr(C, packed)]
#[derive(Clone, Copy)]
struct Place {
    at: u32,
    bytes: u32,
    cut: u16,
}

struct Reference {
    place: usize,
    _mark: Rc<()>,
    number: u32,
    order: i32,
}

/// Places on the card for decoded pictures, all in one texture. Decoders for pictures of the same size share it.
pub struct Pool {
    pub texture: ID3D11Texture2D,
    /// In blocks of 16 pixels.
    size: (u32, u32),
    views: Vec<ID3D11VideoDecoderOutputView>,
    /// A place is free when nobody else holds its mark.
    marks: Vec<Rc<()>>,
    /// The place that was taken last.
    last: Cell<usize>,
}

impl Pool {
    fn new(gpu: &Gpu, video: &ID3D11VideoDevice, size: (u32, u32), count: usize) -> Option<Pool> {
        let mut texture = None;
        let desc = D3D11_TEXTURE2D_DESC {
            Width: size.0 * 16,
            Height: size.1 * 16,
            MipLevels: 1,
            ArraySize: count as u32,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_DECODER.0 as u32,
            ..Default::default()
        };
        unsafe { gpu.device.CreateTexture2D(&desc, None, Some(&mut texture)).ok()? };
        let texture = texture?;
        let views = (0..count as u32).map(|i| {
            let mut view = None;
            let mut desc = D3D11_VIDEO_DECODER_OUTPUT_VIEW_DESC { DecodeProfile: KIND, ViewDimension: D3D11_VDOV_DIMENSION_TEXTURE2D, ..Default::default() };
            desc.Anonymous.Texture2D.ArraySlice = i;
            unsafe { video.CreateVideoDecoderOutputView(&texture, &desc, Some(&mut view)).ok()? };
            view
        });
        Some(Pool { size, views: views.collect::<Option<_>>()?, marks: (0..count).map(|_| Rc::new(())).collect(), last: Cell::new(0), texture })
    }

    /// The places are used in turns, so that a picture that has just gone from the screen is not painted over at once.
    fn free(&self) -> Option<usize> {
        let n = self.marks.len();
        let place = (1..=n).map(|i| (self.last.get() + i) % n).find(|&i| Rc::strong_count(&self.marks[i]) == 1)?;
        self.last.set(place);
        Some(place)
    }
}

/// A decoded picture stays in its place as long as one of these exists.
#[derive(Clone)]
pub struct Held {
    pub pool: Rc<Pool>,
    pub place: u32,
    _mark: Rc<()>,
}

const KIND: GUID = D3D11_DECODER_PROFILE_H264_VLD_NOFGT;

/// The card has too much to do right now (E_PENDING).
const BUSY: HRESULT = HRESULT(0x8000_000Au32 as i32);

pub struct Chip {
    head: Head,
    /// What it was read from.
    sets: [Vec<u8>; 2],
    context: ID3D11VideoContext,
    decoder: ID3D11VideoDecoder,
    pub pool: Rc<Pool>,
    refs: VecDeque<Reference>,
    /// Numbers start again at 0 after a while.
    before: u32,
    turns: u32,
    report: u32,
    data: Vec<u8>,
    slices: Vec<Place>,
}

impl Chip {
    /// `None`: this video or this card needs the decoder of Windows. One of the `pools` is used if it fits.
    /// `room`: so many pictures will be held at the same time.
    pub fn new(gpu: &Gpu, sps: &[u8], pps: &[u8], pools: &[Rc<Pool>], room: usize) -> Option<Chip> {
        let head = Head::read(sps, pps)?;
        unsafe {
            let video: ID3D11VideoDevice = gpu.device.cast().ok()?;
            let desc = D3D11_VIDEO_DECODER_DESC { Guid: KIND, SampleWidth: head.width * 16, SampleHeight: head.height * 16, OutputFormat: DXGI_FORMAT_NV12 };
            // Kind 2: the card reads the slices by itself.
            let config = (0..video.GetVideoDecoderConfigCount(&desc).ok()?).find_map(|i| {
                let mut c = D3D11_VIDEO_DECODER_CONFIG::default();
                video.GetVideoDecoderConfig(&desc, i, &mut c).ok()?;
                (c.ConfigBitstreamRaw == 2).then_some(c)
            })?;
            // Two decoders may share it.
            let (size, count) = ((head.width, head.height), 2 * head.refs + room);
            let known = pools.iter().find(|p| p.size == size && p.marks.len() >= count).cloned();
            let pool = known.or_else(|| Some(Rc::new(Pool::new(gpu, &video, size, count)?)))?;
            Some(Chip {
                context: gpu.context.cast().ok()?,
                decoder: video.CreateVideoDecoder(&desc, &config).ok()?,
                pool,
                refs: VecDeque::new(),
                before: 0,
                turns: 0,
                report: 0,
                data: vec![],
                slices: vec![],
                sets: [sps.to_vec(), pps.to_vec()],
                head,
            })
        }
    }

    /// Goes on with another video. False if it is too different.
    pub fn turn_to(&mut self, sps: &[u8], pps: &[u8]) -> bool {
        let fits = |h: &Head| (h.width, h.height, h.refs) == (self.head.width, self.head.height, self.head.refs);
        let Some(head) = Head::read(sps, pps).filter(fits) else { return false };
        (self.head, self.sets) = (head, [sps.to_vec(), pps.to_vec()]);
        self.refs.clear();
        true
    }

    /// The next picture has nothing to do with the last one.
    pub fn restart(&mut self) {
        self.refs.clear();
    }

    /// Decodes the packet `raw`, whose parts have `prefix` bytes of length in front. An error
    /// means that Windows has to do it.
    pub fn decode(&mut self, raw: &[u8], prefix: usize) -> Result<Held> {
        self.data.clear();
        self.slices.clear();
        let (mut rest, mut found) = (raw, None);
        while rest.len() > prefix {
            let len = rest[..prefix].iter().fold(0usize, |n, &b| n << 8 | b as usize).min(rest.len() - prefix);
            let nal = &rest[prefix..prefix + len];
            rest = &rest[prefix + len..];
            let kind = nal.first().map_or(0, |b| b & 31);
            // Joined videos may have several heads.
            if let 7 | 8 = kind
                && nal != self.sets[kind as usize - 7]
            {
                return Err(E_FAIL.into());
            }
            if let 1 | 5 = kind {
                let slice = Slice::read(nal, &self.head).ok_or(E_FAIL)?;
                let intra = found.as_ref().is_none_or(|(s, _, _): &(Slice, _, _)| s.intra) && slice.intra;
                self.slices.push(Place { at: self.data.len() as u32, bytes: len as u32 + 3, cut: 0 });
                self.data.extend([0, 0, 1]);
                self.data.extend_from_slice(nal);
                found = Some((Slice { intra, ..slice }, kind == 5, nal[0] >> 5 & 3 != 0));
            }
        }
        let (slice, start, used) = found.ok_or(E_FAIL)?;
        // The card reads in steps of this size.
        let full = self.data.len().next_multiple_of(128);
        self.slices.last_mut().unwrap().bytes += (full - self.data.len()) as u32;
        self.data.resize(full, 0);

        if start {
            self.refs.clear();
            (self.before, self.turns) = (0, 0);
        } else if self.refs.is_empty() {
            return Err(E_FAIL.into());
        }
        if slice.number < self.before {
            self.turns += 1;
        }
        self.before = slice.number;
        let order = 2 * ((self.turns << self.head.number_bits) + slice.number) as i32 - !used as i32;
        let place = self.pool.free().ok_or(E_FAIL)?;
        let about = self.about(&slice, place, order, used);
        self.submit(place, &about)?;
        let mark = self.pool.marks[place].clone();
        if used {
            self.refs.push_back(Reference { place, _mark: mark.clone(), number: slice.number, order });
            if self.refs.len() > self.head.refs {
                self.refs.pop_front();
            }
        }
        Ok(Held { pool: self.pool.clone(), place: place as u32, _mark: mark })
    }

    fn about(&mut self, s: &Slice, place: usize, order: i32, used: bool) -> About {
        let h = &self.head;
        self.report += 1;
        let mut a = About {
            width: h.width as u16 - 1,
            height: h.height as u16 - 1,
            current: place as u8,
            refs: h.refs as u8,
            // Halved colours, slices in order, whole pictures.
            flags: 1 << 4 | (used as u16) << 6 | (h.constrained as u16) << 7 | 1 << 11 | 1 << 12 | (h.big_blocks as u16) << 13 | ((h.level >= 31) as u16) << 14 | (s.intra as u16) << 15,
            depths: [0; 2],
            reserved: 3,
            report: self.report,
            list: [0xff; 16],
            order: [order; 2],
            orders: [[0; 2]; 16],
            qs: h.qs,
            chroma: h.chroma,
            complete: 1,
            qp: h.qp,
            ref_counts: s.ref_counts,
            reserved_a: 0,
            numbers: [0; 16],
            used: 0,
            missing: 0,
            number: s.number as u16,
            number_bits: h.number_bits as u8 - 4,
            order_kind: 2,
            order_bits: 0,
            order_zero: 0,
            direct_8x8: h.direct_8x8 as u8,
            cabac: h.cabac as u8,
            order_in_slices: h.order_in_slices as u8,
            groups: 0,
            group_kind: 0,
            deblocking: h.deblocking as u8,
            redundant: h.redundant as u8,
            reserved_b: 0,
            group_change: 0,
            group_map: [0; 810],
        };
        // The newest first.
        for (i, r) in self.refs.iter().rev().enumerate() {
            a.list[i] = r.place as u8;
            a.numbers[i] = r.number as u16;
            a.orders[i] = [r.order; 2];
            a.used |= 3 << (2 * i);
        }
        a
    }

    fn submit(&self, place: usize, about: &About) -> Result<()> {
        unsafe {
            let c = &self.context;
            let mut tries = 0;
            while let Err(e) = c.DecoderBeginFrame(&self.decoder, &self.pool.views[place], 0, None) {
                tries += 1;
                if e.code() != BUSY || tries > 500 {
                    return Err(e);
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            let bytes = |p: *const u8, n: usize| std::slice::from_raw_parts(p, n);
            // All blocks alike: no tables of its own.
            let tables = [16u8; 6 * 16 + 2 * 64];
            let blocks = self.head.width * self.head.height;
            let parts = [
                (D3D11_VIDEO_DECODER_BUFFER_PICTURE_PARAMETERS, bytes(about as *const _ as _, size_of::<About>()), 0),
                (D3D11_VIDEO_DECODER_BUFFER_INVERSE_QUANTIZATION_MATRIX, &tables[..], 0),
                (D3D11_VIDEO_DECODER_BUFFER_BITSTREAM, &self.data[..], blocks),
                (D3D11_VIDEO_DECODER_BUFFER_SLICE_CONTROL, bytes(self.slices.as_ptr() as _, size_of_val(&self.slices[..])), blocks),
            ];
            let mut descs = [D3D11_VIDEO_DECODER_BUFFER_DESC::default(); 4];
            let mut fits = true;
            for ((kind, data, blocks), desc) in parts.into_iter().zip(&mut descs) {
                let (mut room, mut into) = (0, std::ptr::null_mut());
                c.GetDecoderBuffer(&self.decoder, kind, &mut room, &mut into)?;
                if data.len() <= room as usize {
                    std::ptr::copy_nonoverlapping(data.as_ptr(), into as *mut u8, data.len());
                } else {
                    fits = false;
                }
                c.ReleaseDecoderBuffer(&self.decoder, kind)?;
                (desc.BufferType, desc.DataSize, desc.NumMBsInBuffer) = (kind, data.len() as u32, blocks);
            }
            let sent = if fits { c.SubmitDecoderBuffers(&self.decoder, &descs) } else { Err(E_FAIL.into()) };
            c.DecoderEndFrame(&self.decoder)?;
            sent
        }
    }
}

/// Asks for the card's full speed until told otherwise. An idle card takes a second to notice that somebody waits
/// for it, and needs twice as long for everything until then. Only NVIDIA has a way to ask (the one games use).
pub fn full_speed(gpu: &Gpu, on: bool) {
    #[repr(C)]
    struct Wish {
        version: u32,
        quick: u8,
        fast: u8,
        interval: u32,
        rest: [u8; 32],
    }
    type Set = extern "C" fn(*mut c_void, *const Wish) -> i32;
    static SET: OnceLock<Option<Set>> = OnceLock::new();
    let set = SET.get_or_init(|| unsafe {
        let maker = gpu.device.cast::<IDXGIDevice>().and_then(|d| d.GetAdapter()?.GetDesc()).ok()?.VendorId;
        if maker != 0x10DE {
            return None;
        }
        let library = LoadLibraryExW(w!("nvapi64.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
        let find: extern "C" fn(u32) -> *const c_void = transmute(GetProcAddress(library, s!("nvapi_QueryInterface"))?);
        let start = find(0x0150_E828);
        let set = find(0xAC1C_A9E0);
        (!start.is_null() && !set.is_null() && transmute::<_, extern "C" fn() -> i32>(start)() == 0).then(|| transmute::<_, Set>(set))
    });
    if let Some(set) = set {
        set(gpu.device.as_raw(), &Wish { version: size_of::<Wish>() as u32 | 1 << 16, quick: on as u8, fast: on as u8, interval: 0, rest: [0; 32] });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heads_are_read() {
        // What the encoder of an NVIDIA card writes for 1920 x 1080.
        let sps = [
            0x67, 0x64, 0x00, 0x2a, 0xac, 0x2b, 0x40, 0x3c, 0x01, 0x13, 0xf2, 0xe0, 0x2d, 0x40, 0x40, 0x40, 0x50, 0x00, 0x00, 0x3e, 0x80, 0x00,
            0x1d, 0x4c, 0x00, 0xf1, 0xc2, 0xaa,
        ];
        let pps = [0x68, 0xee, 0x3c, 0xb0];
        let h = Head::read(&sps, &pps).unwrap();
        assert_eq!((h.width, h.height, h.level, h.refs, h.number_bits), (120, 68, 42, 1, 8));
        assert!(h.cabac && h.big_blocks && !h.redundant);
        // Cut off or changed anywhere: no panic, whatever comes out.
        for n in 0..sps.len() {
            let _ = Head::read(&sps[..n], &pps[..n.min(4)]);
            for bit in 0..8 {
                let mut bad = sps;
                bad[n] ^= 1 << bit;
                let _ = Head::read(&bad, &pps);
            }
        }
        assert!(Head::read(&[], &[]).is_none() && Head::read(&[0xff; 9], &[0xff; 9]).is_none());
        assert!(Slice::read(&[0x65], &h).is_none());
    }
}
