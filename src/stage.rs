//! Draws the pictures of the video on the graphics card: the screen and everything that lies on it, straight into the
//! format the encoder reads. The preview on the Studio page comes from the same lines, only in RGB.

use crate::gfx::Rect;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::{Interface, Result};

/// One rectangle on the video, as `stage.hlsl` reads it.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Default, Debug)]
pub struct Quad {
    pub at: [f32; 4],
    pub from: [f32; 4],
    pub colour: [f32; 4],
    pub corner: f32,
    pub soft: f32,
    pub width: f32,
    pub extra: f32,
    pub kind: u32,
    pub flags: u32,
    /// Changes whenever the picture behind it does: equal lists mean equal pictures.
    pub version: u32,
    pub unused: u32,
}

/// 0xRRGGBB and how solid.
pub fn colour(rgb: u32, solid: f32) -> [f32; 4] {
    let part = |shift: u32| (rgb >> shift & 255) as f32 / 255.0;
    [part(16), part(8), part(0), solid]
}

fn four(r: Rect) -> [f32; 4] {
    [r.x, r.y, r.w, r.h]
}

impl Quad {
    fn new(kind: u32, r: Rect, from: [f32; 4], colour: [f32; 4]) -> Quad {
        Quad { at: [r.x + r.w / 2.0, r.y + r.h / 2.0, r.w / 2.0, r.h / 2.0], from, colour, kind, ..Default::default() }
    }
    pub fn plain(r: Rect, colour: [f32; 4]) -> Quad {
        Quad::new(0, r, [0.0; 4], colour)
    }
    /// `part` of the screen.
    pub fn screen(r: Rect, part: Rect) -> Quad {
        Quad::new(1, r, four(part), [1.0; 4])
    }
    /// `part` of the atlas.
    pub fn drawing(r: Rect, part: Rect, solid: f32) -> Quad {
        Quad::new(2, r, four(part), [1.0, 1.0, 1.0, solid])
    }
    /// `part` of the moving picture number `n`; a negative width mirrors it. `solid`: it has no transparent places.
    /// `green`: a colour that is taken out, and how strongly.
    pub fn live(r: Rect, n: usize, version: u32, part: Rect, solid: bool, green: [f32; 4], alpha: f32) -> Quad {
        let [a, b, c, extra] = green;
        Quad { flags: (n as u32) << 8 | (solid as u32) << 1, version, extra, ..Quad::new(3, r, four(part), [a, b, c, alpha]) }
    }
    /// The screen out of focus, multiplied with `colour`; in blocks of `extra` pixels.
    pub fn haze(r: Rect, part: Rect, colour: [f32; 4]) -> Quad {
        Quad::new(4, r, four(part), colour)
    }
    /// `colour` everywhere except around a point.
    pub fn spotlight(r: Rect, (x, y): (f32, f32), radius: f32, soft: f32, colour: [f32; 4]) -> Quad {
        Quad::new(5, r, [x, y, radius, soft], colour)
    }
    pub fn blend(r: Rect, a: [f32; 4], b: [f32; 4]) -> Quad {
        Quad::new(6, r, b, a)
    }
    pub fn circle((x, y): (f32, f32), radius: f32, colour: [f32; 4]) -> Quad {
        let r = Rect { x: x - radius, y: y - radius, w: radius * 2.0, h: radius * 2.0 };
        Quad { corner: radius, ..Quad::plain(r, colour) }
    }
    /// Ends where the screen ends.
    pub fn on_screen(self) -> Quad {
        Quad { flags: self.flags | 1, ..self }
    }
    pub fn round(self, corner: f32) -> Quad {
        Quad { corner: corner.min(self.at[2]).min(self.at[3]), ..self }
    }
    /// Where `r` of the screen is on the video, if this is the screen.
    pub fn place(&self, r: Rect) -> Rect {
        let k = 2.0 * self.at[2] / self.from[2];
        Rect { x: self.at[0] - self.at[2] + (r.x - self.from[0]) * k, y: self.at[1] - self.at[3] + (r.y - self.from[1]) * k, w: r.w * k, h: r.h * k }
    }
}

