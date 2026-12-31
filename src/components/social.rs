//! Friends-related building blocks shared by the home and room screens: avatar with presence
//! dot, row icon buttons, panel header, search field, dialog head / actions, toast stack,
//! invite modal.

use std::collections::HashSet;
use std::time::Instant;

use iced::widget::image::Handle as ImageHandle;
use iced::widget::{
    Space, button, column, container, mouse_area, opaque, row, scrollable, stack, svg, text, text_input, tooltip,
};
use iced::{Color, Element, Length, alignment};
use lumora_proto::{FriendInfo, PeerId, PeerInfo};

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

/// Tint of a row action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowTone {
    Normal,
    Success,
    Danger,
}

/// 32x32 icon action of a list row with a tooltip; `msg = None` renders it visibly disabled
/// (the tooltip then says why).
pub fn row_button<'a, M: Clone + 'a>(
    ic: Icon,
    tip: &'static str,
    tone: RowTone,
    msg: Option<M>,
) -> Element<'a, M> {
    let color = match (&msg, tone) {
        (None, _) => theme::with_alpha(theme::TEXT_FAINT, 0.55),
        (_, RowTone::Normal) => theme::TEXT_MUTED,
        (_, RowTone::Success) => theme::SUCCESS,
        (_, RowTone::Danger) => theme::DANGER_TEXT,
    };
    let btn = button(container(icon(ic, 18.0, color)).center(Length::Fill))
        .width(theme::CONTROL_H)
        .height(theme::CONTROL_H)
        .padding(0)
        .on_press_maybe(msg)
        .style(theme::ghost_button);
    components::with_tooltip(btn, tip, tooltip::Position::Top)
}

/// [`components::header_bar`] on a side panel: same height and hairline, panel background.
pub fn panel_header<'a, M: 'a>(content: impl Into<Element<'a, M>>) -> Element<'a, M> {
    let bar = container(content)
        .padding([0.0, theme::SPACE_4])
        .width(Length::Fill)
        .height(theme::HEADER_H)
        .align_y(alignment::Vertical::Center)
        .style(theme::panel);
    column![bar, components::divider()].into()
}

/// Magnifier (Lucide "search"), tinted like the other icons.
fn magnifier<'a, M: 'a>() -> Element<'a, M> {
    static HANDLE: std::sync::LazyLock<svg::Handle> = std::sync::LazyLock::new(|| {
        svg::Handle::from_memory(
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#ffffff" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="11" cy="11" r="8"/><path d="m21 21-4.3-4.3"/></svg>"##
                .as_bytes(),
        )
    });
    svg(HANDLE.clone())
        .width(16)
        .height(16)
        .style(|_, _| svg::Style { color: Some(theme::TEXT_FAINT) })
        .into()
}

/// Text field with a magnifier inside and a clear button while it has text.
pub fn search_field<'a, M: Clone + 'a>(
    placeholder: &'static str,
    value: &str,
    id: &'static str,
    on_input: impl Fn(String) -> M + Clone + 'a,
) -> Element<'a, M> {
    let clear = on_input.clone();
    let field = text_input(placeholder, value)
        .id(id)
        .on_input(on_input)
        .padding(iced::Padding { top: 9.0, right: 40.0, bottom: 9.0, left: 36.0 })
        .size(theme::BODY)
        .style(theme::input);
    let lead = container(magnifier()).padding([0, 12]).height(Length::Fill).align_y(alignment::Vertical::Center);
    let mut layers = stack![field, lead];
    if !value.is_empty() {
        let x = button(container(icon(Icon::X, 14.0, theme::TEXT_MUTED)).center(Length::Fill))
            .width(28)
            .height(28)
            .padding(0)
            .on_press(clear(String::new()))
            .style(theme::ghost_button);
        layers = layers.push(
            container(components::with_tooltip(x, "Temizle", tooltip::Position::Top))
                .padding([0, 4])
                .width(Length::Fill)
                .height(Length::Fill)
                .align_x(alignment::Horizontal::Right)
                .align_y(alignment::Vertical::Center),
        );
    }
    layers.into()
}

