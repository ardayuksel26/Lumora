//! Voice activity gate: speech probability + energy, with hangover.

/// 10 ms frames; 300 ms hangover so word endings are not clipped.
const HANGOVER_FRAMES: u32 = 30;

#[derive(Debug, Clone, Default)]
pub struct Vad {
    hang: u32,
    pub active: bool,
}

/// Thresholds derived from the user-facing sensitivity slider (0 = always on).
/// Returns `(min_speech_probability, min_rms_dbfs)`.
pub fn thresholds(vad_threshold: f32) -> (f32, f32) {
    let t = vad_threshold.clamp(0.0, 1.0);
    (0.2 + 0.6 * t, -75.0 + 40.0 * t)
}

/// Sensitivity used for the `voice_active` flag when gating is disabled (threshold 0).
pub const DEFAULT_SENSITIVITY: f32 = 0.3;

impl Vad {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one frame. `prob` = speech probability 0..1 (use 1.0 when the DSP has none),
    /// `rms_db` = frame level in dBFS. Returns whether the gate is open for this frame.
    pub fn update(&mut self, vad_threshold: f32, prob: f32, rms_db: f32) -> bool {
        let (pt, et) = thresholds(vad_threshold);
        let speech = prob >= pt && rms_db >= et;
        if speech {
            self.hang = HANGOVER_FRAMES;
            self.active = true;
        } else if self.hang > 0 {
            self.hang -= 1;
            self.active = true;
        } else {
            self.active = false;
        }
        self.active
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_immediately_and_holds_300ms() {
        let mut v = Vad::new();
        assert!(!v.update(0.5, 0.0, -90.0));
        assert!(v.update(0.5, 0.95, -30.0));
        let mut open = 0;
        for _ in 0..100 {
            if v.update(0.5, 0.0, -90.0) {
                open += 1;
            }
        }
        assert_eq!(open, 30);
        assert!(!v.active);
    }

    #[test]
    fn energy_gate_blocks_quiet_speech_prob() {
        let mut v = Vad::new();
        assert!(!v.update(0.9, 0.99, -60.0));
        assert!(v.update(0.9, 0.99, -30.0));
    }

    #[test]
    fn sensitivity_monotonic() {
        let (p1, e1) = thresholds(0.1);
        let (p2, e2) = thresholds(0.9);
        assert!(p2 > p1 && e2 > e1);
    }
}
