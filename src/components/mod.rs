//! Small reusable UI pieces.

pub mod call;
pub mod control_bar;
pub mod grid;
pub mod party;
pub mod settings_ui;
pub mod social;
pub mod splitter;
pub mod stream_area;
pub mod stream_bar;
pub mod streamer;
pub mod tile;

use iced::widget::image::Handle as ImageHandle;
use iced::widget::{Space, column, container, image, text};
use iced::{ContentFit, Element, Length, alignment};
use lumora_proto::PeerInfo;

use crate::{chat, theme};

/// Circular avatar with initials; color derived from the peer id.
pub fn avatar<'a, M: 'a>(peer: &PeerInfo, size: f32) -> Element<'a, M> {
    let color = theme::avatar_color(chat::color_index(&peer.id, 8));
    container(text(chat::initials(&peer.name)).size(size * 0.4).font(theme::FONT_BOLD))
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

/// Red inline banner for errors.
pub fn error_banner<'a, M: 'a>(msg: &'a str) -> Element<'a, M> {
    container(column![text(msg).size(14)])
        .padding([10, 14])
        .width(Length::Fill)
        .style(theme::error_banner)
        .into()
}

/// Small red "CANLI" tag.
pub fn live_badge<'a, M: 'a>() -> Element<'a, M> {
    container(text("CANLI").size(10).font(theme::FONT_BOLD)).padding([2, 7]).style(theme::live_badge).into()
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
