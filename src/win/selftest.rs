//! `clipplus --selftest <folder> [game fps] [seconds] [height]`: runs the real pipeline against a
//! simulated game. Every frame carries its number as black/white squares, and each second starts
//! with a white flash and a beep, so the saved clip can be checked for pacing, colour and sync.
use super::session::Session;
use super::{now, Sleeper};
use crate::audio_ring::AudioRing;
use crate::config::{Config, Quality};
use crate::log;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};

const W: usize = 1280;
const H: usize = 720;
/// RGB patches along the bottom, checked after decoding.
const PATCHES: [[u8; 3]; 8] = [[255, 0, 0], [0, 255, 0], [0, 0, 255], [255, 255, 255], [128, 128, 128], [0, 0, 0], [90, 140, 60], [120, 85, 60]];

fn paint(img: &mut [u8], number: u32, t: f64) {
    let flash = t.fract() < 0.1;
    let bar = (t * 600.0) as usize % (W - 40);
    for y in 0..H {
        for x in 0..W {
            let rgb = if y < 80 {
                let bit = x / 80;
                if number >> bit & 1 == 1 { [255; 3] } else { [0; 3] }
            } else if y >= H - 160 {
                PATCHES[x / 160]
            } else if x < 200 && y < 280 {
                if flash { [255; 3] } else { [0; 3] }
            } else if (bar..bar + 40).contains(&x) {
                [240, 200, 40]
            } else {
                [(x * 255 / W) as u8, (y * 255 / H) as u8, 90]
            };
            let o = (y * W + x) * 4;
            img[o..o + 4].copy_from_slice(&[rgb[2], rgb[1], rgb[0], 255]);
        }
    }
}

pub fn run(args: &[String]) -> i32 {
    let num = |i: usize, d: u32| args.get(i).and_then(|a| a.parse().ok()).unwrap_or(d);
    let folder = args.first().map(Into::into).unwrap_or_else(|| std::env::temp_dir().join("clipplus-selftest"));
    let (game_fps, secs) = (num(1, 144), num(2, 6));
    let cfg = Config { folder, seconds: secs, height: num(3, 0), quality: Quality::Ultra, ..Default::default() };
    let mut s = match Session::start(&cfg, None) {
        Ok(s) => s,
        Err(e) => {
            log(&format!("selftest failed: {e}"));
            return 1;
        }
    };
    let ring = Arc::new(Mutex::new(AudioRing::new(secs + 10)));
    s.test_audio = Some(ring.clone());

    let cursor = super::pointer::test_cursor();
    let sleeper = Sleeper::new();
    // Random phase, so repeated runs cover every alignment between game and recording.
    let t0 = now() + (now() / 10_000 * 7919) % 200_000;
    let interval = 1e7 / game_fps as f64;
    let mut img = vec![0u8; W * H * 4];
    let (mut n, mut audio_pos, mut seed) = (0u32, 0i64, 1u32);
    let end = t0 + (secs as i64 + 3) * 10_000_000;
    let mut skipped = 0;
    let mut saving: Option<std::thread::JoinHandle<_>> = None;
    // Save while the game keeps running, exactly as a key press would.
    while !saving.as_ref().is_some_and(|t| t.is_finished()) {
        if saving.is_none() && now() > end {
            saving = Some(std::thread::spawn(s.saver()));
        }
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let jitter = ((seed >> 16) as f64 / 65535.0 - 0.5) * interval * 0.2;
        let ts = t0 + (n as f64 * interval + jitter) as i64;
        sleeper.until(ts);
        if now() - ts < 40_000_000 / 100 {
            paint(&mut img, n, (ts - t0) as f64 / 1e7);
            // The cursor moves with the frame number, so the check can tell if it lags behind.
            let pointer = super::pointer::Pointer { id: cursor, at: (170 + (n % 64) as i32, 570) };
            let g = s.gpu.lock().unwrap();
            let tex = g.upload(&img, (W as u32, H as u32));
            drop(g);
            if let Err(e) = tex.and_then(|t| s.gpu.lock().unwrap().offer(&t, (0, 0), (W as u32, H as u32), ts, Some(pointer))) {
                log(&format!("selftest: {e}"));
                return 1;
            }
        } else {
            skipped += 1; // this PC can't paint test frames that fast
        }
        n += 1;
        while audio_pos < (now() - t0) * 48_000 / 10_000_000 {
            let block: Vec<f32> = (audio_pos..audio_pos + 480)
                .flat_map(|p| {
                    let t = p as f64 / 48_000.0;
                    let v = if t.fract() < 0.1 { (t * 1000.0 * std::f64::consts::TAU).sin() as f32 * 0.5 } else { 0.0 };
                    [v, v]
                })
                .collect();
            ring.lock().unwrap().write(t0 + audio_pos * 10_000_000 / 48_000, &block);
            audio_pos += 480;
        }
        if let Some(e) = s.error.lock().unwrap().clone() {
            log(&format!("selftest failed: {e}"));
            return 1;
        }
    }
    let r = saving.unwrap().join().unwrap();
    log(&format!("selftest: {n} game frames ({skipped} not painted), {} output frames dropped, {} MB buffered", s.stats.dropped.load(Relaxed), s.stats.ram_mb.load(Relaxed)));
    match r {
        Ok(p) => {
            log(&format!("selftest saved {}", p.display()));
            0
        }
        Err(e) => {
            log(&format!("selftest failed: {e}"));
            1
        }
    }
}
