//! Safe wrapper around native/enc.c, plus the encoder settings themselves.
use crate::config::{Codec, Quality};
use crate::ring::Packet;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::path::Path;

#[repr(C)]
struct RawPkt {
    data: *const u8,
    size: c_int,
    key: c_int,
    pts: i64,
    dts: i64,
}

extern "C" {
    fn cp_set_log(f: extern "C" fn(*const c_char));
    fn cp_enc_open(name: *const c_char, w: c_int, h: c_int, fps: c_int, bitrate: i64, maxrate: i64, bframes: c_int, opts: *const c_char, device: *mut c_void, err: *mut c_char, errlen: c_int) -> *mut c_void;
    fn cp_enc_close(e: *mut c_void);
    fn cp_enc_begin_hw(e: *mut c_void, tex: *mut *mut c_void, slice: *mut c_int) -> c_int;
    fn cp_enc_send_hw(e: *mut c_void, pts: i64) -> c_int;
    fn cp_enc_send_sw(e: *mut c_void, y: *const u8, ys: c_int, uv: *const u8, uvs: c_int, pts: i64) -> c_int;
    fn cp_enc_receive(e: *mut c_void, out: *mut RawPkt) -> c_int;
    fn cp_enc_extradata(e: *mut c_void, size: *mut c_int) -> *const u8;
    fn cp_enc_codec_id(e: *mut c_void) -> c_int;
    fn cp_mux_open(path: *const c_char, codec: c_int, w: c_int, h: c_int, fps: c_int, extra: *const u8, extra_size: c_int, first: *const u8, first_size: c_int, naudio: c_int, names: *const *const c_char, err: *mut c_char, errlen: c_int) -> *mut c_void;
    fn cp_mux_video(m: *mut c_void, data: *const u8, size: c_int, pts: i64, dts: i64, key: c_int) -> c_int;
    fn cp_mux_audio(m: *mut c_void, track: c_int, pcm: *const f32, n: c_int) -> c_int;
    fn cp_mux_close(m: *mut c_void) -> c_int;
}

extern "C" fn log_line(s: *const c_char) {
    let s = unsafe { CStr::from_ptr(s) }.to_string_lossy();
    if !s.is_empty() {
        crate::log(&format!("ffmpeg: {s}"));
    }
}

pub fn init() {
    unsafe { cp_set_log(log_line) }
}

