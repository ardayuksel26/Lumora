//! Direct-message conversation shown in the main area of the home screen.

use iced::widget::image::Handle as ImageHandle;
use iced::widget::{Space, button, column, container, row, scrollable, text, text_input};
use iced::{Element, Length, alignment};
use lumora_proto::{DirectMessage, FriendInfo, PeerInfo};

use crate::components::social::avatar_status;
use crate::icons::{Icon, icon};
use crate::screens::friends::{DM_INPUT, DM_SCROLL, Message};
use crate::{chat, components, theme};

/// Consecutive messages of one side within this window share a header.
const GROUP_WINDOW_MS: u64 = 5 * 60 * 1000;

/// One run of messages by the same side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DmGroup {
    pub outgoing: bool,
    pub timestamp_ms: u64,
    /// (text, delivered); `delivered` is only meaningful for outgoing messages.
    pub lines: Vec<(String, bool)>,
}

pub fn group_dms(messages: &[DirectMessage]) -> Vec<DmGroup> {
    let mut groups: Vec<DmGroup> = Vec::new();
    for m in messages {
        if let Some(g) = groups.last_mut()
            && g.outgoing == m.outgoing
            && m.timestamp_ms.saturating_sub(g.timestamp_ms) <= GROUP_WINDOW_MS
        {
            g.lines.push((m.text.clone(), m.delivered));
            continue;
        }
        groups.push(DmGroup {
            outgoing: m.outgoing,
            timestamp_ms: m.timestamp_ms,
            lines: vec![(m.text.clone(), m.delivered)],
        });
    }
    groups
}

fn group_view<'a>(g: DmGroup, who: &PeerInfo) -> Element<'a, Message> {
    let mut body = column![row![
        text(who.name.clone()).size(14).font(theme::FONT_BOLD),
        text(chat::format_time(g.timestamp_ms)).size(11).style(theme::muted),
    ]
    .spacing(8)
    .align_y(alignment::Vertical::Center)]
    .spacing(2)
    .width(Length::Fill);
    for (t, delivered) in g.lines {
        let pending = g.outgoing && !delivered;
        let line = text(t).size(14);
        body = body.push(if pending {
            column![line.style(theme::muted), text("gönderiliyor…").size(11).style(theme::muted)].spacing(1)
        } else {
            column![line]
        });
    }
    row![components::avatar(who, 36.0), body].spacing(12).into()
}

pub fn view<'a>(
    friend: &'a FriendInfo,
    messages: &'a [DirectMessage],
    me: &PeerInfo,
    input: &'a str,
    can_call: bool,
    photo: Option<&'a ImageHandle>,
) -> Element<'a, Message> {
    let peer = PeerInfo { id: friend.id.clone(), name: friend.display_name().to_string() };
    let status = if friend.in_room {
        text("Bir odada").size(12).style(theme::in_room_text)
    } else if friend.online {
        text("Çevrimiçi").size(12).style(theme::success)
    } else {
        text("Çevrimdışı").size(12).style(theme::muted)
    };
    // Only online friends can be called.
    let call_button: Element<'a, Message> = if friend.online {
        button(
            row![icon(Icon::Phone, 15.0, iced::Color::WHITE), text("Ara").size(13)]
                .spacing(6)
                .align_y(alignment::Vertical::Center),
        )
        .padding([6, 14])
        .on_press_maybe(can_call.then(|| Message::Call(friend.id.clone())))
        .style(theme::primary_button)
        .into()
    } else {
        Space::new().into()
    };
    let header = container(
        row![
            avatar_status(&peer, 30.0, Some(friend.online), theme::BG_0, photo),
            text(friend.display_name().to_string()).size(16).font(theme::FONT_BOLD),
            status,
            Space::new().width(Length::Fill),
            call_button,
        ]
        .spacing(10)
        .align_y(alignment::Vertical::Center),
    )
    .padding([0, 24])
    .width(Length::Fill)
    .height(52)
    .center_y(52)
    .style(theme::header_bar);

    let mut list = column![].spacing(16).padding(iced::Padding::new(0.0).right(12).top(16).bottom(8));
    if messages.is_empty() {
        list = list.push(
            column![
                components::avatar(&peer, 64.0),
                text(friend.display_name().to_string()).size(22).font(theme::FONT_BOLD),
                text(format!("Bu, {} ile yazışmanın başlangıcı.", friend.display_name())).size(13).style(theme::muted),
            ]
            .spacing(8)
            .width(Length::Fill)
            .padding([40, 0])
            .align_x(alignment::Horizontal::Center),
        );
    }
    for g in group_dms(messages) {
        let who = if g.outgoing { me } else { &peer };
        list = list.push(group_view(g, who));
    }

    let field = text_input(&format!("{} kişisine mesaj yaz", friend.display_name()), input)
        .id(DM_INPUT)
        .on_input(Message::DmInput)
        .on_submit(Message::DmSend)
        .padding(12)
        .size(14)
        .style(theme::input)
        .width(Length::Fill);
    let send = button(row![icon(Icon::Send, 15.0, iced::Color::WHITE), text("Gönder").size(14)].spacing(8).align_y(alignment::Vertical::Center))
        .padding([11, 18])
        .on_press_maybe((!input.trim().is_empty()).then_some(Message::DmSend))
        .style(theme::primary_button);

    column![
        header,
        components::divider(),
        container(scrollable(list).id(DM_SCROLL).style(theme::scroll).width(Length::Fill).height(Length::Fill))
            .padding([0, 24])
            .height(Length::Fill),
        container(row![field, send].spacing(8).align_y(alignment::Vertical::Center)).padding(iced::Padding { top: 8.0, right: 24.0, bottom: 16.0, left: 24.0 }),
    ]
    .width(Length::Fill)
    .height(Length::Fill)
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumora_proto::PeerId;

    fn dm(outgoing: bool, text: &str, ts: u64, delivered: bool) -> DirectMessage {
        DirectMessage { with: PeerId("a".into()), outgoing, text: text.into(), timestamp_ms: ts, delivered }
    }

    #[test]
    fn groups_by_side_and_window() {
        let g = group_dms(&[
            dm(false, "1", 0, true),
            dm(false, "2", 1000, true),
            dm(true, "3", 2000, false),
            dm(true, "4", GROUP_WINDOW_MS + 5000, true),
        ]);
        assert_eq!(g.len(), 3);
        assert_eq!(g[0].lines.len(), 2);
        assert_eq!(g[1].lines, vec![("3".to_string(), false)]);
    }
}