/// This `part` of the screen on a video of the size `video`, with black next to it where the shape is another one.
pub fn screen_only(part: Rect, video: (u32, u32)) -> Vec<Quad> {
    let to = crate::video::fit((part.w as u32, part.h as u32), video);
    let place = Rect { x: to.left as f32, y: to.top as f32, w: (to.right - to.left) as f32, h: (to.bottom - to.top) as f32 };
    let all = Rect { x: 0.0, y: 0.0, w: video.0 as f32, h: video.1 as f32 };
    let show = Quad::screen(place, part);
    if place == all { vec![show, show] } else { vec![show, Quad::plain(all, [0.0, 0.0, 0.0, 1.0]), show] }
}

/// Pictures that belong to a scene.
#[derive(Default)]
pub struct Pictures {
    pub atlas: Option<ID3D11Texture2D>,
    pub live: [Option<ID3D11Texture2D>; 6],
}

/// What is drawn on: both halves of a picture for the encoder, or a window.
#[derive(Default)]
pub struct Sheet(Vec<Option<ID3D11RenderTargetView>>);

struct Plane {
    format: DXGI_FORMAT,
    port: D3D11_VIEWPORT,
    /// See `Plane` in `stage.hlsl`.
    set: Option<ID3D11Buffer>,
}

struct Haze {
    size: (u32, u32),
    /// A quarter of the screen, then a sixteenth twice.
    steps: [(Option<ID3D11RenderTargetView>, Option<ID3D11ShaderResourceView>, D3D11_VIEWPORT); 3],
}

/// Nobody else gives the card orders meanwhile: what is bound to its context belongs to whoever draws.
struct Alone(ID3D11Multithread);

impl Alone {
    fn new(lock: &ID3D11Multithread) -> Alone {
        unsafe { lock.Enter() };
        Alone(lock.clone())
    }
}

impl Drop for Alone {
    fn drop(&mut self) {
        unsafe { self.0.Leave() };
    }
}

pub struct Stage {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    lock: ID3D11Multithread,
    planes: Vec<Plane>,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    all_vs: ID3D11VertexShader,
    plain_ps: ID3D11PixelShader,
    haze_ps: [ID3D11PixelShader; 3],
    sampler: Option<ID3D11SamplerState>,
    blend: ID3D11BlendState,
    /// The list on the card, and what is in it.
    list: Option<(ID3D11Buffer, Option<ID3D11ShaderResourceView>)>,
    quads: Vec<Quad>,
    /// Windows hands out the same few pictures again and again.
    views: Vec<(ID3D11Texture2D, Option<ID3D11ShaderResourceView>)>,
    haze: Option<Haze>,
}

const LONGEST: usize = 400;

/// Colours for the video: BT.709, limited range.
const BRIGHTNESS: [f32; 12] = [0.182586, 0.614231, 0.062007, 0.0627451, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
const TINT: [f32; 12] = [-0.100644, -0.338572, 0.439216, 0.501961, 0.439216, -0.398942, -0.040274, 0.501961, 0.0, 0.0, 0.0, 0.0];
const RGB: [f32; 12] = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0];

macro_rules! code {
    ($name:literal) => {
        include_bytes!(concat!(env!("OUT_DIR"), "/", $name, ".bin"))
    };
}

/// Calls a method that gives its result back through its last argument.
macro_rules! made {
    ($on:ident . $make:ident ( $($arg:expr),* )) => {{
        let mut out = None;
        $on.$make($($arg,)* Some(&mut out)).map(|_| out.unwrap())
    }};
}