fn buf_str(b: &[c_char]) -> String {
    unsafe { CStr::from_ptr(b.as_ptr()) }.to_string_lossy().into_owned()
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Vendor {
    Amd,
    Nvidia,
    Other,
}

#[derive(Clone, Debug)]
pub struct Attempt {
    pub name: &'static str,
    pub hw: bool,
    pub bframes: i32,
    pub opts: String,
    pub bitrate: i64,
    pub maxrate: i64,
}

/// Encoder configurations to try, best first.
pub fn attempts(vendor: Vendor, codec: Codec, quality: Quality, w: u32, h: u32, fps: u32) -> Vec<Attempt> {
    if let Some(name) = std::env::var("CLIPPLUS_ENCODER").ok().filter(|s| !s.is_empty()) {
        let name: &'static str = Box::leak(name.into_boxed_str());
        return vec![Attempt { name, hw: false, bframes: 0, opts: String::new(), bitrate: 0, maxrate: 0 }];
    }
    // Constant-quality levels: lower is better. High / Ultra / Max.
    let qp = match quality {
        Quality::High => 23,
        Quality::Ultra => 19,
        Quality::Max => 15,
    };
    // Target for the encoders that need a bitrate: bits per pixel, scaled by quality.
    let bpp = match quality {
        Quality::High => 0.15,
        Quality::Ultra => 0.30,
        Quality::Max => 0.50,
    };
    let rate = (w as f64 * h as f64 * fps as f64 * bpp) as i64;
    let codecs: &[Codec] = match codec {
        Codec::Auto => &[Codec::Hevc, Codec::H264],
        Codec::Hevc => &[Codec::Hevc, Codec::H264],
        Codec::Av1 => &[Codec::Av1, Codec::Hevc, Codec::H264],
        Codec::H264 => &[Codec::H264],
    };
    let mut out = vec![];
    for c in codecs {
        match vendor {
            Vendor::Amd => {
                // Fixed quantiser: every frame gets the same quality, however hectic the fight is.
                // AV1 quantisers run 0-255 instead of 0-51.
                let (name, opts) = match c {
                    Codec::Av1 => ("av1_amf", format!("usage=transcoding:quality=quality:rc=cqp:qp_i={0}:qp_p={0}", qp * 5 - 10)),
                    Codec::H264 => ("h264_amf", format!("usage=transcoding:quality=quality:profile=high:rc=cqp:qp_i={0}:qp_p={0}:qp_b={1}", qp, qp + 2)),
                    _ => ("hevc_amf", format!("usage=transcoding:quality=quality:rc=cqp:qp_i={0}:qp_p={0}", qp)),
                };
                out.push(Attempt { name, hw: true, bframes: 0, opts, bitrate: rate, maxrate: 0 });
            }
            Vendor::Nvidia => {
                let (name, q, extra) = match c {
                    Codec::Av1 => ("av1_nvenc", qp + 9, ""),
                    Codec::H264 => ("h264_nvenc", qp, ":profile=high"),
                    _ => ("hevc_nvenc", qp, ":profile=main"),
                };
                let opts = format!("preset=p5:tune=hq:rc=vbr:cq={q}:spatial-aq=1:multipass=disabled:rc-lookahead=0:forced-idr=1{extra}");
                out.push(Attempt { name, hw: true, bframes: 2, opts: format!("{opts}:b_ref_mode=middle"), bitrate: 0, maxrate: rate * 4 });
                out.push(Attempt { name, hw: true, bframes: 0, opts, bitrate: 0, maxrate: rate * 4 });
            }
            Vendor::Other => {}
        }
        if *c != Codec::Av1 {
            let name = if *c == Codec::H264 { "h264_mf" } else { "hevc_mf" };
            out.push(Attempt { name, hw: true, bframes: 0, opts: "hw_encoding=1:rate_control=u_vbr".into(), bitrate: rate, maxrate: 0 });
        }
    }
    out.push(Attempt { name: "h264_mf", hw: false, bframes: 0, opts: "rate_control=u_vbr".into(), bitrate: rate, maxrate: 0 });
    out
}

pub struct Encoder {
    raw: *mut c_void,
}
unsafe impl Send for Encoder {}

impl Encoder {
    pub fn open(a: &Attempt, w: u32, h: u32, fps: u32, device: *mut c_void) -> Result<Self, String> {
        let name = CString::new(a.name).unwrap();
        let opts = CString::new(a.opts.as_str()).unwrap();
        let mut err = [0 as c_char; 256];
        let dev = if a.hw { device } else { std::ptr::null_mut() };
        let raw = unsafe {
            cp_enc_open(name.as_ptr(), w as _, h as _, fps as _, a.bitrate, a.maxrate, a.bframes, opts.as_ptr(), dev, err.as_mut_ptr(), 256)
        };
        if raw.is_null() { Err(buf_str(&err)) } else { Ok(Encoder { raw }) }
    }

    /// Borrow a pooled GPU texture to draw the next frame into. Not reference-counted for the caller.
    pub fn begin_hw(&mut self) -> Result<(*mut c_void, u32), String> {
        let (mut t, mut s) = (std::ptr::null_mut(), 0);
        match unsafe { cp_enc_begin_hw(self.raw, &mut t, &mut s) } {
            rc if rc < 0 => Err(format!("frame pool error {rc}")),
            _ => Ok((t, s as u32)),
        }
    }
    pub fn send_hw(&mut self, pts: i64) -> Result<(), String> {
        check(unsafe { cp_enc_send_hw(self.raw, pts) }, "encode")
    }
    pub fn send_sw(&mut self, y: &[u8], ys: u32, uv: &[u8], uvs: u32, pts: i64) -> Result<(), String> {
        check(unsafe { cp_enc_send_sw(self.raw, y.as_ptr(), ys as _, uv.as_ptr(), uvs as _, pts) }, "encode")
    }
    pub fn receive(&mut self) -> Result<Option<Packet>, String> {
        let mut p = RawPkt { data: std::ptr::null(), size: 0, key: 0, pts: 0, dts: 0 };
        match unsafe { cp_enc_receive(self.raw, &mut p) } {
            1 => {
                let data = unsafe { std::slice::from_raw_parts(p.data, p.size as usize) }.into();
                Ok(Some(Packet { data, pts: p.pts, dts: p.dts, key: p.key != 0 }))
            }
            0 => Ok(None),
            rc => Err(format!("encoder error {rc}")),
        }
    }
    pub fn extradata(&self) -> Vec<u8> {
        let mut n = 0;
        let p = unsafe { cp_enc_extradata(self.raw, &mut n) };
        if p.is_null() || n <= 0 { vec![] } else { unsafe { std::slice::from_raw_parts(p, n as usize) }.to_vec() }
    }
    pub fn codec_id(&self) -> i32 {
        unsafe { cp_enc_codec_id(self.raw) }
    }
}
impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe { cp_enc_close(self.raw) }
    }
}

