//! Small reusable UI pieces.

pub mod call;
pub mod control_bar;
pub mod grid;
pub mod party;
pub mod social;
pub mod stream_area;
pub mod streamer;
pub mod tile;

use iced::widget::{Space, column, container, text};
use iced::{Element, Length, alignment};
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
