//! Decides which captured frame goes into which slot of the constant-frame-rate output.
//!
//! The game presents frames whenever it likes; editors need exactly one frame every 1/fps.
//! Taking "whatever is newest" at each tick causes judder, because a frame landing a hair before
//! or after the tick flips between being shown twice and being skipped. Instead we look slightly
//! into the future (the encoder runs a little behind real time) and pick the frame whose own
//! timestamp fits the tick best. When the game runs at about the output rate, we follow it
//! one-to-one and only correct once real drift has built up.
//!
//! All times are in 100 ns units.

pub const SLOTS: usize = 7;

#[derive(Clone, Copy, Debug)]
struct Held {
    slot: usize,
    ts: i64,
    seq: u64,
}

pub struct Pacer {
    epoch: i64,
    interval: f64,
    held: Vec<Held>, // ascending by ts
    last: Option<Held>,
    prev_ts: Option<i64>,
    src_interval: f64,
    seq: u64,
    pub duplicates: u64,
    pub unique: u64,
}

impl Pacer {
    pub fn new(fps: u32, epoch: i64) -> Self {
        let interval = 1e7 / fps as f64;
        Pacer { epoch, interval, held: Vec::new(), last: None, prev_ts: None, src_interval: interval, seq: 0, duplicates: 0, unique: 0 }
    }

    pub fn tick_time(&self, n: i64) -> i64 {
        self.epoch + (n as f64 * self.interval).round() as i64
    }

    /// How long after a tick's nominal time it should be encoded, so its neighbours have arrived.
    pub fn delay(&self) -> i64 {
        (self.interval * 1.5) as i64
    }

    pub fn source_fps(&self) -> f64 {
        1e7 / self.src_interval
    }

    /// Offer a new frame. Returns the slot to copy it into, or None if it isn't worth copying.
    pub fn offer(&mut self, ts: i64) -> Option<usize> {
        if let Some(p) = self.prev_ts {
            let d = (ts - p) as f64;
            if d <= 0.0 {
                return None;
            }
            // Ignore pauses (static menus send no frames) when estimating the game's rate.
            if d < self.interval * 6.0 {
                self.src_interval += (d - self.src_interval) * 0.05;
            }
        }
        self.prev_ts = Some(ts);
        self.seq += 1;
        let seq = self.seq;

        // Fast game: keep only the best candidate per tick. Saves GPU copies and VRAM.
        if self.src_interval < self.interval * 0.6 {
            let tick = |t: i64| ((t - self.epoch) as f64 / self.interval).round() as i64;
            let k = tick(ts);
            if let Some(h) = self.held.last().copied().filter(|h| tick(h.ts) == k) {
                let t = self.tick_time(k);
                if (ts - t).abs() >= (h.ts - t).abs() {
                    return None;
                }
                if self.last.map(|l| l.seq) != Some(h.seq) {
                    let i = self.held.len() - 1;
                    self.held[i] = Held { slot: h.slot, ts, seq };
                    return Some(h.slot);
                }
            }
        }

        let busy = |s: usize| self.held.iter().any(|h| h.slot == s) || self.last.is_some_and(|l| l.slot == s);
        let slot = match (0..SLOTS).find(|&s| !busy(s)) {
            Some(s) => s,
            // Encoder is stalled: recycle the oldest frame that is not on screen right now.
            None => {
                let i = self.held.iter().position(|h| self.last.map(|l| l.seq) != Some(h.seq))?;
                self.held.remove(i).slot
            }
        };
        self.held.push(Held { slot, ts, seq });
        Some(slot)
    }

    /// Choose the frame for output tick `n`. The returned slot stays valid until the next call.
    pub fn pick(&mut self, n: i64) -> Option<usize> {
        let t = self.tick_time(n);
        let last_seq = self.last.map_or(0, |l| l.seq);
        let fresh = |h: &&Held| h.seq > last_seq;
        let nearest = self.held.iter().filter(fresh).min_by_key(|h| (h.ts - t).abs()).copied();
        let next = self.held.iter().find(fresh).copied();

        let ratio = self.src_interval / self.interval;
        let one_to_one = (0.88..1.12).contains(&ratio);
        let mut choice = match next {
            Some(nx) if one_to_one && ((nx.ts - t).abs() as f64) < self.interval * 0.95 => Some(nx),
            _ => nearest,
        };
        // Don't show a frame early if the one already on screen is closer to this tick.
        if let (Some(c), Some(l), false) = (choice, self.last, one_to_one) {
            if (l.ts - t).abs() < (c.ts - t).abs() {
                choice = None;
            }
        }
        // Never pull in a frame from more than one tick ahead.
        if choice.is_some_and(|c| (c.ts - t) as f64 > self.interval && self.last.is_some()) {
            choice = None;
        }
        match choice {
            Some(c) => {
                self.held.retain(|h| h.seq > c.seq);
                self.last = Some(c);
                self.unique += 1;
            }
            None if self.last.is_some() => self.duplicates += 1,
            None => {}
        }
        self.last.map(|l| l.slot)
    }