fn check(rc: c_int, what: &str) -> Result<(), String> {
    if rc < 0 { Err(format!("{what} failed ({rc})")) } else { Ok(()) }
}

pub struct VideoInfo {
    pub codec_id: i32,
    pub w: u32,
    pub h: u32,
    pub fps: u32,
    pub extradata: Vec<u8>,
}

/// Write a finished clip. `audio` tracks are interleaved stereo starting at the first video frame.
pub fn write_clip(path: &Path, v: &VideoInfo, packets: &[Packet], audio: &[(&str, Vec<f32>)]) -> Result<(), String> {
    let first = packets.first().ok_or("nothing recorded yet")?;
    let cpath = CString::new(path.to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
    let names: Vec<CString> = audio.iter().map(|(n, _)| CString::new(*n).unwrap()).collect();
    let ptrs: Vec<*const c_char> = names.iter().map(|n| n.as_ptr()).collect();
    let mut err = [0 as c_char; 256];
    let m = unsafe {
        cp_mux_open(cpath.as_ptr(), v.codec_id, v.w as _, v.h as _, v.fps as _, v.extradata.as_ptr(), v.extradata.len() as _, first.data.as_ptr(), first.data.len() as _, audio.len() as _, ptrs.as_ptr(), err.as_mut_ptr(), 256)
    };
    if m.is_null() {
        return Err(buf_str(&err));
    }
    let base = first.pts;
    let mut pos = 0usize;
    let mut res = Ok(());
    let longest = audio.iter().map(|a| a.1.len()).max().unwrap_or(0);
    let mut write_audio = |upto: usize| -> Result<(), String> {
        while pos < longest && pos / 2 < upto {
            for (t, (_, pcm)) in audio.iter().enumerate() {
                let block = &pcm[pos.min(pcm.len())..(pos + 2048).min(pcm.len())];
                if !block.is_empty() {
                    check(unsafe { cp_mux_audio(m, t as _, block.as_ptr(), (block.len() / 2) as _) }, "audio")?;
                }
            }
            pos += 2048;
        }
        Ok(())
    };
    for p in packets {
        res = write_audio(((p.pts - base).max(0) * 48_000 / v.fps as i64) as usize)
            .and_then(|_| check(unsafe { cp_mux_video(m, p.data.as_ptr(), p.data.len() as _, p.pts - base, p.dts - base, p.key as _) }, "write"));
        if res.is_err() {
            break;
        }
    }
    let res = res.and_then(|_| write_audio(usize::MAX));
    let closed = check(unsafe { cp_mux_close(m) }, "finish file");
    res.and(closed)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Real H.264/HEVC streams with B-frames, prepared by scripts/mux_test.sh, go through the same
    /// writer the app uses. The script then compares every decoded frame with the original.
    #[test]
    fn mux_external_stream() {
        let Some(dir) = std::env::var("CLIPPLUS_MUXTEST").ok().filter(|d| !d.is_empty()) else { return };
        for (name, id) in [("h264", 27), ("hevc", 173)] {
            let bytes = std::fs::read(format!("{dir}/{name}.bin")).unwrap();
            let list = std::fs::read_to_string(format!("{dir}/{name}.txt")).unwrap();
            let (mut at, mut packets) = (0, vec![]);
            for l in list.lines().filter(|l| !l.starts_with('#')) {
                let f: Vec<i64> = l.split(',').take(5).map(|x| x.trim().parse().unwrap()).collect();
                let size = f[4] as usize;
                // Same start offset a clip cut from a long session would have.
                packets.push(Packet { data: bytes[at..at + size].into(), dts: f[1] + 100_000, pts: f[2] + 100_000, key: packets.is_empty() });
                at += size;
            }
            assert_eq!(at, bytes.len());
            let v = VideoInfo { codec_id: id, w: 640, h: 360, fps: 60, extradata: vec![] };
            let pcm = vec![0.1f32; packets.len() * 800 * 2];
            let tracks = [("Mix", pcm.clone()), ("Game", pcm.clone()), ("Microphone", pcm)];
            write_clip(Path::new(&format!("{dir}/{name}_out.mp4")), &v, &packets, &tracks).unwrap();
        }
    }
}
