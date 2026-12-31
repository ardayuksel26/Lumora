//! The chat panel: header, grouped messages, typing line and the composer.

use super::*;
use super::sidebar::panel_header;

use iced::widget::{Space, button, column, container, row, scrollable, stack, text, text_input};
use iced::{Element, Length, alignment};

use crate::chat::{self, Group};
use crate::icons::{Icon, icon};
use crate::{components, theme};

const COMPOSER_H: f32 = 40.0;

impl State {
    pub(super) fn chat_panel(&self, overlay: bool) -> Element<'_, Message> {
        let head = row![
            icon(Icon::MessageSquare, 18.0, theme::TEXT_MUTED),
            text("Sohbet").size(theme::TITLE).font(theme::FONT_SEMIBOLD),
            Space::new().width(Length::Fill),
            header_button(Icon::X, false, "Sohbeti gizle", Message::ToggleChat),
        ]
        .spacing(10)
        .align_y(alignment::Vertical::Center);

        let body: Element<'_, Message> = if self.chat.is_empty() {
            components::empty_state(Icon::MessageSquare, "Henüz mesaj yok", "İlk mesajı sen yaz.", None)
        } else {
            let mut messages = column![].spacing(theme::SPACE_3).padding([12, 16]);
            for group in self.chat.groups() {
                messages = messages.push(group_view(group));
            }
            scrollable(messages)
                .id(CHAT_SCROLL)
                .direction(theme::scrollbar())
                .style(theme::scroll)
                .height(Length::Fill)
                .width(Length::Fill)
                .into()
        };

        let footer = column![
            container(self.typing_indicator()).padding([0, 4]),
            self.composer(),
        ]
        .spacing(4);

        container(column![
            panel_header(head, 10.0),
            container(body).height(Length::Fill),
            container(footer).padding(iced::Padding { top: 0.0, right: 12.0, bottom: 14.0, left: 12.0 }),
        ])
        .width(self.chat_w())
        .height(Length::Fill)
        .style(if overlay { theme::panel_overlay } else { theme::panel })
        .into()
    }

    /// "Deniz yazıyor…" line shown right above the chat input.
    pub(super) fn typing_indicator(&self) -> Element<'_, Message> {
        let mut names: Vec<String> = self.typing.keys().map(|id| self.name_of(id)).collect();
        names.sort();
        let dots = ["•", "• •", "• • •"][self.dots as usize];
        let label = match names.as_slice() {
            [] => String::new(),
            [a] => format!("{a} yazıyor"),
            [a, b] => format!("{a} ve {b} yazıyor"),
            _ => "Birkaç kişi yazıyor".to_string(),
        };
        let content: Element<'_, Message> = if names.is_empty() {
            Space::new().into()
        } else {
            row![
                text(dots).size(theme::SMALL).style(theme::accent),
                text(label).size(theme::SMALL).font(theme::FONT_SEMIBOLD).style(theme::muted),
            ]
            .spacing(6)
            .align_y(alignment::Vertical::Center)
            .into()
        };
        // Fixed height so the chat doesn't jump when the line appears.
        container(content).height(16).width(Length::Fill).into()
    }

    /// One rounded field with the send button inside it.
    fn composer(&self) -> Element<'_, Message> {
        let ready = !self.input.trim().is_empty();
        let input = text_input("Mesaj yaz…", &self.input)
            .id(CHAT_INPUT)
            .on_input(Message::InputChanged)
            .on_submit(Message::Send)
            .padding(iced::Padding { top: 11.0, right: 44.0, bottom: 11.0, left: 12.0 })
            .size(theme::BODY)
            .line_height(iced::widget::text::LineHeight::Absolute(18.0.into()))
            .style(theme::composer)
            .width(Length::Fill);
        let color = if ready { theme::ACCENT_TEXT } else { theme::TEXT_FAINT };
        let send = button(container(icon(Icon::Send, 18.0, color)).center(Length::Fill))
            .width(theme::CONTROL_H)
            .height(theme::CONTROL_H)
            .padding(0)
            .on_press_maybe(ready.then_some(Message::Send))
            .style(theme::toggle_icon_button(false));
        let send = components::with_tooltip(send, "Gönder (Enter)", iced::widget::tooltip::Position::Top);
        stack![
            input,
            container(send)
                .padding([0, 4])
                .width(Length::Fill)
                .height(COMPOSER_H)
                .align_x(alignment::Horizontal::Right)
                .align_y(alignment::Vertical::Center),
        ]
        .into()
    }
}

fn group_view(group: &Group) -> Element<'_, Message> {
    match group {
        Group::System(s) => text(s.as_str())
            .size(theme::SMALL)
            .style(theme::muted)
            .width(Length::Fill)
            .align_x(alignment::Horizontal::Center)
            .into(),
        Group::Messages { from, timestamp_ms, texts } => {
            let mut body = column![
                row![
                    text(from.name.as_str()).size(theme::BODY).font(theme::FONT_SEMIBOLD),
                    text(chat::format_time(*timestamp_ms)).size(theme::CAPTION).style(theme::faint),
                ]
                .spacing(theme::SPACE_2)
                .align_y(alignment::Vertical::Center)
            ]
            .spacing(2)
            .width(Length::Fill);
            for t in texts {
                body = body.push(text(t.as_str()).size(theme::BODY).wrapping(iced::widget::text::Wrapping::WordOrGlyph));
            }
            row![components::avatar(from, 32.0), body].spacing(10).into()
        }
    }
}
