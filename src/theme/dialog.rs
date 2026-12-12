//! Styles of the settings dialogs.

use super::*;

use iced::widget::{button, container};
use iced::{Background, Border, Color, Shadow, Theme};

/// Left category entry: accent-tinted while selected, soft highlight on hover.
pub fn settings_nav(active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let hovered = matches!(status, button::Status::Hovered | button::Status::Pressed);
        let background = if active {
            Some(with_alpha(ACCENT, 0.16))
        } else if hovered {
            Some(BG_2)
        } else {
            None
        };
        button::Style {
            background: background.map(Background::Color),
            text_color: if active {
                ACCENT_HOVER
            } else if hovered {
                TEXT
            } else {
                TEXT_MUTED
            },
            border: Border { color: Color::TRANSPARENT, width: 0.0, radius: RADIUS_SM.into() },
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

/// Card that groups the rows of one settings section.
pub fn settings_group(_: &Theme) -> container::Style {
    container::Style {
        background: Some(BG_2.into()),
        text_color: Some(TEXT),
        border: border(BORDER, RADIUS),
        ..Default::default()
    }
}
