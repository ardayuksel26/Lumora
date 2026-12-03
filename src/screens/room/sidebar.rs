//! Left voice-channel sidebar (participants, volume popover, voice panel) and the chat panel.

use super::*;

use iced::widget::{Space, button, column, container, row, scrollable, slider, text, text_input, tooltip};
use iced::{Element, Length, alignment};
use lumora_proto::{FriendStatus, PeerInfo};

use crate::chat;
use crate::icons::{Icon, icon};
use crate::voice;
use crate::{components, theme};

impl State {
    /// Left column like a Discord voice channel: room header, participants, voice panel.
    pub(super) fn sidebar(&self) -> Element<'_, Message> {
        let count = self.peers.len() + 1;
        let copy_ic = if self.copied { icon(Icon::Check, 16.0, theme::SUCCESS) } else { icon(Icon::Copy, 16.0, theme::TEXT) };
        let copy_btn = tooltip(
            button(container(copy_ic).center(Length::Fill))
                .width(32)
                .height(32)
                .padding(0)
                .on_press(Message::Copy)
                .style(theme::icon_button(false)),
            container(text(if self.copied { "Kopyalandı" } else { "Oda kodunu kopyala" }).size(12))
                .padding([4, 8])
                .style(theme::pill),
            tooltip::Position::Bottom,
        )
        .gap(6);

        let mut title = row![text("Oda").size(18).font(theme::FONT_BOLD)]
            .spacing(8)
            .align_y(alignment::Vertical::Center);
        if self.is_host {
            title = title.push(
                container(
                    row![icon(Icon::Crown, 12.0, theme::ACCENT_HOVER), text("Oda sahibi").size(11)]
                        .spacing(4)
                        .align_y(alignment::Vertical::Center),
                )
                .padding([2, 8])
                .style(theme::badge),
            );
        }
        let header = column![
            text("Lumora").size(12).font(theme::FONT_BOLD).style(theme::accent),
            title,
            row![
                container(text(chat::truncate_code(&self.ticket)).size(12).font(iced::Font::MONOSPACE))
                    .padding([6, 10])
                    .width(Length::Fill)
                    .style(theme::pill),
                copy_btn,
            ]
            .spacing(6)
            .align_y(alignment::Vertical::Center),
            button(
                row![icon(Icon::UserPlus, 15.0, theme::TEXT), text("Arkadaş davet et").size(13)]
                    .spacing(8)
                    .align_y(alignment::Vertical::Center),
            )
            .width(Length::Fill)
            .padding([7, 10])
            .on_press(Message::InviteFriends)
            .style(theme::secondary_button),
        ]
        .spacing(8);

        let mut list = column![
            text(format!("SESLİ SOHBET — {count}")).size(11).font(theme::FONT_BOLD).style(theme::section)
        ]
        .spacing(2);
        list = list.push(Space::new().height(4));
        list = list.push(self.participant_row(&self.me, true));
        for peer in &self.peers {
            list = list.push(self.participant_row(peer, false));
            if self.popover.as_ref() == Some(&peer.id) {
                list = list.push(self.volume_popover(peer));
            }
        }

