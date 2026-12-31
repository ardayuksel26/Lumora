//! Right column of the friends screen: start / join a room, and the friends who are in one.

use super::*;

use iced::widget::{column, container, row, scrollable, text};
use iced::{Element, Length, alignment};
use lumora_proto::{FriendInfo, FriendStatus, PeerInfo};

use crate::components::social::{RowTone, avatar_status, panel_header, row_button};
use crate::icons::Icon;
use crate::screens::home;
use crate::screens::room::ellipsize;
use crate::{components, theme};

impl State {
    pub(super) fn room_panel<'a>(&'a self, home: &'a home::State) -> Element<'a, Message> {
        let width = self.right_width();
        let header = panel_header(text("Oda").size(theme::TITLE).font(theme::FONT_SEMIBOLD));
        let mut body = column![home::room_start(home, true).map(Message::Home)].spacing(theme::SPACE_6);

        let mut busy: Vec<&FriendInfo> = self
            .friends
            .iter()
            .filter(|f| f.status == FriendStatus::Friend && f.online && f.in_room)
            .collect();
        busy.sort_by_key(|f| fold_tr(f.display_name()));
        if !busy.is_empty() {
            let mut list = column![components::section_label(format!("Şu an bir odada · {}", busy.len()))]
                .spacing(theme::SPACE_1);
            for f in busy {
                let peer = PeerInfo { id: f.id.clone(), name: f.display_name().to_string() };
                let name_room = width - 32.0 - 32.0 - 10.0 - theme::CONTROL_H - 10.0;
                let call = (!self.call_active && !home.busy).then(|| Message::Call(f.id.clone()));
                list = list.push(
                    row![
                        avatar_status(&peer, 32.0, Some(true), theme::BG_1, self.avatar_handle(&f.id)),
                        text(ellipsize(f.display_name(), fit_chars(name_room, 8.6)))
                            .size(theme::BODY)
                            .wrapping(text::Wrapping::None)
                            .width(Length::Fill),
                        row_button(Icon::Phone, if call.is_some() { "Ara" } else { "Zaten bir arama var" }, RowTone::Normal, call),
                    ]
                    .spacing(10)
                    .height(44)
                    .align_y(alignment::Vertical::Center),
                );
            }
            body = body.push(column![components::divider(), list].spacing(theme::SPACE_4));
        }

        container(column![
            header,
            scrollable(container(body).padding(theme::SPACE_4))
                .direction(theme::scrollbar())
                .style(theme::scroll)
                .height(Length::Fill),
        ])
        .width(width)
        .height(Length::Fill)
        .style(theme::panel)
        .into()
    }
}
