//! Left voice-channel sidebar: room code, participants, volume popover and my profile strip.

use super::*;

use std::sync::OnceLock;

use iced::widget::{Space, button, column, container, row, scrollable, slider, svg, text, tooltip};
use iced::{Element, Length, alignment};
use lumora_proto::{FriendStatus, PeerInfo};

use crate::chat;
use crate::icons::{Icon, icon};
use crate::voice;
use crate::{components, theme};

/// Width of the sidebar (without the hairline on its right).
pub(super) const SIDEBAR_W: f32 = 240.0;
/// Height of the profile strip at the bottom; the call bar next to it uses the same.
pub const DOCK_H: f32 = 68.0;
const ROW_H: f32 = 40.0;

/// Lucide "refresh-cw" (ISC), for "Yeni kod".
fn refresh_icon<'a, M: 'a>(size: f32, color: iced::Color) -> Element<'a, M> {
    static HANDLE: OnceLock<svg::Handle> = OnceLock::new();
    let handle = HANDLE.get_or_init(|| {
        svg::Handle::from_memory(
            br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#ffffff" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M3 12a9 9 0 0 1 9-9 9.75 9.75 0 0 1 6.74 2.74L21 8"/><path d="M21 3v5h-5"/><path d="M21 12a9 9 0 0 1-9 9 9.75 9.75 0 0 1-6.74-2.74L3 16"/><path d="M8 16H3v5"/></svg>"##.as_slice(),
        )
    });
    svg(handle.clone())
        .width(size)
        .height(size)
        .style(move |_, _| svg::Style { color: Some(color) })
        .into()
}

/// Square 32 px button next to the room code.
fn code_button<'a>(content: Element<'a, Message>, tip: &'a str, msg: Option<Message>) -> Element<'a, Message> {
    let btn = button(container(content).center(Length::Fill))
        .width(theme::CONTROL_H)
        .height(theme::CONTROL_H)
        .padding(0)
        .on_press_maybe(msg)
        .style(theme::toggle_icon_button(false));
    components::with_tooltip(btn, tip, tooltip::Position::Bottom)
}

/// A panel header: the same 52 px + hairline as `components::header_bar`, on the panel colour.
pub(super) fn panel_header<'a>(content: impl Into<Element<'a, Message>>, right_pad: f32) -> Element<'a, Message> {
    column![
        container(content)
            .padding(iced::Padding::new(0.0).left(theme::SPACE_4).right(right_pad))
            .width(Length::Fill)
            .height(theme::HEADER_H)
            .align_y(alignment::Vertical::Center),
        components::divider(),
    ]
    .into()
}

impl State {
    /// Left column: room header, code and invite, participants, my profile strip.
    pub(super) fn sidebar(&self) -> Element<'_, Message> {
        let mut title = row![text("Oda").size(theme::TITLE).font(theme::FONT_SEMIBOLD)]
            .spacing(theme::SPACE_2)
            .align_y(alignment::Vertical::Center);
        if self.is_host {
            title = title.push(components::badge("Oda sahibi"));
        }

        let mut list = column![
            container(components::section_label(format!("Sesli sohbet · {}", self.peers.len() + 1)))
                .padding(iced::Padding::new(0.0).left(8).bottom(4))
        ]
        .spacing(2);
        list = list.push(self.participant_row(&self.me, true));
        for peer in &self.peers {
            list = list.push(self.participant_row(peer, false));
            if self.popover.as_ref() == Some(&peer.id) {
                list = list.push(self.volume_popover(peer));
            }
        }

