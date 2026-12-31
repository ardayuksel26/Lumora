//! The in-room "Ayarlar" dialog: a centered panel with a "Ses" and a "Kamera" page.

use super::*;

use iced::widget::{column, container, progress_bar, slider, stack, text};
use iced::{Element, Length, alignment};

use crate::components::settings_ui as ui;
use crate::media::{self, AudioDevices};
use crate::theme;

/// Selected category of the settings dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsTab {
    #[default]
    Voice,
    Camera,
}

/// The settings dialog (opened from the voice bar's cog; Esc / backdrop / X close it).
pub(super) fn audio_settings_view<'a>(
    m: &'a AudioModal,
    a: &'a media::AudioSettings,
    camera: Option<&str>,
    mirror_for_others: bool,
) -> Element<'a, Message> {
    let nav = ui::nav(vec![
        ("Ses", m.tab == SettingsTab::Voice, Message::AudioTab(SettingsTab::Voice)),
        ("Kamera", m.tab == SettingsTab::Camera, Message::AudioTab(SettingsTab::Camera)),
    ]);
    let body = match m.tab {
        SettingsTab::Voice => voice_page(m, a),
        SettingsTab::Camera => camera_page(m, camera, mirror_for_others),
    };
    ui::modal("Ayarlar", nav, body, Message::CloseAudioSettings)
}

fn voice_page<'a>(m: &'a AudioModal, a: &'a media::AudioSettings) -> Element<'a, Message> {
    let empty = AudioDevices::default();
    let devices = m.devices.as_ref().unwrap_or(&empty);
    let picker = |names: &[String], selected: &Option<String>, on: fn(DeviceChoice) -> Message| {
        pick_list(device_choices(names), Some(DeviceChoice(selected.clone())), on)
            .width(Length::Fill)
            .padding([9, 12])
            .text_size(theme::BODY)
            .style(theme::pick_list_style)
            .menu_style(theme::menu_style)
    };
    let loading = m.devices.is_none();
    let input_hint = if loading { "Cihazlar yükleniyor…" } else { "Sesin bu mikrofondan alınır" };
    let output_hint = if loading { "Cihazlar yükleniyor…" } else { "Odadaki sesleri bu cihazdan duyarsın" };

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
        text(format!("%{:.0}", a.vad_threshold * 100.0))
            .size(theme::SMALL)
            .style(theme::muted)
            .width(Length::Fill)
            .align_x(alignment::Horizontal::Right),
        threshold,
    ]
    .spacing(4)
    .width(Length::Fill);

    ui::page(
        "Ses",
        vec![
            ui::section(
                "Cihazlar",
                vec![
                    ui::setting_row("Giriş cihazı", input_hint, picker(&devices.inputs, &a.input_device, Message::PickInput)),
                    ui::setting_row(
                        "Çıkış cihazı",
                        output_hint,
                        picker(&devices.outputs, &a.output_device, Message::PickOutput),
                    ),
                ],
            ),
            ui::section(
                "Mikrofon",
                vec![
                    ui::setting_row(
                        "Mikrofon hassasiyeti",
                        "Seviye çubuğu işaretçiyi geçtiğinde konuşuyor sayılırsın.",
                        sensitivity,
                    ),
                    ui::toggle_row(
                        "Gürültü engelleme",
                        "Arka plan gürültüsünü bastırır",
                        a.noise_suppression,
                        Message::NoiseSuppression,
                    ),
                    ui::toggle_row(
                        "Yankı engelleme",
                        "Hoparlörden gelen sesin geri dönmesini önler",
                        a.echo_cancellation,
                        Message::EchoCancellation,
                    ),
                ],
            ),
        ],
    )
}

fn camera_page<'a>(m: &'a AudioModal, selected: Option<&str>, mirrored: bool) -> Element<'a, Message> {
    let list = m.cameras.as_deref().unwrap_or_default();
    let current = selected.and_then(|id| list.iter().find(|d| d.id == id)).cloned();
    let picker = pick_list(camera_choices(list), Some(CameraChoice(current)), |c| Message::Party(PartyMsg::PickCamera(c)))
        .width(Length::Fill)
        .padding([9, 12])
        .text_size(theme::BODY)
        .style(theme::pick_list_style)
        .menu_style(theme::menu_style);
    let hint = if m.cameras.is_none() { "Kameralar yükleniyor…" } else { "Odada paylaşılacak kamera" };
    let mirror = ui::choice(vec![
        ("Normal", !mirrored, Message::Party(PartyMsg::SetCameraMirror(false))),
        ("Aynalı", mirrored, Message::Party(PartyMsg::SetCameraMirror(true))),
    ]);
    ui::page(
        "Kamera",
        vec![ui::section(
            "Görüntü",
            vec![
                ui::setting_row("Kamera", hint, picker),
                ui::setting_row(
                    "Kamera görüntüm karşı tarafa",
                    "Kendi önizlemen her zaman aynalı görünür; bu seçim sadece diğerlerinin gördüğünü değiştirir.",
                    mirror,
                ),
            ],
        )],
    )
}
