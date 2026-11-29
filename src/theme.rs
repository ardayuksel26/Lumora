//! Single source of truth for colors and widget styles.

use iced::widget::{button, checkbox, container, pick_list, progress_bar, scrollable, slider, text, text_input, toggler};
use iced::overlay::menu;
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

// --- Participant grid & call controls ---------------------------------------

fn mix(a: Color, b: Color, t: f32) -> Color {
    Color::from_rgb(a.r + (b.r - a.r) * t, a.g + (b.g - a.g) * t, a.b + (b.b - a.b) * t)
}

/// Participant tile: dark with a faint tint of the user's color; green border while speaking.
pub fn tile(speaking: bool, tint: Color) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(mix(BG_2, tint, 0.10).into()),
        text_color: Some(TEXT),
        border: Border {
            color: if speaking { SUCCESS } else { BORDER },
            width: if speaking { 3.0 } else { 1.0 },
            radius: RADIUS.into(),
        },
        ..Default::default()
    }
}

/// Screen-share tile (neutral, darker than a participant tile).
pub fn stream_tile(live: bool) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(BG_1.into()),
        text_color: Some(TEXT),
        border: Border { color: if live { with_alpha(DANGER, 0.6) } else { BORDER }, width: 1.0, radius: RADIUS.into() },
        ..Default::default()
    }
}

/// "Invite your friends" tile: same size as a participant tile, subdued.
pub fn invite_tile(_: &Theme) -> container::Style {
    container::Style {
        background: Some(BG_1.into()),
        text_color: Some(TEXT),
        border: Border { color: with_alpha(ACCENT, 0.35), width: 1.0, radius: RADIUS.into() },
        ..Default::default()
    }
}

/// Name label floating on a tile.
pub fn tile_label(_: &Theme) -> container::Style {
    container::Style {
        background: Some(with_alpha(Color::BLACK, 0.6).into()),
        text_color: Some(TEXT),
        border: Border { radius: 6.0.into(), ..Border::default() },
        ..Default::default()
    }
}

/// Look of a round button in the call control bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallKind {
    Normal,
    /// Muted / deafened (red tint).
    Alert,
    /// Toggled on, e.g. while sharing the screen.
    Active,
    /// The red "leave" button.
    Leave,
}

