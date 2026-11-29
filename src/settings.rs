//! Persistent user settings: `<config dir>/lumora/settings.json`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::media::AudioSettings;
use crate::voice::MAX_GAIN;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub audio: AudioSettings,
    /// Per-peer playback gain (0.0..=2.0), keyed by peer id.
    pub peer_volumes: BTreeMap<String, f32>,
    /// Gain of the watched stream's audio (0.0..=2.0).
    pub stream_volume: f32,
    /// Ambiyans modu: soft glow around the watched video.
    pub ambient: bool,
    /// Camera id picked in the settings (`None` = first / default camera).
    pub camera_device: Option<String>,
    /// Chat panel is shown (the header toggle).
    pub chat_visible: bool,
    /// Chat panel width in logical pixels (dragged with the splitter).
    pub chat_width: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            audio: AudioSettings::default(),
            peer_volumes: BTreeMap::new(),
            stream_volume: 1.0,
            ambient: false,
            camera_device: None,
            chat_visible: true,
            chat_width: crate::room_ui::CHAT_DEFAULT,
        }
    }
}

impl Settings {
    /// Clamps everything to its valid range (the file is user-editable).
    pub fn sanitized(mut self) -> Self {
        let fix = |v: f32, default: f32| if v.is_finite() { v.clamp(0.0, MAX_GAIN) } else { default };
        self.stream_volume = fix(self.stream_volume, 1.0);
        self.audio.vad_threshold = if self.audio.vad_threshold.is_finite() {
            self.audio.vad_threshold.clamp(0.0, 1.0)
        } else {
            AudioSettings::default().vad_threshold
        };
        self.chat_width = if self.chat_width.is_finite() {
            self.chat_width.clamp(crate::room_ui::CHAT_MIN, 4000.0)
        } else {
            crate::room_ui::CHAT_DEFAULT
        };
        for v in self.peer_volumes.values_mut() {
            *v = fix(*v, 1.0);
        }
        self
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }

    /// Lenient: unknown/missing fields are fine; garbage yields defaults.
    pub fn from_json(s: &str) -> Self {
        serde_json::from_str::<Settings>(s).unwrap_or_default().sanitized()
    }
}

pub fn path() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("lumora").join("settings.json"))
}

pub fn load() -> Settings {
    path().and_then(|p| std::fs::read_to_string(p).ok()).map(|s| Settings::from_json(&s)).unwrap_or_default()
}

pub fn save(settings: &Settings) {
    if let Some(p) = path()
        && let Err(e) = write_to(&p, settings)
    {
        tracing::warn!("settings could not be saved: {e}");
    }
}

fn write_to(path: &Path, settings: &Settings) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, settings.to_json())?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let mut s = Settings::default();
        s.audio.input_device = Some("Mikrofon (Realtek)".into());
        s.audio.noise_suppression = false;
        s.audio.vad_threshold = 0.4;
        s.peer_volumes.insert("abc".into(), 1.5);
        s.stream_volume = 0.25;
        assert_eq!(Settings::from_json(&s.to_json()), s);
    }

    #[test]
    fn missing_fields_use_defaults() {
        let s = Settings::from_json(r#"{"stream_volume": 0.5, "audio": {"echo_cancellation": false}}"#);
        assert_eq!(s.stream_volume, 0.5);
        assert!(!s.audio.echo_cancellation);
        assert!(s.audio.noise_suppression);
        assert_eq!(s.audio.vad_threshold, 0.15);
    }

    #[test]
    fn chat_layout_defaults_and_persists() {
        let d = Settings::from_json("{}");
        assert!(d.chat_visible);
        assert_eq!(d.chat_width, crate::room_ui::CHAT_DEFAULT);
        let s = Settings::from_json(r#"{"chat_visible": false, "chat_width": 410.5}"#);
        assert!(!s.chat_visible);
        assert_eq!(Settings::from_json(&s.to_json()).chat_width, 410.5);
        assert_eq!(Settings::from_json(r#"{"chat_width": 5}"#).chat_width, crate::room_ui::CHAT_MIN);
    }

    #[test]
    fn garbage_and_out_of_range_are_sane() {
        assert_eq!(Settings::from_json("not json"), Settings::default());
        let s = Settings::from_json(r#"{"stream_volume": 9, "peer_volumes": {"a": -3}, "audio": {"vad_threshold": 4}}"#);
        assert_eq!(s.stream_volume, 2.0);
        assert_eq!(s.peer_volumes["a"], 0.0);
        assert_eq!(s.audio.vad_threshold, 1.0);
    }

    #[test]
    fn write_then_read_file() {
        let dir = std::env::temp_dir().join(format!("lumora-test-{}", std::process::id()));
        let file = dir.join("settings.json");
        let s = Settings { stream_volume: 0.75, ..Settings::default() };
        write_to(&file, &s).unwrap();
        assert_eq!(Settings::from_json(&std::fs::read_to_string(&file).unwrap()), s);
        let _ = std::fs::remove_dir_all(dir);
    }
}
