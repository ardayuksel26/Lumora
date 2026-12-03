//! Room styles: participant grid, call controls, header; control bar, splitter, HUD, prompts.

use super::*;

use iced::widget::{button, container, text};
use iced::{Background, Border, Color, Shadow, Theme};

// --- Participant grid & call controls ---------------------------------------

pub(super) fn mix(a: Color, b: Color, t: f32) -> Color {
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
