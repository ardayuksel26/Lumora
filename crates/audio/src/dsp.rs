//! Microphone DSP chain, 10 ms mono 48 kHz frames:
//!
//! 1. `sonora` (pure-Rust WebRTC APM port): high-pass filter, AEC3 echo canceller
//!    (far-end = what the mixer played), AGC2 (adaptive digital gain + limiter).
//! 2. `nnnoiseless` (RNNoise): noise suppression and a per-frame speech probability
//!    that feeds the VAD.

use crate::vad::{self, Vad};
use nnnoiseless::DenoiseState;
use sonora::config::{
    AdaptiveDigital, EchoCanceller, GainController2, HighPassFilter,
};
use sonora::{AudioProcessing, Config, StreamConfig};

pub const FRAME: usize = 480;

fn apm_config(aec: bool) -> Config {
    Config {
        high_pass_filter: Some(HighPassFilter::default()),
        echo_canceller: aec.then(EchoCanceller::default),
        noise_suppression: None, // RNNoise does this
        gain_controller2: Some(GainController2 {
            input_volume_controller: false,
            adaptive_digital: Some(AdaptiveDigital {
                headroom_db: 6.0,
                max_gain_db: 18.0,
                initial_gain_db: 0.0,
                max_gain_change_db_per_second: 6.0,
                max_output_noise_level_dbfs: -50.0,
            }),
            fixed_digital: Default::default(),
        }),
        ..Default::default()
    }
}

pub struct MicProcessor {
    apm: AudioProcessing,
    aec: bool,
    ns: bool,
    rnn: Box<DenoiseState<'static>>,
    rnn_primed: bool,
    pub vad: Vad,
    tmp_in: [f32; FRAME],
    tmp_out: [f32; FRAME],
    render_scratch: [f32; FRAME],
}

/// Result of processing one capture frame.
pub struct FrameInfo {
    /// Speech probability 0..1 from RNNoise (1.0 when RNNoise did not run).
    pub speech_prob: f32,
    pub rms_db: f32,
}

pub fn rms_db(frame: &[f32]) -> f32 {
    let e: f32 = frame.iter().map(|x| x * x).sum::<f32>() / frame.len().max(1) as f32;
    10.0 * e.max(1e-12).log10()
}

impl MicProcessor {
    pub fn new(aec: bool, ns: bool) -> Self {
        let apm = AudioProcessing::builder()
            .config(apm_config(aec))
            .capture_config(StreamConfig::new(48000, 1))
            .render_config(StreamConfig::new(48000, 1))
            .build();
        Self {
            apm,
            aec,
            ns,
            rnn: DenoiseState::new(),
            rnn_primed: false,
            vad: Vad::new(),
            tmp_in: [0.0; FRAME],
            tmp_out: [0.0; FRAME],
            render_scratch: [0.0; FRAME],
        }
    }

    pub fn set_toggles(&mut self, aec: bool, ns: bool) {
        if aec != self.aec {
            self.aec = aec;
            self.apm.apply_config(apm_config(aec));
        }
        self.ns = ns;
    }

    pub fn set_delay_ms(&mut self, ms: i32) {
        let _ = self.apm.set_stream_delay_ms(ms);
    }

    /// Far-end (played) mono frame, 480 samples.
    pub fn process_render(&mut self, frame: &[f32]) {
        debug_assert_eq!(frame.len(), FRAME);
        let mut dst = [0.0f32; FRAME];
        self.render_scratch.copy_from_slice(frame);
        let _ = self.apm.process_render_f32(&[&self.render_scratch[..]], &mut [&mut dst[..]]);
    }

