//! Friends / home screen styles.

use super::*;

use iced::widget::{button, container, text, text_input};
use iced::{Border, Color, Theme};

// --- Friends / home -----------------------------------------------------------

/// Color of the "offline" status dot.
pub const OFFLINE: Color = TEXT_FAINT;

/// The "Arkadaş ekle" tab: the header's primary action, neutral while its page is open.
pub fn add_friend_tab(active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |theme, status| if active { tab(true)(theme, status) } else { primary_button(theme, status) }
}

/// Red helper / error text under a field.
pub fn danger_text(_: &Theme) -> text::Style {
    text::Style { color: Some(DANGER_TEXT) }
}

/// Default text colour (the counterpart of `muted` where the style is chosen at runtime).
pub fn plain(_: &Theme) -> text::Style {
    text::Style { color: Some(TEXT) }
}

/// A field whose last submission failed: red outline until it is edited or focused.
pub fn input_error(theme: &Theme, status: text_input::Status) -> text_input::Style {
    let mut s = input(theme, status);
    if !matches!(status, text_input::Status::Focused { .. }) {
        s.border.color = with_alpha(DANGER, 0.7);
    }
    s
}

/// Friend list row (raised while hovered).
pub fn friend_row(hovered: bool) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: if hovered { Some(BG_2.into()) } else { None },
        text_color: Some(TEXT),
        border: Border { radius: RADIUS_CARD.into(), ..Border::default() },
        ..Default::default()
    }
}

/// Small red counter (unread messages, pending requests).
pub fn count_badge(_: &Theme) -> container::Style {
    container::Style {
        background: Some(DANGER_PRESSED.into()),
        text_color: Some(Color::WHITE),
        border: Border { radius: 9.0.into(), ..Border::default() },
        ..Default::default()
    }
}

/// Online / offline dot on an avatar; `ring` is the surface color behind it.
pub fn status_dot(online: bool, ring: Color) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(if online { SUCCESS } else { OFFLINE }.into()),
        border: Border { color: ring, width: 2.5, radius: 8.0.into() },
        ..Default::default()
    }
}

/// Floating notification card.
pub fn toast_card(_: &Theme) -> container::Style {
    container::Style {
        background: Some(BG_2.into()),
        text_color: Some(TEXT),
        border: border(BORDER_STRONG, RADIUS),
        shadow: float_shadow(6.0, 20.0),
        ..Default::default()
    }
}

/// Text color for the "Bir odada" status.
pub fn in_room_text(_: &Theme) -> text::Style {
    text::Style { color: Some(ACCENT_TEXT) }
}
