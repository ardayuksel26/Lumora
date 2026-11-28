//! Home screen: pick a name, create or join a room.

use iced::widget::{Space, button, column, container, row, text, text_input};
use iced::{Element, Length, alignment};

use crate::{components, theme};

#[derive(Debug, Clone)]
pub enum Message {
    NameChanged(String),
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
            Message::NameChanged(v) => {
                self.name = v;
                self.error = None;
                None
            }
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
                    self.error = Some("Lütfen oda kodunu gir.".into());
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
            self.error = Some("Lütfen bir görünen ad gir.".into());
            None
        } else {
            self.error = None;
            Some(name)
        }
    }
}

pub fn view(state: &State, connected: bool) -> Element<'_, Message> {
    let ready = connected && !state.busy;

    let name_input = text_input("Görünen adın", &state.name)
        .on_input(Message::NameChanged)
        .padding(12)
        .size(15)
        .style(theme::input);

    let ticket_input = text_input("Oda kodu", &state.ticket)
        .on_input(Message::TicketChanged)
        .on_submit_maybe(ready.then_some(Message::Join))
        .padding(12)
        .size(15)
        .style(theme::input);

    let create_label = if state.busy { "Bağlanılıyor…" } else { "Oda oluştur" };

    let mut card = column![
        text("Lumora").size(40).font(theme::FONT_BOLD).style(theme::accent),
        text("Arkadaşlarınla birlikte film izle.").size(15).style(theme::muted),
        Space::new().height(8),
        text("Görünen ad").size(13).style(theme::muted),
        name_input,
        Space::new().height(4),
        button(text(create_label).size(15).width(Length::Fill).align_x(alignment::Horizontal::Center))
            .width(Length::Fill)
            .padding(12)
            .on_press_maybe(ready.then_some(Message::Create))
            .style(theme::primary_button),
        row![
            container(components::divider()).width(Length::Fill).align_y(alignment::Vertical::Center),
            text("veya").size(13).style(theme::muted),
            container(components::divider()).width(Length::Fill).align_y(alignment::Vertical::Center),
        ]
        .spacing(12)
        .align_y(alignment::Vertical::Center),
        text("Oda kodu").size(13).style(theme::muted),
        row![
            ticket_input.width(Length::Fill),
            button(text("Katıl").size(15))
                .padding([12, 22])
                .on_press_maybe(ready.then_some(Message::Join))
                .style(theme::secondary_button),
        ]
        .spacing(8),
    ]
    .spacing(10);

    if let Some(err) = &state.error {
        card = card.push(components::error_banner(err));
    }
    if !connected {
        card = card.push(
            text("Ağa bağlanılıyor…")
                .size(13)
                .style(theme::muted)
                .width(Length::Fill)
                .align_x(alignment::Horizontal::Center),
        );
    }

    container(container(card).width(420).padding(32).style(theme::card))
        .center(Length::Fill)
        .style(theme::root)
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
