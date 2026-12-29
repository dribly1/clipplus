//! D3D11 device, the small pool of captured frames, and RGB -> NV12 drawing.
use crate::av::{Encoder, Vendor};
use super::pointer::{self, Pointer};
use crate::pacer::{Pacer, SLOTS};
use std::time::{Duration, Instant};
use windows::core::{s, Interface, Result, PCSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::HMONITOR;

pub type Err = Box<dyn std::error::Error + Send + Sync>;

struct Slot {
    tex: ID3D11Texture2D,
    srv: ID3D11ShaderResourceView,
    rtv: ID3D11RenderTargetView,
    size: (u32, u32),
}

struct Cursor {
    id: isize,
    read_at: Instant,
    size: (u32, u32),
    hot: (i32, i32),
    /// (picture, how to blend it)
    layers: Vec<(ID3D11ShaderResourceView, ID3D11BlendState)>,
}

struct Scaled {
    rtv: ID3D11RenderTargetView,
    srv: ID3D11ShaderResourceView,
    size: (u32, u32),
}

/// Plain textures and CPU copies, for encoders that can't take GPU frames.
struct Readback {
    y: (ID3D11Texture2D, ID3D11RenderTargetView, ID3D11Texture2D),
    uv: (ID3D11Texture2D, ID3D11RenderTargetView, ID3D11Texture2D),
}

pub struct Gpu {
    pub device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    pub vendor: Vendor,
    pub name: String,
    vs: ID3D11VertexShader,
    ps_y: ID3D11PixelShader,
    ps_uv: ID3D11PixelShader,
    ps_scale: ID3D11PixelShader,
    ps_cursor: ID3D11PixelShader,
    over: ID3D11BlendState,
    flip: ID3D11BlendState,
    cursor: Option<Cursor>,
    cb: ID3D11Buffer,
    slots: [Option<Slot>; SLOTS],
    scaled: Option<Scaled>,
    readback: Option<Readback>,
    pub pacer: Option<Pacer>,
    /// Size of the most recent frame offered by the game.
    pub src_size: (u32, u32),
    pub first_ts: Option<i64>,
}

fn compile(entry: PCSTR, target: PCSTR) -> std::result::Result<Vec<u8>, Err> {
    let src = include_str!("convert.hlsl");
    let (mut code, mut errs) = (None, None);
    unsafe {
        let r = D3DCompile(src.as_ptr() as _, src.len(), None, None, None, entry, target, 1 << 15, 0, &mut code, Some(&mut errs));
        if let Err(e) = r {
            let msg = errs.map(|b: ID3DBlob| String::from_utf8_lossy(std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize())).into_owned());
            return Err(format!("shader: {e} {}", msg.unwrap_or_default()).into());
        }
        let b = code.unwrap();
        Ok(std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize()).to_vec())
    }
}

/// The adapter driving `monitor`: capturing there avoids copying frames between two GPUs.
fn pick_adapter(monitor: Option<HMONITOR>) -> Result<IDXGIAdapter1> {
    unsafe {
        let f: IDXGIFactory1 = CreateDXGIFactory1()?;
        let mut i = 0;
        while let Ok(a) = f.EnumAdapters1(i) {
            let mut o = 0;
            while let Ok(out) = a.EnumOutputs(o) {
                if monitor.is_some() && out.GetDesc().map(|d| d.Monitor).ok() == monitor {
                    return Ok(a);
                }
                o += 1;
            }
            i += 1;
        }
        f.EnumAdapters1(0)
    }
}

