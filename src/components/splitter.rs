//! Vertical splitter handle for resizable side panels, plus the pure width math.
//!
//! The handle is a thin hit area with a 1 px line that lights up on hover / drag. The caller
//! owns the drag state (see `screens::friends::layout`); this module only offers the widget and
//! the clamping rules, which take explicit values so they are unit-testable.

use iced::widget::{Space, container, mouse_area, row};
use iced::{Element, Length, mouse};

use crate::theme;

/// Narrowest side panel.
pub const MIN_PANEL: f32 = 200.0;
/// A side panel may take at most this fraction of the window width.
pub const MAX_FRACTION: f32 = 0.40;
/// The center area always keeps at least this much room.
pub const MIN_CENTER: f32 = 360.0;
/// Hit area of one handle.
pub const HANDLE_W: f32 = 6.0;
/// Default (and double click) widths of the home screen panels.
pub const DEFAULT_LEFT: f32 = 272.0;
pub const DEFAULT_RIGHT: f32 = 320.0;
/// Sanity cap for stored widths (the settings file is user-editable).
const STORED_MAX: f32 = 4000.0;

/// Which panel a handle resizes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    /// Panel on the left edge; its handle sits on the panel's right.
    Left,
    /// Panel on the right edge; its handle sits on the panel's left.
    Right,
}

impl Side {
    /// +1 when dragging right widens the panel, -1 when it narrows it.
    pub fn direction(self) -> f32 {
        match self {
            Side::Left => 1.0,
            Side::Right => -1.0,
        }
    }

    pub fn default_width(self) -> f32 {
        match self {
            Side::Left => DEFAULT_LEFT,
            Side::Right => DEFAULT_RIGHT,
        }
    }
}

/// Largest width a panel may have, given the window and the opposite panel's width
/// (0 when there is none). The minimum wins in tiny windows.
pub fn max_panel(window_w: f32, other_w: f32) -> f32 {
    let by_ratio = window_w * MAX_FRACTION;
    let by_center = window_w - other_w - 2.0 * HANDLE_W - MIN_CENTER;
    by_ratio.min(by_center).max(MIN_PANEL)
}

/// Clamps a panel width to `MIN_PANEL ..= max_panel`; non-finite input becomes `default`.
pub fn clamp_panel(width: f32, window_w: f32, other_w: f32, default: f32) -> f32 {
    let w = if width.is_finite() { width } else { default };
    w.clamp(MIN_PANEL, max_panel(window_w, other_w))
}

/// Effective `(left, right)` widths for this window. `right_shown = false` means there is no
/// right panel (its width is then 0 and does not limit the left one).
pub fn resolve(left: f32, right: f32, window_w: f32, right_shown: bool) -> (f32, f32) {
    let left_alone = clamp_panel(left, window_w, 0.0, DEFAULT_LEFT);
    let right = if right_shown { clamp_panel(right, window_w, left_alone, DEFAULT_RIGHT) } else { 0.0 };
    (clamp_panel(left, window_w, right, DEFAULT_LEFT), right)
}

/// Width of a panel after the cursor moved from `start_x` to `cursor_x` (window coordinates)
/// while the panel was `start_w` wide.
pub fn dragged_width(side: Side, start_w: f32, start_x: f32, cursor_x: f32, window_w: f32, other_w: f32) -> f32 {
    clamp_panel(start_w + side.direction() * (cursor_x - start_x), window_w, other_w, side.default_width())
}

/// Range check for a width read from the settings file (window size unknown at that point).
pub fn sanitize_stored(width: f32, default: f32) -> f32 {
    if width.is_finite() { width.clamp(MIN_PANEL, STORED_MAX) } else { default }
}

