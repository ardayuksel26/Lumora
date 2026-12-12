//! Friends-related building blocks shared by the home and room screens:
//! avatar with presence dot, tooltip icon buttons, toast stack, invite modal.

use std::collections::HashSet;
use std::time::Instant;

use iced::widget::image::Handle as ImageHandle;
use iced::widget::{Space, button, column, container, mouse_area, opaque, row, scrollable, stack, text, tooltip};
use iced::{Color, Element, Length, alignment};
use lumora_proto::{PeerId, PeerInfo};

use crate::icons::{Icon, icon};
use crate::screens::friends::{self, InviteState, Message, State, Toast, ToastKind};
use crate::screens::room::ellipsize;
use crate::{components, theme};

/// Avatar with an online / offline dot at the bottom-right (`presence = None` hides the dot).
/// `photo` is an already-decoded handle (see `friends::State::avatar_handle`); `None` falls
/// back to the colored-initials avatar.
pub fn avatar_status<'a, M: 'a>(
    peer: &PeerInfo,
    size: f32,
    presence: Option<bool>,
    ring: Color,
    photo: Option<&ImageHandle>,
) -> Element<'a, M> {
    let base = components::avatar_or_photo(peer, size, photo);
    let Some(online) = presence else { return base };
    let d = (size * 0.38).clamp(12.0, 16.0);
    let dot = container(Space::new()).width(d).height(d).style(theme::status_dot(online, ring));
    stack![
        base,
        container(dot)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(alignment::Horizontal::Right)
            .align_y(alignment::Vertical::Bottom)
    ]
    .width(size)
    .height(size)
    .into()
}

/// Small square icon button with a tooltip.
pub fn tip_button<'a>(ic: Icon, tip: &'static str, msg: Message) -> Element<'a, Message> {
    let btn = button(container(icon(ic, 18.0, theme::TEXT_MUTED)).center(Length::Fill))
        .width(32)
        .height(32)
        .padding(0)
        .on_press(msg)
        .style(theme::icon_button(false));
    tooltip(btn, container(text(tip).size(12)).padding([4, 8]).style(theme::pill), tooltip::Position::Top)
        .gap(6)
        .into()
}

/// Round action button for friend rows; `msg = None` renders it disabled.
pub fn round_button<'a>(
    ic: Icon,
    tip: &'static str,
    tone: theme::ActionTone,
    msg: Option<Message>,
) -> Element<'a, Message> {
    let enabled = msg.is_some();
    let btn = button(container(icon(ic, 18.0, theme::round_action_color(tone, enabled))).center(Length::Fill))
        .width(36)
        .height(36)
        .padding(0)
        .on_press_maybe(msg)
        .style(theme::round_action(tone));
    tooltip(btn, container(text(tip).size(12)).padding([4, 8]).style(theme::pill), tooltip::Position::Top)
        .gap(6)
        .into()
}

/// Red counter pill.
pub fn count_badge<'a, M: 'a>(n: u32) -> Element<'a, M> {
    let label = if n > 99 { "99+".to_string() } else { n.to_string() };
    container(text(label).size(11).font(theme::FONT_BOLD)).padding([1, 6]).style(theme::count_badge).into()
}

fn notice_card<'a>(t: &'a Toast, msg: &'a str) -> Element<'a, Message> {
    container(
        row![
            icon(Icon::Info, 16.0, theme::TEXT_MUTED),
            text(msg).size(14).width(Length::Fill),
            button(container(icon(Icon::X, 14.0, theme::TEXT_MUTED)).center(Length::Fill))
                .width(24)
                .height(24)
                .padding(0)
                .on_press(Message::DismissToast(t.id))
                .style(theme::icon_button(false)),
        ]
        .spacing(10)
        .align_y(alignment::Vertical::Center),
    )
    .padding(14)
    .width(340)
    .style(theme::toast_card)
    .into()
}

fn toast_card(t: &Toast) -> Element<'_, Message> {
    if let ToastKind::Notice { text } = &t.kind {
        return notice_card(t, text.as_str());
    }
    let (from, title, primary, primary_msg) = match &t.kind {
        ToastKind::Notice { .. } => unreachable!("handled above"),
        ToastKind::Invite { from, .. } => {
            (from, format!("{} seni odaya davet etti", ellipsize(&from.name, 18)), "Katıl", Message::JoinInvite(t.id))
        }
        ToastKind::Request { from } => (
            from,
            format!("{} sana arkadaşlık isteği gönderdi", ellipsize(&from.name, 18)),
            "Kabul et",
            Message::AcceptFromToast(t.id),
        ),
    };
    let head = row![
        components::avatar(from, 36.0),
        text(title).size(14).font(theme::FONT_BOLD).width(Length::Fill),
        button(container(icon(Icon::X, 14.0, theme::TEXT_MUTED)).center(Length::Fill))
            .width(24)
            .height(24)
            .padding(0)
            .on_press(Message::DismissToast(t.id))
            .style(theme::icon_button(false)),
    ]
    .spacing(10)
    .align_y(alignment::Vertical::Center);
    let actions = row![
        button(text(primary).size(13).width(Length::Fill).align_x(alignment::Horizontal::Center))
            .padding([7, 12])
            .width(Length::FillPortion(1))
            .on_press(primary_msg)
            .style(theme::primary_button),
        button(text("Yoksay").size(13).width(Length::Fill).align_x(alignment::Horizontal::Center))
            .padding([7, 12])
            .width(Length::FillPortion(1))
            .on_press(Message::DismissToast(t.id))
            .style(theme::secondary_button),
    ]
    .spacing(8);
    container(column![head, actions].spacing(12)).padding(14).width(340).style(theme::toast_card).into()
}

