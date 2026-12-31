//! Left column: brand header, "Arkadaşlar", the direct-message list and the profile bar.

use super::*;
use super::layout::PROFILE_BAR_H;

use iced::widget::{Space, button, column, container, row, scrollable, text};
use iced::{Element, Length, alignment};
use lumora_proto::PeerInfo;

use crate::components::social::{avatar_status, count_badge, panel_header};
use crate::icons::{Icon, icon};
use crate::screens::room::ellipsize;
use crate::{components, theme};

/// Height of a sidebar row.
const ROW_H: f32 = 40.0;
/// Avatar size in the direct-message list (the nav icon sits in a slot of the same width).
const DM_AVATAR: f32 = 28.0;

impl State {
    pub(super) fn sidebar<'a>(&'a self, me: &PeerInfo) -> Element<'a, Message> {
        let width = self.left_width();
        let header = panel_header(
            row![crate::brand::logo(22.0), text("Lumora").size(theme::TITLE).font(theme::FONT_SEMIBOLD)]
                .spacing(theme::SPACE_2)
                .align_y(alignment::Vertical::Center),
        );

        let on_friends = self.view == View::Friends;
        let pending = incoming_count(&self.friends);
        let mut nav = row![
            container(icon(Icon::Users, 18.0, if on_friends { theme::TEXT } else { theme::TEXT_MUTED }))
                .center_x(DM_AVATAR),
            text("Arkadaşlar").size(theme::BODY).font(theme::FONT_SEMIBOLD).width(Length::Fill),
        ]
        .spacing(10)
        .height(Length::Fill)
        .align_y(alignment::Vertical::Center);
        if pending > 0 {
            nav = nav.push(count_badge(pending));
        }
        let nav = button(nav)
            .width(Length::Fill)
            .height(ROW_H)
            .padding([0, 8])
            .on_press(Message::ShowFriends)
            .style(theme::nav_row(on_friends));

        let mut dms = column![].spacing(2);
        let friends = filter_friends(&self.friends, Tab::All);
        if friends.is_empty() {
            dms = dms.push(container(text("Henüz arkadaşın yok").size(theme::SMALL).style(theme::muted)).padding([4, 8]));
        }
        for f in friends {
            let active = self.view == View::Dm(f.id.clone());
            let peer = PeerInfo { id: f.id.clone(), name: f.display_name().to_string() };
            let strong = f.online || active || f.unread > 0;
            let ring = if active { theme::BG_3 } else { theme::BG_1 };
            let name_room = width - 32.0 - DM_AVATAR - 10.0 - if f.unread > 0 { 30.0 } else { 0.0 };
            let mut line = row![
                avatar_status(&peer, DM_AVATAR, Some(f.online), ring, self.avatar_handle(&f.id)),
                text(ellipsize(f.display_name(), fit_chars(name_room, 8.2)))
                    .size(theme::BODY)
                    .wrapping(text::Wrapping::None)
                    .style(if strong { theme::plain } else { theme::muted }),
                Space::new().width(Length::Fill),
            ]
            .spacing(10)
            .height(Length::Fill)
            .align_y(alignment::Vertical::Center);
            if f.unread > 0 {
                line = line.push(count_badge(f.unread));
            }
            dms = dms.push(
                button(line)
                    .width(Length::Fill)
                    .height(ROW_H)
                    .padding([0, 8])
                    .on_press(Message::OpenDm(f.id.clone()))
                    .style(theme::nav_row(active)),
            );
        }

        let body = column![
            container(nav).padding(8),
            container(components::section_label("Özel mesajlar"))
                .padding(iced::Padding { top: 8.0, right: 16.0, bottom: 8.0, left: 16.0 }),
            scrollable(container(dms).padding([0, 8]))
                .direction(theme::scrollbar())
                .style(theme::scroll)
                .height(Length::Fill),
        ]
        .height(Length::Fill);

        container(column![header, body, components::divider(), self.profile_bar(me, width)])
            .width(width)
            .height(Length::Fill)
            .style(theme::panel)
            .into()
    }

    fn profile_bar<'a>(&'a self, me: &PeerInfo, width: f32) -> Element<'a, Message> {
        let copied = self.copied_at.is_some();
        let copy = components::icon_button(
            if copied { Icon::Check } else { Icon::Copy },
            if copied { "Kopyalandı" } else { "Arkadaşlık kodunu kopyala" },
            Some(Message::CopyCode),
            theme::IconKind::Ghost,
        );
        let settings =
            components::icon_button(Icon::Settings, "Ayarlar", Some(Message::ToggleProfile), theme::IconKind::Ghost);
        let name_room = width - 24.0 - 32.0 - 10.0 - 2.0 * theme::CONTROL_H - 12.0;
        container(
            row![
                avatar_status(me, 32.0, Some(true), theme::BG_1, self.profile_avatar_handle.as_ref()),
                Space::new().width(10),
                column![
                    text(ellipsize(&me.name, fit_chars(name_room, 8.6)))
                        .size(theme::BODY)
                        .font(theme::FONT_SEMIBOLD)
                        .wrapping(text::Wrapping::None),
                    text("Çevrimiçi").size(theme::SMALL).style(theme::muted)
                ]
                .width(Length::Fill),
                copy,
                Space::new().width(theme::SPACE_1),
                settings,
            ]
            .align_y(alignment::Vertical::Center),
        )
        .padding([0, 12])
        .height(PROFILE_BAR_H)
        .width(Length::Fill)
        .align_y(alignment::Vertical::Center)
        .into()
    }
}
