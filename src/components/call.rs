//! Direct-call UI: incoming-call modal (any screen) and the outgoing-call banner.

use iced::widget::image::Handle as ImageHandle;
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
pub fn incoming_modal<'a>(state: &'a CallState, in_room: bool, photo: Option<&ImageHandle>) -> Option<Element<'a, Msg>> {
    let i = state.incoming.as_ref()?;
    let mut body = column![
        components::avatar_or_photo(&i.from, 72.0, photo),
        text(ellipsize(&i.from.name, 24)).size(theme::HEADING).font(theme::FONT_BOLD),
        text(format!("seni arıyor{}", dots(state.beat()))).size(theme::BODY).style(theme::muted),
    ]
    .spacing(theme::SPACE_2)
    .width(Length::Fill)
    .align_x(alignment::Horizontal::Center);
    if in_room {
        body = body.push(text("Kabul edersen mevcut odadan çıkarsın.").size(theme::SMALL).style(theme::muted));
    }
    let answer = |ic: Icon, color: iced::Color, label: &'static str| {
        container(
            row![icon(ic, 16.0, color), text(label).size(theme::BODY).font(theme::FONT_MEDIUM)]
                .spacing(theme::SPACE_2)
                .align_y(alignment::Vertical::Center),
        )
        .center_x(Length::Fill)
    };
    let actions = row![
        button(answer(Icon::PhoneOff, theme::DANGER_TEXT, "Reddet"))
            .width(Length::Fill)
            .padding([9, 16])
            .on_press(Msg::Decline)
            .style(theme::danger_button),
        button(answer(Icon::Phone, iced::Color::WHITE, "Kabul et"))
            .width(Length::Fill)
            .padding([9, 16])
            .on_press(Msg::Accept)
            .style(theme::primary_button),
    ]
    .spacing(theme::SPACE_2);
    let card = container(column![body, actions].spacing(theme::SPACE_6))
        .padding(theme::SPACE_6)
        .width(340)
        .style(theme::card);
    Some(opaque(container(opaque(card)).center(Length::Fill).style(theme::scrim)))
}

/// "{ad} aranıyor" pill while we ring someone (positioned by the app).
pub fn outgoing_banner(state: &CallState) -> Option<Element<'_, Msg>> {
    let o = state.outgoing.as_ref()?;
    let pill = container(
        row![
            components::avatar(&o.to, 28.0),
            text(format!("{} aranıyor{}", ellipsize(&o.to.name, 24), dots(state.beat())))
                .size(theme::BODY)
                .font(theme::FONT_SEMIBOLD)
                .width(Length::Shrink),
            button(text("İptal").size(theme::BODY).font(theme::FONT_MEDIUM))
                .padding([7, 16])
                .on_press(Msg::Cancel)
                .style(theme::danger_button),
        ]
        .spacing(theme::SPACE_3)
        .align_y(alignment::Vertical::Center),
    )
    .padding([8, 12])
    .style(theme::toast_card);
    Some(pill.into())
}