        container(column![
            panel_header(title, theme::SPACE_4),
            container(self.room_code()).padding(12),
            container(components::divider()).padding([0, 12]),
            scrollable(container(list).padding([12, 8]))
                .direction(theme::scrollbar())
                .style(theme::scroll)
                .height(Length::Fill),
            self.profile_strip(),
        ])
        .width(SIDEBAR_W)
        .height(Length::Fill)
        .style(theme::panel)
        .into()
    }

    /// The room code with copy (and, for the host, "Yeni kod") and the invite button.
    fn room_code(&self) -> Element<'_, Message> {
        let moving = self.is_moving();
        let code: Element<'_, Message> = if moving {
            text("Oda taşınıyor…").size(theme::SMALL).style(theme::muted).into()
        } else {
            text(chat::truncate_code(&self.ticket))
                .size(theme::SMALL)
                .font(iced::Font::MONOSPACE)
                .wrapping(iced::widget::text::Wrapping::None)
                .into()
        };
        let copy_icon = if self.copied { icon(Icon::Check, 16.0, theme::SUCCESS) } else { icon(Icon::Copy, 16.0, theme::TEXT_MUTED) };
        let mut line = row![
            container(code)
                .padding([0, 10])
                .width(Length::Fill)
                .height(theme::CONTROL_H)
                .align_y(alignment::Vertical::Center)
                .clip(true)
                .style(theme::pill),
            code_button(
                copy_icon,
                if self.copied { "Kopyalandı" } else { "Oda kodunu kopyala" },
                (!moving).then_some(Message::Copy),
            ),
        ]
        .spacing(theme::SPACE_1);
        if self.is_host {
            let color = if moving { theme::TEXT_FAINT } else { theme::TEXT_MUTED };
            line = line.push(code_button(
                refresh_icon(16.0, color),
                "Yeni kod",
                (!moving).then_some(Message::Moderation(ModMsg::AskRotate)),
            ));
        }
        let invite = button(
            container(
                row![icon(Icon::UserPlus, 16.0, theme::TEXT), text("Arkadaş davet et").size(theme::BODY).font(theme::FONT_MEDIUM)]
                    .spacing(theme::SPACE_2)
                    .align_y(alignment::Vertical::Center),
            )
            .center(Length::Fill),
        )
        .width(Length::Fill)
        .height(theme::CONTROL_H)
        .padding(0)
        .on_press(Message::InviteFriends)
        .style(theme::secondary_button);
        column![line, invite].spacing(theme::SPACE_2).into()
    }

    /// One participant: avatar with speaking ring, name, badges, voice icons.
    pub(super) fn participant_row<'a>(&'a self, peer: &'a PeerInfo, is_me: bool) -> Element<'a, Message> {
        let t = self.person_tile(peer, is_me);
        let max = if t.live { 12 } else { 17 };
        let mut name = row![text(ellipsize(&peer.name, max)).size(theme::BODY).wrapping(iced::widget::text::Wrapping::None)]
            .spacing(6)
            .align_y(alignment::Vertical::Center);
        if is_me {
            name = name.push(text("(sen)").size(theme::SMALL).style(theme::muted));
        }
        let mut r = row![
            components::speaking_avatar(peer, 28.0, t.speaking),
            container(name).width(Length::Fill).clip(true),
        ]
        .spacing(theme::SPACE_2)
        .align_y(alignment::Vertical::Center);
        if t.deafened {
            r = r.push(icon(Icon::HeadphonesOff, 16.0, theme::DANGER_TEXT));
        } else if t.muted {
            r = r.push(icon(Icon::MicOff, 16.0, theme::DANGER_TEXT));
        }
        if t.live {
            r = r.push(components::live_badge());
        }
        let content = container(r).height(Length::Fill).align_y(alignment::Vertical::Center);
        if is_me {
            return container(content).padding([0, 8]).width(Length::Fill).height(ROW_H).into();
        }
        button(content)
            .padding([0, 8])
            .width(Length::Fill)
            .height(ROW_H)
            .on_press(Message::PeerClicked(peer.id.clone()))
            .style(theme::participant_button(self.popover.as_ref() == Some(&peer.id)))
            .into()
    }

    /// Popover shown under a participant: volume, friendship and (host) removal.
    pub(super) fn volume_popover<'a>(&'a self, peer: &'a PeerInfo) -> Element<'a, Message> {
        let gain = self.settings.peer_volumes.get(&peer.id.0).copied().unwrap_or(1.0);
        let pct = voice::gain_to_pct(gain);
        let id = peer.id.clone();
        let mut body = column![
            row![
                text("Ses seviyesi").size(theme::SMALL).font(theme::FONT_SEMIBOLD),
                Space::new().width(Length::Fill),
                text(format!("%{pct:.0}")).size(theme::SMALL).style(theme::muted),
            ]
            .align_y(alignment::Vertical::Center),
            slider(0.0..=200.0, pct, move |v| Message::PeerVolume(id.clone(), v))
                .step(1.0_f32)
                .shift_step(10.0_f32)
                .on_release(Message::SliderReleased)
                .style(theme::slider_style),
            components::divider(),
            self.friend_action(peer),
        ]
        .spacing(theme::SPACE_2);
        if self.is_host {
            let msg = (!self.is_moving()).then(|| Message::Moderation(ModMsg::AskKick(peer.id.clone())));
            body = body.push(popover_button(Icon::UserMinus, theme::DANGER_TEXT, "Odadan çıkar").on_press_maybe(msg).style(theme::danger_button));
        }
        container(container(body).padding(12).width(Length::Fill).style(theme::popover))
            .padding(iced::Padding::new(0.0).top(2).bottom(6))
            .into()
    }

    /// Friendship line of the participant popover: add / accept button or the current state.
    pub(super) fn friend_action<'a>(&'a self, peer: &'a PeerInfo) -> Element<'a, Message> {
        let note = |ic: Icon, color, label: &'static str| -> Element<'a, Message> {
            row![icon(ic, 14.0, color), text(label).size(theme::SMALL).style(theme::muted)]
                .spacing(6)
                .align_y(alignment::Vertical::Center)
                .into()
        };
        let action = |label: &'static str, msg: Message| -> Element<'a, Message> {
            popover_button(Icon::UserPlus, theme::TEXT, label).on_press(msg).style(theme::secondary_button).into()
        };
        match self.friend_status(&peer.id) {
            Some(FriendStatus::Friend) => note(Icon::Check, theme::SUCCESS, "Arkadaşın"),
            Some(FriendStatus::OutgoingRequest) => note(Icon::Clock, theme::TEXT_MUTED, "Arkadaşlık isteği gönderildi"),
            Some(FriendStatus::IncomingRequest) => action("İsteği kabul et", Message::AcceptFriend(peer.id.clone())),
            None => action("Arkadaş ekle", Message::AddFriend(peer.id.clone())),
        }
    }

    /// Docked strip at the bottom: me, my voice state and the settings button. Mute and
    /// deafen live in the call bar.
    fn profile_strip(&self) -> Element<'_, Message> {
        let v = &self.voice;
        let status = text(voice_status(v)).size(theme::CAPTION);
        let status = if v.muted || v.deafened { status.style(theme::muted) } else { status.style(theme::success) };
        let info = column![
            text(ellipsize(&self.me.name, 18))
                .size(theme::BODY)
                .font(theme::FONT_SEMIBOLD)
                .wrapping(iced::widget::text::Wrapping::None),
            status
        ]
        .spacing(1);
        let strip = row![
            components::speaking_avatar(&self.me, 32.0, self.me_speaking),
            container(info).width(Length::Fill).clip(true),
            components::icon_button(Icon::Settings, "Ses ve kamera ayarları", Some(Message::OpenAudioSettings), theme::IconKind::Ghost),
        ]
        .spacing(10)
        .align_y(alignment::Vertical::Center);
        column![
            components::divider(),
            container(strip)
                .padding(iced::Padding::new(0.0).left(10).right(8))
                .height(DOCK_H - 1.0)
                .width(Length::Fill)
                .align_y(alignment::Vertical::Center),
        ]
        .into()
    }
}

/// Full-width small button of the participant popover (set `on_press` and a style).
fn popover_button<'a>(ic: Icon, color: iced::Color, label: &'static str) -> iced::widget::Button<'a, Message> {
    button(
        container(
            row![icon(ic, 14.0, color), text(label).size(theme::SMALL).font(theme::FONT_MEDIUM)]
                .spacing(6)
                .align_y(alignment::Vertical::Center),
        )
        .center(Length::Fill),
    )
    .width(Length::Fill)
    .height(theme::CONTROL_H)
    .padding(0)
}
