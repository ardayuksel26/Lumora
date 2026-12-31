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
            (button::Status::Pressed, false) => BG_4,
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

/// Ring around an avatar; green while the person speaks.
pub fn speaking_ring(speaking: bool, size: f32) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        border: Border {
            color: if speaking { SUCCESS } else { Color::TRANSPARENT },
            width: SPEAKING_W,
            radius: (size / 2.0).into(),
        },
        ..Default::default()
    }
}

/// Participant row (a button so it can open the volume popover).
pub fn participant_button(open: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |theme, status| {
        let mut s = nav_row(open)(theme, status);
        s.text_color = TEXT;
        s
    }
}

/// Inline popover card under a participant.
pub fn popover(_: &Theme) -> container::Style {
    container::Style {
        background: Some(BG_2.into()),
        text_color: Some(TEXT),
        border: border(BORDER_STRONG, RADIUS_CARD),
        shadow: float_shadow(4.0, 12.0),
        ..Default::default()
    }
}

pub fn slider_style(_: &Theme, status: slider::Status) -> slider::Style {
    let handle = match status {
        slider::Status::Active => TEXT,
        slider::Status::Hovered => Color::WHITE,
        slider::Status::Dragged => ACCENT_TEXT,
    };
    slider::Style {
        rail: slider::Rail {
            backgrounds: (ACCENT.into(), BG_4.into()),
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
    s.handle.background = ACCENT_TEXT.into();
    s.handle.border_width = 1.0;
    s.handle.border_color = BG_0;
    s
}

/// Live input-level bar; green once above the voice-activity threshold.
pub fn meter(over_threshold: bool) -> impl Fn(&Theme) -> progress_bar::Style {
    move |_| progress_bar::Style {
        background: BG_2.into(),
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
        background: if on { if hovered { ACCENT_HOVER } else { ACCENT } } else if hovered { BORDER_STRONG } else { BG_4 }.into(),
        background_border_width: 0.0,
        background_border_color: Color::TRANSPARENT,
        foreground: if matches!(status, toggler::Status::Disabled { .. }) { TEXT_MUTED } else { Color::WHITE }.into(),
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
        background: if checked { ACCENT.into() } else { BG_2.into() },
        icon_color: Color::WHITE,
        border: Border {
            color: if checked { ACCENT_HOVER } else if hovered { TEXT_FAINT } else { BORDER_STRONG },
            width: 1.5,
            radius: 5.0.into(),
        },
        text_color: Some(TEXT),
    }
}

pub fn pick_list_style(_: &Theme, status: pick_list::Status) -> pick_list::Style {
    let outline = match status {
        pick_list::Status::Active => BORDER,
        pick_list::Status::Hovered => BORDER_STRONG,
        pick_list::Status::Opened { .. } => ACCENT,
    };
    pick_list::Style {
        text_color: TEXT,
        placeholder_color: TEXT_MUTED,
        handle_color: TEXT_MUTED,
        background: BG_2.into(),
        border: border(outline, RADIUS_SM),
    }
}

pub fn menu_style(_: &Theme) -> menu::Style {
    menu::Style {
        background: BG_2.into(),
        border: border(BORDER_STRONG, RADIUS_SM),
        text_color: TEXT,
        selected_text_color: TEXT,
        selected_background: BG_4.into(),
        shadow: float_shadow(6.0, 16.0),
    }
}

/// Look of [`crate::components::icon_button`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconKind {
    /// No chrome until hovered.
    Ghost,
    /// A toggle that is on: neutral fill.
    #[allow(dead_code)] // used by the screen redesign
    Active,
    /// Muted / deafened: red tint.
    #[allow(dead_code)] // used by the screen redesign
    Alert,
}

pub fn icon_kind_button(kind: IconKind) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |theme, status| match kind {
        IconKind::Ghost => toggle_icon_button(false)(theme, status),
        IconKind::Active => toggle_icon_button(true)(theme, status),
        IconKind::Alert => icon_button(true)(theme, status),
    }
}

/// Icon tint matching [`icon_kind_button`].
pub fn icon_kind_color(kind: IconKind, enabled: bool) -> Color {
    match kind {
        _ if !enabled => TEXT_FAINT,
        IconKind::Ghost => TEXT_MUTED,
        IconKind::Active => TEXT,
        IconKind::Alert => DANGER_TEXT,
    }
}
