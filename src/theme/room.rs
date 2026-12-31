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
        background: Some(mix(BG_2, tint, 0.06).into()),
        text_color: Some(TEXT),
        border: Border {
            color: if speaking { SUCCESS } else { BORDER },
            width: if speaking { SPEAKING_W } else { 1.0 },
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
        border: Border { color: if live { BORDER_STRONG } else { BORDER }, width: 1.0, radius: RADIUS.into() },
        ..Default::default()
    }
}

/// "Invite your friends" tile: same size as a participant tile, subdued.
pub fn invite_tile(_: &Theme) -> container::Style {
    container::Style {
        background: Some(BG_1.into()),
        text_color: Some(TEXT),
        border: border(BORDER, RADIUS),
        ..Default::default()
    }
}

/// Name label floating on a tile.
pub fn tile_label(_: &Theme) -> container::Style {
    container::Style {
        background: Some(with_alpha(Color::BLACK, 0.65).into()),
        text_color: Some(TEXT),
        border: Border { radius: RADIUS_SM.into(), ..Border::default() },
        ..Default::default()
    }
}

/// Look of a round button in the call control bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallKind {
    Normal,
    /// Muted / deafened (red tint).
    Alert,
    /// Toggled on, e.g. while sharing the screen (neutral, outlined).
    Active,
    /// The red "leave" button.
    Leave,
}

pub fn call_button(kind: CallKind) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let (idle, hover, press) = match kind {
            CallKind::Normal => (BG_2, BG_3, BG_4),
            CallKind::Alert => (with_alpha(DANGER, 0.16), with_alpha(DANGER, 0.26), with_alpha(DANGER, 0.36)),
            CallKind::Active => (BG_4, BORDER_STRONG, BG_3),
            CallKind::Leave => (DANGER, DANGER_HOVER, DANGER_PRESSED),
        };
        let bg = match status {
            button::Status::Hovered => hover,
            button::Status::Pressed => press,
            button::Status::Disabled => with_alpha(idle, idle.a * 0.4),
            button::Status::Active => idle,
        };
        let outline = match kind {
            CallKind::Normal => Color::TRANSPARENT,
            CallKind::Active => TEXT_FAINT,
            CallKind::Alert | CallKind::Leave => Color::TRANSPARENT,
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: TEXT,
            border: border(outline, RADIUS_CARD),
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

/// The docked group of call controls.
pub fn call_dock(_: &Theme) -> container::Style {
    container::Style {
        background: Some(BG_1.into()),
        text_color: Some(TEXT),
        border: border(BORDER, RADIUS),
        ..Default::default()
    }
}

/// Icon tint matching [`call_button`].
pub fn call_icon_color(kind: CallKind) -> Color {
    match kind {
        CallKind::Normal | CallKind::Active => TEXT,
        CallKind::Alert => DANGER_TEXT,
        CallKind::Leave => Color::WHITE,
    }
}

/// Square header toggle; neutral fill while `on`.
pub fn toggle_icon_button(on: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| neutral_toggle(on, status, RADIUS_SM)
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
        let base = if danger { DANGER } else { Color::WHITE };
        let bg = match (status, on || danger) {
            (button::Status::Hovered, true) => with_alpha(base, 0.3),
            (button::Status::Pressed, true) => with_alpha(base, 0.4),
            (_, true) if danger => with_alpha(base, 0.2),
            (_, true) => with_alpha(base, 0.18),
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

/// Text + icon button on the video bar ("Kontrol iste"); neutral, outlined while `on`.
pub fn bar_pill_button(on: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let alpha = match status {
            button::Status::Hovered => 0.18,
            button::Status::Pressed => 0.26,
            button::Status::Disabled => 0.05,
            button::Status::Active if on => 0.18,
            button::Status::Active => 0.09,
        };
        button::Style {
            background: Some(Background::Color(with_alpha(Color::WHITE, alpha))),
            text_color: if status == button::Status::Disabled { TEXT_MUTED } else { TEXT },
            border: border(if on { TEXT_FAINT } else { Color::TRANSPARENT }, RADIUS_SM),
            shadow: Shadow::default(),
            snap: true,
        }
    }
}

/// Chat composer: the field whose right end holds the send button.
pub fn composer(theme: &Theme, status: iced::widget::text_input::Status) -> iced::widget::text_input::Style {
    let mut s = input(theme, status);
    s.border.radius = RADIUS_CARD.into();
    s
}

/// Amber notice (clock skew).
pub fn warning_banner(_: &Theme) -> container::Style {
    container::Style {
        background: Some(with_alpha(WARNING, 0.1).into()),
        text_color: Some(TEXT),
        border: border(with_alpha(WARNING, 0.4), RADIUS_CARD),
        ..Default::default()
    }
}

/// Chat panel floating over a fullscreen video.
pub fn panel_overlay(_: &Theme) -> container::Style {
    container::Style {
        background: Some(with_alpha(BG_1, 0.92).into()),
        text_color: Some(TEXT),
        border: border(BORDER, 0.0),
        shadow: Shadow { color: with_alpha(Color::BLACK, 0.35), offset: iced::Vector::new(-6.0, 0.0), blur_radius: 20.0 },
        ..Default::default()
    }
}

/// Hairline of a panel splitter; stronger while hovered / dragged.
pub fn splitter_line(active: bool) -> impl Fn(&Theme) -> container::Style {
    move |_| container::Style {
        background: Some(if active { BORDER_STRONG } else { BORDER }.into()),
        ..Default::default()
    }
}

/// Track of a segmented switch ("Kumanda").
pub fn segment_track(_: &Theme) -> container::Style {
    container::Style {
        background: Some(with_alpha(Color::WHITE, 0.07).into()),
        border: Border { radius: RADIUS_CARD.into(), ..Border::default() },
        ..Default::default()
    }
}

/// One option of a segmented switch; neutral when selected.
pub fn segment_item(active: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let bg = match (active, status) {
            (true, _) => Some(with_alpha(Color::WHITE, 0.16)),
            (false, button::Status::Hovered) => Some(with_alpha(Color::WHITE, 0.07)),
            (false, button::Status::Pressed) => Some(with_alpha(Color::WHITE, 0.12)),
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
        background: Some(with_alpha(BG_0, 0.9).into()),
        text_color: Some(TEXT),
        border: Border { color: with_alpha(Color::WHITE, 0.14), width: 1.0, radius: 22.0.into() },
        ..Default::default()
    }
}

/// Solid red button ("Paylaşımı durdur").
pub fn stop_button(_: &Theme, status: button::Status) -> button::Style {
    button_style(
        status,
        [Some(DANGER_PRESSED), Some(DANGER), Some(DANGER_SOLID_PRESSED)],
        Color::WHITE,
        Color::TRANSPARENT,
    )
}

/// "Allow" button of the request prompt (the prompt's primary action).
pub fn allow_button(theme: &Theme, status: button::Status) -> button::Style {
    primary_button(theme, status)
}

/// Prompt card asking the streamer for remote-control permission.
pub fn request_card(_: &Theme) -> container::Style {
    container::Style {
        background: Some(with_alpha(BG_2, 0.97).into()),
        text_color: Some(TEXT),
        border: border(BORDER_STRONG, RADIUS),
        shadow: float_shadow(8.0, 24.0),
        ..Default::default()
    }
}

/// Pulsing-looking red dot of the HUD ("canlı").
pub fn live_dot(_: &Theme) -> container::Style {
    container::Style {
        background: Some(DANGER.into()),
        border: Border { radius: 5.0.into(), ..Border::default() },
                ..Default::default()
    }
}
