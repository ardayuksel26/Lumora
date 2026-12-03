//! Free-standing view helpers of the room: share picker, audio settings modal, small buttons.

use super::*;

use iced::widget::{
    Space, button, checkbox, column, container, image, mouse_area, opaque, pick_list, progress_bar, row, scrollable,
    slider, stack, text, toggler, tooltip,
};
use iced::{Element, Length, alignment};
use lumora_proto::CaptureSource;

use crate::chat::{self, Group};
use crate::icons::{Icon, icon};
use crate::media::{self, AudioDevices};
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

/// One labelled settings row.
pub(super) fn field<'a>(label: &'static str, control: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    column![text(label).size(13).style(theme::muted), control.into()].spacing(6).into()
}

/// The "Ses ayarları" modal.
pub(super) fn audio_settings_view<'a>(
    m: &'a AudioModal,
    a: &'a media::AudioSettings,
    camera: Option<&str>,
) -> Element<'a, Message> {
    let empty = AudioDevices::default();
    let devices = m.devices.as_ref().unwrap_or(&empty);
    let picker = |names: &[String], selected: &Option<String>, on: fn(DeviceChoice) -> Message| {
        pick_list(device_choices(names), Some(DeviceChoice(selected.clone())), on)
            .width(Length::Fill)
            .padding([9, 12])
            .text_size(14)
            .style(theme::pick_list_style)
            .menu_style(theme::menu_style)
    };

    // Live level bar with the threshold handle on top. The bar is inset by half
    // the handle width so both share the same 0..1 mapping.
    let level = m.level;
    let meter = container(progress_bar(0.0..=1.0, level).girth(8).style(theme::meter(level >= a.vad_threshold)))
        .padding([0, 2])
        .center_y(Length::Fill);
    let threshold = stack![
        meter,
        slider(0.0..=1.0, a.vad_threshold, Message::Vad)
            .step(0.01_f32)
            .height(22)
            .on_release(Message::SliderReleased)
            .style(theme::threshold_slider),
    ]
    .height(22);

    let sensitivity = column![
        row![
            text("Mikrofon hassasiyeti").size(13).style(theme::muted),
            Space::new().width(Length::Fill),
            text(format!("%{:.0}", a.vad_threshold * 100.0)).size(13).style(theme::muted),
        ],
        threshold,
        text("Seviye çubuğu işaretçiyi geçtiğinde konuşuyor sayılırsın.").size(12).style(theme::muted),
    ]
    .spacing(6);

    let loading: Element<'a, Message> = if m.devices.is_none() {
        text("Cihazlar yükleniyor…").size(12).style(theme::muted).into()
    } else {
        Space::new().height(0).into()
    };

    let card = column![
        text("Ses ayarları").size(18).font(theme::FONT_BOLD),
        loading,
        field("Giriş cihazı", picker(&devices.inputs, &a.input_device, Message::PickInput)),
        field("Çıkış cihazı", picker(&devices.outputs, &a.output_device, Message::PickOutput)),
        camera_field(m, camera),
        sensitivity,
        toggler(a.noise_suppression)
            .label("Gürültü engelleme")
            .on_toggle(Message::NoiseSuppression)
            .size(20)
            .spacing(10)
            .width(Length::Fill)
            .style(theme::toggler_style),
        toggler(a.echo_cancellation)
            .label("Yankı engelleme")
            .on_toggle(Message::EchoCancellation)
            .size(20)
            .spacing(10)
            .width(Length::Fill)
            .style(theme::toggler_style),
        components::divider(),
        row![
            Space::new().width(Length::Fill),
            button(text("Kapat").size(14))
                .padding([9, 22])
                .on_press(Message::CloseAudioSettings)
                .style(theme::primary_button),
        ],
    ]
    .spacing(14);

    let card = container(card).padding(22).width(460).style(theme::card);
    let backdrop = container(opaque(card)).center(Length::Fill).style(theme::scrim);
    opaque(mouse_area(backdrop).on_press(Message::CloseAudioSettings))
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