/// Dialog title row with the close button.
pub fn dialog_head<'a, M: Clone + 'a>(title: &'static str, on_close: M) -> Element<'a, M> {
    row![
        text(title).size(theme::TITLE).font(theme::FONT_SEMIBOLD).width(Length::Fill),
        components::icon_button(Icon::X, "Kapat", Some(on_close), theme::IconKind::Ghost),
    ]
    .align_y(alignment::Vertical::Center)
    .into()
}

/// A dialog / toast footer button.
pub fn dialog_button<'a, M: Clone + 'a>(label: &'static str, msg: Option<M>, primary: bool) -> Element<'a, M> {
    let b = button(text(label).size(theme::BODY).font(theme::FONT_MEDIUM)).padding([7, 16]).on_press_maybe(msg);
    if primary { b.style(theme::primary_button).into() } else { b.style(theme::secondary_button).into() }
}

/// Right-aligned footer: pass the buttons secondary first, primary last.
pub fn dialog_actions<'a, M: 'a>(buttons: Vec<Element<'a, M>>) -> Element<'a, M> {
    let mut r = row![Space::new().width(Length::Fill)].spacing(theme::SPACE_2).align_y(alignment::Vertical::Center);
    for b in buttons {
        r = r.push(b);
    }
    r.into()
}

/// Red counter pill.
pub fn count_badge<'a, M: 'a>(n: u32) -> Element<'a, M> {
    let label = if n > 99 { "99+".to_string() } else { n.to_string() };
    container(text(label).size(theme::CAPTION).font(theme::FONT_SEMIBOLD)).padding([1, 6]).style(theme::count_badge).into()
}

/// Width of a toast card.
const TOAST_W: f32 = 340.0;
/// Distance of the lowest toast from the bottom edge.
const TOAST_LIFT: f32 = 76.0;

fn dismiss<'a>(id: u64) -> Element<'a, Message> {
    components::icon_button(Icon::X, "Kapat", Some(Message::DismissToast(id)), theme::IconKind::Ghost)
}

fn toast_card<'a>(state: &'a State, t: &'a Toast) -> Element<'a, Message> {
    let (from, title, body, primary, primary_msg) = match &t.kind {
        ToastKind::Notice { text: msg } => {
            return container(
                row![
                    icon(Icon::Info, 18.0, theme::TEXT_MUTED),
                    text(msg.as_str()).size(theme::BODY).width(Length::Fill),
                    dismiss(t.id),
                ]
                .spacing(theme::SPACE_3)
                .align_y(alignment::Vertical::Center),
            )
            .padding(iced::Padding { top: 8.0, right: 8.0, bottom: 8.0, left: 16.0 })
            .width(TOAST_W)
            .style(theme::toast_card)
            .into();
        }
        ToastKind::Invite { from, .. } => (from, ellipsize(&from.name, 24), "Seni odaya davet etti", "Katıl", Message::JoinInvite(t.id)),
        ToastKind::Request { from } => {
            (from, ellipsize(&from.name, 24), "Arkadaşlık isteği gönderdi", "Kabul et", Message::AcceptFromToast(t.id))
        }
    };
    let head = row![
        components::avatar_or_photo(from, 36.0, state.avatar_handle(&from.id)),
        column![
            text(title).size(theme::BODY).font(theme::FONT_SEMIBOLD),
            text(body).size(theme::SMALL).style(theme::muted),
        ]
        .spacing(2)
        .width(Length::Fill),
        dismiss(t.id),
    ]
    .spacing(theme::SPACE_3)
    .align_y(alignment::Vertical::Center);
    let actions = dialog_actions(vec![
        dialog_button("Yoksay", Some(Message::DismissToast(t.id)), false),
        dialog_button(primary, Some(primary_msg), true),
    ]);
    let body = column![head, container(actions).padding(iced::Padding::new(0.0).right(4))].spacing(theme::SPACE_3);
    container(body)
        .padding(iced::Padding { top: 12.0, right: 8.0, bottom: 12.0, left: 12.0 })
        .width(TOAST_W)
        .style(theme::toast_card)
        .into()
}

/// Stacked notifications in the bottom-right corner (`None` = nothing to show).
pub fn toast_overlay(state: &State) -> Option<Element<'_, Message>> {
    if state.toasts.is_empty() {
        return None;
    }
    let mut col = column![].spacing(theme::SPACE_2).align_x(alignment::Horizontal::Right);
    for t in &state.toasts {
        col = col.push(toast_card(state, t));
    }
    Some(
        container(col)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(alignment::Horizontal::Right)
            .align_y(alignment::Vertical::Bottom)
            // Clear of the message composers at the bottom of the DM and room chat.
            .padding(iced::Padding::new(theme::SPACE_4).bottom(TOAST_LIFT))
            .into(),
    )
}

/// Fixed widths of the two action columns of the invite list, so rows line up.
const CALL_W: f32 = 80.0;
const INVITE_W: f32 = 108.0;

fn invite_row<'a>(state: &'a State, f: &'a FriendInfo, st: InviteState) -> Element<'a, Message> {
    let peer = PeerInfo { id: f.id.clone(), name: f.display_name().to_string() };
    let status = match st {
        InviteState::InRoom => "Bu odada",
        InviteState::Offline => "Çevrimdışı",
        _ if f.in_room => "Bir odada",
        _ => "Çevrimiçi",
    };
    let label = |t: &'static str| {
        text(t).size(theme::BODY).font(theme::FONT_MEDIUM).width(Length::Fill).align_x(alignment::Horizontal::Center)
    };
    let actions: Element<'a, Message> = if st == InviteState::InRoom {
        container(components::badge("Odada"))
            .width(CALL_W + theme::SPACE_2 + INVITE_W)
            .align_x(alignment::Horizontal::Right)
            .into()
    } else {
        let offline = st == InviteState::Offline;
        let can_call = !offline && !state.call_active;
        let call = button(label("Ara"))
            .width(CALL_W)
            .padding([7, 8])
            .on_press_maybe(can_call.then(|| Message::Call(f.id.clone())))
            .style(theme::secondary_button);
        let call: Element<'a, Message> = if can_call {
            call.into()
        } else {
            let why = if offline { "Çevrimdışı" } else { "Zaten bir arama var" };
            components::with_tooltip(call, why, tooltip::Position::Top)
        };
        let invite: Element<'a, Message> = match st {
            InviteState::Sent => container(
                row![icon(Icon::Check, 14.0, theme::SUCCESS), text("Gönderildi").size(theme::BODY).style(theme::success)]
                    .spacing(6)
                    .align_y(alignment::Vertical::Center),
            )
            .center_x(INVITE_W)
            .into(),
            _ => {
                let b = button(label("Davet et"))
                    .width(INVITE_W)
                    .padding([7, 8])
                    .on_press_maybe((!offline).then(|| Message::InviteTo(f.id.clone())))
                    .style(theme::primary_button);
                if offline { components::with_tooltip(b, "Çevrimdışı", tooltip::Position::Top) } else { b.into() }
            }
        };
        row![call, invite].spacing(theme::SPACE_2).align_y(alignment::Vertical::Center).into()
    };
    row![
        avatar_status(&peer, 32.0, Some(f.online), theme::BG_1, state.avatar_handle(&f.id)),
        column![
            text(ellipsize(f.display_name(), 18)).size(theme::BODY).font(theme::FONT_SEMIBOLD).wrapping(text::Wrapping::None),
            text(status).size(theme::SMALL).style(theme::muted)
        ]
        .width(Length::Fill)
        .clip(true),
        actions,
    ]
    .spacing(theme::SPACE_3)
    .height(52)
    .align_y(alignment::Vertical::Center)
    .into()
}

