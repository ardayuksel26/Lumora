//! Room-level notices: the clock-skew warning banner and the confirm dialog of the host's
//! moderation actions. Pure views.

use iced::widget::{Space, button, column, container, mouse_area, opaque, row, text};
use iced::{Element, Length, alignment};

use crate::components::with_tooltip;
use crate::icons::{Icon, icon};
use crate::theme;

/// The warning shown when messages of `name` are dropped because the clocks disagree.
/// `ahead_secs` > 0: our clock is ahead of theirs.
pub fn clock_message(name: &str, ahead_secs: i64) -> String {
    let secs = ahead_secs.unsigned_abs();
    let amount = match secs {
        0..60 => format!("{secs} sn"),
        60..5400 => format!("{} dk", (secs + 30) / 60),
        _ => format!("{} saat", (secs + 1800) / 3600),
    };
    let direction = if ahead_secs >= 0 { "ileri" } else { "geri" };
    format!(
        "Bilgisayar saatin yaklaşık {amount} {direction} görünüyor. {name} ile mesajlar iletilemeyebilir. Saat ayarlarını kontrol et."
    )
}

/// Amber banner under the room header, closable.
pub fn clock_banner<'a, M: Clone + 'a>(name: &str, ahead_secs: i64, on_close: M) -> Element<'a, M> {
    let close = button(container(icon(Icon::X, 16.0, theme::TEXT_MUTED)).center(Length::Fill))
        .width(theme::CONTROL_H)
        .height(theme::CONTROL_H)
        .padding(0)
        .on_press(on_close)
        .style(theme::toggle_icon_button(false));
    let bar = container(
        row![
            icon(Icon::Clock, 18.0, theme::WARNING),
            text(clock_message(name, ahead_secs)).size(theme::SMALL).width(Length::Fill),
            with_tooltip(close, "Uyarıyı kapat", iced::widget::tooltip::Position::Bottom),
        ]
        .spacing(theme::SPACE_3)
        .align_y(alignment::Vertical::Center),
    )
    .padding(iced::Padding { top: 6.0, right: 8.0, bottom: 6.0, left: 12.0 })
    .width(Length::Fill)
    .style(theme::warning_banner);
    container(bar).padding(iced::Padding { top: 12.0, right: 12.0, bottom: 0.0, left: 12.0 }).into()
}

/// Centered "are you sure?" dialog over a dimmed backdrop: cancel on the left, the action on
/// the right. `danger` draws the action solid red. Clicking the backdrop cancels.
pub fn confirm_dialog<'a, M: Clone + 'a>(
    title: String,
    body: &'a str,
    action: &'a str,
    danger: bool,
    on_confirm: M,
    on_cancel: M,
) -> Element<'a, M> {
    let label = |s: &'a str| text(s).size(theme::BODY).font(theme::FONT_MEDIUM);
    let confirm = button(label(action)).padding([8, 16]).on_press(on_confirm);
    let confirm = if danger { confirm.style(theme::stop_button) } else { confirm.style(theme::primary_button) };
    let card = container(
        column![
            text(title).size(theme::TITLE).font(theme::FONT_SEMIBOLD),
            text(body).size(theme::BODY).style(theme::muted),
            Space::new().height(theme::SPACE_2),
            row![
                Space::new().width(Length::Fill),
                button(label("Vazgeç")).padding([8, 16]).on_press(on_cancel.clone()).style(theme::secondary_button),
                confirm,
            ]
            .spacing(theme::SPACE_2),
        ]
        .spacing(theme::SPACE_2),
    )
    .padding(theme::SPACE_5)
    .width(400)
    .style(theme::card);
    let backdrop = container(opaque(card)).center(Length::Fill).padding(theme::SPACE_6).style(theme::scrim);
    opaque(mouse_area(backdrop).on_press(on_cancel))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_message_names_the_peer_and_the_direction() {
        let ahead = clock_message("Deniz", 300);
        assert_eq!(
            ahead,
            "Bilgisayar saatin yaklaşık 5 dk ileri görünüyor. Deniz ile mesajlar iletilemeyebilir. Saat ayarlarını kontrol et."
        );
        assert!(clock_message("Elif", -45).contains("45 sn geri"));
        assert!(clock_message("Elif", 7200).contains("2 saat ileri"));
        assert!(clock_message("Elif", i64::MIN).contains("geri"));
    }
}