impl Stage {
    /// `video`: size of the pictures. `window`: size of the preview; without it the pictures are for an encoder (NV12).
    pub fn new(device: &ID3D11Device, video: (u32, u32), window: Option<(u32, u32)>) -> Result<Stage> {
        unsafe {
            let shader = |code: &[u8]| made!(device.CreatePixelShader(code, None));
            let mut blend = D3D11_BLEND_DESC::default();
            blend.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
                BlendEnable: true.into(),
                SrcBlend: D3D11_BLEND_ONE,
                DestBlend: D3D11_BLEND_INV_SRC_ALPHA,
                BlendOp: D3D11_BLEND_OP_ADD,
                SrcBlendAlpha: D3D11_BLEND_ONE,
                DestBlendAlpha: D3D11_BLEND_INV_SRC_ALPHA,
                BlendOpAlpha: D3D11_BLEND_OP_ADD,
                RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
            };
            let sampler = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_LINEAR_MIP_POINT,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                ..Default::default()
            };
            let mut stage = Stage {
                planes: vec![],
                vs: made!(device.CreateVertexShader(code!("vs"), None))?,
                ps: shader(code!("ps"))?,
                all_vs: made!(device.CreateVertexShader(code!("all_vs"), None))?,
                plain_ps: shader(code!("plain_ps"))?,
                haze_ps: [shader(code!("quarter_ps"))?, shader(code!("across_ps"))?, shader(code!("down_ps"))?],
                sampler: Some(made!(device.CreateSamplerState(&sampler))?),
                blend: made!(device.CreateBlendState(&blend))?,
                list: None,
                quads: vec![],
                views: vec![],
                haze: None,
                context: device.GetImmediateContext()?,
                lock: device.cast()?,
                device: device.clone(),
            };
            stage.resize(video, window)?;
            Ok(stage)
        }
    }

    pub fn resize(&mut self, video: (u32, u32), window: Option<(u32, u32)>) -> Result<()> {
        let (w, h) = (video.0 as f32, video.1 as f32);
        // Colours stand for two pixels each way and lie on the left one.
        let planes = match window {
            Some(size) => vec![(DXGI_FORMAT_B8G8R8A8_UNORM, size, RGB, [w / size.0 as f32, 0.0])],
            None => vec![
                (DXGI_FORMAT_R8_UNORM, video, BRIGHTNESS, [1.0, 0.0]),
                (DXGI_FORMAT_R8G8_UNORM, (video.0 / 2, video.1 / 2), TINT, [2.0, -0.5]),
            ],
        };
        let make = |(format, size, turn, pace): (DXGI_FORMAT, (u32, u32), [f32; 12], [f32; 2])| -> Result<Plane> {
            let mut set = [0f32; 16];
            set[..12].copy_from_slice(&turn);
            set[12..].copy_from_slice(&[w, h, pace[0], pace[1]]);
            let desc = D3D11_BUFFER_DESC { ByteWidth: 64, Usage: D3D11_USAGE_IMMUTABLE, BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32, ..Default::default() };
            let data = D3D11_SUBRESOURCE_DATA { pSysMem: set.as_ptr() as _, ..Default::default() };
            let device = &self.device;
            Ok(Plane { format, port: port(size), set: Some(unsafe { made!(device.CreateBuffer(&desc, Some(&data)))? }) })
        };
        self.planes = planes.into_iter().map(make).collect::<Result<_>>()?;
        Ok(())
    }

    /// `slice`: which picture of the texture, if it holds several.
    pub fn sheet(&self, texture: &ID3D11Texture2D, slice: u32) -> Result<Sheet> {
        let device = &self.device;
        let view = |p: &Plane| unsafe {
            let desc = D3D11_RENDER_TARGET_VIEW_DESC {
                Format: p.format,
                ViewDimension: D3D11_RTV_DIMENSION_TEXTURE2DARRAY,
                Anonymous: D3D11_RENDER_TARGET_VIEW_DESC_0 { Texture2DArray: D3D11_TEX2D_ARRAY_RTV { MipSlice: 0, FirstArraySlice: slice, ArraySize: 1 } },
            };
            made!(device.CreateRenderTargetView(texture, Some(&desc))).map(Some)
        };
        self.planes.iter().map(view).collect::<Result<_>>().map(Sheet)
    }

    /// `quads` as in `screen_only`: the first one tells where the screen lies.
    pub fn draw(&mut self, sheet: &Sheet, quads: &[Quad], screen: &ID3D11Texture2D, pictures: &Pictures) -> Result<()> {
        let _alone = Alone::new(&self.lock);
        let screen = self.view(screen)?;
        let quads = &quads[..quads.len().min(LONGEST)];
        // Nearly every recording: nothing but the screen in its own size.
        let bare = matches!(quads, [_, q] if q.kind == 1 && q.from == [0.0, 0.0, q.at[2] * 2.0, q.at[3] * 2.0] && q.corner == 0.0);
        let bare = bare && self.planes.len() == 2;
        if !bare {
            self.fill(quads)?;
            if quads[1..].iter().any(|q| q.kind == 4) {
                self.haze(&screen)?;
            }
        }
        let mut extra = [const { None }; 7];
        if !bare {
            for (view, picture) in extra.iter_mut().zip([&pictures.atlas].into_iter().chain(&pictures.live)) {
                *view = picture.as_ref().map_or(Ok(None), |p| self.view(p))?;
            }
        }
        let c = &self.context;
        unsafe {
            c.PSSetSamplers(0, Some(std::slice::from_ref(&self.sampler)));
            if bare {
                c.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                c.VSSetShader(&self.all_vs, None);
                c.PSSetShader(&self.plain_ps, None);
                c.PSSetShaderResources(1, Some(&[screen]));
            } else {
                let list = self.list.as_ref().unwrap().1.clone();
                let haze = self.haze.as_ref().and_then(|h| h.steps[1].1.clone());
                let [atlas, a, b, d, e, f, g] = extra;
                c.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
                c.VSSetShader(&self.vs, None);
                c.PSSetShader(&self.ps, None);
                c.VSSetShaderResources(0, Some(std::slice::from_ref(&list)));
                c.PSSetShaderResources(0, Some(&[list.clone(), screen, atlas, haze, a, b, d, e, f, g]));
                c.OMSetBlendState(&self.blend, None, u32::MAX);
            }
            for (plane, view) in self.planes.iter().zip(&sheet.0) {
                c.RSSetViewports(Some(&[plane.port]));
                c.OMSetRenderTargets(Some(std::slice::from_ref(view)), None);
                c.PSSetConstantBuffers(0, Some(std::slice::from_ref(&plane.set)));
                if bare {
                    c.Draw(3, 0);
                } else {
                    c.VSSetConstantBuffers(0, Some(std::slice::from_ref(&plane.set)));
                    c.DrawInstanced(4, quads.len() as u32 - 1, 0, 0);
                }
            }
            c.OMSetRenderTargets(None, None);
            if !bare {
                c.OMSetBlendState(None, None, u32::MAX);
            }
        }
        Ok(())
    }

    /// The pictures are others from now on.
    pub fn forget(&mut self) {
        self.views.clear();
    }

    fn view(&mut self, texture: &ID3D11Texture2D) -> Result<Option<ID3D11ShaderResourceView>> {
        if let Some((_, view)) = self.views.iter().find(|(t, _)| t.as_raw() == texture.as_raw()) {
            return Ok(view.clone());
        }
        let device = &self.device;
        let view = Some(unsafe { made!(device.CreateShaderResourceView(texture, None))? });
        if self.views.len() >= 40 {
            self.views.clear();
        }
        self.views.push((texture.clone(), view.clone()));
        Ok(view)
    }

    fn fill(&mut self, quads: &[Quad]) -> Result<()> {
        if self.quads == quads {
            return Ok(());
        }
        let device = &self.device;
        unsafe {
            if self.list.is_none() {
                let desc = D3D11_BUFFER_DESC {
                    ByteWidth: (size_of::<Quad>() * LONGEST) as u32,
                    Usage: D3D11_USAGE_DYNAMIC,
                    BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                    CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                    MiscFlags: D3D11_RESOURCE_MISC_BUFFER_STRUCTURED.0 as u32,
                    StructureByteStride: size_of::<Quad>() as u32,
                };
                let buffer = made!(device.CreateBuffer(&desc, None))?;
                let view = made!(device.CreateShaderResourceView(&buffer, None))?;
                self.list = Some((buffer, Some(view)));
            }
            let buffer = &self.list.as_ref().unwrap().0;
            let mut to = D3D11_MAPPED_SUBRESOURCE::default();
            self.context.Map(buffer, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut to))?;
            std::ptr::copy_nonoverlapping(quads.as_ptr(), to.pData as *mut Quad, quads.len());
            self.context.Unmap(buffer, 0);
        }
        self.quads.clear();
        self.quads.extend_from_slice(quads);
        Ok(())
    }

    fn haze(&mut self, screen: &Option<ID3D11ShaderResourceView>) -> Result<()> {
        let device = &self.device;
        unsafe {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            screen.as_ref().unwrap().GetResource()?.cast::<ID3D11Texture2D>()?.GetDesc(&mut desc);
            let size = (desc.Width, desc.Height);
            if self.haze.as_ref().is_none_or(|h| h.size != size) {
                let step = |k: u32| -> Result<_> {
                    let small = (size.0.div_ceil(k), size.1.div_ceil(k));
                    let texture = picture(device, small, DXGI_FORMAT_B8G8R8A8_UNORM, D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE, None)?;
                    let target = made!(device.CreateRenderTargetView(&texture, None))?;
                    Ok((Some(target), Some(made!(device.CreateShaderResourceView(&texture, None))?), port(small)))
                };
                self.haze = Some(Haze { size, steps: [step(4)?, step(16)?, step(16)?] });
            }
            let (c, h) = (&self.context, self.haze.as_ref().unwrap());
            c.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            c.VSSetShader(&self.all_vs, None);
            c.PSSetSamplers(0, Some(std::slice::from_ref(&self.sampler)));
            // The result of a step must not still be bound as a source when it is painted again.
            c.PSSetShaderResources(3, Some(&[None]));
            for (shader, from, to) in [(0, screen, 0), (0, &h.steps[0].1, 1), (1, &h.steps[1].1, 2), (2, &h.steps[2].1, 1)] {
                c.PSSetShaderResources(1, Some(&[None]));
                c.OMSetRenderTargets(Some(std::slice::from_ref(&h.steps[to].0)), None);
                c.PSSetShaderResources(1, Some(std::slice::from_ref(from)));
                c.RSSetViewports(Some(&[h.steps[to].2]));
                c.PSSetShader(&self.haze_ps[shader], None);
                c.Draw(3, 0);
            }
            c.OMSetRenderTargets(None, None);
        }
        Ok(())
    }
}

fn port((w, h): (u32, u32)) -> D3D11_VIEWPORT {
    D3D11_VIEWPORT { Width: w as f32, Height: h as f32, MaxDepth: 1.0, ..Default::default() }
}

/// An empty picture on the card, or one with these pixels (four bytes each).
pub fn picture(device: &ID3D11Device, (w, h): (u32, u32), format: DXGI_FORMAT, uses: D3D11_BIND_FLAG, pixels: Option<&[u8]>) -> Result<ID3D11Texture2D> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        BindFlags: uses.0 as u32,
        ..Default::default()
    };
    let data = pixels.map(|p| {
        assert!(p.len() >= w as usize * h as usize * 4);
        D3D11_SUBRESOURCE_DATA { pSysMem: p.as_ptr() as _, SysMemPitch: w * 4, SysMemSlicePitch: 0 }
    });
    unsafe { made!(device.CreateTexture2D(&desc, data.as_ref().map(|d| d as *const _))) }
}
