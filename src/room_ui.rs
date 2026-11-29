//! Pure UI logic of the room: chat splitter geometry and the auto-hide timing
//! of the video control bar. No iced types, everything takes explicit values
//! so it is unit-testable.

use std::time::{Duration, Instant};

/// Narrowest chat panel.
pub const CHAT_MIN: f32 = 260.0;
/// Default chat panel width (also what a double click on the splitter restores).
pub const CHAT_DEFAULT: f32 = 320.0;
/// The chat may take at most this fraction of the window.
pub const CHAT_MAX_FRACTION: f32 = 0.5;
/// How long the video control bar stays after the last mouse movement.
pub const OVERLAY_HIDE_AFTER: Duration = Duration::from_millis(2500);

/// Clamps a chat width to `CHAT_MIN ..= window / 2` (the minimum wins in tiny windows).
pub fn clamp_chat_width(width: f32, window_w: f32) -> f32 {
    let max = (window_w * CHAT_MAX_FRACTION).max(CHAT_MIN);
    if width.is_finite() { width.clamp(CHAT_MIN, max) } else { CHAT_DEFAULT.clamp(CHAT_MIN, max) }
}

/// Width of a right-docked panel while its left edge is dragged to `cursor_x`
/// (window coordinates). `grip` is half the splitter handle so the cursor
/// stays centered on it.
pub fn dragged_chat_width(cursor_x: f32, window_w: f32, grip: f32) -> f32 {
    clamp_chat_width(window_w - cursor_x + grip, window_w)
}

/// When the video control bar is shown: while the pointer moves over the
/// video (and for [`OVERLAY_HIDE_AFTER`] afterwards), or while it rests on the bar itself.
#[derive(Debug, Clone, Copy, Default)]
pub struct OverlayVisibility {
    /// The pointer is over the video.
    pub hovered: bool,
    /// The pointer is over the bar (keeps it open).
    pub over_bar: bool,
    last_move: Option<Instant>,
}

impl OverlayVisibility {
    pub fn enter(&mut self, now: Instant) {
        self.hovered = true;
        self.last_move = Some(now);
    }

    pub fn exit(&mut self) {
        self.hovered = false;
        self.over_bar = false;
    }

    pub fn moved(&mut self, now: Instant) {
        self.hovered = true;
        self.last_move = Some(now);
    }

    pub fn visible(&self, now: Instant) -> bool {
        self.hovered
            && (self.over_bar || self.last_move.is_some_and(|t| now.saturating_duration_since(t) < OVERLAY_HIDE_AFTER))
    }

    /// Needs a periodic redraw to notice the timeout.
    pub fn counting_down(&self, now: Instant) -> bool {
        self.hovered && !self.over_bar && self.visible(now)
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn chat_width_is_clamped() {
        assert_eq!(clamp_chat_width(100.0, 1280.0), CHAT_MIN);
        assert_eq!(clamp_chat_width(320.0, 1280.0), 320.0);
        assert_eq!(clamp_chat_width(900.0, 1280.0), 640.0);
        // Tiny window: the minimum still wins.
        assert_eq!(clamp_chat_width(400.0, 400.0), CHAT_MIN);
        assert_eq!(clamp_chat_width(f32::NAN, 1280.0), CHAT_DEFAULT);
    }

    #[test]
    fn dragging_left_widens_right_docked_panel() {
        let w = 1280.0;
        assert_eq!(dragged_chat_width(w - 400.0, w, 0.0), 400.0);
        assert_eq!(dragged_chat_width(w - 400.0, w, 3.0), 403.0);
        assert!(dragged_chat_width(w - 100.0, w, 0.0) >= CHAT_MIN);
        assert_eq!(dragged_chat_width(10.0, w, 0.0), 640.0);
        assert_eq!(dragged_chat_width(w + 50.0, w, 0.0), CHAT_MIN);
    }

    #[test]
    fn overlay_hides_after_idle_and_returns_on_move() {
        let t0 = Instant::now();
        let mut o = OverlayVisibility::default();
        assert!(!o.visible(t0));
        o.enter(t0);
        assert!(o.visible(t0 + ms(2400)));
        assert!(!o.visible(t0 + ms(2600)));
        o.moved(t0 + ms(3000));
        assert!(o.visible(t0 + ms(4000)));
        assert!(o.counting_down(t0 + ms(4000)));
        assert!(!o.counting_down(t0 + ms(6000)));
    }

    #[test]
    fn overlay_stays_while_pointer_rests_on_the_bar() {
        let t0 = Instant::now();
        let mut o = OverlayVisibility::default();
        o.enter(t0);
        o.over_bar = true;
        assert!(o.visible(t0 + ms(60_000)));
        assert!(!o.counting_down(t0 + ms(1000)));
        o.exit();
        assert!(!o.visible(t0 + ms(100)));
    }
}