    #[cfg(test)]
    fn last_ts(&self) -> Option<i64> {
        self.last.map(|l| l.ts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Rng(u64);
    impl Rng {
        fn unit(&mut self) -> f64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % 1_000_000) as f64 / 500_000.0 - 1.0
        }
    }

    /// Returns (repeated ticks, RMS motion error in ms, same two for a naive "newest frame" sampler).
    fn simulate(src_fps: f64, jitter_ms: f64, phase: f64, secs: f64) -> (usize, f64, usize, f64) {
        let mut rng = Rng(0x9E3779B97F4A7C15);
        let i = 1e7 / src_fps;
        let frames: Vec<i64> = (0..(secs * src_fps) as i64)
            .map(|k| ((k as f64 + phase) * i + rng.unit() * jitter_ms * 1e4) as i64 + 1_000_000)
            .collect();
        let mut p = Pacer::new(60, 1_000_000);
        let (mut fi, mut shown, mut naive) = (0, vec![], vec![]);
        for n in 0..((secs - 0.5) * 60.0) as i64 {
            let now = p.tick_time(n) + p.delay();
            while fi < frames.len() && frames[fi] <= now {
                p.offer(frames[fi]);
                fi += 1;
            }
            p.pick(n);
            if n > 60 {
                shown.push(p.last_ts().unwrap());
                let t = p.tick_time(n);
                naive.push(*frames.iter().take_while(|f| **f <= t).last().unwrap());
            }
        }
        let score = |v: &[i64]| {
            let rep = v.windows(2).filter(|w| w[0] == w[1]).count();
            let e: f64 = v.windows(2).map(|w| ((w[1] - w[0]) as f64 / 1e4 - 1000.0 / 60.0).powi(2)).sum();
            (rep, (e / v.len() as f64).sqrt())
        };
        let (a, b) = (score(&shown), score(&naive));
        (a.0, a.1, b.0, b.1)
    }

    #[test]
    fn sixty_fps_game_is_followed_one_to_one_at_any_phase() {
        for phase in [0.0, 0.25, 0.5, 0.75, 0.99] {
            let (rep, err, nrep, nerr) = simulate(60.0, 2.0, phase, 60.0);
            println!("60fps phase {phase}: {rep} repeats {err:.2}ms | naive {nrep} repeats {nerr:.2}ms");
            assert!(rep <= 1, "phase {phase}: {rep} repeats");
        }
        let (_, _, naive_repeats, _) = simulate(60.0, 2.0, 0.0, 60.0);
        assert!(naive_repeats > 500, "the scenario must actually be hard");
    }

    #[test]
    fn slightly_off_rate_only_corrects_for_real_drift() {
        // 59.94 loses one frame every ~16.7 s, so 60 s needs about 4 repeats and no more.
        let (rep, ..) = simulate(59.94, 1.5, 0.3, 60.0);
        assert!(rep <= 6, "{rep}");
    }

    #[test]
    fn fast_game_is_evenly_sampled() {
        for fps in [120.0, 144.0, 165.0, 240.0, 360.0] {
            let (rep, err, _, nerr) = simulate(fps, 0.3, 0.37, 30.0);
            println!("{fps}fps: {rep} repeats {err:.2}ms | naive {nerr:.2}ms");
            assert_eq!(rep, 0, "{fps}");
            assert!(err <= 1000.0 / fps * 0.65, "{fps}: {err}");
        }
    }

    #[test]
    fn stalled_encoder_never_runs_out_of_slots_or_overwrites_the_shown_frame() {
        let mut p = Pacer::new(60, 0);
        p.offer(1);
        let shown = p.pick(0).unwrap();
        for k in 0..500 {
            assert_ne!(p.offer(170_000 * (k + 1)), Some(shown));
        }
        assert!(p.pick(500).is_some());
    }

    #[test]
    fn frozen_game_repeats_last_frame() {
        let mut p = Pacer::new(60, 0);
        assert_eq!(p.pick(0), None);
        p.offer(1);
        let s = p.pick(1);
        assert!(s.is_some());
        assert_eq!(p.pick(2), s);
        assert_eq!(p.duplicates, 1);
    }
}
