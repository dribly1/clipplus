//! One recording session: a video source feeding the pacer, the encoder thread, and saving.
use super::audio::{AudioCapture, Source};
use super::capture::{Capture, GameWindow};
use super::gpu::{Err, Gpu};
use super::{now, Sleeper};
use crate::audio_ring::{mix, AudioRing};
use crate::av::{self, Encoder, VideoInfo};
use crate::config::{AudioSource, Config};
use crate::pacer::Pacer;
use crate::ring::VideoRing;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::SystemInformation::GetLocalTime;

/// Encoded video since the last (re)start, and the clock needed to line audio up with it.
struct Buffer {
    ring: VideoRing,
    info: VideoInfo,
    epoch: i64,
}

#[derive(Default)]
pub struct Stats {
    pub buffered_secs: AtomicU64,
    pub source_fps: AtomicU64,
    /// Output frames skipped because the encoder couldn't keep up.
    pub dropped: AtomicU64,
    pub ram_mb: AtomicU64,
}

pub struct Session {
    pub game: Option<GameWindow>,
    pub gpu: Arc<Mutex<Gpu>>,
    pub stats: Arc<Stats>,
    pub error: Arc<Mutex<Option<String>>>,
    cfg: Config,
    buffer: Arc<Mutex<Option<Buffer>>>,
    stop: Arc<AtomicBool>,
    capture: Option<Capture>,
    encoder: Option<std::thread::JoinHandle<()>>,
    audio: Option<AudioCapture>,
    mic: Option<AudioCapture>,
    pub test_audio: Option<Arc<Mutex<AudioRing>>>,
}

impl Session {
    /// With `game: None` nothing is captured; the caller feeds frames itself (self-test).
    pub fn start(cfg: &Config, game: Option<GameWindow>) -> Result<Self, Err> {
        let monitor = game.map(|g| unsafe { MonitorFromWindow(g.handle(), MONITOR_DEFAULTTONEAREST) });
        let gpu = Arc::new(Mutex::new(Gpu::new(monitor)?));
        crate::log(&format!("graphics: {}", gpu.lock().unwrap().name));
        let capture = game.map(|g| Capture::start(gpu.clone(), g, cfg.cursor)).transpose()?;
        let keep = cfg.seconds + 10;
        let audio = game.and_then(|g| match cfg.audio {
            AudioSource::Game => Some(Source::Process(g.pid)),
            AudioSource::Desktop => Some(Source::Desktop),
            AudioSource::Off => None,
        });
        let mic = (cfg.mic && game.is_some()).then_some(Source::Microphone);
        let mut s = Session {
            game,
            gpu,
            stats: Default::default(),
            error: Default::default(),
            cfg: cfg.clone(),
            buffer: Default::default(),
            stop: Default::default(),
            capture,
            encoder: None,
            audio: audio.map(|a| AudioCapture::start(a, keep)),
            mic: mic.map(|m| AudioCapture::start(m, keep)),
            test_audio: None,
        };
        let (gpu, cfg, buffer, stop, stats, error) = (s.gpu.clone(), cfg.clone(), s.buffer.clone(), s.stop.clone(), s.stats.clone(), s.error.clone());
        s.encoder = Some(std::thread::spawn(move || {
            super::raise_priority();
            while !stop.load(Relaxed) {
                if let Err(e) = encode_loop(&gpu, &cfg, &buffer, &stop, &stats) {
                    crate::log(&format!("recording stopped: {e}"));
                    *error.lock().unwrap() = Some(e.to_string());
                    return;
                }
                gpu.lock().unwrap().reset_output();
            }
        }));
        Ok(s)
    }