/// Stacked notifications in the bottom-right corner (`None` = nothing to show).
pub fn toast_overlay(state: &State) -> Option<Element<'_, Message>> {
    if state.toasts.is_empty() {
        return None;
    }
    let mut col = column![].spacing(10).align_x(alignment::Horizontal::Right);
    for t in &state.toasts {
        col = col.push(toast_card(t));
    }
    Some(
        container(col)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(alignment::Horizontal::Right)
            .align_y(alignment::Vertical::Bottom)
            .padding(20)
            .into(),
    )
}

/// Modal listing friends with "Davet et" buttons (opened from the room sidebar). Friends who are
/// already in the room show a disabled "Odada", offline ones a disabled "Çevrimdışı", and a
/// friend invited a moment ago "Gönderildi" (cooldown). `in_room` = peers in the current room.
pub fn invite_modal<'a>(state: &'a State, in_room: &HashSet<PeerId>) -> Element<'a, Message> {
    let now = Instant::now();
    let rows = friends::invite_rows(&state.friends, in_room, &state.invite_cooldown, now);
    let mut list = column![].spacing(4);
    for (f, st) in &rows {
        let peer = PeerInfo { id: f.id.clone(), name: f.display_name().to_string() };
        let status = match st {
            InviteState::InRoom => "Odada",
            InviteState::Offline => "Çevrimdışı",
            _ if f.in_room => "Bir odada",
            _ => "Çevrimiçi",
        };
        let action: Element<'_, Message> = match st {
            InviteState::Sent => {
                row![icon(Icon::Check, 14.0, theme::SUCCESS), text("Gönderildi").size(13).style(theme::success)]
                    .spacing(6)
                    .align_y(alignment::Vertical::Center)
                    .into()
            }
            InviteState::Available => button(text("Davet et").size(13))
                .padding([7, 16])
                .on_press(Message::InviteTo(f.id.clone()))
                .style(theme::primary_button)
                .into(),
            InviteState::InRoom => {
                button(text("Odada").size(13)).padding([7, 16]).style(theme::secondary_button).into()
            }
            InviteState::Offline => {
                button(text("Davet et").size(13)).padding([7, 16]).style(theme::secondary_button).into()
            }
        };
        list = list.push(
            container(
                row![
                    avatar_status(&peer, 36.0, Some(f.online), theme::BG_1, state.avatar_handle(&f.id)),
                    column![
                        text(ellipsize(f.display_name(), 24)).size(14).font(theme::FONT_BOLD),
                        text(status).size(12).style(theme::muted)
                    ]
                    .spacing(1)
                    .width(Length::Fill),
                    action,
                ]
                .spacing(12)
                .align_y(alignment::Vertical::Center),
            )
            .padding([8, 10]),
        );
    }
    let body: Element<'_, Message> = if rows.is_empty() {
        container(text("Henüz arkadaşın yok.").size(13).style(theme::muted))
            .width(Length::Fill)
            .center_x(Length::Fill)
            .padding([28, 0])
            .into()
    } else {
        scrollable(list).style(theme::scroll).height(Length::Shrink).into()
    };
    let head = row![
        text("Arkadaşlarını davet et").size(18).font(theme::FONT_BOLD).width(Length::Fill),
        button(container(icon(Icon::X, 16.0, theme::TEXT_MUTED)).center(Length::Fill))
            .width(28)
            .height(28)
            .padding(0)
            .on_press(Message::CloseInvite)
            .style(theme::icon_button(false)),
    ]
    .align_y(alignment::Vertical::Center);
    let card = container(
        column![
            head,
            text("Çevrimiçi arkadaşların odaya tek tıkla katılabilir.").size(13).style(theme::muted),
            components::divider(),
            container(body).max_height(360),
        ]
        .spacing(12),
    )
    .padding(22)
    .width(440)
    .style(theme::card);
    let backdrop = container(opaque(card)).center(Length::Fill).style(theme::scrim);
    opaque(mouse_area(backdrop).on_press(Message::CloseInvite))
}
