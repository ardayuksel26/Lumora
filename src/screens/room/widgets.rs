//! Free-standing view helpers of the room: share picker, small buttons, chat groups.

use super::*;

use iced::widget::{Space, button, checkbox, column, container, image, mouse_area, opaque, row, scrollable, text, tooltip};
use iced::{Element, Length, alignment};
use lumora_proto::CaptureSource;

use crate::chat::{self, Group};
use crate::icons::{Icon, icon};
use crate::media;
use crate::{components, theme};

pub(super) fn segmented<'a>(
    labels: impl IntoIterator<Item = String>,
    selected: usize,
    on_pick: fn(usize) -> Message,
) -> Element<'a, Message> {
    let mut r = row![].spacing(6);
    for (i, label) in labels.into_iter().enumerate() {
        r = r.push(
            button(text(label).size(13))
                .padding([7, 14])
                .on_press(on_pick(i))
                .style(theme::segment_button(i == selected)),
        );
    }
    r.into()
}

/// The "what do you want to share" modal.
pub(super) fn picker_view(p: &Picker) -> Element<'_, Message> {
    let tab = |label: &'static str, t: SourceTab| {
        button(text(label).size(14))
            .padding([8, 18])
            .on_press(Message::PickerTab(t))
            .style(theme::segment_button(p.tab == t))
    };
    let tabs = row![
        tab("Uygulamalar", SourceTab::Apps),
        tab("Ekranlar", SourceTab::Screens),
        Space::new().width(Length::Fill),
        checkbox(p.audio).label("Sesi de paylaş").on_toggle(Message::PickerAudio).size(18).style(theme::checkbox_style),
    ]
    .spacing(8)
    .align_y(alignment::Vertical::Center);

    let content: Element<'_, Message> = match &p.sources {
        None => container(text("Kaynaklar yükleniyor…").size(14).style(theme::muted))
            .center(Length::Fill)
            .into(),
        Some(sources) => {
            let items: Vec<usize> = (0..sources.len()).filter(|&i| p.tab.matches(&sources[i])).collect();
            if items.is_empty() {
                container(text("Paylaşılabilir kaynak bulunamadı.").size(14).style(theme::muted))
                    .center(Length::Fill)
                    .into()
            } else {
                let mut grid = column![].spacing(12);
                for chunk in items.chunks(PICKER_COLUMNS) {
                    let mut r = row![].spacing(12);
                    for &i in chunk {
                        r = r.push(source_card(&sources[i], p.thumbs.get(i).and_then(Option::as_ref), i, p.selected == Some(i)));
                    }
                    for _ in chunk.len()..PICKER_COLUMNS {
                        r = r.push(Space::new().width(Length::FillPortion(1)));
                    }
                    grid = grid.push(r);
                }
                scrollable(container(grid).padding(iced::Padding::new(0.0).right(12)))
                    .style(theme::scroll)
                    .height(Length::Fill)
                    .into()
            }
        }
    };

    let resolutions = segmented(media::RESOLUTIONS.iter().map(|r| r.label.to_string()), p.resolution, Message::PickerResolution);
    let fps = segmented(media::FPS_OPTIONS.iter().map(|f| f.to_string()), p.fps, Message::PickerFps);
    let settings = row![
        text("Çözünürlük").size(13).style(theme::muted),
        resolutions,
        Space::new().width(16),
        text("FPS").size(13).style(theme::muted),
        fps,
    ]
    .spacing(10)
    .align_y(alignment::Vertical::Center);

    let mut footer = row![settings, Space::new().width(Length::Fill)].spacing(10).align_y(alignment::Vertical::Center);
    footer = footer
        .push(button(text("İptal").size(14)).padding([9, 18]).on_press(Message::PickerCancel).style(theme::secondary_button))
        .push(
            button(text("Yayına başla").size(14))
                .padding([9, 20])
                .on_press_maybe(p.selected.map(|_| Message::PickerStart))
                .style(theme::primary_button),
        );

    let mut card = column![
        text("Ne paylaşmak istiyorsun?").size(18).font(theme::FONT_BOLD),
        tabs,
        container(content).width(Length::Fill).height(Length::Fill),
    ]
    .spacing(14);
    if let Some(e) = &p.error {
        card = card.push(components::error_banner(e));
    }
    card = card.push(components::divider()).push(footer);

    let card = container(card).padding(22).width(820).height(560).style(theme::card);
    let backdrop = container(opaque(card)).center(Length::Fill).style(theme::scrim);
    opaque(mouse_area(backdrop).on_press(Message::PickerCancel))
}

pub(super) fn source_card<'a>(
    s: &'a CaptureSource,
    thumb: Option<&image::Handle>,
    index: usize,
    selected: bool,
) -> Element<'a, Message> {
    let preview: Element<'a, Message> = match thumb {
        Some(h) => image(h.clone()).width(Length::Fill).height(112).content_fit(iced::ContentFit::Cover).into(),
        None => container(Space::new()).width(Length::Fill).height(112).style(theme::pill).into(),
    };
    let subtitle = if s.app_name.is_empty() {
        format!("{}x{}", s.width, s.height)
    } else {
        s.app_name.clone()
    };
    button(
        column![
            container(preview).clip(true).style(theme::video_bg),
            text(ellipsize(&s.title, 30)).size(13).font(theme::FONT_BOLD),
            text(subtitle).size(12).style(theme::muted),
        ]
        .spacing(6),
    )
    .padding(8)
    .width(Length::FillPortion(1))
    .on_press(Message::PickerSelect(index))
    .style(theme::source_card(selected))
    .into()
}

/// Square header button; accent-tinted while `on`.
pub(super) fn header_button<'a>(ic: Icon, on: bool, tip: &'static str, msg: Message) -> Element<'a, Message> {
    let btn = button(container(icon(ic, 18.0, if on { theme::ACCENT_HOVER } else { theme::TEXT_MUTED })).center(Length::Fill))
        .width(32)
        .height(32)
        .padding(0)
        .on_press(msg)
        .style(theme::toggle_icon_button(on));
    tooltip(btn, container(text(tip).size(12)).padding([4, 8]).style(theme::pill), tooltip::Position::Bottom)
        .gap(6)
        .into()
}

pub(super) fn voice_button<'a>(ic: Icon, alert: bool, tip: &'static str, msg: Message) -> Element<'a, Message> {
    let btn = button(container(icon(ic, 18.0, theme::icon_color(alert))).center(Length::Fill))
        .width(32)
        .height(32)
        .padding(0)
        .on_press(msg)
        .style(theme::icon_button(alert));
    tooltip(btn, container(text(tip).size(12)).padding([4, 8]).style(theme::pill), tooltip::Position::Top)
        .gap(6)
        .into()
}

pub(super) fn group_view(group: &Group) -> Element<'_, Message> {
    match group {
        Group::System(s) => text(s.as_str())
            .size(12)
            .style(theme::muted)
            .width(Length::Fill)
            .align_x(alignment::Horizontal::Center)
            .into(),
        Group::Messages { from, timestamp_ms, texts } => {
            let mut body = column![row![
                text(from.name.as_str()).size(14).font(theme::FONT_BOLD),
                text(chat::format_time(*timestamp_ms)).size(11).style(theme::muted),
            ]
            .spacing(8)
            .align_y(alignment::Vertical::Center)]
            .spacing(2)
            .width(Length::Fill);
            for t in texts {
                body = body.push(text(t.as_str()).size(14));
            }
            row![components::avatar(from, 32.0), body].spacing(10).into()
        }
    }
}
