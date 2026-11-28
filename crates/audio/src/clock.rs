//! Maps a sample counter onto `media_clock_us`, tracking device-clock drift.

pub const RATE: u64 = lumora_proto::AUDIO_SAMPLE_RATE as u64;

/// Converts "sample index since stream start" into a media-clock timestamp.
/// `observe` is called with measured capture times (jittery, but unbiased); the
/// offset follows them with a slow low-pass so timestamps are smooth and still
/// follow clock drift between the audio device and the system clock.
#[derive(Debug, Default)]
pub struct ClockTracker {
    offset_us: Option<f64>,
}

impl ClockTracker {
    pub fn new() -> Self {
        Self::default()
    }

    fn nominal(n: u64) -> f64 {
        n as f64 * 1_000_000.0 / RATE as f64
    }

    /// `n` = index of the first sample of the chunk, `measured_us` = measured capture time of it.
    pub fn observe(&mut self, n: u64, measured_us: u64) -> i64 {
        let off = measured_us as f64 - Self::nominal(n);
        let cur = match self.offset_us {
            None => off,
            Some(o) => {
                let d = off - o;
                if d.abs() > 40_000.0 { off } else { o + d * 0.02 }
            }
        };
        self.offset_us = Some(cur);
        cur as i64
    }
}

/// Timestamp of sample `n` given an offset produced by [`ClockTracker::observe`].
pub fn timestamp_us(offset_us: i64, n: u64) -> u64 {
    (offset_us as f64 + ClockTracker::nominal(n)).max(0.0) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_steady_clock() {
        let mut c = ClockTracker::new();
        let mut off = 0;
        for i in 0..100u64 {
            off = c.observe(i * 480, 1_000_000 + i * 10_000);
        }
        assert!((timestamp_us(off, 100 * 480) as i64 - (1_000_000 + 100 * 10_000)).abs() < 5);
    }

    #[test]
    fn smooths_jitter_and_follows_drift() {
        let mut c = ClockTracker::new();
        let mut off = 0;
        for i in 0..2000u64 {
            let jitter = if i % 2 == 0 { 2000 } else { 0 };
            // device clock is 0.1% slow relative to media clock
            let t = 5_000_000 + (i as f64 * 10_010.0) as u64 + jitter;
            off = c.observe(i * 480, t);
        }
        let want = 5_000_000.0 + 2000.0 * 10_010.0;
        assert!((timestamp_us(off, 2000 * 480) as f64 - want).abs() < 5_000.0);
    }
}
