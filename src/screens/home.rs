//! Home screen state: create or join a room (the block itself is shown by `friends`).

use iced::widget::{button, column, row, text, text_input};
use iced::{Element, Length, alignment};

use crate::icons::{Icon, icon};
use crate::{components, theme};

#[derive(Debug, Clone)]
pub enum Message {
    TicketChanged(String),
    Create,
    Join,
}

/// What the app should do after a home update.
#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Create { display_name: String },
    Join { ticket: String, display_name: String },
}

#[derive(Debug, Default)]
pub struct State {
    pub name: String,
    pub ticket: String,
    pub error: Option<String>,
    /// A create/join request is in flight.
    pub busy: bool,
}

impl State {
    pub fn update(&mut self, message: Message) -> Option<Action> {
        match message {
            Message::TicketChanged(v) => {
                self.ticket = v;
                self.error = None;
                None
            }
            Message::Create => {
                let display_name = self.validated_name()?;
                self.busy = true;
                Some(Action::Create { display_name })
            }
            Message::Join => {
                let display_name = self.validated_name()?;
                let ticket = self.ticket.trim().to_string();
                if ticket.is_empty() {
                    self.error = Some("Katılmak için oda kodunu gir.".into());
                    return None;
                }
                self.busy = true;
                Some(Action::Join { ticket, display_name })
            }
        }
    }

    fn validated_name(&mut self) -> Option<String> {
        let name = self.name.trim().to_string();
        if name.is_empty() {
            self.error = Some("Önce profil adını belirle.".into());
            None
        } else {
            self.error = None;
            Some(name)
        }
    }
}

/// The room block of the friends screen's right column: create a room or join one by code.
/// The display name comes from the profile (`State::name`).
pub fn room_start(state: &State, connected: bool) -> Element<'_, Message> {
    let ready = connected && !state.busy;

    let ticket_input = text_input("Oda kodu", &state.ticket)
        .on_input(Message::TicketChanged)
        .on_submit_maybe(ready.then_some(Message::Join))
        .padding([9, 12])
        .size(theme::BODY)
        .style(if state.error.is_some() { theme::input_error } else { theme::input })
        .width(Length::Fill);

    let create_label = if state.busy { "Bağlanılıyor…" } else { "Oda oluştur" };
    let create = button(
        text(create_label).size(theme::BODY).font(theme::FONT_MEDIUM).width(Length::Fill).align_x(alignment::Horizontal::Center),
    )
    .width(Length::Fill)
    .padding([9, 16])
    .on_press_maybe(ready.then_some(Message::Create))
    .style(theme::primary_button);

    let mut join = column![
        components::section_label("Oda kodun mu var?"),
        row![
            ticket_input,
            button(text("Katıl").size(theme::BODY).font(theme::FONT_MEDIUM))
                .padding([9, 14])
                .on_press_maybe(ready.then_some(Message::Join))
                .style(theme::secondary_button),
        ]
        .spacing(theme::SPACE_2)
        .align_y(alignment::Vertical::Center),
    ]
    .spacing(theme::SPACE_2);
    if let Some(err) = &state.error {
        join = join.push(
            row![icon(Icon::Info, 14.0, theme::DANGER_TEXT), text(err).size(theme::SMALL).style(theme::danger_text).width(Length::Fill)]
                .spacing(6),
        );
    }
    if !connected {
        join = join.push(text("Ağa bağlanılıyor…").size(theme::SMALL).style(theme::muted));
    }

    column![
        column![
            text("Birlikte bir şeyler yapın").size(theme::TITLE).font(theme::FONT_SEMIBOLD),
            text("Oda aç, arkadaşlarını davet et, konuşun ve ekran paylaşın.").size(theme::BODY).style(theme::muted),
        ]
        .spacing(theme::SPACE_1),
        create,
        join,
    ]
    .spacing(theme::SPACE_4)
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_name_is_rejected() {
        let mut s = State::default();
        assert_eq!(s.update(Message::Create), None);
        assert!(s.error.is_some() && !s.busy);
    }

    #[test]
    fn create_and_join_actions() {
        let mut s = State { name: "  Ada ".into(), ..Default::default() };
        assert_eq!(s.update(Message::Create), Some(Action::Create { display_name: "Ada".into() }));
        s.busy = false;
        assert_eq!(s.update(Message::Join), None); // empty code
        s.ticket = " abc ".into();
        assert_eq!(
            s.update(Message::Join),
            Some(Action::Join { ticket: "abc".into(), display_name: "Ada".into() })
        );
    }
}
