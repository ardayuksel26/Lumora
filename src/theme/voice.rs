//! Voice styles: icon buttons, speaking ring, participant rows, sliders, toggles, pick lists.

use super::*;

use iced::widget::{button, checkbox, container, pick_list, progress_bar, slider, toggler};
use iced::overlay::menu;
use iced::{Background, Border, Color, Shadow, Theme};

// --- Voice ----------------------------------------------------------------

/// Square icon button in the voice panel. `alert` = muted/deafened (red).
pub fn icon_button(alert: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let bg = match (status, alert) {
            (button::Status::Hovered, true) => with_alpha(DANGER, 0.26),
            (button::Status::Pressed, true) => with_alpha(DANGER, 0.34),
            (_, true) => with_alpha(DANGER, 0.16),
            (button::Status::Hovered, false) => BG_3,
            (button::Status::Pressed, false) => BG_1,
            _ => Color::TRANSPARENT,
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: TEXT,
            border: Border { radius: RADIUS_SM.into(), ..Border::default() },
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

/// Icon color matching [`icon_button`].
pub fn icon_color(alert: bool) -> Color {
    if alert { DANGER_HOVER } else { TEXT_MUTED }
}

/// Voice panel at the bottom of the sidebar.
pub fn voice_panel(_: &Theme) -> container::Style {
    container::Style {
        background: Some(BG_2.into()),
        text_color: Some(TEXT),
        border: border(BORDER, RADIUS),
        ..Default::default()
    }
}

/// Ring around an avatar; green while the person speaks.
pub fn speaking_ring(speaking: bool, size: f32) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        border: Border {
            color: if speaking { SUCCESS } else { Color::TRANSPARENT },
            width: 2.0,
            radius: (size / 2.0).into(),
        },
        ..Default::default()
    }
}

/// Participant row (a button so it can open the volume popover).
pub fn participant_button(open: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let bg = match status {
            button::Status::Hovered | button::Status::Pressed => Some(BG_2),
            _ if open => Some(BG_2),
            _ => None,
        };
        button::Style {
            background: bg.map(Background::Color),
            text_color: TEXT,
            border: Border { radius: RADIUS_SM.into(), ..Border::default() },
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

/// Inline popover card under a participant.
pub fn popover(_: &Theme) -> container::Style {
    container::Style {
        background: Some(BG_2.into()),
        text_color: Some(TEXT),
        border: border(BORDER, RADIUS_SM),
        ..Default::default()
    }
}

pub fn slider_style(_: &Theme, status: slider::Status) -> slider::Style {
    let handle = match status {
        slider::Status::Active => TEXT,
        slider::Status::Hovered => Color::WHITE,
        slider::Status::Dragged => ACCENT_HOVER,
    };
    slider::Style {
        rail: slider::Rail {
            backgrounds: (ACCENT.into(), BG_3.into()),
            width: 4.0,
            border: Border { radius: 2.0.into(), ..Border::default() },
        },
        handle: slider::Handle {
            shape: slider::HandleShape::Circle { radius: 7.0 },
            background: handle.into(),
            border_width: 0.0,
            border_color: Color::TRANSPARENT,
        },
    }
}

/// Slider laid over a [`meter`]: invisible rail, only the handle shows.
pub fn threshold_slider(_: &Theme, status: slider::Status) -> slider::Style {
    let mut s = slider_style(&Theme::Dark, status);
    s.rail.backgrounds = (Color::TRANSPARENT.into(), Color::TRANSPARENT.into());
    s.handle.shape = slider::HandleShape::Rectangle { width: 4, border_radius: 2.0.into() };
    s.handle.background = ACCENT_HOVER.into();
    s.handle.border_width = 1.0;
    s.handle.border_color = BG_0;
    s
}

/// Live input-level bar; green once above the voice-activity threshold.
pub fn meter(over_threshold: bool) -> impl Fn(&Theme) -> progress_bar::Style {
    move |_| progress_bar::Style {
        background: BG_0.into(),
        bar: if over_threshold { SUCCESS } else { TEXT_MUTED }.into(),
        border: Border { radius: 4.0.into(), width: 1.0, color: BORDER },
    }
}

pub fn toggler_style(_: &Theme, status: toggler::Status) -> toggler::Style {
    let on = match status {
        toggler::Status::Active { is_toggled } | toggler::Status::Hovered { is_toggled } => is_toggled,
        toggler::Status::Disabled { is_toggled } => is_toggled,
    };
    let hovered = matches!(status, toggler::Status::Hovered { .. });
    toggler::Style {
        background: if on { if hovered { ACCENT_HOVER } else { ACCENT } } else { BG_3 }.into(),
        background_border_width: 0.0,
        background_border_color: Color::TRANSPARENT,
        foreground: Color::WHITE.into(),
        foreground_border_width: 0.0,
        foreground_border_color: Color::TRANSPARENT,
        text_color: Some(TEXT),
        border_radius: None,
        padding_ratio: 0.2,
    }
}

pub fn checkbox_style(_: &Theme, status: checkbox::Status) -> checkbox::Style {
    let (checked, hovered) = match status {
        checkbox::Status::Active { is_checked } => (is_checked, false),
        checkbox::Status::Hovered { is_checked } => (is_checked, true),
        checkbox::Status::Disabled { is_checked } => (is_checked, false),
    };
    checkbox::Style {
        background: if checked { ACCENT.into() } else { BG_0.into() },
        icon_color: Color::WHITE,
        border: Border {
            color: if checked || hovered { ACCENT_HOVER } else { rgb(0x3A3A4C) },
            width: 1.5,
            radius: 5.0.into(),
        },
        text_color: Some(TEXT),
    }
}

pub fn pick_list_style(_: &Theme, status: pick_list::Status) -> pick_list::Style {
    let outline = match status {
        pick_list::Status::Active => BORDER,
        pick_list::Status::Hovered => rgb(0x3A3A4C),
        pick_list::Status::Opened { .. } => ACCENT,
    };
    pick_list::Style {
        text_color: TEXT,
        placeholder_color: TEXT_MUTED,
        handle_color: TEXT_MUTED,
        background: BG_0.into(),
        border: border(outline, RADIUS_SM),
    }
}

pub fn menu_style(_: &Theme) -> menu::Style {
    menu::Style {
        background: BG_2.into(),
        border: border(BORDER, RADIUS_SM),
        text_color: TEXT,
        selected_text_color: Color::WHITE,
        selected_background: ACCENT.into(),
        shadow: Shadow { color: with_alpha(Color::BLACK, 0.45), offset: iced::Vector::new(0.0, 6.0), blur_radius: 16.0 },
    }
}
