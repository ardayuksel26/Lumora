//! Small free helpers of the room screen.

use super::*;

/// Icon + label of the voice status line under my name.
pub(super) fn voice_status(v: &VoiceState) -> &'static str {
    if v.deafened {
        "Kulaklık kapalı"
    } else if v.muted {
        "Mikrofon kapalı"
    } else {
        "Ses bağlı"
    }
}

/// Stream-volume icon for a gain.
pub(super) fn volume_icon(gain: f32) -> Icon {
    if gain <= 0.0 {
        Icon::VolumeX
    } else if gain < 0.5 {
        Icon::Volume1
    } else {
        Icon::Volume2
    }
}

pub(super) fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

pub(super) fn scroll_to_end() -> Task<Message> {
    operation::snap_to_end(CHAT_SCROLL)
}

pub(super) fn set_fullscreen(on: bool) -> Task<Message> {
    let mode = if on { window::Mode::Fullscreen } else { window::Mode::Windowed };
    window::oldest().and_then(move |id| window::set_mode(id, mode))
}

/// Shortens `s` to at most `max` characters, adding an ellipsis.
pub fn ellipsize(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let head: String = s.chars().take(max.saturating_sub(1)).collect();
        format!("{}…", head.trim_end())
    }
}

/// Lines of the stats overlay.
pub(super) fn stats_lines(s: Option<&StreamStats>, ui_fps: f32) -> Vec<String> {
    let mut lines = vec!["İstatistikler".to_string()];
    match s {
        Some(s) => {
            lines.push(format!("Çözünürlük : {}x{}", s.width, s.height));
            lines.push(format!("FPS (akış) : {:.0}", s.fps));
            lines.push(format!("FPS (ekran): {ui_fps:.0}"));
            lines.push(format!("Bitrate    : {} kbps", s.bitrate_kbps));
            lines.push(format!("Arka uç    : {}", s.backend));
            lines.push(match s.latency_ms {
                Some(ms) => format!("Gecikme    : {ms} ms"),
                None => "Gecikme    : -".to_string(),
            });
        }
        None => lines.push("Veri bekleniyor…".to_string()),
    }
    lines
}