/// The handle widget. `on_hover(true/false)` fires on pointer enter / exit.
pub fn handle<'a, M: Clone + 'a>(
    side: Side,
    active: bool,
    on_press: M,
    on_release: M,
    on_reset: M,
    on_hover: impl Fn(bool) -> M,
) -> Element<'a, M> {
    let line = container(Space::new())
        .width(if active { 2 } else { 1 })
        .height(Length::Fill)
        .style(theme::splitter_line(active));
    mouse_area(gutter(side, line.into()))
        .on_press(on_press)
        .on_release(on_release)
        .on_double_click(on_reset)
        .on_enter(on_hover(true))
        .on_exit(on_hover(false))
        .interaction(mouse::Interaction::ResizingHorizontally)
        .into()
}

/// The hit area around a splitter line. The half next to the panel takes the panel colour, so
/// the line is exactly the panel's edge (one hairline, never two).
pub fn gutter<'a, M: 'a>(side: Side, line: Element<'a, M>) -> Element<'a, M> {
    let half = |panel: bool| {
        let fill = container(Space::new()).width(Length::Fill).height(Length::Fill);
        if panel { fill.style(theme::panel) } else { fill.style(theme::root) }
    };
    row![half(side == Side::Left), line, half(side == Side::Right)].width(HANDLE_W).height(Length::Fill).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn width_is_clamped_to_min_and_ratio() {
        let w = 1280.0;
        assert_eq!(clamp_panel(50.0, w, 0.0, 300.0), MIN_PANEL);
        assert_eq!(clamp_panel(300.0, w, 0.0, 300.0), 300.0);
        assert_eq!(clamp_panel(900.0, w, 0.0, 300.0), 512.0);
        assert_eq!(clamp_panel(f32::NAN, w, 0.0, 300.0), 300.0);
        assert_eq!(clamp_panel(f32::INFINITY, w, 0.0, 300.0), 300.0);
    }

    #[test]
    fn center_keeps_its_minimum() {
        // 900 wide, other panel 320: 900 - 320 - 12 - 360 = 208 (< 40% = 360).
        assert_eq!(max_panel(900.0, 320.0), 208.0);
        // Tiny window: the minimum panel width still wins.
        assert_eq!(max_panel(500.0, 320.0), MIN_PANEL);
    }

    #[test]
    fn resolve_never_squeezes_the_center() {
        for win in [900.0_f32, 1000.0, 1280.0, 1920.0] {
            for (l, r) in [(272.0, 320.0), (2000.0, 2000.0), (0.0, 0.0), (500.0, 100.0)] {
                let (el, er) = resolve(l, r, win, true);
                assert!(el >= MIN_PANEL && er >= MIN_PANEL);
                assert!(win - el - er - 2.0 * HANDLE_W >= MIN_CENTER - 0.001, "win {win} l {l} r {r}");
            }
        }
        // Without a right panel the left one may use the whole ratio.
        assert_eq!(resolve(2000.0, 320.0, 1280.0, false), (512.0, 0.0));
    }

    #[test]
    fn window_shrink_reclamps_stored_widths() {
        assert_eq!(resolve(500.0, 320.0, 1600.0, true), (500.0, 320.0));
        let (l, r) = resolve(500.0, 320.0, 1000.0, true);
        assert!(l <= 400.0 && r >= MIN_PANEL && 1000.0 - l - r - 12.0 >= MIN_CENTER - 0.001);
    }

    #[test]
    fn dragging_follows_the_side() {
        let w = 1600.0;
        assert_eq!(dragged_width(Side::Left, 272.0, 272.0, 300.0, w, 320.0), 300.0);
        assert_eq!(dragged_width(Side::Right, 320.0, 1280.0, 1250.0, w, 272.0), 350.0);
        assert_eq!(dragged_width(Side::Left, 272.0, 272.0, -500.0, w, 320.0), MIN_PANEL);
        assert_eq!(dragged_width(Side::Right, 320.0, 1280.0, 0.0, w, 272.0), 640.0);
    }

    #[test]
    fn stored_values_are_sanitized() {
        assert_eq!(sanitize_stored(f32::NAN, 272.0), 272.0);
        assert_eq!(sanitize_stored(10.0, 272.0), MIN_PANEL);
        assert_eq!(sanitize_stored(99999.0, 272.0), 4000.0);
        assert_eq!(sanitize_stored(333.0, 272.0), 333.0);
    }
}
