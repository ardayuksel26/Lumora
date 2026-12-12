//! Capture / encode / decode / network-video facade used by the UI.
//!
//! The UI only talks to [`Media`]. Today it is backed by `mock` (fake sources,
//! synthetic 1080p60 test frames); the integrator replaces the single
//! `mod`/`pub use` pair below with a `real` module exposing the same API.
//! Everything that exists only because of the mock is marked `MOCK-ONLY`.

mod input_inject;

/// Horizontal frame flip for the sender-side camera mirror (shared by real and mock).
pub mod flip;

/// Profile-photo capture/processing (camera snapshot + gallery pick). Independent of the
/// mock/real media backend switch below: it never touches the room or the network.
pub mod avatar;

// --- backend switch (the one line to change) -------------------------------
// `cargo run --features mock-media` uses fake sources and a synthetic feed.
#[cfg(feature = "mock-media")]
mod mock;
#[cfg(feature = "mock-media")]
pub use mock::Media;
#[cfg(not(feature = "mock-media"))]
mod real;
#[cfg(not(feature = "mock-media"))]
mod voice_io;
#[cfg(not(feature = "mock-media"))]
mod camera_io;
#[cfg(not(feature = "mock-media"))]
mod remote;
#[cfg(not(feature = "mock-media"))]
pub use real::Media;
// ----------------------------------------------------------------------------

/// Live numbers of one direction (sending or receiving), polled ~1x/s.
#[derive(Debug, Clone, Default)]
pub struct StreamStats {
    /// Human readable pipeline, e.g. "NVENC H.264" or "mock".
    pub backend: String,
    pub width: u32,
    pub height: u32,
    pub fps: f32,
    pub bitrate_kbps: u32,
    /// End-to-end latency estimate when known.
    pub latency_ms: Option<u32>,
}

#[derive(Debug, Clone, Default)]
pub struct MediaStats {
    pub streaming: Option<StreamStats>,
    pub watching: Option<StreamStats>,
}

/// Resolution choice in the picker ("Kaynak" = native, never scaled).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolutionPreset {
    pub label: &'static str,
    pub max_height: u32,
}

pub const RESOLUTIONS: [ResolutionPreset; 4] = [
    ResolutionPreset { label: "720p", max_height: 720 },
    ResolutionPreset { label: "1080p", max_height: 1080 },
    ResolutionPreset { label: "1440p", max_height: 1440 },
    ResolutionPreset { label: "Kaynak", max_height: u32::MAX },
];
pub const FPS_OPTIONS: [u32; 2] = [30, 60];
/// Defaults: 1080p, 30 fps.
pub const DEFAULT_RESOLUTION: usize = 1;
pub const DEFAULT_FPS: usize = 0;

/// A camera found on this machine; `id` is what `Media::start_camera` takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CameraDevice {
    pub id: String,
    pub name: String,
}

/// Audio devices found on this machine (names are what `AudioSettings` stores).
#[derive(Debug, Clone, Default)]
#[allow(dead_code)] // default_* are part of the facade contract (UI shows "Varsayılan")
pub struct AudioDevices {
    pub inputs: Vec<String>,
    pub outputs: Vec<String>,
    pub default_input: Option<String>,
    pub default_output: Option<String>,
}

/// User audio preferences; `None` devices mean "system default".
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct AudioSettings {
    pub input_device: Option<String>,
    pub output_device: Option<String>,
    pub noise_suppression: bool,
    pub echo_cancellation: bool,
    /// Voice-activity threshold, 0..1.
    pub vad_threshold: f32,
}

impl Default for AudioSettings {
    fn default() -> Self {
        Self {
            input_device: None,
            output_device: None,
            noise_suppression: true,
            echo_cancellation: true,
            vad_threshold: 0.15,
        }
    }
}

/// Combines the two independent selectors into `StreamSettings`.
pub fn settings(resolution: usize, fps: usize, audio: bool) -> lumora_proto::StreamSettings {
    lumora_proto::StreamSettings {
        max_height: RESOLUTIONS[resolution.min(RESOLUTIONS.len() - 1)].max_height,
        fps: FPS_OPTIONS[fps.min(FPS_OPTIONS.len() - 1)],
        audio,
    }
}

/// Output size for a source of `sw`x`sh` under `max_height` (never upscales,
/// aspect kept, both sides even as video codecs require).
pub fn output_size(sw: u32, sh: u32, max_height: u32) -> (u32, u32) {
    if sw == 0 || sh == 0 {
        return (0, 0);
    }
    lumora_codec::output_size(sw, sh, max_height)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_1080p30() {
        let s = settings(DEFAULT_RESOLUTION, DEFAULT_FPS, true);
        assert_eq!((s.max_height, s.fps), (1080, 30));
    }

    #[test]
    fn selectors_are_independent() {
        assert_eq!(settings(0, 0, true), lumora_proto::StreamSettings { max_height: 720, fps: 30, audio: true });
        assert_eq!(settings(2, 1, true).max_height, 1440);
        assert_eq!(settings(3, 0, true).max_height, u32::MAX);
        assert_eq!(settings(99, 99, false).fps, 60); // clamped
    }

    #[test]
    fn audio_flag_passes_through() {
        assert!(settings(1, 1, true).audio);
        assert!(!settings(1, 1, false).audio);
    }

    #[test]
    fn native_keeps_source_size() {
        assert_eq!(output_size(2561, 1441, settings(3, 1, true).max_height), (2560, 1440));
    }

    #[test]
    fn output_size_scales_down_only() {
        assert_eq!(output_size(2560, 1440, 1080), (1920, 1080));
        assert_eq!(output_size(1280, 720, 1440), (1280, 720));
        assert_eq!(output_size(3440, 1440, 1080), (2580, 1080));
        assert_eq!(output_size(1001, 563, 360), (640, 360));
        assert_eq!(output_size(0, 10, 10), (0, 0));
    }
}