impl Gpu {
    pub fn new(monitor: Option<HMONITOR>) -> std::result::Result<Self, Err> {
        unsafe {
            let adapter = pick_adapter(monitor)?;
            let desc = adapter.GetDesc1()?;
            let vendor = match desc.VendorId {
                0x1002 | 0x1022 => Vendor::Amd,
                0x10DE => Vendor::Nvidia,
                _ => Vendor::Other,
            };
            let name = String::from_utf16_lossy(desc.Description.split(|c| *c == 0).next().unwrap_or(&[]));
            let (mut device, mut ctx) = (None, None);
            let mut create = |flags| {
                D3D11CreateDevice(
                    &adapter.cast::<IDXGIAdapter>()?,
                    D3D_DRIVER_TYPE_UNKNOWN,
                    HMODULE::default(),
                    flags,
                    Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]),
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut ctx),
                )
            };
            // Video support is what the hardware encoders want; not every driver accepts the flag.
            create(D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT).or_else(|_| create(D3D11_CREATE_DEVICE_BGRA_SUPPORT))?;
            let (device, ctx): (ID3D11Device, ID3D11DeviceContext) = (device.unwrap(), ctx.unwrap());
            if let Ok(mt) = ctx.cast::<ID3D11Multithread>() {
                let _ = mt.SetMultithreadProtected(true);
            }
            // Our work is tiny; let it jump the queue so recording stays even when the game maxes the GPU.
            if let Ok(d) = device.cast::<IDXGIDevice>() {
                let _ = d.SetGPUThreadPriority(7);
            }

            let code = compile(s!("vs"), s!("vs_5_0"))?;
            let mut vs = None;
            device.CreateVertexShader(&code, None, Some(&mut vs))?;
            let ps = |entry| -> std::result::Result<ID3D11PixelShader, Err> {
                let mut p = None;
                device.CreatePixelShader(&compile(entry, s!("ps_5_0"))?, None, Some(&mut p))?;
                Ok(p.unwrap())
            };
            let (ps_y, ps_uv, ps_scale, ps_cursor) = (ps(s!("ps_y"))?, ps(s!("ps_uv"))?, ps(s!("ps_scale"))?, ps(s!("ps_cursor"))?);
            let blend = |src, dst| -> Result<ID3D11BlendState> {
                let mut d = D3D11_BLEND_DESC::default();
                d.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
                    BlendEnable: true.into(),
                    SrcBlend: src,
                    DestBlend: dst,
                    BlendOp: D3D11_BLEND_OP_ADD,
                    SrcBlendAlpha: D3D11_BLEND_ZERO,
                    DestBlendAlpha: D3D11_BLEND_ONE,
                    BlendOpAlpha: D3D11_BLEND_OP_ADD,
                    RenderTargetWriteMask: 7,
                };
                let mut b = None;
                device.CreateBlendState(&d, Some(&mut b))?;
                Ok(b.unwrap())
            };
            let over = blend(D3D11_BLEND_ONE, D3D11_BLEND_INV_SRC_ALPHA)?;
            let flip = blend(D3D11_BLEND_INV_DEST_COLOR, D3D11_BLEND_INV_SRC_COLOR)?;
            let mut cb = None;
            device.CreateBuffer(
                &D3D11_BUFFER_DESC { ByteWidth: 16, Usage: D3D11_USAGE_DEFAULT, BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32, ..Default::default() },
                None,
                Some(&mut cb),
            )?;
            Ok(Gpu {
                vs: vs.unwrap(), ps_y, ps_uv, ps_scale, ps_cursor, over, flip, cursor: None, cb: cb.unwrap(), device, ctx, vendor, name,
                slots: Default::default(), scaled: None, readback: None, pacer: None, src_size: (0, 0), first_ts: None,
            })
        }
    }

    fn texture(&self, size: (u32, u32), format: DXGI_FORMAT, bind: u32, staging: bool) -> Result<ID3D11Texture2D> {
        let d = D3D11_TEXTURE2D_DESC {
            Width: size.0,
            Height: size.1,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: if staging { D3D11_USAGE_STAGING } else { D3D11_USAGE_DEFAULT },
            BindFlags: bind,
            CPUAccessFlags: if staging { D3D11_CPU_ACCESS_READ.0 as u32 } else { 0 },
            MiscFlags: 0,
        };
        let mut t = None;
        unsafe { self.device.CreateTexture2D(&d, None, Some(&mut t))? };
        Ok(t.unwrap())
    }

    fn srv(&self, t: &ID3D11Texture2D) -> Result<ID3D11ShaderResourceView> {
        let mut v = None;
        unsafe { self.device.CreateShaderResourceView(t, None, Some(&mut v))? };
        Ok(v.unwrap())
    }

    /// Take a frame from the game. `origin` and `size` select the part without title bar and borders.
    pub fn offer(&mut self, tex: &ID3D11Texture2D, origin: (u32, u32), size: (u32, u32), ts: i64, pointer: Option<Pointer>) -> Result<()> {
        self.src_size = size;
        self.first_ts.get_or_insert(ts);
        let Some(i) = self.pacer.as_mut().and_then(|p| p.offer(ts)) else { return Ok(()) };
        if self.slots[i].as_ref().map(|s| s.size) != Some(size) {
            let bind = (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32;
            let tex = self.texture(size, DXGI_FORMAT_B8G8R8A8_UNORM, bind, false)?;
            self.slots[i] = Some(Slot { srv: self.srv(&tex)?, rtv: self.rtv(&tex, DXGI_FORMAT_B8G8R8A8_UNORM, None)?, tex, size });
        }
        let b = D3D11_BOX { left: origin.0, top: origin.1, front: 0, right: origin.0 + size.0, bottom: origin.1 + size.1, back: 1 };
        unsafe { self.ctx.CopySubresourceRegion(&self.slots[i].as_ref().unwrap().tex, 0, 0, 0, 0, tex, 0, Some(&b)) };
        if let Some(p) = pointer {
            self.draw_cursor(i, p)?;
        }
        Ok(())
    }

    /// Draw the cursor onto slot `i`, so it stays in step with the frame it belongs to.
    fn draw_cursor(&mut self, i: usize, p: Pointer) -> Result<()> {
        // Handles get reused for new pictures, so look again now and then.
        if !self.cursor.as_ref().is_some_and(|c| c.id == p.id && c.read_at.elapsed() < Duration::from_secs(1)) {
            let Some(img) = pointer::image(p.id) else { return Ok(()) };
            let mut layers = vec![(self.srv(&self.upload(&img.normal, img.size)?)?, self.over.clone())];
            if let Some(v) = &img.invert {
                layers.push((self.srv(&self.upload(v, img.size)?)?, self.flip.clone()));
            }
            self.cursor = Some(Cursor { id: p.id, read_at: Instant::now(), size: img.size, hot: img.hot, layers });
        }
        let (Some(cur), Some(slot)) = (&self.cursor, &self.slots[i]) else { return Ok(()) };
        let at = ((p.at.0 - cur.hot.0) as f32, (p.at.1 - cur.hot.1) as f32);
        let size = (cur.size.0 as f32, cur.size.1 as f32);
        unsafe {
            let c = &self.ctx;
            let k = [size.0, size.1, at.0, at.1];
            c.UpdateSubresource(&self.cb, 0, None, k.as_ptr() as _, 0, 0);
            c.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            c.VSSetShader(&self.vs, None);
            c.PSSetShader(&self.ps_cursor, None);
            c.PSSetConstantBuffers(0, Some(&[Some(self.cb.clone())]));
            c.RSSetViewports(Some(&[D3D11_VIEWPORT { TopLeftX: at.0, TopLeftY: at.1, Width: size.0, Height: size.1, MinDepth: 0.0, MaxDepth: 1.0 }]));
            c.OMSetRenderTargets(Some(&[Some(slot.rtv.clone())]), None);
            for (srv, blend) in &cur.layers {
                c.OMSetBlendState(blend, None, u32::MAX);
                c.PSSetShaderResources(0, Some(&[Some(srv.clone())]));
                c.Draw(3, 0);
            }
            c.OMSetBlendState(None, None, u32::MAX);
            c.PSSetShaderResources(0, Some(&[None]));
            c.OMSetRenderTargets(None, None);
        }
        Ok(())
    }

    fn rtv(&self, t: &ID3D11Texture2D, format: DXGI_FORMAT, slice: Option<u32>) -> Result<ID3D11RenderTargetView> {
        let mut d = D3D11_RENDER_TARGET_VIEW_DESC { Format: format, ..Default::default() };
        match slice {
            Some(s) => {
                d.ViewDimension = D3D11_RTV_DIMENSION_TEXTURE2DARRAY;
                d.Anonymous.Texture2DArray = D3D11_TEX2D_ARRAY_RTV { MipSlice: 0, FirstArraySlice: s, ArraySize: 1 };
            }
            None => d.ViewDimension = D3D11_RTV_DIMENSION_TEXTURE2D,
        }
        let mut v = None;
        unsafe { self.device.CreateRenderTargetView(t, Some(&d), Some(&mut v))? };
        Ok(v.unwrap())
    }

    fn draw(&self, ps: &ID3D11PixelShader, src: &ID3D11ShaderResourceView, src_size: (u32, u32), dst: &ID3D11RenderTargetView, size: (u32, u32)) {
        unsafe {
            let c = &self.ctx;
            let k = [src_size.0 as f32, src_size.1 as f32, size.0 as f32, size.1 as f32];
            c.UpdateSubresource(&self.cb, 0, None, k.as_ptr() as _, 0, 0);
            c.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            c.VSSetShader(&self.vs, None);
            c.PSSetShader(ps, None);
            c.PSSetConstantBuffers(0, Some(&[Some(self.cb.clone())]));
            c.RSSetViewports(Some(&[D3D11_VIEWPORT { Width: size.0 as f32, Height: size.1 as f32, MaxDepth: 1.0, ..Default::default() }]));
            c.OMSetRenderTargets(Some(&[Some(dst.clone())]), None);
            c.PSSetShaderResources(0, Some(&[Some(src.clone())]));
            c.Draw(3, 0);
            c.PSSetShaderResources(0, Some(&[None]));
            c.OMSetRenderTargets(None, None);
        }
    }

    /// Convert slot `i` to the encoder's format and submit it as frame `pts`.
    pub fn encode(&mut self, i: usize, out: (u32, u32), enc: &mut Encoder, hw: bool, pts: i64) -> std::result::Result<(), Err> {
        let slot = self.slots[i].as_ref().ok_or("empty slot")?;
        let (mut srv, mut size) = (slot.srv.clone(), slot.size);
        // Odd window sizes lose one row or column; anything else goes through the scaler.
        if (size.0 & !1, size.1 & !1) != out {
            if self.scaled.as_ref().map(|s| s.size) != Some(out) {
                let t = self.texture(out, DXGI_FORMAT_R8G8B8A8_UNORM, (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32, false)?;
                self.scaled = Some(Scaled { rtv: self.rtv(&t, DXGI_FORMAT_R8G8B8A8_UNORM, None)?, srv: self.srv(&t)?, size: out });
            }
            let s = self.scaled.as_ref().unwrap();
            self.draw(&self.ps_scale, &srv, size, &s.rtv, out);
            (srv, size) = (s.srv.clone(), out);
        }
        let half = (out.0 / 2, out.1 / 2);
        if hw {
            let (raw, slice) = enc.begin_hw()?;
            let tex = unsafe { ID3D11Texture2D::from_raw_borrowed(&raw) }.ok_or("no texture")?;
            let mut d = D3D11_TEXTURE2D_DESC::default();
            unsafe { tex.GetDesc(&mut d) };
            let slice = (d.ArraySize > 1).then_some(slice);
            // The pool may round the texture up; drawing only the visible part is fine.
            self.draw(&self.ps_y, &srv, size, &self.rtv(tex, DXGI_FORMAT_R8_UNORM, slice)?, out);
            self.draw(&self.ps_uv, &srv, size, &self.rtv(tex, DXGI_FORMAT_R8G8_UNORM, slice)?, half);
            unsafe { self.ctx.Flush() };
            enc.send_hw(pts)?;
        } else {
            if self.readback.is_none() {
                let make = |f, s| -> Result<_> {
                    let t = self.texture(s, f, D3D11_BIND_RENDER_TARGET.0 as u32, false)?;
                    Ok((t.clone(), self.rtv(&t, f, None)?, self.texture(s, f, 0, true)?))
                };
                self.readback = Some(Readback { y: make(DXGI_FORMAT_R8_UNORM, out)?, uv: make(DXGI_FORMAT_R8G8_UNORM, half)? });
            }
            let r = self.readback.as_ref().unwrap();
            self.draw(&self.ps_y, &srv, size, &r.y.1, out);
            self.draw(&self.ps_uv, &srv, size, &r.uv.1, half);
            unsafe {
                self.ctx.CopyResource(&r.y.2, &r.y.0);
                self.ctx.CopyResource(&r.uv.2, &r.uv.0);
                let (mut a, mut b) = (D3D11_MAPPED_SUBRESOURCE::default(), D3D11_MAPPED_SUBRESOURCE::default());
                self.ctx.Map(&r.y.2, 0, D3D11_MAP_READ, 0, Some(&mut a))?;
                if let Err(e) = self.ctx.Map(&r.uv.2, 0, D3D11_MAP_READ, 0, Some(&mut b)) {
                    self.ctx.Unmap(&r.y.2, 0);
                    return Err(e.into());
                }
                let y = std::slice::from_raw_parts(a.pData as *const u8, (a.RowPitch * out.1) as usize);
                let uv = std::slice::from_raw_parts(b.pData as *const u8, (b.RowPitch * half.1) as usize);
                let sent = enc.send_sw(y, a.RowPitch, uv, b.RowPitch, pts);
                self.ctx.Unmap(&r.y.2, 0);
                self.ctx.Unmap(&r.uv.2, 0);
                sent?;
            }
        }
        Ok(())
    }

    /// Forget everything tied to the previous output size.
    pub fn reset_output(&mut self) {
        self.scaled = None;
        self.readback = None;
        self.pacer = None;
        self.first_ts = None;
        self.slots = Default::default();
    }

    /// Upload a BGRA image.
    pub fn upload(&self, bgra: &[u8], size: (u32, u32)) -> Result<ID3D11Texture2D> {
        let t = self.texture(size, DXGI_FORMAT_B8G8R8A8_UNORM, D3D11_BIND_SHADER_RESOURCE.0 as u32, false)?;
        unsafe { self.ctx.UpdateSubresource(&t, 0, None, bgra.as_ptr() as _, size.0 * 4, 0) };
        Ok(t)
    }
}
