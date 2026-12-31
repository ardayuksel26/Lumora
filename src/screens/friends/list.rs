//! Friends tabs: header, search field, the list and one friend row (actions, nickname editor).

use super::*;

use iced::widget::{Space, button, column, container, mouse_area, row, scrollable, text, text_input};
use iced::{Element, Length, alignment};
use lumora_proto::{FriendInfo, FriendStatus, PeerInfo};

use crate::components::social::{RowTone, avatar_status, count_badge, row_button, search_field};
use crate::icons::{Icon, icon};
use crate::screens::room::ellipsize;
use crate::{components, theme};

/// Below this width of the middle column the "Arkadaş ekle" button is icon-only.
const NARROW_HEADER: f32 = 440.0;
/// Below this width rows drop the (home screen: always disabled) invite slot.
const NARROW_ROWS: f32 = 520.0;
const ROW_H: f32 = 56.0;

impl State {
    // --- main area ----------------------------------------------------------------

    pub(super) fn friends_main<'a>(&'a self, me: &PeerInfo) -> Element<'a, Message> {
        let narrow = self.center_width() < NARROW_HEADER;
        let pending = incoming_count(&self.friends);
        let tab = |label: &'static str, t: Tab, badge: u32| {
            let mut r = row![text(label).size(theme::BODY).font(theme::FONT_MEDIUM)]
                .spacing(6)
                .align_y(alignment::Vertical::Center);
            if badge > 0 {
                r = r.push(count_badge(badge));
            }
            button(r.height(Length::Fill))
                .height(theme::CONTROL_H)
                .padding([0.0, if narrow { 10.0 } else { 12.0 }])
                .on_press(Message::SetTab(t))
                .style(theme::tab(self.tab == t))
        };
        let adding = self.tab == Tab::Add;
        let add_color = if adding { theme::TEXT } else { iced::Color::WHITE };
        let mut add_label = row![icon(Icon::UserPlus, 16.0, add_color)].spacing(8).align_y(alignment::Vertical::Center);
        if !narrow {
            add_label = add_label.push(text("Arkadaş ekle").size(theme::BODY).font(theme::FONT_MEDIUM));
        }
        let add = button(add_label.height(Length::Fill))
            .height(theme::CONTROL_H)
            .padding([0.0, if narrow { 8.0 } else { 12.0 }])
            .on_press(Message::SetTab(Tab::Add))
            .style(theme::add_friend_tab(adding));
        let add: Element<'a, Message> = if narrow {
            components::with_tooltip(add, "Arkadaş ekle", iced::widget::tooltip::Position::Bottom)
        } else {
            add.into()
        };
        let header = components::header_bar(
            row![
                tab("Çevrimiçi", Tab::Online, 0),
                tab("Tümü", Tab::All, 0),
                tab("Bekleyen", Tab::Pending, pending),
                Space::new().width(Length::Fill),
                add,
            ]
            .spacing(theme::SPACE_1)
            .align_y(alignment::Vertical::Center),
        );

        let body = if adding { self.add_friend_view(me) } else { self.list_view() };
        column![header, body].width(Length::Fill).height(Length::Fill).into()
    }

    fn list_view(&self) -> Element<'_, Message> {
        let all = filter_friends(&self.friends, self.tab);
        if all.is_empty() {
            let has_friends = self.friends.iter().any(|f| f.status == FriendStatus::Friend);
            return match self.tab {
                Tab::Online | Tab::All if !has_friends => components::empty_state(
                    Icon::UserPlus,
                    "Henüz arkadaşın yok",
                    "Arkadaşlık koduyla ilk arkadaşını ekle.",
                    Some(("Arkadaş ekle", Message::SetTab(Tab::Add))),
                ),
                Tab::Online => components::empty_state(
                    Icon::Users,
                    "Şu an çevrimiçi kimse yok",
                    "Arkadaşların çevrimiçi olunca burada görünür.",
                    None,
                ),
                _ => components::empty_state(
                    Icon::Check,
                    "Bekleyen istek yok",
                    "Gelen ve giden arkadaşlık istekleri burada listelenir.",
                    None,
                ),
            };
        }
        let list: Vec<&FriendInfo> = all.into_iter().filter(|f| matches_query(f, &self.search)).collect();

        let search = container(search_field(
            "Arkadaş ara",
            &self.search,
            SEARCH_INPUT,
            Message::SearchChanged,
        ))
        .padding(iced::Padding { top: 16.0, right: 16.0, bottom: 8.0, left: 16.0 });

        if list.is_empty() {
            let none = components::empty_state(
                Icon::Users,
                "Sonuç bulunamadı",
                format!("“{}” ile eşleşen kimse yok.", ellipsize(self.search.trim(), 24)),
                Some(("Aramayı temizle", Message::SearchChanged(String::new()))),
            );
            return column![search, none].into();
        }

        let mut col = column![].spacing(2).padding([0, 8]);
        let mut last_group: Option<FriendStatus> = None;
        let count_of = |s: FriendStatus| list.iter().filter(|f| f.status == s).count();
        for f in &list {
            let label = if self.tab == Tab::Pending && last_group != Some(f.status) {
                last_group = Some(f.status);
                let kind = if f.status == FriendStatus::IncomingRequest { "Gelen" } else { "Giden" };
                Some(format!("{kind} · {}", count_of(f.status)))
            } else if self.tab != Tab::Pending && last_group.is_none() {
                last_group = Some(FriendStatus::Friend);
                let kind = if self.tab == Tab::Online { "Çevrimiçi" } else { "Tüm arkadaşlar" };
                Some(format!("{kind} · {}", list.len()))
            } else {
                None
            };
            if let Some(label) = label {
                col = col.push(
                    container(components::section_label(label))
                        .padding(iced::Padding { top: 8.0, right: 8.0, bottom: 6.0, left: 8.0 }),
                );
            }
            col = col.push(self.friend_row(f));
        }
        column![
            search,
            scrollable(col).direction(theme::scrollbar()).style(theme::scroll).width(Length::Fill).height(Length::Fill)
        ]
        .into()
    }

    fn friend_row<'a>(&'a self, f: &'a FriendInfo) -> Element<'a, Message> {
        let is_friend = f.status == FriendStatus::Friend;
        let hovered = self.hovered.as_ref() == Some(&f.id);
        let confirming = self.confirm_remove.as_ref() == Some(&f.id);
        let editing = self.nick_edit.as_ref().filter(|(id, _)| id == &f.id).map(|(_, t)| t.as_str());
        let peer = PeerInfo { id: f.id.clone(), name: f.display_name().to_string() };
        let ring = if hovered { theme::BG_2 } else { theme::BG_0 };
        let narrow = self.center_width() < NARROW_ROWS;
        let avatar = avatar_status(&peer, 36.0, is_friend.then_some(f.online), ring, self.avatar_handle(&f.id));

        let slot = |content: Element<'a, Message>| container(content).width(theme::CONTROL_H).height(theme::CONTROL_H);
        let empty = || Element::from(Space::new());
        // Room left for the text: row width minus paddings, avatar, gaps and the action slots.
        let mut slots = 0.0;
        let actions: Element<'a, Message> = match f.status {
            FriendStatus::IncomingRequest => {
                slots = 2.0;
                row![
                    row_button(Icon::X, "Reddet", RowTone::Danger, Some(Message::Reject(f.id.clone()))),
                    row_button(Icon::Check, "Kabul et", RowTone::Success, Some(Message::Accept(f.id.clone()))),
                ]
                .spacing(theme::SPACE_1)
                .into()
            }
            FriendStatus::OutgoingRequest => {
                slots = 1.0;
                row_button(Icon::X, "İsteği iptal et", RowTone::Danger, Some(Message::Remove(f.id.clone())))
            }
            FriendStatus::Friend if confirming => row![
                button(text("Vazgeç").size(theme::BODY).font(theme::FONT_MEDIUM))
                    .padding([6, 12])
                    .on_press(Message::CancelRemove)
                    .style(theme::secondary_button),
                button(text("Çıkar").size(theme::BODY).font(theme::FONT_MEDIUM))
                    .padding([6, 12])
                    .on_press(Message::Remove(f.id.clone()))
                    .style(theme::danger_button),
            ]
            .spacing(theme::SPACE_2)
            .into(),
            FriendStatus::Friend => {
                let call_tip = if !f.online {
                    "Çevrimdışı"
                } else if self.call_active {
                    "Zaten bir arama var"
                } else {
                    "Ara"
                };
                let call = (f.online && !self.call_active).then(|| Message::Call(f.id.clone()));
                // Every slot is always laid out, so nothing moves on hover.
                let extra = |content: Element<'a, Message>| slot(if hovered { content } else { empty() });
                // Hover-only actions sit left of the two quick ones, which stay flush right.
                let mut r = row![].spacing(theme::SPACE_1);
                slots = 4.0;
                if !narrow {
                    // On the home screen we are never in a room.
                    r = r.push(extra(row_button(Icon::LogIn, "Davet için önce bir odaya katıl", RowTone::Normal, None)));
                    slots = 5.0;
                }
                r.push(extra(row_button(Icon::Pencil, "Takma ad ver", RowTone::Normal, Some(Message::EditNickname(f.id.clone())))))
                    .push(extra(row_button(
                        Icon::UserMinus,
                        "Arkadaşlıktan çıkar",
                        RowTone::Danger,
                        Some(Message::AskRemove(f.id.clone())),
                    )))
                    .push(slot(row_button(Icon::MessageSquare, "Mesaj gönder", RowTone::Normal, Some(Message::OpenDm(f.id.clone())))))
                    .push(slot(row_button(Icon::Phone, call_tip, RowTone::Normal, call)))
                    .into()
            }
        };

        let text_room = self.center_width() - 32.0 - 36.0 - 12.0 - 12.0 - slots * (theme::CONTROL_H + theme::SPACE_1);
        let content = if let Some(value) = editing {
            row![
                avatar,
                text_input(if narrow { "Takma ad" } else { "Takma ad (boş bırakırsan kalkar)" }, value)
                    .id(NICK_INPUT)
                    .on_input(Message::NicknameInput)
                    .on_submit(Message::SaveNickname)
                    .padding([7, 10])
                    .size(theme::BODY)
                    .width(Length::Fill)
                    .style(theme::input),
                button(text("Vazgeç").size(theme::BODY).font(theme::FONT_MEDIUM))
                    .padding([6, 12])
                    .on_press(Message::CancelNickname)
                    .style(theme::secondary_button),
                button(text("Kaydet").size(theme::BODY).font(theme::FONT_MEDIUM))
                    .padding([6, 12])
                    .on_press(Message::SaveNickname)
                    .style(theme::primary_button),
            ]
        } else {
            let max = if confirming { fit_chars(self.center_width() - 260.0, 9.4) } else { fit_chars(text_room, 9.4) };
            let status = match f.status {
                _ if confirming => {
                    text(if narrow { "Çıkarılsın mı?" } else { "Arkadaşlıktan çıkarılsın mı?" }).style(theme::danger_text)
                }
                FriendStatus::IncomingRequest => text("Arkadaşlık isteği gönderdi").style(theme::muted),
                FriendStatus::OutgoingRequest => text("Yanıt bekleniyor").style(theme::muted),
                FriendStatus::Friend if f.in_room => text("Bir odada").style(theme::in_room_text),
                FriendStatus::Friend if f.online => text("Çevrimiçi").style(theme::muted),
                FriendStatus::Friend => text("Çevrimdışı").style(theme::muted),
            };
            let shown = ellipsize(f.display_name(), max);
            let left = max.saturating_sub(shown.chars().count() + 2);
            let mut title = row![
                text(shown)
                    .size(theme::BODY)
                    .font(theme::FONT_SEMIBOLD)
                    .wrapping(text::Wrapping::None)
                    .style(if is_friend && !f.online { theme::muted } else { theme::plain })
            ]
            .spacing(8)
            .align_y(alignment::Vertical::Center);
            if f.nickname.is_some() && left >= 4 {
                // Their own name stays visible next to our nickname.
                title = title.push(
                    text(ellipsize(&f.name, left)).size(theme::SMALL).wrapping(text::Wrapping::None).style(theme::muted),
                );
            }
            let info = column![title, status.size(theme::SMALL).wrapping(text::Wrapping::None)].spacing(2);
            row![avatar, container(info).width(Length::Fill).clip(true), actions]
        };

        let row_view = container(content.spacing(12).align_y(alignment::Vertical::Center))
            .padding([0, 8])
            .width(Length::Fill)
            .height(ROW_H)
            .align_y(alignment::Vertical::Center)
            .style(theme::friend_row(hovered));
        let mut area = mouse_area(row_view)
            .on_enter(Message::Hover(f.id.clone()))
            .on_exit(Message::Unhover(f.id.clone()));
        if is_friend && !confirming && editing.is_none() {
            area = area.on_press(Message::OpenDm(f.id.clone()));
        }
        area.into()
    }
}
