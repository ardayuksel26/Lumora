//! Friends / home screen styles.

use super::*;

use iced::widget::{button, container, text};
use iced::{Background, Border, Color, Shadow, Theme};

// --- Friends / home -----------------------------------------------------------

/// Color of the "offline" status dot.
pub const OFFLINE: Color = rgb(0x5C5C70);

/// Sidebar navigation / direct-message row.
pub fn nav_item(active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let bg = match status {
            button::Status::Hovered | button::Status::Pressed => Some(BG_3),
            _ if active => Some(BG_2),
            _ => None,
        };
        button::Style {
            background: bg.map(Background::Color),
            text_color: if active { TEXT } else { TEXT_MUTED },
            border: Border { radius: RADIUS_SM.into(), ..Border::default() },
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

/// Tab in the friends header (selected = raised, no outline).
pub fn tab_button(active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let bg = match status {
            button::Status::Hovered | button::Status::Pressed => Some(BG_3),
            _ if active => Some(BG_3),
            _ => None,
        };
        button::Style {
            background: bg.map(Background::Color),
            text_color: if active { TEXT } else { TEXT_MUTED },
            border: Border { radius: RADIUS_SM.into(), ..Border::default() },
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

/// The primary "Arkadaş ekle" tab: filled accent, outlined while selected.
pub fn add_friend_tab(active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        if active {
            button_style(
                status,
                [Some(with_alpha(ACCENT, 0.16)), Some(with_alpha(ACCENT, 0.26)), Some(with_alpha(ACCENT, 0.12))],
                ACCENT_HOVER,
                with_alpha(ACCENT, 0.6),
            )
        } else {
            button_style(
                status,
                [Some(ACCENT), Some(ACCENT_HOVER), Some(ACCENT_PRESSED)],
                Color::WHITE,
                Color::TRANSPARENT,
            )
        }
    }
}

/// Tone of a round row action button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionTone {
    Normal,
    Success,
    Danger,
}

/// Round icon button shown on friend rows.
pub fn round_action(tone: ActionTone) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let hover = match tone {
            ActionTone::Normal => BG_0,
            ActionTone::Success => with_alpha(SUCCESS, 0.25),
            ActionTone::Danger => with_alpha(DANGER, 0.25),
        };
        let bg = match status {
            button::Status::Hovered | button::Status::Pressed => hover,
            _ => rgb(0x0F0F15),
        };
        button::Style {
            background: Some(Background::Color(if status == button::Status::Disabled { with_alpha(bg, 0.5) } else { bg })),
            text_color: TEXT,
            border: Border { radius: 18.0.into(), ..Border::default() },
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

/// Tint of the icon inside [`round_action`].
pub fn round_action_color(tone: ActionTone, enabled: bool) -> Color {
    if !enabled {
        return with_alpha(TEXT_MUTED, 0.5);
    }
    match tone {
        ActionTone::Normal => TEXT_MUTED,
        ActionTone::Success => SUCCESS,
        ActionTone::Danger => DANGER_HOVER,
    }
}

/// Friend list row (raised while hovered).
pub fn friend_row(hovered: bool) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: if hovered { Some(BG_2.into()) } else { None },
        text_color: Some(TEXT),
        border: Border { radius: RADIUS_SM.into(), ..Border::default() },
        ..Default::default()
    }
}

/// Small red counter (unread messages, pending requests).
pub fn count_badge(_: &Theme) -> container::Style {
    container::Style {
        background: Some(DANGER.into()),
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
        border: border(rgb(0x3A3A4C), RADIUS),
        shadow: Shadow { color: with_alpha(Color::BLACK, 0.5), offset: iced::Vector::new(0.0, 6.0), blur_radius: 24.0 },
        ..Default::default()
    }
}

/// Sidebar user panel at the bottom of the home screen.
pub fn user_panel(_: &Theme) -> container::Style {
    container::Style {
        background: Some(BG_2.into()),
        text_color: Some(TEXT),
        border: border(BORDER, RADIUS),
        ..Default::default()
    }
}

/// Text color for the "Bir odada" status.
pub fn in_room_text(_: &Theme) -> text::Style {
    text::Style { color: Some(ACCENT_HOVER) }
}
