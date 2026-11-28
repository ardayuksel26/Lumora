#![allow(clippy::collapsible_if, clippy::chunks_exact_to_as_chunks)]
//! lumora-audio: device I/O, mixing, mic DSP and WASAPI process loopback.
//!
//! See the crate-level docs of each module; all audio is f32 at 48 kHz.

mod clock;
mod devices;
mod dsp;
mod engine;
mod loopback;
pub mod mixer;
mod resample;
pub mod vad;

pub use devices::{AudioDevices, list_devices};
pub use engine::AudioEngine;
pub use loopback::{LoopbackSession, LoopbackTarget, start_loopback};

/// Engine configuration. Device names are the strings from [`list_devices`].
#[derive(Debug, Clone)]
pub struct EngineConfig {
    /// `None` = system default.
    pub input_device: Option<String>,
    pub output_device: Option<String>,
    pub noise_suppression: bool,
    pub echo_cancellation: bool,
    /// Voice activation threshold 0.0..=1.0 (0 = always transmit).
    pub vad_threshold: f32,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            input_device: None,
            output_device: None,
            noise_suppression: true,
            echo_cancellation: true,
            vad_threshold: 0.0,
        }
    }
}

/// 10 ms of processed mic audio, mono 48 kHz (480 samples).
#[derive(Debug, Clone)]
pub struct MicFrame {
    pub samples: Vec<f32>,
    /// `media_clock_us` of the first sample.
    pub timestamp_us: u64,
    pub voice_active: bool,
    /// 0..1 for meters (-60..0 dBFS mapped).
    pub level: f32,
}

/// A playback source pulled by the mixer from the audio thread. Must be cheap and non-blocking.
pub trait PlaybackSource: Send {
    /// Fill `out` (interleaved STEREO f32, 48 kHz) -- write silence when nothing is available.
    fn fill(&mut self, out: &mut [f32]);
}

/// Benchmark helper for the probe example: average wall time of one 10 ms DSP frame
/// (render + capture + RNNoise/VAD) with the given toggles.
#[doc(hidden)]
pub fn bench_dsp_frame(aec: bool, ns: bool, frames: usize) -> std::time::Duration {
    let mut p = dsp::MicProcessor::new(aec, ns);
    let mut seed = 1u32;
    let mut noise = move || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        ((seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5) * 0.3
    };
    let mut render = vec![0.0f32; dsp::FRAME];
    let mut cap = vec![0.0f32; dsp::FRAME];
    // warm up
    for _ in 0..100 {
        render.iter_mut().for_each(|x| *x = noise());
        cap.iter_mut().for_each(|x| *x = noise());
        p.process_render(&render);
        p.process_capture(&mut cap, true);
    }
    let mut total = std::time::Duration::ZERO;
    for _ in 0..frames {
        render.iter_mut().for_each(|x| *x = noise());
        cap.iter_mut().for_each(|x| *x = noise());
        let t = std::time::Instant::now();
        if aec {
            p.process_render(&render);
        }
        let info = p.process_capture(&mut cap, true);
        let _ = p.gate(0.5, &info);
        total += t.elapsed();
    }
    total / frames as u32
}