    /// Process one capture frame in place. `need_vad` also runs RNNoise when NS is off.
    pub fn process_capture(&mut self, frame: &mut [f32], need_vad: bool) -> FrameInfo {
        debug_assert_eq!(frame.len(), FRAME);
        self.tmp_in.copy_from_slice(frame);
        if self
            .apm
            .process_capture_f32(&[&self.tmp_in[..]], &mut [&mut self.tmp_out[..]])
            .is_ok()
        {
            frame.copy_from_slice(&self.tmp_out);
        }
        let mut prob = 1.0;
        if self.ns || need_vad {
            // RNNoise works on 16-bit-scaled floats.
            for (d, s) in self.tmp_in.iter_mut().zip(frame.iter()) {
                *d = *s * 32768.0;
            }
            let p = self.rnn.process_frame(&mut self.tmp_out, &self.tmp_in);
            prob = p;
            if self.ns {
                if self.rnn_primed {
                    for (d, s) in frame.iter_mut().zip(self.tmp_out.iter()) {
                        *d = (*s / 32768.0).clamp(-1.0, 1.0);
                    }
                } else {
                    // first RNNoise output is a fade-in artefact
                    self.rnn_primed = true;
                    frame.fill(0.0);
                }
            }
        }
        let db = rms_db(frame);
        FrameInfo { speech_prob: prob, rms_db: db }
    }

    /// Gate decision for this frame, `threshold == 0` means "always transmit".
    pub fn gate(&mut self, threshold: f32, info: &FrameInfo) -> (bool, bool) {
        if threshold <= 0.0 {
            let v = self.vad.update(vad::DEFAULT_SENSITIVITY, info.speech_prob, info.rms_db);
            (true, v)
        } else {
            let v = self.vad.update(threshold, info.speech_prob, info.rms_db);
            (v, v)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(n: usize, f: f32, amp: f32, phase: &mut f32) -> Vec<f32> {
        (0..n)
            .map(|_| {
                *phase += 2.0 * std::f32::consts::PI * f / 48000.0;
                amp * phase.sin()
            })
            .collect()
    }

    #[test]
    fn silence_stays_silent_and_not_voice() {
        let mut p = MicProcessor::new(true, true);
        let mut info = None;
        for _ in 0..50 {
            let mut f = vec![0.0f32; FRAME];
            info = Some(p.process_capture(&mut f, true));
            assert!(f.iter().all(|x| x.abs() < 1e-3));
        }
        let info = info.unwrap();
        let (_, voice) = p.gate(0.5, &info);
        assert!(!voice);
    }

    #[test]
    fn aec_reduces_pure_echo() {
        // Capture = delayed copy of render (pure echo, noise-like broadband). AEC3 should attenuate it.
        let mut p = MicProcessor::new(true, false);
        p.set_delay_ms(30);
        let mut seed = 12345u32;
        let mut noise = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            ((seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5) * 0.4
        };
        let delay = 1440; // 30 ms
        let mut hist: Vec<f32> = vec![0.0; delay];
        let (mut first, mut last) = (0.0f32, 0.0f32);
        for i in 0..600 {
            let render: Vec<f32> = (0..FRAME).map(|_| noise()).collect();
            p.process_render(&render);
            hist.extend_from_slice(&render);
            let mut cap: Vec<f32> = hist.drain(..FRAME).collect();
            let e_in = rms_db(&cap);
            p.process_capture(&mut cap, false);
            let e_out = rms_db(&cap);
            if i == 20 {
                first = e_in - e_out;
            }
            if i >= 580 {
                last = last.max(e_in - e_out);
            }
        }
        eprintln!("early attenuation {first:.1} dB, late {last:.1} dB");
        assert!(last > 10.0, "AEC attenuation only {last} dB");
    }

    #[test]
    fn tone_passes_without_gate_issues() {
        let mut p = MicProcessor::new(false, false);
        let mut ph = 0.0;
        let mut out_db = -100.0;
        for _ in 0..100 {
            let mut f = tone(FRAME, 300.0, 0.3, &mut ph);
            p.process_capture(&mut f, false);
            out_db = rms_db(&f);
        }
        assert!(out_db > -25.0, "{out_db}");
    }
}
