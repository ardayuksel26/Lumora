//! Home screen state: create or join a room (the card itself is shown by `friends`).

use iced::widget::{Space, button, column, container, row, text, text_input};
use iced::{Element, Length, alignment};

use crate::icons::{self, Icon};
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
            self.error = Some("Önce profil adını belirle.".into());
            None
        } else {
            self.error = None;
            Some(name)
        }
    }
}

/// The "Oda" card in the right column of the friends screen: create a room or
/// join one by code. The display name comes from the profile (`State::name`).
pub fn room_card(state: &State, connected: bool) -> Element<'_, Message> {
    let ready = connected && !state.busy;

    let ticket_input = text_input("Oda kodu", &state.ticket)
        .on_input(Message::TicketChanged)
        .on_submit_maybe(ready.then_some(Message::Join))
        .padding(11)
        .size(14)
        .style(theme::input);

    let create_label = if state.busy { "Bağlanılıyor…" } else { "Oda oluştur" };

    let mut card = column![
        row![
            icons::icon(Icon::Monitor, 18.0, theme::ACCENT_HOVER),
            text("Oda").size(16).font(theme::FONT_BOLD)
        ]
        .spacing(8)
        .align_y(alignment::Vertical::Center),
        text("Yeni bir oda aç ya da bir arkadaşının odasına kodla katıl.").size(13).style(theme::muted),
        Space::new().height(2),
        button(text(create_label).size(14).width(Length::Fill).align_x(alignment::Horizontal::Center))
            .width(Length::Fill)
            .padding(11)
            .on_press_maybe(ready.then_some(Message::Create))
            .style(theme::primary_button),
        row![
            container(components::divider()).width(Length::Fill).align_y(alignment::Vertical::Center),
            text("veya").size(12).style(theme::muted),
            container(components::divider()).width(Length::Fill).align_y(alignment::Vertical::Center),
        ]
        .spacing(10)
        .align_y(alignment::Vertical::Center),
        text("Koda göre katıl").size(13).style(theme::muted),
        ticket_input.width(Length::Fill),
        button(text("Katıl").size(14).width(Length::Fill).align_x(alignment::Horizontal::Center))
            .width(Length::Fill)
            .padding(11)
            .on_press_maybe(ready.then_some(Message::Join))
            .style(theme::secondary_button),
    ]
    .spacing(10);

    if let Some(err) = &state.error {
        card = card.push(components::error_banner(err));
    }
    if !connected {
        card = card.push(text("Ağa bağlanılıyor…").size(12).style(theme::muted));
    }

    container(card).width(Length::Fill).padding(18).style(theme::card).into()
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