/// Modal listing friends with "Ara" (rings them into this room) and "Davet et" buttons, opened
/// from the room sidebar. Friends already in the room show "Odada", offline ones have both
/// buttons disabled, and a friend invited a moment ago shows "Gönderildi" (cooldown).
/// `in_room` = peers in the current room.
pub fn invite_modal<'a>(state: &'a State, in_room: &HashSet<PeerId>) -> Element<'a, Message> {
    let now = Instant::now();
    let rows = friends::invite_rows(&state.friends, in_room, &state.invite_cooldown, now);
    let body: Element<'_, Message> = if rows.is_empty() {
        container(text("Henüz arkadaşın yok.").size(theme::BODY).style(theme::muted))
            .center_x(Length::Fill)
            .padding([28, 0])
            .into()
    } else {
        let mut list = column![].spacing(theme::SPACE_1).padding(iced::Padding::new(0.0).right(10));
        for (f, st) in rows {
            list = list.push(invite_row(state, f, st));
        }
        scrollable(list).direction(theme::scrollbar()).style(theme::scroll).height(Length::Shrink).into()
    };
    let card = container(
        column![
            dialog_head("Arkadaşlarını davet et", Message::CloseInvite),
            text("Ara ile zili çaldır ya da davet gönder.").size(theme::BODY).style(theme::muted),
            components::divider(),
            container(body).max_height(336),
        ]
        .spacing(theme::SPACE_3),
    )
    .padding(theme::SPACE_5)
    .width(460)
    .style(theme::card);
    let backdrop = container(opaque(card)).center(Length::Fill).style(theme::scrim);
    opaque(mouse_area(backdrop).on_press(Message::CloseInvite))
}
