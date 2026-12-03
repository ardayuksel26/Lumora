//! Friends tabs: the list, one friend row (actions, nickname editor) and the add-friend page.

use super::*;

use iced::widget::{Space, button, column, container, mouse_area, row, scrollable, text, text_input};
use iced::{Element, Length, alignment};
use lumora_proto::{FriendInfo, FriendStatus, PeerInfo};

use crate::components::social::{avatar_status, count_badge, round_button};
use crate::icons::{Icon, icon};
use crate::screens::room::ellipsize;
use crate::theme::{self, ActionTone};
use crate::components;

impl State {
    // --- main area ----------------------------------------------------------------

    pub(super) fn friends_main<'a>(&'a self, me: &PeerInfo) -> Element<'a, Message> {
        let pending = incoming_count(&self.friends);
        let tab = |label: &'static str, t: Tab, badge: u32| {
            let mut r = row![text(label).size(14)].spacing(8).align_y(alignment::Vertical::Center);
            if badge > 0 {
                r = r.push(count_badge(badge));
            }
            button(r).padding([6, 12]).on_press(Message::SetTab(t)).style(theme::tab_button(self.tab == t))
        };
        let header = container(
            row![
                icon(Icon::Users, 20.0, theme::TEXT_MUTED),
                text("Arkadaşlar").size(16).font(theme::FONT_BOLD),
                Space::new().width(8),
                tab("Çevrimiçi", Tab::Online, 0),
                tab("Tümü", Tab::All, 0),
                tab("Bekleyen", Tab::Pending, pending),
                button(text("Arkadaş ekle").size(14))
                    .padding([6, 14])
                    .on_press(Message::SetTab(Tab::Add))
                    .style(theme::add_friend_tab(self.tab == Tab::Add)),
            ]
            .spacing(10)
            .align_y(alignment::Vertical::Center),
        )
        .padding([0, 24])
        .height(52)
        .center_y(52)
        .width(Length::Fill)
        .style(theme::header_bar);

        let body = if self.tab == Tab::Add { self.add_friend_view(me) } else { self.list_view() };
        column![header, components::divider(), body].width(Length::Fill).height(Length::Fill).into()
    }

    pub(super) fn list_view(&self) -> Element<'_, Message> {
        let list = filter_friends(&self.friends, self.tab);
        if list.is_empty() {
            let (ic, title, hint) = match self.tab {
                Tab::Online => (Icon::Users, "Şu an çevrimiçi kimse yok", "Arkadaşların çevrimiçi olunca burada görünür."),
                Tab::All => (Icon::UserPlus, "Henüz arkadaşın yok", "“Arkadaş ekle” sekmesinden bir arkadaşlık kodu girerek başla."),
                _ => (Icon::Check, "Bekleyen istek yok", "Gelen ve giden arkadaşlık istekleri burada listelenir."),
            };
            return empty_state(ic, title, hint);
        }
        let mut col = column![].spacing(2).padding(iced::Padding::new(0.0).right(10));
        let mut last_group: Option<FriendStatus> = None;
        let count_of = |s: FriendStatus| list.iter().filter(|f| f.status == s).count();
        for f in &list {
            if self.tab == Tab::Pending && last_group != Some(f.status) {
                let label = if f.status == FriendStatus::IncomingRequest { "GELEN" } else { "GİDEN" };
                col = col.push(section_label(format!("{label} — {}", count_of(f.status))));
                last_group = Some(f.status);
            } else if self.tab != Tab::Pending && last_group.is_none() {
                let label = if self.tab == Tab::Online { "ÇEVRİMİÇİ" } else { "TÜM ARKADAŞLAR" };
                col = col.push(section_label(format!("{label} — {}", list.len())));
                last_group = Some(FriendStatus::Friend);
            }
            col = col.push(self.friend_row(f));
        }
        scrollable(col).style(theme::scroll).width(Length::Fill).height(Length::Fill).into()
    }

    pub(super) fn friend_row<'a>(&'a self, f: &'a FriendInfo) -> Element<'a, Message> {
        let is_friend = f.status == FriendStatus::Friend;
        let hovered = self.hovered.as_ref() == Some(&f.id);
        let confirming = self.confirm_remove.as_ref() == Some(&f.id);
        let editing = self.nick_edit.as_ref().filter(|(id, _)| id == &f.id).map(|(_, t)| t.as_str());
        let peer = PeerInfo { id: f.id.clone(), name: f.display_name().to_string() };
        let ring = if hovered { theme::BG_2 } else { theme::BG_0 };

        let status: Element<'a, Message> = match f.status {
            FriendStatus::IncomingRequest => text("Gelen arkadaşlık isteği").size(12).style(theme::muted).into(),
            FriendStatus::OutgoingRequest => text("Giden arkadaşlık isteği").size(12).style(theme::muted).into(),
            FriendStatus::Friend if f.in_room => text("Bir odada").size(12).style(theme::in_room_text).into(),
            FriendStatus::Friend if f.online => text("Çevrimiçi").size(12).style(theme::muted).into(),
            FriendStatus::Friend => text("Çevrimdışı").size(12).style(theme::muted).into(),
        };
        let mut title = row![text(ellipsize(f.display_name(), 28)).size(15).font(theme::FONT_BOLD)]
            .spacing(8)
            .align_y(alignment::Vertical::Center);
        if f.nickname.is_some() {
            // Their own name stays visible next to our nickname.
            title = title.push(text(ellipsize(&f.name, 20)).size(12).style(theme::muted));
        }
        let info = column![title, status].spacing(2);

        let actions: Element<'a, Message> = match f.status {
            FriendStatus::IncomingRequest => row![
                round_button(Icon::Check, "Kabul et", ActionTone::Success, Some(Message::Accept(f.id.clone()))),
                round_button(Icon::X, "Reddet", ActionTone::Danger, Some(Message::Reject(f.id.clone()))),
            ]
            .spacing(8)
            .into(),
            FriendStatus::OutgoingRequest => {
                round_button(Icon::X, "İptal et", ActionTone::Danger, Some(Message::Remove(f.id.clone())))
            }
            FriendStatus::Friend if editing.is_some() => row![
                text_input("Takma ad (boş = kaldır)", editing.unwrap_or_default())
                    .id(NICK_INPUT)
                    .on_input(Message::NicknameInput)
                    .on_submit(Message::SaveNickname)
                    .padding([6, 10])
                    .size(13)
                    .width(220)
                    .style(theme::input),
                button(text("Kaydet").size(13))
                    .padding([6, 12])
                    .on_press(Message::SaveNickname)
                    .style(theme::primary_button),
                button(text("Vazgeç").size(13))
                    .padding([6, 12])
                    .on_press(Message::CancelNickname)
                    .style(theme::secondary_button),
            ]
            .spacing(8)
            .align_y(alignment::Vertical::Center)
            .into(),
            FriendStatus::Friend if confirming => row![
                text("Arkadaşlıktan çıkarılsın mı?").size(13).style(theme::muted),
                button(text("Evet, çıkar").size(13))
                    .padding([6, 12])
                    .on_press(Message::Remove(f.id.clone()))
                    .style(theme::danger_button),
                button(text("Vazgeç").size(13))
                    .padding([6, 12])
                    .on_press(Message::CancelRemove)
                    .style(theme::secondary_button),
            ]
            .spacing(8)
            .align_y(alignment::Vertical::Center)
            .into(),
            FriendStatus::Friend if hovered => row![
                round_button(Icon::MessageSquare, "Mesaj", ActionTone::Normal, Some(Message::OpenDm(f.id.clone()))),
                round_button(
                    Icon::Phone,
                    if f.online { "Ara" } else { "Çevrimdışı" },
                    ActionTone::Normal,
                    (f.online && !self.call_active).then(|| Message::Call(f.id.clone())),
                ),
                // On the home screen we are never in a room.
                round_button(Icon::LogIn, "Odaya davet et — önce bir odaya katılmalısın", ActionTone::Normal, None),
                round_button(Icon::Pencil, "Takma ad ver", ActionTone::Normal, Some(Message::EditNickname(f.id.clone()))),
                round_button(Icon::UserMinus, "Arkadaşlıktan çıkar", ActionTone::Danger, Some(Message::AskRemove(f.id.clone()))),
            ]
            .spacing(8)
            .into(),
            FriendStatus::Friend => Space::new().into(),
        };

        let content = row![
            avatar_status(&peer, 40.0, is_friend.then_some(f.online), ring, self.avatar_handle(&f.id)),
            info,
            Space::new().width(Length::Fill),
            actions
        ]
        .spacing(14)
        .align_y(alignment::Vertical::Center);
        let row_view = container(content)
            .padding([0, 14])
            .width(Length::Fill)
            .height(60)
            .align_y(alignment::Vertical::Center)
            .style(theme::friend_row(hovered));
        let mut area = mouse_area(row_view)
            .on_enter(Message::Hover(Some(f.id.clone())))
            .on_exit(Message::Hover(None));
        if is_friend && !confirming && editing.is_none() {
            area = area.on_press(Message::OpenDm(f.id.clone()));
        }
        area.into()
    }

    pub(super) fn add_friend_view<'a>(&'a self, me: &PeerInfo) -> Element<'a, Message> {
        let input = text_input("Arkadaşlık kodunu yapıştır", &self.code_input)
            .on_input(Message::CodeChanged)
            .on_submit(Message::SendRequest)
            .padding(12)
            .size(14)
            .style(theme::input)
            .width(Length::Fill);
        let mut send_card = column![
            text("Arkadaş ekle").size(18).font(theme::FONT_BOLD),
            text("Arkadaşının Lumora’daki arkadaşlık kodunu girerek ona istek gönder. İstek kabul edilince birbirinizi çevrimiçi görür, mesajlaşır ve odalara davet edebilirsiniz.")
                .size(13)
                .style(theme::muted),
            row![
                input,
                button(text("İstek gönder").size(14))
                    .padding([11, 20])
                    .on_press_maybe((!self.code_input.trim().is_empty()).then_some(Message::SendRequest))
                    .style(theme::primary_button),
            ]
            .spacing(8),
        ]
        .spacing(12);
        if let Some((ok, msg)) = &self.feedback {
            send_card = send_card.push(if *ok {
                row![icon(Icon::Check, 14.0, theme::SUCCESS), text(msg.as_str()).size(13).style(theme::success)]
                    .spacing(8)
                    .align_y(alignment::Vertical::Center)
                    .into()
            } else {
                components::error_banner(msg.as_str())
            });
        }

        let copied = self.copied_at.is_some();
        let own = column![
            text("Senin kodun").size(16).font(theme::FONT_BOLD),
            text("Bu kodu arkadaşınla paylaş; seni bu kodla ekleyebilir.").size(13).style(theme::muted),
            row![
                container(text(me.id.0.clone()).size(12).font(iced::Font::MONOSPACE).wrapping(text::Wrapping::Glyph))
                    .padding([10, 12])
                    .width(Length::Fill)
                    .style(theme::pill),
                button(
                    row![
                        icon(if copied { Icon::Check } else { Icon::Copy }, 15.0, theme::TEXT),
                        text(if copied { "Kopyalandı" } else { "Kopyala" }).size(14)
                    ]
                    .spacing(8)
                    .align_y(alignment::Vertical::Center)
                )
                .padding([10, 16])
                .on_press(Message::CopyCode)
                .style(theme::secondary_button),
            ]
            .spacing(8)
            .align_y(alignment::Vertical::Center),
        ]
        .spacing(10);

        container(
            column![
                container(send_card).padding(20).width(Length::Fill).style(theme::card),
                container(own).padding(20).width(Length::Fill).style(theme::card),
            ]
            .spacing(16)
            .max_width(680),
        )
        .padding(24)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
    }
}
