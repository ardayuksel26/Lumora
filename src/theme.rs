//! Single source of truth for colors and widget styles.

use iced::widget::{button, container, scrollable, text, text_input};
use iced::{Background, Border, Color, Font, Shadow, Theme, font};

// --- Palette -------------------------------------------------------------

const fn rgb(hex: u32) -> Color {
    Color::from_rgb8((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

/// Window background (lowest elevation).
pub const BG_0: Color = rgb(0x0B0B10);
/// Panels / sidebars.
pub const BG_1: Color = rgb(0x121218);
/// Cards, inputs.
pub const BG_2: Color = rgb(0x1A1A23);
/// Hover / raised.
pub const BG_3: Color = rgb(0x242430);

pub const BORDER: Color = rgb(0x2A2A38);
pub const TEXT: Color = rgb(0xEDEDF4);
pub const TEXT_MUTED: Color = rgb(0x8B8B9E);

pub const ACCENT: Color = rgb(0x7C5CFF);
pub const ACCENT_HOVER: Color = rgb(0x8E72FF);
pub const ACCENT_PRESSED: Color = rgb(0x6A49E8);

pub const SUCCESS: Color = rgb(0x3DDC97);
pub const DANGER: Color = rgb(0xF0526B);
pub const DANGER_HOVER: Color = rgb(0xF56B80);
pub const DANGER_PRESSED: Color = rgb(0xD63F57);

const AVATAR_COLORS: [Color; 8] = [
    rgb(0x7C5CFF),
    rgb(0x2F9BFF),
    rgb(0x1FB5A3),
    rgb(0x3DB86B),
    rgb(0xE5A23B),
    rgb(0xE4673F),
    rgb(0xD2467F),
    rgb(0xA24BD8),
];

pub fn avatar_color(index: usize) -> Color {
    AVATAR_COLORS[index % AVATAR_COLORS.len()]
}

pub const RADIUS: f32 = 12.0;
pub const RADIUS_SM: f32 = 8.0;

// --- Fonts ---------------------------------------------------------------

pub const FONT_BYTES: &[u8] = include_bytes!("../assets/fonts/Inter.ttf");
pub const FONT: Font = Font::with_name("Inter");
pub const FONT_BOLD: Font = Font {
    weight: font::Weight::Bold,
    ..Font::with_name("Inter")
};

// --- Theme ---------------------------------------------------------------

pub fn app_theme() -> Theme {
    Theme::custom(
        "Lumora",
        iced::theme::Palette {
            background: BG_0,
            text: TEXT,
            primary: ACCENT,
            success: SUCCESS,
            warning: rgb(0xE5A23B),
            danger: DANGER,
        },
    )
}

pub fn with_alpha(c: Color, a: f32) -> Color {
    Color { a, ..c }
}

fn border(color: Color, radius: f32) -> Border {
    Border { color, width: 1.0, radius: radius.into() }
}

// --- Buttons -------------------------------------------------------------

fn button_style(
    status: button::Status,
    [normal, hover, pressed]: [Option<Color>; 3],
    fg: Color,
    outline: Color,
) -> button::Style {
    let bg = match status {
        button::Status::Active => normal,
        button::Status::Hovered => hover,
        button::Status::Pressed => pressed,
        button::Status::Disabled => normal.map(|c| with_alpha(c, c.a * 0.4)),
    };
    let fg = if status == button::Status::Disabled { with_alpha(fg, 0.45) } else { fg };
    let outline = if status == button::Status::Disabled { with_alpha(outline, outline.a * 0.5) } else { outline };
    button::Style {
        background: bg.map(Background::Color),
        text_color: fg,
        border: border(outline, RADIUS_SM),
        shadow: Shadow::default(),
        snap: true,
    }
}

pub fn primary_button(_: &Theme, status: button::Status) -> button::Style {
    button_style(
        status,
        [Some(ACCENT), Some(ACCENT_HOVER), Some(ACCENT_PRESSED)],
        Color::WHITE,
        Color::TRANSPARENT,
    )
}

pub fn secondary_button(_: &Theme, status: button::Status) -> button::Style {
    button_style(status, [Some(BG_2), Some(BG_3), Some(BG_1)], TEXT, BORDER)
}

#[allow(dead_code)] // part of the style kit, not used yet
pub fn ghost_button(_: &Theme, status: button::Status) -> button::Style {
    button_style(status, [None, Some(BG_2), Some(BG_1)], TEXT_MUTED, Color::TRANSPARENT)
}

pub fn danger_button(_: &Theme, status: button::Status) -> button::Style {
    button_style(
        status,
        [
            Some(with_alpha(DANGER, 0.14)),
            Some(DANGER_HOVER),
            Some(DANGER_PRESSED),
        ],
        match status {
            button::Status::Hovered | button::Status::Pressed => Color::WHITE,
            _ => DANGER,
        },
        with_alpha(DANGER, 0.5),
    )
}

// --- Inputs --------------------------------------------------------------

pub fn input(_: &Theme, status: text_input::Status) -> text_input::Style {
    let outline = match status {
        text_input::Status::Active | text_input::Status::Disabled => BORDER,
        text_input::Status::Hovered => rgb(0x3A3A4C),
        text_input::Status::Focused { .. } => ACCENT,
    };
    text_input::Style {
        background: Background::Color(BG_0),
        border: border(outline, RADIUS_SM),
        icon: TEXT_MUTED,
        placeholder: with_alpha(TEXT_MUTED, 0.7),
        value: TEXT,
        selection: with_alpha(ACCENT, 0.4),
    }
}

// --- Scrollable ----------------------------------------------------------

pub fn scroll(_: &Theme, status: scrollable::Status) -> scrollable::Style {
    let active = matches!(status, scrollable::Status::Hovered { .. } | scrollable::Status::Dragged { .. });
    let thumb = if active { rgb(0x4A4A60) } else { rgb(0x2E2E3E) };
    let rail = scrollable::Rail {
        background: None,
        border: Border { radius: 4.0.into(), ..Border::default() },
        scroller: scrollable::Scroller {
            background: Background::Color(thumb),
            border: Border { radius: 4.0.into(), ..Border::default() },
        },
    };
    scrollable::Style {
        container: container::Style::default(),
        vertical_rail: rail,
        horizontal_rail: rail,
        gap: None,
        auto_scroll: scrollable::AutoScroll {
            background: Background::Color(BG_2),
            border: border(BORDER, 20.0),
            shadow: Shadow::default(),
            icon: TEXT,
        },
    }
}

// --- Containers ----------------------------------------------------------

/// Window-level background.
pub fn root(_: &Theme) -> container::Style {
    container::Style { background: Some(BG_0.into()), text_color: Some(TEXT), ..Default::default() }
}

/// Sidebars, top bar, chat panel.
pub fn panel(_: &Theme) -> container::Style {
    container::Style {
        background: Some(BG_1.into()),
        text_color: Some(TEXT),
        border: border(BORDER, 0.0),
        ..Default::default()
    }
}

/// Rounded elevated card.
pub fn card(_: &Theme) -> container::Style {
    container::Style {
        background: Some(BG_1.into()),
        text_color: Some(TEXT),
        border: border(BORDER, RADIUS),
        shadow: Shadow {
            color: with_alpha(Color::BLACK, 0.45),
            offset: iced::Vector::new(0.0, 8.0),
            blur_radius: 32.0,
        },
        ..Default::default()
    }
}

/// Large media surface (stream area).
pub fn stage(_: &Theme) -> container::Style {
    container::Style {
        background: Some(BG_1.into()),
        text_color: Some(TEXT),
        border: border(BORDER, RADIUS),
        ..Default::default()
    }
}

pub fn pill(_: &Theme) -> container::Style {
    container::Style {
        background: Some(BG_2.into()),
        text_color: Some(TEXT),
        border: border(BORDER, RADIUS_SM),
        ..Default::default()
    }
}

pub fn badge(_: &Theme) -> container::Style {
    container::Style {
        background: Some(with_alpha(ACCENT, 0.18).into()),
        text_color: Some(ACCENT_HOVER),
        border: border(with_alpha(ACCENT, 0.5), 20.0),
        ..Default::default()
    }
}

pub fn error_banner(_: &Theme) -> container::Style {
    container::Style {
        background: Some(with_alpha(DANGER, 0.12).into()),
        text_color: Some(DANGER_HOVER),
        border: border(with_alpha(DANGER, 0.5), RADIUS_SM),
        ..Default::default()
    }
}

pub fn divider(_: &Theme) -> container::Style {
    container::Style { background: Some(BORDER.into()), ..Default::default() }
}

pub fn avatar(color: Color, size: f32) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(color.into()),
        text_color: Some(Color::WHITE),
        border: Border { radius: (size / 2.0).into(), ..Border::default() },
        ..Default::default()
    }
}

// --- Text ----------------------------------------------------------------

pub fn muted(_: &Theme) -> text::Style {
    text::Style { color: Some(TEXT_MUTED) }
}

pub fn accent(_: &Theme) -> text::Style {
    text::Style { color: Some(ACCENT_HOVER) }
}

pub fn success(_: &Theme) -> text::Style {
    text::Style { color: Some(SUCCESS) }
}

#[allow(dead_code)] // part of the style kit, not used yet
pub fn danger(_: &Theme) -> text::Style {
    text::Style { color: Some(DANGER_HOVER) }
}

// --- Screen sharing -------------------------------------------------------

/// Dimmed backdrop behind modals.
pub fn scrim(_: &Theme) -> container::Style {
    container::Style { background: Some(with_alpha(Color::BLACK, 0.68).into()), ..Default::default() }
}

/// Black video surface.
pub fn video_bg(_: &Theme) -> container::Style {
    container::Style {
        background: Some(Color::BLACK.into()),
        border: border(BORDER, RADIUS),
        ..Default::default()
    }
}

/// Translucent bar floating over the video.
pub fn overlay_bar(_: &Theme) -> container::Style {
    container::Style {
        background: Some(with_alpha(Color::BLACK, 0.62).into()),
        text_color: Some(TEXT),
        border: Border { radius: RADIUS_SM.into(), ..Border::default() },
        ..Default::default()
    }
}

/// "CANLI" badge.
pub fn live_badge(_: &Theme) -> container::Style {
    container::Style {
        background: Some(DANGER.into()),
        text_color: Some(Color::WHITE),
        border: Border { radius: 4.0.into(), ..Border::default() },
        ..Default::default()
    }
}

/// Tab / segmented-control button (selected = accent).
pub fn segment_button(active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        if active {
            button_style(
                status,
                [Some(ACCENT), Some(ACCENT_HOVER), Some(ACCENT_PRESSED)],
                Color::WHITE,
                Color::TRANSPARENT,
            )
        } else {
            button_style(status, [Some(BG_2), Some(BG_3), Some(BG_1)], TEXT_MUTED, BORDER)
        }
    }
}

/// Source-picker card.
pub fn source_card(selected: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let bg = match status {
            button::Status::Hovered | button::Status::Pressed => BG_3,
            _ => BG_2,
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: TEXT,
            border: Border {
                color: if selected { ACCENT } else { BORDER },
                width: if selected { 2.0 } else { 1.0 },
                radius: RADIUS.into(),
            },
            shadow: Shadow::default(),
            snap: true,
        }
    }
}
