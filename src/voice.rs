//! Pure voice-state logic (mute / deafen state machine, volume mapping).

/// Highest volume the sliders allow (200 %).
pub const MAX_GAIN: f32 = 2.0;

/// Slider percent (0..=200) -> gain (0.0..=2.0).
pub fn pct_to_gain(pct: f32) -> f32 {
    if pct.is_finite() { (pct / 100.0).clamp(0.0, MAX_GAIN) } else { 1.0 }
}

/// Gain (0.0..=2.0) -> slider percent (0..=200).
pub fn gain_to_pct(gain: f32) -> f32 {
    if gain.is_finite() { (gain * 100.0).clamp(0.0, MAX_GAIN * 100.0).round() } else { 100.0 }
}

/// My own microphone / headphone state. Deafening implies muting (Discord
/// behaviour); undeafening restores the mute state from before.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VoiceState {
    pub muted: bool,
    pub deafened: bool,
    /// Was I muted when I deafened? Restored on undeafen.
    muted_before_deafen: bool,
}

impl VoiceState {
    pub fn toggle_mute(&mut self) {
        if self.deafened {
            // Unmuting while deafened also undeafens.
            self.deafened = false;
            self.muted = false;
        } else {
            self.muted = !self.muted;
        }
    }

    pub fn toggle_deafen(&mut self) {
        if self.deafened {
            self.deafened = false;
            self.muted = self.muted_before_deafen;
        } else {
            self.muted_before_deafen = self.muted;
            self.deafened = true;
            self.muted = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deafen_implies_mute_and_restores() {
        let mut v = VoiceState::default();
        v.toggle_deafen();
        assert!(v.deafened && v.muted);
        v.toggle_deafen();
        assert!(!v.deafened && !v.muted);
    }

    #[test]
    fn deafen_keeps_prior_mute() {
        let mut v = VoiceState::default();
        v.toggle_mute();
        v.toggle_deafen();
        v.toggle_deafen();
        assert!(!v.deafened && v.muted);
    }

    #[test]
    fn unmute_while_deafened_undeafens() {
        let mut v = VoiceState::default();
        v.toggle_deafen();
        v.toggle_mute();
        assert!(!v.deafened && !v.muted);
    }

    #[test]
    fn volume_mapping() {
        assert_eq!(pct_to_gain(100.0), 1.0);
        assert_eq!(pct_to_gain(250.0), 2.0);
        assert_eq!(pct_to_gain(-5.0), 0.0);
        assert_eq!(pct_to_gain(f32::NAN), 1.0);
        assert_eq!(gain_to_pct(1.5), 150.0);
        assert_eq!(gain_to_pct(9.0), 200.0);
        for p in [0.0, 37.0, 100.0, 200.0] {
            assert_eq!(gain_to_pct(pct_to_gain(p)), p);
        }
    }
}
