//! Opus encode/decode and an adaptive, audio-thread-safe jitter buffer for Lumora.
//!
//! * [`AudioEncoder`]: PCM (48 kHz f32 interleaved) -> 20 ms [`AudioPacket`]s.
//! * [`jitter_buffer`]: split producer (network thread) / consumer (audio thread)
//!   handles that reorder, conceal and time-align packets and output stereo PCM.
//!
//! Opus comes from the `opus` crate (0.4), which statically builds libopus
//! through `opusic-sys` + cmake on all platforms.

mod encoder;
mod jitter;

pub use encoder::AudioEncoder;
pub use jitter::{JitterConsumer, JitterProducer, JitterStats, jitter_buffer};

/// Samples per channel in one 20 ms frame at 48 kHz.
pub(crate) const FRAME_SAMPLES: usize = 960;
/// One frame in microseconds.
pub(crate) const FRAME_US: u64 = 20_000;
