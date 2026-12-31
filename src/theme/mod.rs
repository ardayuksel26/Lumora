//! Single source of truth for colors and widget styles.

use iced::widget::{button, container, scrollable, text, text_input};
use iced::{Background, Border, Color, Font, Shadow, Theme, font};

mod dialog;
mod friends;
mod party;
mod room;
mod voice;

pub use dialog::*;
pub use friends::*;
pub use party::*;
pub use room::*;
pub use voice::*;

// --- Palette -------------------------------------------------------------

const fn rgb(hex: u32) -> Color {
    Color::from_rgb8((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

/// Window background (lowest elevation).
pub const BG_0: Color = rgb(0x0E0F11);
/// Side panels and modals.
pub const BG_1: Color = rgb(0x141518);
/// Cards, inputs, raised surfaces.
pub const BG_2: Color = rgb(0x1B1C20);
/// Hover, and the neutral "selected" fill of nav rows / tabs / segments.
pub const BG_3: Color = rgb(0x25272C);
/// Pressed / active.
pub const BG_4: Color = rgb(0x2F3137);

/// Hairline between panels and around cards.
pub const BORDER: Color = rgb(0x26282D);
/// Input hover, floating surfaces, emphasized outlines.
pub const BORDER_STRONG: Color = rgb(0x3A3D44);

pub const TEXT: Color = rgb(0xECEDEE);
pub const TEXT_MUTED: Color = rgb(0x9A9DA4);
/// Placeholders, timestamps and disabled text only.
pub const TEXT_FAINT: Color = rgb(0x6B6E76);

/// Primary action, toggles / sliders, focus ring, unread / selection indicator, links.
pub const ACCENT: Color = rgb(0x6E56CF);
pub const ACCENT_HOVER: Color = rgb(0x7D66D9);
pub const ACCENT_PRESSED: Color = rgb(0x5F48BD);
/// Purple text / icons on dark surfaces.
pub const ACCENT_TEXT: Color = rgb(0xA99BEC);

pub const SUCCESS: Color = rgb(0x3FB87F);
pub const WARNING: Color = rgb(0xE0A33A);
pub const DANGER: Color = rgb(0xE5484D);
pub const DANGER_HOVER: Color = rgb(0xEC5D61);
pub const DANGER_PRESSED: Color = rgb(0xCE3B40);

const AVATAR_COLORS: [Color; 8] = [
    rgb(0x7462C2), // violet
    rgb(0x3D7AB8), // blue
    rgb(0x2B8279), // teal
    rgb(0x3F8259), // green
    rgb(0x97712F), // ochre
    rgb(0xB05C3E), // terracotta
    rgb(0xAD5377), // rose
    rgb(0x8A5AA8), // plum
];

pub fn avatar_color(index: usize) -> Color {
    AVATAR_COLORS[index % AVATAR_COLORS.len()]
}

// --- Radii ---------------------------------------------------------------

/// Controls: buttons, inputs, pick lists.
pub const RADIUS_SM: f32 = 6.0;
/// List rows and cards.
pub const RADIUS_CARD: f32 = 8.0;
/// Modals and video tiles.
pub const RADIUS: f32 = 12.0;

// --- Type scale ----------------------------------------------------------

pub const CAPTION: f32 = 11.0;
pub const SMALL: f32 = 12.0;
pub const BODY: f32 = 14.0;
pub const TITLE: f32 = 16.0;
pub const HEADING: f32 = 20.0;

// --- Spacing (4 px grid) -------------------------------------------------

pub const SPACE_1: f32 = 4.0;
pub const SPACE_2: f32 = 8.0;
pub const SPACE_3: f32 = 12.0;
pub const SPACE_4: f32 = 16.0;
pub const SPACE_5: f32 = 20.0;
pub const SPACE_6: f32 = 24.0;

/// Height of every header bar (the hairline below it comes on top).
pub const HEADER_H: f32 = 52.0;
/// Side of a square icon button (minimum hit area).
pub const CONTROL_H: f32 = 32.0;
/// Width of the green border / ring around someone who is speaking.
pub const SPEAKING_W: f32 = 2.0;

// --- Fonts ---------------------------------------------------------------

/// Inter is a variable font: the weight axis is applied by the text renderer.
pub const FONT_BYTES: &[u8] = include_bytes!("../../assets/fonts/Inter.ttf");
/// Body text.
pub const FONT: Font = Font::with_name("Inter");
/// Buttons and labels.
pub const FONT_MEDIUM: Font = Font { weight: font::Weight::Medium, ..Font::with_name("Inter") };
/// Names and titles.
pub const FONT_SEMIBOLD: Font = Font { weight: font::Weight::Semibold, ..Font::with_name("Inter") };
/// Headings ([`HEADING`] size and up) only.
pub const FONT_BOLD: Font = Font { weight: font::Weight::Bold, ..Font::with_name("Inter") };

// --- Theme ---------------------------------------------------------------

pub fn app_theme() -> Theme {
    Theme::custom(
        "Lumora",
        iced::theme::Palette {
            background: BG_0,
            text: TEXT,
            primary: ACCENT,
            success: SUCCESS,
            warning: WARNING,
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
    let disabled = status == button::Status::Disabled;
    let bg = match status {
        button::Status::Active => normal,
        button::Status::Hovered => hover,
        button::Status::Pressed => pressed,
        button::Status::Disabled => normal.map(|c| with_alpha(c, c.a * 0.4)),
    };
    let fg = if disabled { with_alpha(fg, 0.45) } else { fg };
    let outline = if disabled { with_alpha(outline, outline.a * 0.5) } else { outline };
    button::Style {
        background: bg.map(Background::Color),
        text_color: fg,
        border: border(outline, RADIUS_SM),
        shadow: Shadow::default(),
        snap: true,
    }
}

/// The single main action of a view.
pub fn primary_button(_: &Theme, status: button::Status) -> button::Style {
    button_style(
        status,
        [Some(ACCENT), Some(ACCENT_HOVER), Some(ACCENT_PRESSED)],
        Color::WHITE,
        Color::TRANSPARENT,
    )
}

/// Every other action: neutral fill with a hairline.
pub fn secondary_button(_: &Theme, status: button::Status) -> button::Style {
    let mut s = button_style(status, [Some(BG_2), Some(BG_3), Some(BG_4)], TEXT, BORDER);
    if matches!(status, button::Status::Hovered | button::Status::Pressed) {
        s.border.color = BORDER_STRONG;
    }
    s
}

/// Text / icon button without chrome until hovered.
pub fn ghost_button(_: &Theme, status: button::Status) -> button::Style {
    button_style(status, [None, Some(BG_3), Some(BG_4)], TEXT, Color::TRANSPARENT)
}

/// Destructive action: red tint, solid on hover.
pub fn danger_button(_: &Theme, status: button::Status) -> button::Style {
    let solid = matches!(status, button::Status::Hovered | button::Status::Pressed);
    button_style(
        status,
        [Some(with_alpha(DANGER, 0.12)), Some(DANGER_PRESSED), Some(DANGER_SOLID_PRESSED)],
        if solid { Color::WHITE } else { DANGER_TEXT },
        with_alpha(DANGER, 0.4),
    )
}

/// Red text on a dark or red-tinted surface (4.5:1 or better).
pub const DANGER_TEXT: Color = rgb(0xF2777B);
/// Pressed state of a solid red control.
pub const DANGER_SOLID_PRESSED: Color = rgb(0xB23338);

/// Neutral row / tab / segment look: `active` = BG_3 fill and TEXT colour.
fn neutral_toggle(active: bool, status: button::Status, radius: f32) -> button::Style {
    let hovered = status == button::Status::Hovered;
    let bg = match status {
        button::Status::Pressed => Some(BG_4),
        button::Status::Hovered if active => Some(BG_4),
        button::Status::Hovered => Some(BG_2),
        _ if active => Some(BG_3),
        _ => None,
    };
    let fg = if active || hovered || status == button::Status::Pressed { TEXT } else { TEXT_MUTED };
    button::Style {
        background: bg.map(Background::Color),
        text_color: if status == button::Status::Disabled { TEXT_FAINT } else { fg },
        border: Border { radius: radius.into(), ..Border::default() },
        shadow: Shadow::default(),
        snap: true,
    }
}

/// Sidebar navigation / list row; neutral when selected.
pub fn nav_row(active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| neutral_toggle(active, status, RADIUS_CARD)
}

/// Header tab; neutral when selected.
pub fn tab(active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| neutral_toggle(active, status, RADIUS_SM)
}

// --- Inputs --------------------------------------------------------------

/// Text field; focus draws a 2 px accent ring.
pub fn input(_: &Theme, status: text_input::Status) -> text_input::Style {
    let (outline, width) = match status {
        text_input::Status::Active | text_input::Status::Disabled => (BORDER, 1.0),
        text_input::Status::Hovered => (BORDER_STRONG, 1.0),
        text_input::Status::Focused { .. } => (ACCENT, 2.0),
    };
    text_input::Style {
        background: Background::Color(BG_2),
        border: Border { color: outline, width, radius: RADIUS_SM.into() },
        icon: TEXT_MUTED,
        placeholder: TEXT_FAINT,
        value: if status == text_input::Status::Disabled { TEXT_FAINT } else { TEXT },
        selection: with_alpha(ACCENT, 0.45),
    }
}

// --- Scrollable ----------------------------------------------------------

/// Thin vertical scrollbar; pair with [`scroll`].
pub fn scrollbar() -> scrollable::Direction {
    scrollable::Direction::Vertical(scrollable::Scrollbar::new().width(6).scroller_width(4))
}

pub fn scroll(_: &Theme, status: scrollable::Status) -> scrollable::Style {
    let thumb = match status {
        scrollable::Status::Dragged { .. } => TEXT_FAINT,
        scrollable::Status::Hovered { .. } => BORDER_STRONG,
        _ => with_alpha(BORDER_STRONG, 0.55),
    };
    let rail = scrollable::Rail {
        background: None,
        border: Border { radius: 3.0.into(), ..Border::default() },
        scroller: scrollable::Scroller {
            background: Background::Color(thumb),
            border: Border { radius: 3.0.into(), ..Border::default() },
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

/// Shadow of floating things only (modals, toasts, popovers, tooltips).
pub(super) fn float_shadow(offset_y: f32, blur: f32) -> Shadow {
    Shadow { color: with_alpha(Color::BLACK, 0.35), offset: iced::Vector::new(0.0, offset_y), blur_radius: blur }
}

/// Window-level background.
pub fn root(_: &Theme) -> container::Style {
    container::Style { background: Some(BG_0.into()), text_color: Some(TEXT), ..Default::default() }
}

/// Side panels. No border: the single hairline between panels is drawn by the splitter
/// (or a `divider`), so lines never double up.
pub fn panel(_: &Theme) -> container::Style {
    container::Style { background: Some(BG_1.into()), text_color: Some(TEXT), ..Default::default() }
}

/// Modal dialog (floating).
pub fn card(_: &Theme) -> container::Style {
    container::Style {
        background: Some(BG_1.into()),
        text_color: Some(TEXT),
        border: border(BORDER_STRONG, RADIUS),
        shadow: float_shadow(8.0, 28.0),
        ..Default::default()
    }
}

/// Flat in-page card (not floating, no shadow).
pub fn surface(_: &Theme) -> container::Style {
    container::Style {
        background: Some(BG_1.into()),
        text_color: Some(TEXT),
        border: border(BORDER, RADIUS_CARD),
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

/// Tooltip bubble.
pub fn tooltip(_: &Theme) -> container::Style {
    container::Style {
        background: Some(BG_3.into()),
        text_color: Some(TEXT),
        border: border(BORDER_STRONG, RADIUS_SM),
        shadow: float_shadow(2.0, 8.0),
        ..Default::default()
    }
}

/// Small neutral tag ("Oda sahibi", viewer count).
pub fn badge(_: &Theme) -> container::Style {
    container::Style {
        background: Some(BG_3.into()),
        text_color: Some(TEXT_MUTED),
        border: border(Color::TRANSPARENT, RADIUS_SM),
        ..Default::default()
    }
}

pub fn error_banner(_: &Theme) -> container::Style {
    container::Style {
        background: Some(with_alpha(DANGER, 0.1).into()),
        text_color: Some(DANGER_TEXT),
        border: border(with_alpha(DANGER, 0.4), RADIUS_SM),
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

/// Rounds a photo avatar's corners into a circle (paired with `.clip(true)` on the
/// container wrapping the image widget).
pub fn avatar_photo_frame(size: f32) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style { border: Border { radius: (size / 2.0).into(), ..Border::default() }, ..Default::default() }
}

// --- Text ----------------------------------------------------------------

/// Placeholders, timestamps, disabled text.
pub fn faint(_: &Theme) -> text::Style {
    text::Style { color: Some(TEXT_FAINT) }
}

pub fn muted(_: &Theme) -> text::Style {
    text::Style { color: Some(TEXT_MUTED) }
}

pub fn accent(_: &Theme) -> text::Style {
    text::Style { color: Some(ACCENT_TEXT) }
}

pub fn success(_: &Theme) -> text::Style {
    text::Style { color: Some(SUCCESS) }
}

// --- Screen sharing -------------------------------------------------------

/// Dimmed backdrop behind modals.
pub fn scrim(_: &Theme) -> container::Style {
    container::Style { background: Some(with_alpha(Color::BLACK, 0.65).into()), ..Default::default() }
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
        background: Some(with_alpha(Color::BLACK, 0.65).into()),
        text_color: Some(TEXT),
        border: Border { radius: RADIUS_CARD.into(), ..Border::default() },
        ..Default::default()
    }
}

/// "Canlı" badge.
pub fn live_badge(_: &Theme) -> container::Style {
    container::Style {
        background: Some(DANGER_PRESSED.into()),
        text_color: Some(Color::WHITE),
        border: Border { radius: 4.0.into(), ..Border::default() },
        ..Default::default()
    }
}

/// Segmented-control button; neutral when selected.
pub fn segment_button(active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let mut s = neutral_toggle(active, status, RADIUS_SM);
        s.border = border(if active { BORDER_STRONG } else { BORDER }, RADIUS_SM);
        s
    }
}

/// Source-picker card.
pub fn source_card(selected: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let bg = match status {
            button::Status::Hovered => BG_3,
            button::Status::Pressed => BG_4,
            _ => BG_2,
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: TEXT,
            border: Border {
                color: if selected { ACCENT } else { BORDER },
                width: if selected { 2.0 } else { 1.0 },
                radius: RADIUS_CARD.into(),
            },
            shadow: Shadow::default(),
            snap: true,
        }
    }
}
