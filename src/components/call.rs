//! Direct-call UI: incoming-call modal (any screen) and the outgoing-call banner.

use iced::widget::{button, column, container, opaque, row, text};
use iced::{Element, Length, alignment};

use crate::call::{CallState, Msg};
use crate::icons::{Icon, icon};
use crate::screens::room::ellipsize;
use crate::{components, theme};

fn dots(beat: usize) -> &'static str {
    ["", ".", ".."][beat.min(2)]
}

/// Modal over every screen while someone is calling. `in_room`: accepting leaves the current room.
pub fn incoming_modal(state: &CallState, in_room: bool) -> Option<Element<'_, Msg>> {
    let i = state.incoming.as_ref()?;
    let mut body = column![
        components::avatar(&i.from, 72.0),
        text(ellipsize(&i.from.name, 24)).size(20).font(theme::FONT_BOLD),
        text(format!("seni arıyor…{}", dots(state.beat()))).size(14).style(theme::muted),
    ]
    .spacing(8)
    .align_x(alignment::Horizontal::Center);
    if in_room {
        body = body.push(text("Mevcut odadan çıkacaksın").size(12).style(theme::muted));
    }
    let actions = row![
        button(
            row![icon(Icon::Phone, 16.0, iced::Color::WHITE), text("Kabul et").size(14)]
                .spacing(8)
                .align_y(alignment::Vertical::Center),
        )
        .padding([10, 22])
        .on_press(Msg::Accept)
        .style(theme::primary_button),
        button(
            row![icon(Icon::PhoneOff, 16.0, iced::Color::WHITE), text("Reddet").size(14)]
                .spacing(8)
                .align_y(alignment::Vertical::Center),
        )
        .padding([10, 22])
        .on_press(Msg::Decline)
        .style(theme::danger_button),
    ]
    .spacing(12);
    let card = container(column![body, actions].spacing(20).align_x(alignment::Horizontal::Center))
        .padding(28)
        .width(340)
        .style(theme::card);
    Some(opaque(container(opaque(card)).center(Length::Fill).style(theme::scrim)))
}

/// "{ad} aranıyor…" pill at the top of the window while we ring someone.
pub fn outgoing_banner(state: &CallState) -> Option<Element<'_, Msg>> {
    let o = state.outgoing.as_ref()?;
    let pill = container(
        row![
            components::avatar(&o.to, 28.0),
            text(format!("{} aranıyor…{}", ellipsize(&o.to.name, 24), dots(state.beat()))).size(14).font(theme::FONT_BOLD),
            button(text("İptal").size(13))
                .padding([6, 14])
                .on_press(Msg::Cancel)
                .style(theme::danger_button),
        ]
        .spacing(12)
        .align_y(alignment::Vertical::Center),
    )
    .padding([8, 14])
    .style(theme::toast_card);
    Some(
        container(pill)
            .width(Length::Fill)
            .align_x(alignment::Horizontal::Center)
            .padding(iced::Padding::new(0.0).top(14))
            .into(),
    )
}
