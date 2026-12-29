//! Raw stereo 48 kHz audio kept on the same clock as the video, so clips stay in sync however long
//! the game has been running. Gaps become silence; clock drift is absorbed one sample at a time.
use std::collections::VecDeque;

pub const RATE: i64 = 48_000;
/// Above this we treat a timestamp jump as a real gap rather than jitter (40 ms).
const GAP: i64 = RATE * 40 / 1000;

pub struct AudioRing {
    buf: VecDeque<f32>,
    /// Position of buf's first stereo frame, in samples on the shared clock.
    start: i64,
    cap: usize,
    drift: f64,
    started: bool,
}

pub fn to_sample(ts: i64) -> i64 {
    (ts as i128 * RATE as i128 / 10_000_000) as i64
}

impl AudioRing {
    pub fn new(seconds: u32) -> Self {
        AudioRing { buf: VecDeque::new(), start: 0, cap: seconds as usize * RATE as usize, drift: 0.0, started: false }
    }

    fn end(&self) -> i64 {
        self.start + (self.buf.len() / 2) as i64
    }

    /// Append interleaved stereo captured at `ts` (100 ns units).
    pub fn write(&mut self, ts: i64, pcm: &[f32]) {
        let at = to_sample(ts);
        if !self.started {
            self.started = true;
            self.start = at;
        }
        let mut pcm = pcm;
        let diff = at - self.end();
        if diff > GAP {
            if diff as usize >= self.cap {
                self.buf.clear();
                self.start = at;
            } else {
                self.buf.extend(std::iter::repeat_n(0.0, diff as usize * 2));
            }
            self.drift = 0.0;
        } else if diff < -GAP {
            let skip = ((-diff) as usize * 2).min(pcm.len());
            pcm = &pcm[skip..];
            self.drift = 0.0;
        } else {
            self.drift += (diff as f64 - self.drift) * 0.05;
        }

        let n = pcm.len() / 2;
        let step = if self.drift > 48.0 { 1 } else if self.drift < -48.0 { -1 } else { 0 };
        if step != 0 && n > 32 {
            // Stretch or shrink this block by a single sample: inaudible, unlike a gap or a skip.
            let m = (n as i64 + step) as usize;
            let k = (n - 1) as f32 / (m - 1) as f32;
            for i in 0..m {
                let p = i as f32 * k;
                let a = (p as usize).min(n - 1);
                let b = (a + 1).min(n - 1);
                let f = p - a as f32;
                for c in 0..2 {
                    self.buf.push_back(pcm[a * 2 + c] * (1.0 - f) + pcm[b * 2 + c] * f);
                }
            }
            self.drift -= step as f64;
        } else {
            self.buf.extend(&pcm[..n * 2]);
        }
        let extra = (self.buf.len() / 2).saturating_sub(self.cap);
        self.buf.drain(..extra * 2);
        self.start += extra as i64;
    }

    /// Read `frames` stereo frames from `ts`; anything we don't have is silence.
    pub fn read(&self, ts: i64, frames: usize) -> Vec<f32> {
        let from = to_sample(ts);
        let mut out = vec![0.0; frames * 2];
        let skip = (self.start - from).max(0) as usize;
        let off = (from - self.start).max(0) as usize;
        for (o, s) in out.iter_mut().skip(skip * 2).zip(self.buf.iter().skip(off * 2)) {
            *o = *s;
        }
        out
    }
}

pub fn mix(a: &[f32], b: &[f32]) -> Vec<f32> {
    a.iter().zip(b).map(|(x, y)| (x + y).clamp(-1.0, 1.0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    const BLOCK: usize = 480;
    fn ts_of(sample: i64) -> i64 {
        1_000_000_000 + sample * 10_000_000 / RATE
    }

    #[test]
    fn gap_becomes_silence_and_later_audio_stays_in_place() {
        let mut r = AudioRing::new(10);
        r.write(ts_of(0), &[0.5; BLOCK * 2]);
        r.write(ts_of(48_000), &[0.25; BLOCK * 2]);
        assert_eq!(r.read(ts_of(100), 1)[0], 0.5);
        assert_eq!(r.read(ts_of(20_000), 1)[0], 0.0);
        assert_eq!(r.read(ts_of(48_010), 1)[0], 0.25);
    }

    #[test]
    fn drifting_clock_stays_in_sync_without_gaps() {
        // Sound card running 200 ppm slow against the system clock for ten minutes.
        let mut r = AudioRing::new(30);
        let mut t = 0.0;
        for _ in 0..60_000 {
            r.write(ts_of(0) + (t * 1e7) as i64, &[1.0; BLOCK * 2]);
            t += BLOCK as f64 / RATE as f64 * 1.0002;
        }
        let err = to_sample(ts_of(0) + (t * 1e7) as i64) - r.end();
        assert!(err.abs() < 150, "{err} samples out of sync");
        assert!(r.buf.iter().all(|s| (*s - 1.0).abs() < 1e-3), "no holes");
    }

    #[test]
    fn capacity_is_bounded_and_reads_outside_are_silent() {
        let mut r = AudioRing::new(1);
        for i in 0..500 {
            r.write(ts_of(i * BLOCK as i64), &[1.0; BLOCK * 2]);
        }
        assert_eq!(r.buf.len(), RATE as usize * 2);
        assert_eq!(r.read(ts_of(0), 10), vec![0.0; 20]);
    }
}