    /// Save the last `seconds` to a new file. Runs on the calling thread; recording carries on.
    pub fn saver(&self) -> impl FnOnce() -> Result<PathBuf, Err> + Send + 'static {
        let (buffer, cfg) = (self.buffer.clone(), self.cfg.clone());
        let game = self.test_audio.clone().or(self.audio.as_ref().map(|a| a.ring.clone()));
        let mic = self.mic.as_ref().map(|a| a.ring.clone());
        move || {
            // Let the frames around the key press get through the encoder first.
            std::thread::sleep(Duration::from_millis(350));
            let (packets, info, start) = {
                let g = buffer.lock().unwrap();
                let b = g.as_ref().ok_or("nothing recorded yet")?;
                let p = b.ring.last((cfg.seconds * cfg.fps) as i64);
                let first = p.first().ok_or("nothing recorded yet")?.pts;
                let i = &b.info;
                let info = VideoInfo { extradata: i.extradata.clone(), ..*i };
                (p, info, b.epoch + (first as f64 * 1e7 / cfg.fps as f64) as i64)
            };
            let span = packets.iter().map(|p| p.pts).max().unwrap() + 1 - packets[0].pts;
            let frames = (span * 48_000 / cfg.fps as i64) as usize;
            let read = |r: Arc<Mutex<AudioRing>>| r.lock().unwrap().read(start, frames);
            let mut tracks: Vec<(&str, Vec<f32>)> = vec![];
            match (game.map(read), mic.map(read)) {
                (Some(g), Some(m)) => {
                    // Players use the first track, so that's the mix; the others are for editing.
                    tracks.push(("Mix", mix(&g, &m)));
                    tracks.push(("Game", g));
                    tracks.push(("Microphone", m));
                }
                (Some(g), None) => tracks.push(("Game", g)),
                (None, Some(m)) => tracks.push(("Microphone", m)),
                _ => {}
            }
            std::fs::create_dir_all(&cfg.folder)?;
            let t = unsafe { GetLocalTime() };
            let stem = format!("Minecraft {:04}-{:02}-{:02} {:02}-{:02}-{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond);
            let mut path = cfg.folder.join(format!("{stem}.mp4"));
            let mut n = 2;
            while path.exists() {
                path = cfg.folder.join(format!("{stem} ({n}).mp4"));
                n += 1;
            }
            // Write under another name so a half-finished file never looks like a clip.
            let part = path.with_extension("part");
            if let Err(e) = av::write_clip(&part, &info, &packets, &tracks) {
                let _ = std::fs::remove_file(&part);
                return Err(e.into());
            }
            std::fs::rename(&part, &path)?;
            Ok(path)
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        self.capture = None;
        if let Some(t) = self.encoder.take() {
            let _ = t.join();
        }
    }
}

fn output_size(src: (u32, u32), height: u32) -> (u32, u32) {
    if height == 0 || height == src.1 {
        return (src.0 & !1, src.1 & !1);
    }
    let w = (src.0 as f64 * height as f64 / src.1 as f64).round() as u32;
    (w.next_multiple_of(2), height & !1)
}

fn encode_loop(gpu: &Mutex<Gpu>, cfg: &Config, buffer: &Mutex<Option<Buffer>>, stop: &AtomicBool, stats: &Stats) -> Result<(), Err> {
    // Wait for the game to draw something, so we know its size.
    let (first, src) = loop {
        if stop.load(Relaxed) {
            return Ok(());
        }
        let g = gpu.lock().unwrap();
        if let Some(t) = g.first_ts {
            break (t, g.src_size);
        }
        drop(g);
        std::thread::sleep(Duration::from_millis(5));
    };
    let _ = first;
    let out = output_size(src, cfg.height);
    let (vendor, device) = {
        let g = gpu.lock().unwrap();
        (g.vendor, windows::core::Interface::as_raw(&g.device))
    };
    let mut opened = None;
    for a in av::attempts(vendor, cfg.codec, cfg.quality, out.0, out.1, cfg.fps) {
        match Encoder::open(&a, out.0, out.1, cfg.fps, device) {
            Ok(e) => {
                crate::log(&format!("encoder: {} {}x{} {} fps ({})", a.name, out.0, out.1, cfg.fps, a.opts));
                opened = Some((e, a.hw));
                break;
            }
            Err(e) => crate::log(&format!("encoder {} not usable: {e}", a.name)),
        }
    }
    let (mut enc, hw) = opened.ok_or("no working video encoder; update your graphics driver")?;

    // Start the clock only now: opening an encoder can take a second.
    let mut pacer = Pacer::new(cfg.fps, now());
    let epoch = pacer.tick_time(0);
    let delay = pacer.delay();
    pacer.duplicates = 0;
    gpu.lock().unwrap().pacer = Some(pacer);
    let info = VideoInfo { codec_id: enc.codec_id(), w: out.0, h: out.1, fps: cfg.fps, extradata: enc.extradata() };
    *buffer.lock().unwrap() = Some(Buffer { ring: VideoRing::new(cfg.seconds, cfg.fps, cfg.max_ram_mb as usize * 1_000_000), info, epoch });

    let tick = |n: i64| epoch + (n as f64 * 1e7 / cfg.fps as f64).round() as i64;
    let sleeper = Sleeper::new();
    let mut resized_for = 0;
    let mut n = 0;
    while !stop.load(Relaxed) {
        sleeper.until(tick(n) + delay);
        let late = ((now() - tick(n) - delay) as f64 * cfg.fps as f64 / 1e7) as i64;
        if late > 6 {
            // Hopelessly behind (PC froze or went to sleep): skip ahead instead of racing to catch up.
            stats.dropped.fetch_add(late as u64, Relaxed);
            n += late;
        }
        {
            let mut g = gpu.lock().unwrap();
            if let Some(slot) = g.pacer.as_mut().and_then(|p| p.pick(n)) {
                g.encode(slot, out, &mut enc, hw, n)?;
            }
            stats.source_fps.store(g.pacer.as_ref().map_or(0, |p| p.source_fps().round() as u64), Relaxed);
            resized_for = if g.src_size != src { resized_for + 1 } else { 0 };
        }
        while let Some(p) = enc.receive()? {
            let mut b = buffer.lock().unwrap();
            let b = b.as_mut().unwrap();
            if b.info.extradata.is_empty() {
                b.info.extradata = enc.extradata();
            }
            b.ring.push(p);
            stats.buffered_secs.store((b.ring.ticks() / cfg.fps as i64).min(cfg.seconds as i64) as u64, Relaxed);
            stats.ram_mb.store(b.ring.bytes() as u64 / 1_000_000, Relaxed);
        }
        if resized_for > cfg.fps as i64 {
            crate::log("game window changed size; restarting at the new resolution");
            return Ok(());
        }
        n += 1;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn output_sizes_are_even_and_keep_shape() {
        use super::output_size as o;
        assert_eq!(o((1920, 1080), 0), (1920, 1080));
        assert_eq!(o((855, 481), 0), (854, 480));
        assert_eq!(o((1920, 1080), 1440), (2560, 1440));
        assert_eq!(o((1366, 768), 1080), (1922, 1080));
    }
}
