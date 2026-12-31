//! The "Arkadaş ekle" page: send a request by code, and share your own code.

use super::*;

use iced::widget::{button, column, container, row, scrollable, text, text_input};
use iced::{Element, Length, alignment};
use lumora_proto::PeerInfo;

use crate::icons::{Icon, icon};
use crate::{chat, components, theme};

impl State {
    pub(super) fn add_friend_view<'a>(&'a self, me: &PeerInfo) -> Element<'a, Message> {
        let input = text_input("Kodu yapıştır", &self.code_input)
            .on_input(Message::CodeChanged)
            .on_submit(Message::SendRequest)
            .padding([9, 12])
            .size(theme::BODY)
            .style(if matches!(self.feedback, Some((false, _))) { theme::input_error } else { theme::input })
            .width(Length::Fill);
        let mut send = column![
            text("Arkadaş ekle").size(theme::TITLE).font(theme::FONT_SEMIBOLD),
            text("Arkadaşının kodunu girip istek gönder. Kabul edince mesajlaşabilir ve odalara davet edebilirsiniz.")
                .size(theme::BODY)
                .style(theme::muted),
            row![
                input,
                button(text("İstek gönder").size(theme::BODY).font(theme::FONT_MEDIUM))
                    .padding([9, 16])
                    .on_press_maybe((!self.code_input.trim().is_empty()).then_some(Message::SendRequest))
                    .style(theme::primary_button),
            ]
            .spacing(theme::SPACE_2)
            .align_y(alignment::Vertical::Center),
        ]
        .spacing(theme::SPACE_3);
        if let Some((ok, msg)) = &self.feedback {
            let (mark, color) = if *ok { (Icon::Check, theme::SUCCESS) } else { (Icon::Info, theme::DANGER_TEXT) };
            send = send.push(
                row![
                    icon(mark, 14.0, color),
                    text(msg.as_str())
                        .size(theme::SMALL)
                        .style(if *ok { theme::success } else { theme::danger_text })
                        .width(Length::Fill),
                ]
                .spacing(theme::SPACE_2),
            );
        }

        let copied = self.copied_at.is_some();
        let own = column![
            text("Senin kodun").size(theme::TITLE).font(theme::FONT_SEMIBOLD),
            text("Bu kodu paylaş; arkadaşların seni bununla ekleyebilir.").size(theme::BODY).style(theme::muted),
            row![
                // Shortened for display; "Kopyala" copies the whole code.
                container(text(chat::truncate_code(&me.id.0)).size(theme::BODY).font(iced::Font::MONOSPACE).wrapping(text::Wrapping::None))
                    .padding([9, 12])
                    .width(Length::Fill)
                    .style(theme::pill),
                button(
                    row![
                        icon(if copied { Icon::Check } else { Icon::Copy }, 16.0, theme::TEXT),
                        text(if copied { "Kopyalandı" } else { "Kopyala" }).size(theme::BODY).font(theme::FONT_MEDIUM)
                    ]
                    .spacing(theme::SPACE_2)
                    .align_y(alignment::Vertical::Center)
                )
                .padding([9, 16])
                .on_press(Message::CopyCode)
                .style(theme::secondary_button),
            ]
            .spacing(theme::SPACE_2)
            .align_y(alignment::Vertical::Center),
        ]
        .spacing(theme::SPACE_3);

        let page = column![send, components::divider(), own].spacing(theme::SPACE_6).max_width(600);
        scrollable(container(page).padding(theme::SPACE_6).width(Length::Fill))
            .direction(theme::scrollbar())
            .style(theme::scroll)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }
}