        container(
            column![
                header,
                components::divider(),
                scrollable(list).style(theme::scroll).height(Length::Fill),
                self.voice_panel()
            ]
            .spacing(12),
        )
        .padding(14)
        .width(272)
        .height(Length::Fill)
        .style(theme::panel)
        .into()
    }

    /// One participant: small avatar with speaking ring, name, badges, voice icons.
    pub(super) fn participant_row<'a>(&'a self, peer: &'a PeerInfo, is_me: bool) -> Element<'a, Message> {
        let t = self.person_tile(peer, is_me);
        let mut name = row![text(ellipsize(&peer.name, 16)).size(14)].spacing(6).align_y(alignment::Vertical::Center);
        if is_me {
            name = name.push(text("(sen)").size(12).style(theme::muted));
        }
        let mut r = row![components::speaking_avatar(peer, 24.0, t.speaking), name, Space::new().width(Length::Fill)]
            .spacing(8)
            .align_y(alignment::Vertical::Center);
        if t.live {
            r = r.push(components::live_badge());
        }
        if t.deafened {
            r = r.push(icon(Icon::HeadphonesOff, 15.0, theme::DANGER_HOVER));
        } else if t.muted {
            r = r.push(icon(Icon::MicOff, 15.0, theme::DANGER_HOVER));
        }
        if is_me {
            return container(r).padding([4, 6]).width(Length::Fill).into();
        }
        button(r)
            .padding([4, 6])
            .width(Length::Fill)
            .on_press(Message::PeerClicked(peer.id.clone()))
            .style(theme::participant_button(self.popover.as_ref() == Some(&peer.id)))
            .into()
    }

    /// "Ses seviyesi" popover shown under a participant.
    pub(super) fn volume_popover<'a>(&'a self, peer: &'a PeerInfo) -> Element<'a, Message> {
        let gain = self.settings.peer_volumes.get(&peer.id.0).copied().unwrap_or(1.0);
        let pct = voice::gain_to_pct(gain);
        let id = peer.id.clone();
        container(
            column![
                row![
                    text("Ses seviyesi").size(13).font(theme::FONT_BOLD),
                    Space::new().width(Length::Fill),
                    text(format!("%{pct:.0}")).size(13).style(theme::muted),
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
            .spacing(8),
        )
        .padding([10, 12])
        .width(Length::Fill)
        .style(theme::popover)
        .into()
    }

    /// Friendship line of the participant popover: add / accept button or the current state.
    pub(super) fn friend_action<'a>(&'a self, peer: &'a PeerInfo) -> Element<'a, Message> {
        let note = |ic: Icon, color, label: &'static str| -> Element<'a, Message> {
            row![icon(ic, 14.0, color), text(label).size(12).style(theme::muted)]
                .spacing(6)
                .align_y(alignment::Vertical::Center)
                .into()
        };
        let action = |label: &'static str, msg: Message| -> Element<'a, Message> {
            button(
                row![icon(Icon::UserPlus, 14.0, theme::TEXT), text(label).size(12)]
                    .spacing(6)
                    .align_y(alignment::Vertical::Center),
            )
            .width(Length::Fill)
            .padding([6, 10])
            .on_press(msg)
            .style(theme::secondary_button)
            .into()
        };
        match self.friend_status(&peer.id) {
            Some(FriendStatus::Friend) => note(Icon::Check, theme::SUCCESS, "Arkadaşın"),
            Some(FriendStatus::OutgoingRequest) => note(Icon::Clock, theme::TEXT_MUTED, "Arkadaşlık isteği gönderildi"),
            Some(FriendStatus::IncomingRequest) => action("İsteği kabul et", Message::AcceptFriend(peer.id.clone())),
            None => action("Arkadaş ekle", Message::AddFriend(peer.id.clone())),
        }
    }

    /// Discord-like panel: me + mic / headphones / settings buttons.
    pub(super) fn voice_panel(&self) -> Element<'_, Message> {
        let v = &self.voice;
        let (mic, mic_tip) = if v.muted { (Icon::MicOff, "Sesi aç") } else { (Icon::Mic, "Sustur") };
        let (phones, phones_tip) =
            if v.deafened { (Icon::HeadphonesOff, "Kulaklığı aç") } else { (Icon::Headphones, "Kulaklığı kapat") };
        let status = text(voice_status(v)).size(11).wrapping(iced::widget::text::Wrapping::None);
        let status = if v.muted { status.style(theme::muted) } else { status.style(theme::success) };
        let info = column![text(ellipsize(&self.me.name, 10)).size(13).font(theme::FONT_BOLD), status]
            .spacing(1)
            .width(Length::Fill);
        container(
            row![
                components::speaking_avatar(&self.me, 32.0, self.me_speaking),
                info,
                voice_button(mic, v.muted, mic_tip, Message::ToggleMute),
                voice_button(phones, v.deafened, phones_tip, Message::ToggleDeafen),
                voice_button(Icon::Settings, false, "Ses ayarları", Message::OpenAudioSettings),
            ]
            .spacing(2)
            .align_y(alignment::Vertical::Center),
        )
        .padding([8, 6])
        .width(Length::Fill)
        .style(theme::voice_panel)
        .into()
    }

    pub(super) fn chat_panel(&self, overlay: bool) -> Element<'_, Message> {
        let mut messages = column![].spacing(14).padding(iced::Padding::new(0.0).right(10).top(12).bottom(8));
        if self.chat.is_empty() {
            messages = messages.push(
                text("Henüz mesaj yok. İlk mesajı sen yaz!")
                    .size(13)
                    .style(theme::muted)
                    .width(Length::Fill)
                    .align_x(alignment::Horizontal::Center),
            );
        }
        for group in self.chat.groups() {
            messages = messages.push(group_view(group));
        }

        let input = text_input("Mesaj yaz…", &self.input)
            .id(CHAT_INPUT)
            .on_input(Message::InputChanged)
            .on_submit(Message::Send)
            .padding(11)
            .size(14)
            .style(theme::input)
            .width(Length::Fill);

        let send = button(text("Gönder").size(14))
            .padding([10, 16])
            .on_press_maybe((!self.input.trim().is_empty()).then_some(Message::Send))
            .style(theme::primary_button);

        let head = container(
            row![
                icon(Icon::MessageSquare, 18.0, theme::TEXT_MUTED),
                text("Sohbet").size(16).font(theme::FONT_BOLD),
                Space::new().width(Length::Fill),
                header_button(Icon::X, false, "Sohbeti gizle", Message::ToggleChat),
            ]
            .spacing(10)
            .align_y(alignment::Vertical::Center),
        )
        .height(52)
        .center_y(52);
        container(
            column![
                head,
                components::divider(),
                scrollable(messages)
                    .id(CHAT_SCROLL)
                    .style(theme::scroll)
                    .height(Length::Fill)
                    .width(Length::Fill),
                column![
                    self.typing_indicator(),
                    row![input, send].spacing(8).align_y(alignment::Vertical::Center),
                ]
                .spacing(6),
            ]
            .spacing(0),
        )
        .padding(iced::Padding::new(14.0).top(0))
        .width(self.chat_w())
        .height(Length::Fill)
        .style(if overlay { theme::panel_overlay } else { theme::panel })
        .into()
    }
}