pub fn call_button(kind: CallKind) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let (idle, hover, press) = match kind {
            CallKind::Normal => (BG_3, rgb(0x31313F), BG_2),
            CallKind::Alert => (with_alpha(DANGER, 0.2), with_alpha(DANGER, 0.32), with_alpha(DANGER, 0.4)),
            CallKind::Active => (ACCENT, ACCENT_HOVER, ACCENT_PRESSED),
            CallKind::Leave => (DANGER, DANGER_HOVER, DANGER_PRESSED),
        };
        let bg = match status {
            button::Status::Hovered => hover,
            button::Status::Pressed => press,
            _ => idle,
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: TEXT,
            border: Border { radius: 24.0.into(), ..Border::default() },
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

/// Icon tint matching [`call_button`].
pub fn call_icon_color(kind: CallKind) -> Color {
    match kind {
        CallKind::Normal => TEXT,
        CallKind::Alert => DANGER_HOVER,
        CallKind::Active | CallKind::Leave => Color::WHITE,
    }
}

/// Square icon button that is accent-tinted while `on` (panel toggles).
pub fn toggle_icon_button(on: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let bg = match (status, on) {
            (button::Status::Hovered, _) => BG_3,
            (_, true) => with_alpha(ACCENT, 0.2),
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

/// Header strip of the center column and the chat.
pub fn header_bar(_: &Theme) -> container::Style {
    container::Style {
        background: Some(BG_0.into()),
        text_color: Some(TEXT),
        border: Border { color: BORDER, width: 0.0, radius: 0.0.into() },
        ..Default::default()
    }
}

/// Small bold "section header" text in the sidebar.
pub fn section(_: &Theme) -> text::Style {
    text::Style { color: Some(TEXT_MUTED) }
}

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

// --- Watch party: reactions, pointer, countdown, toasts ------------------------

/// Small emoji button of the reaction bar.
pub fn emoji_button(_: &Theme, status: button::Status) -> button::Style {
    let bg = match status {
        button::Status::Hovered => Some(with_alpha(Color::WHITE, 0.16)),
        button::Status::Pressed => Some(with_alpha(Color::WHITE, 0.26)),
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

/// Pulsing laser-pointer ring in the sender's color; `alpha` fades it out.
pub fn pointer_ring(color: Color, alpha: f32, size: f32) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(with_alpha(color, 0.18 * alpha).into()),
        border: Border { color: with_alpha(color, alpha), width: 3.0, radius: (size / 2.0).into() },
        shadow: Shadow { color: with_alpha(color, 0.55 * alpha), offset: iced::Vector::ZERO, blur_radius: 12.0 },
        ..Default::default()
    }
}

/// Name tag under a pointer ring.
pub fn pointer_tag(color: Color, alpha: f32) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(with_alpha(color, 0.9 * alpha).into()),
        text_color: Some(with_alpha(Color::WHITE, alpha)),
        border: Border { radius: 6.0.into(), ..Border::default() },
        ..Default::default()
    }
}

/// Short notice floating over the stage.
pub fn toast(_: &Theme) -> container::Style {
    container::Style {
        background: Some(with_alpha(BG_0, 0.92).into()),
        text_color: Some(TEXT),
        border: border(BORDER, RADIUS),
        shadow: Shadow { color: with_alpha(Color::BLACK, 0.4), offset: iced::Vector::new(0.0, 4.0), blur_radius: 14.0 },
        ..Default::default()
    }
}

/// Text color with an explicit alpha (countdown / reaction fade).
pub fn faded(color: Color, alpha: f32) -> impl Fn(&Theme) -> text::Style {
    move |_| text::Style { color: Some(with_alpha(color, alpha)) }
}

// --- Room: control bar, chat splitter, streamer HUD, request prompt --------------------

/// Bottom control bar of the video: fades from transparent to dark so the
/// controls stay readable over any picture.
pub fn bar_gradient(_: &Theme) -> container::Style {
    let g = iced::gradient::Linear::new(iced::Radians(std::f32::consts::PI))
        .add_stop(0.0, with_alpha(Color::BLACK, 0.0))
        .add_stop(0.55, with_alpha(Color::BLACK, 0.55))
        .add_stop(1.0, with_alpha(Color::BLACK, 0.86));
    container::Style { background: Some(Background::Gradient(g.into())), text_color: Some(TEXT), ..Default::default() }
}

/// Icon button on the dark video bar; `danger` tints it red (leave / stop).
pub fn bar_button(on: bool, danger: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let base = if danger { DANGER } else { ACCENT };
        let bg = match (status, on || danger) {
            (button::Status::Hovered, true) => with_alpha(base, 0.38),
            (button::Status::Pressed, true) => with_alpha(base, 0.5),
            (_, true) if danger => with_alpha(base, 0.2),
            (_, true) => with_alpha(base, 0.28),
            (button::Status::Hovered, false) => with_alpha(Color::WHITE, 0.16),
            (button::Status::Pressed, false) => with_alpha(Color::WHITE, 0.24),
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

/// Pill shaped text + icon button on the video bar ("Kontrol iste").
pub fn bar_pill_button(_: &Theme, status: button::Status) -> button::Style {
    let bg = match status {
        button::Status::Hovered => with_alpha(ACCENT, 0.9),
        button::Status::Pressed => ACCENT_PRESSED,
        button::Status::Disabled => with_alpha(Color::WHITE, 0.1),
        button::Status::Active => with_alpha(ACCENT, 0.72),
    };
    button::Style {
        background: Some(Background::Color(bg)),
        text_color: if status == button::Status::Disabled { with_alpha(TEXT, 0.8) } else { Color::WHITE },
        border: Border { radius: 15.0.into(), ..Border::default() },
        shadow: Shadow::default(),
        snap: true,
    }
}

/// "Sohbet" toggle of the room header: accent while the chat is open.
pub fn chat_toggle(open: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let (bg, outline) = if open {
            (with_alpha(ACCENT, 0.2), with_alpha(ACCENT, 0.55))
        } else {
            (BG_2, BORDER)
        };
        let bg = if status == button::Status::Hovered { Color { a: bg.a, ..mix(bg, Color::WHITE, 0.08) } } else { bg };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: TEXT,
            border: border(outline, RADIUS_SM),
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

/// Chat panel floating over a fullscreen video.
pub fn panel_overlay(_: &Theme) -> container::Style {
    container::Style {
        background: Some(with_alpha(BG_1, 0.92).into()),
        text_color: Some(TEXT),
        border: border(with_alpha(BORDER, 0.9), 0.0),
        shadow: Shadow { color: with_alpha(Color::BLACK, 0.5), offset: iced::Vector::new(-6.0, 0.0), blur_radius: 24.0 },
        ..Default::default()
    }
}

/// Thin line of the chat splitter; lights up while hovered / dragged.
pub fn splitter_line(active: bool) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(if active { ACCENT } else { BORDER }.into()),
        ..Default::default()
    }
}

/// Track of a segmented switch ("Kumanda").
pub fn segment_track(_: &Theme) -> container::Style {
    container::Style {
        background: Some(with_alpha(Color::WHITE, 0.07).into()),
        border: Border { radius: 9.0.into(), ..Border::default() },
        ..Default::default()
    }
}

/// One option of a segmented switch.
pub fn segment_item(active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let bg = match (active, status) {
            (true, button::Status::Hovered) => Some(ACCENT_HOVER),
            (true, _) => Some(ACCENT),
            (false, button::Status::Hovered) => Some(with_alpha(Color::WHITE, 0.12)),
            (false, button::Status::Pressed) => Some(with_alpha(Color::WHITE, 0.18)),
            _ => None,
        };
        button::Style {
            background: bg.map(Background::Color),
            text_color: if active { Color::WHITE } else { TEXT_MUTED },
            border: Border { radius: 7.0.into(), ..Border::default() },
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

/// Small rounded tag (granted viewer in the HUD).
pub fn chip(_: &Theme) -> container::Style {
    container::Style {
        background: Some(with_alpha(Color::WHITE, 0.09).into()),
        text_color: Some(TEXT),
        border: Border { radius: 12.0.into(), ..Border::default() },
        ..Default::default()
    }
}

/// The floating streamer toolbar (own always-on-top window, semi-transparent).
pub fn hud_pill(_: &Theme) -> container::Style {
    container::Style {
        background: Some(with_alpha(BG_0, 0.84).into()),
        text_color: Some(TEXT),
        border: Border { color: with_alpha(Color::WHITE, 0.14), width: 1.0, radius: 22.0.into() },
        ..Default::default()
    }
}

/// Solid red button ("Paylaşımı durdur").
pub fn stop_button(_: &Theme, status: button::Status) -> button::Style {
    let mut s = button_style(
        status,
        [Some(DANGER), Some(DANGER_HOVER), Some(DANGER_PRESSED)],
        Color::WHITE,
        Color::TRANSPARENT,
    );
    s.border.radius = 15.0.into();
    s
}

/// Green "allow" button of the request prompt.
pub fn allow_button(_: &Theme, status: button::Status) -> button::Style {
    button_style(
        status,
        [Some(ACCENT), Some(ACCENT_HOVER), Some(ACCENT_PRESSED)],
        Color::WHITE,
        Color::TRANSPARENT,
    )
}

/// Prompt card asking the streamer for remote-control permission.
pub fn request_card(_: &Theme) -> container::Style {
    container::Style {
        background: Some(with_alpha(BG_2, 0.97).into()),
        text_color: Some(TEXT),
        border: border(with_alpha(ACCENT, 0.7), RADIUS),
        shadow: Shadow { color: with_alpha(Color::BLACK, 0.55), offset: iced::Vector::new(0.0, 8.0), blur_radius: 28.0 },
        ..Default::default()
    }
}

/// Pulsing-looking red dot of the HUD ("canlı").
pub fn live_dot(_: &Theme) -> container::Style {
    container::Style {
        background: Some(DANGER.into()),
        border: Border { radius: 5.0.into(), ..Border::default() },
        shadow: Shadow { color: with_alpha(DANGER, 0.7), offset: iced::Vector::ZERO, blur_radius: 8.0 },
        ..Default::default()
    }
}
