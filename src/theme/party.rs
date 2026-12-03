//! Watch-party styles: reactions, laser pointer, countdown, toasts.

use super::*;

use iced::widget::{button, container, text};
use iced::{Background, Border, Color, Shadow, Theme};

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
