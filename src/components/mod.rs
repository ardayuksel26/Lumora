//! Small reusable UI pieces.

pub mod call;
pub mod control_bar;
pub mod grid;
pub mod party;
pub mod room_notice;
pub mod settings_ui;
pub mod social;
pub mod splitter;
pub mod stream_area;
pub mod stream_bar;
pub mod streamer;
pub mod tile;

use iced::widget::image::Handle as ImageHandle;
use iced::widget::{Space, button, column, container, image, text, tooltip};
use iced::{ContentFit, Element, Length, alignment};
use lumora_proto::PeerInfo;

use crate::icons::{self, Icon};
use crate::{chat, theme};

/// Circular avatar with initials; color derived from the peer id.
pub fn avatar<'a, M: 'a>(peer: &PeerInfo, size: f32) -> Element<'a, M> {
    let color = theme::avatar_color(chat::color_index(&peer.id, 8));
    container(text(chat::initials(&peer.name)).size(size * 0.4).font(theme::FONT_SEMIBOLD))
        .width(size)
        .height(size)
        .align_x(alignment::Horizontal::Center)
        .align_y(alignment::Vertical::Center)
        .style(theme::avatar(color, size))
        .into()
}

/// Circular avatar: `photo` (an already-decoded handle; see `friends::State::avatar_handle`
/// / `profile_avatar_handle`) if set, else the colored-initials avatar. Never decodes bytes
/// itself — decoding happens once when the avatar actually changes, not on every `view()`.
pub fn avatar_or_photo<'a, M: 'a>(peer: &PeerInfo, size: f32, photo: Option<&ImageHandle>) -> Element<'a, M> {
    match photo {
        Some(handle) => container(image(handle.clone()).width(size).height(size).content_fit(ContentFit::Cover))
            .width(size)
            .height(size)
            .clip(true)
            .style(theme::avatar_photo_frame(size))
            .into(),
        None => avatar(peer, size),
    }
}

/// 1px horizontal rule.
pub fn divider<'a, M: 'a>() -> Element<'a, M> {
    container(Space::new()).width(Length::Fill).height(1).style(theme::divider).into()
}

/// Sentence-case section heading ("Özel mesajlar", "Çevrimiçi · 3"). No outer padding.
pub fn section_label<'a, M: 'a>(label: impl text::IntoFragment<'a>) -> Element<'a, M> {
    text(label).size(theme::SMALL).font(theme::FONT_SEMIBOLD).style(theme::section).into()
}

/// Wraps `content` with a Turkish tooltip bubble at `position`.
pub fn with_tooltip<'a, M: 'a>(
    content: impl Into<Element<'a, M>>,
    tip: impl text::IntoFragment<'a>,
    position: tooltip::Position,
) -> Element<'a, M> {
    let bubble = container(text(tip).size(theme::SMALL)).padding([4, 8]).style(theme::tooltip);
    tooltip(content, bubble, position).gap(6).into()
}

/// 32x32 icon-only button with a tooltip; `on_press = None` renders it disabled.
pub fn icon_button<'a, M: Clone + 'a>(
    icon: Icon,
    tip: impl text::IntoFragment<'a>,
    on_press: Option<M>,
    kind: theme::IconKind,
) -> Element<'a, M> {
    let color = theme::icon_kind_color(kind, on_press.is_some());
    let btn = button(container(icons::icon(icon, 18.0, color)).center(Length::Fill))
        .width(theme::CONTROL_H)
        .height(theme::CONTROL_H)
        .padding(0)
        .on_press_maybe(on_press)
        .style(theme::icon_kind_button(kind));
    with_tooltip(btn, tip, tooltip::Position::Top)
}

/// Centered placeholder filling its area: icon, one line, a short explanation and optionally
/// one action (`(label, message)`, drawn as the primary button).
pub fn empty_state<'a, M: Clone + 'a>(
    icon: Icon,
    title: impl text::IntoFragment<'a>,
    body: impl text::IntoFragment<'a>,
    action: Option<(&'a str, M)>,
) -> Element<'a, M> {
    let mut c = column![
        icons::icon(icon, 36.0, theme::TEXT_FAINT),
        text(title).size(theme::TITLE).font(theme::FONT_SEMIBOLD),
        text(body).size(theme::BODY).style(theme::muted).align_x(alignment::Horizontal::Center),
    ]
    .spacing(theme::SPACE_2)
    .max_width(360)
    .align_x(alignment::Horizontal::Center);
    if let Some((label, msg)) = action {
        c = c.push(Space::new().height(theme::SPACE_1)).push(
            button(text(label).size(theme::BODY).font(theme::FONT_MEDIUM))
                .padding([8, 16])
                .on_press(msg)
                .style(theme::primary_button),
        );
    }
    container(c).padding(theme::SPACE_6).center(Length::Fill).into()
}

/// Panel header: `content` vertically centered in exactly [`theme::HEADER_H`] px, 16 px side
/// padding, with the hairline below.
pub fn header_bar<'a, M: 'a>(content: impl Into<Element<'a, M>>) -> Element<'a, M> {
    let bar = container(content)
        .padding([0.0, theme::SPACE_4])
        .width(Length::Fill)
        .height(theme::HEADER_H)
        .align_y(alignment::Vertical::Center)
        .style(theme::header_bar);
    column![bar, divider()].into()
}

/// Small neutral tag.
pub fn badge<'a, M: 'a>(label: impl text::IntoFragment<'a>) -> Element<'a, M> {
    container(text(label).size(theme::SMALL).font(theme::FONT_MEDIUM)).padding([2, 8]).style(theme::badge).into()
}

/// Red inline banner for errors.
pub fn error_banner<'a, M: 'a>(msg: &'a str) -> Element<'a, M> {
    container(column![text(msg).size(14)])
        .padding([10, 14])
        .width(Length::Fill)
        .style(theme::error_banner)
        .into()
}

/// Small red "Canlı" tag.
pub fn live_badge<'a, M: 'a>() -> Element<'a, M> {
    container(text("Canlı").size(theme::CAPTION).font(theme::FONT_SEMIBOLD)).padding([2, 7]).style(theme::live_badge).into()
}

/// Avatar with a reserved ring slot (green while speaking) so layout never shifts.
pub fn speaking_avatar<'a, M: 'a>(peer: &PeerInfo, size: f32, speaking: bool) -> Element<'a, M> {
    container(avatar(peer, size)).padding(2).style(theme::speaking_ring(speaking, size + 4.0)).into()
}

/// Small red unread counter ("9+" beyond nine).
pub fn unread_badge<'a, M: 'a>(n: u32) -> Element<'a, M> {
    let label = if n > 9 { "9+".to_string() } else { n.to_string() };
    container(text(label).size(10).font(theme::FONT_BOLD))
        .padding([1, 5])
        .center_x(Length::Shrink)
        .style(theme::count_badge)
        .into()
}
