//! In-memory buffer of already-encoded video. Saving is a stream copy, so it costs no quality.
use std::collections::VecDeque;
use std::sync::Arc;

#[derive(Clone)]
pub struct Packet {
    pub data: Arc<[u8]>,
    pub pts: i64,
    pub dts: i64,
    pub key: bool,
}

pub struct VideoRing {
    packets: VecDeque<Packet>,
    bytes: usize,
    max_ticks: i64,
    max_bytes: usize,
}

impl VideoRing {
    pub fn new(seconds: u32, fps: u32, max_bytes: usize) -> Self {
        // One spare second so the clip can start on a keyframe at or before the requested point.
        VideoRing { packets: VecDeque::new(), bytes: 0, max_ticks: ((seconds + 1) * fps) as i64, max_bytes }
    }

    pub fn push(&mut self, p: Packet) {
        let newest = p.dts;
        self.bytes += p.data.len();
        self.packets.push_back(p);
        // Drop whole keyframe groups from the front; a partial group can't be decoded.
        while let Some(second) = self.packets.iter().skip(1).position(|p| p.key).map(|i| i + 1) {
            let too_long = newest - self.packets[second].dts >= self.max_ticks;
            if !too_long && self.bytes <= self.max_bytes {
                break;
            }
            for p in self.packets.drain(..second) {
                self.bytes -= p.data.len();
            }
        }
    }

    /// Packets covering at least the last `ticks`, starting on a keyframe.
    pub fn last(&self, ticks: i64) -> Vec<Packet> {
        let Some(end) = self.packets.iter().map(|p| p.pts).max() else { return vec![] };
        let from = end + 1 - ticks;
        let start = self
            .packets
            .iter()
            .rposition(|p| p.key && p.pts <= from)
            .or_else(|| self.packets.iter().position(|p| p.key));
        start.map_or(vec![], |s| self.packets.iter().skip(s).cloned().collect())
    }

    pub fn ticks(&self) -> i64 {
        match (self.packets.front(), self.packets.back()) {
            (Some(a), Some(b)) => b.dts - a.dts + 1,
            _ => 0,
        }
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fill(r: &mut VideoRing, n: i64, size: usize) {
        for i in 0..n {
            r.push(Packet { data: vec![0u8; size].into(), pts: i, dts: i, key: i % 60 == 0 });
        }
    }

    #[test]
    fn keeps_requested_length_and_starts_on_keyframe() {
        let mut r = VideoRing::new(10, 60, usize::MAX);
        fill(&mut r, 5000, 10);
        let c = r.last(600);
        assert!(c[0].key);
        assert!(c.len() >= 600 && c.len() < 660, "{}", c.len());
        assert_eq!(c.last().unwrap().pts, 4999);
        assert!(r.ticks() <= 12 * 60);
        assert_eq!(r.bytes(), r.ticks() as usize * 10);
    }

    #[test]
    fn memory_cap_wins_over_length() {
        let mut r = VideoRing::new(60, 60, 100_000);
        fill(&mut r, 3600, 1000);
        assert!(r.bytes() <= 100_000);
        assert!(r.last(3600)[0].key);
    }

    #[test]
    fn short_and_empty_buffers() {
        let mut r = VideoRing::new(30, 60, usize::MAX);
        assert!(r.last(100).is_empty());
        fill(&mut r, 90, 1);
        assert_eq!(r.last(1800).len(), 90);
    }
}
