//! The home screen's "Ayarlar" dialog: profile, camera and app (version / update) pages.

use super::*;

use iced::widget::{Space, button, column, row, text, text_input};
use iced::{Element, Length, alignment};
use lumora_proto::PeerInfo;

use crate::components;
use crate::components::settings_ui as ui;
use crate::theme;

/// Selected category of the settings dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProfileTab {
    #[default]
    Profile,
    Camera,
    App,
}

impl State {
    /// Centered settings panel (the crop editor keeps its own small card, see `profile_modal`).
    pub(super) fn settings_modal<'a>(&'a self, me: &PeerInfo, update: UpdateStatus) -> Element<'a, Message> {
        let tab = self.profile_tab;
        let nav = ui::nav(vec![
            ("Profil", tab == ProfileTab::Profile, Message::ProfileTab(ProfileTab::Profile)),
            ("Kamera", tab == ProfileTab::Camera, Message::ProfileTab(ProfileTab::Camera)),
            ("Uygulama", tab == ProfileTab::App, Message::ProfileTab(ProfileTab::App)),
        ]);
        let body = match tab {
            ProfileTab::Profile => self.profile_page(me),
            ProfileTab::Camera => self.camera_page(),
            ProfileTab::App => app_page(update),
        };
        ui::modal("Ayarlar", nav, body, Message::CloseProfile)
    }

    fn profile_page<'a>(&'a self, me: &PeerInfo) -> Element<'a, Message> {
        let input = text_input("Görünen adın", &self.profile_input)
            .on_input(Message::ProfileInput)
            .on_submit(Message::SaveProfile)
            .padding(9)
            .size(theme::BODY)
            .style(theme::input);
        let small = |label: &'static str, msg: Message, danger: bool| {
            let b = button(text(label).size(theme::SMALL).font(theme::FONT_MEDIUM)).padding([7, 12]).on_press(msg);
            if danger { b.style(theme::danger_button) } else { b.style(theme::secondary_button) }
        };
        let mut photo_buttons = row![
            small("Kameradan çek", Message::OpenCamera, false),
            small("Galeriden seç", Message::OpenGallery, false),
        ]
        .spacing(theme::SPACE_2);
        if self.profile_avatar.is_some() {
            photo_buttons = photo_buttons.push(small("Kaldır", Message::RemoveAvatar, true));
        }
        let photo = row![
            components::avatar_or_photo(me, 64.0, self.profile_avatar_handle.as_ref()),
            column![text("Profil fotoğrafı").size(theme::BODY), photo_buttons].spacing(theme::SPACE_2),
        ]
        .spacing(theme::SPACE_4)
        .align_y(alignment::Vertical::Center);
        let actions: Element<'a, Message> = row![
            Space::new().width(Length::Fill),
            button(text("Vazgeç").size(theme::BODY).font(theme::FONT_MEDIUM))
                .padding([7, 16])
                .on_press(Message::ToggleProfile)
                .style(theme::secondary_button),
            button(text("Kaydet").size(theme::BODY).font(theme::FONT_MEDIUM))
                .padding([7, 16])
                .on_press_maybe((!clean_name(&self.profile_input).is_empty()).then_some(Message::SaveProfile))
                .style(theme::primary_button),
        ]
        .spacing(8)
        .align_y(alignment::Vertical::Center)
        .into();
        ui::page(
            "Profil",
            vec![ui::section(
                "Hesabın",
                vec![
                    photo.into(),
                    ui::setting_row("Görünen ad", "Arkadaşların seni bu adla görür", input),
                    actions,
                ],
            )],
        )
    }

    fn camera_page<'a>(&self) -> Element<'a, Message> {
        let mirror = ui::choice(vec![
            ("Normal", !self.camera_mirror, Message::SetCameraMirror(false)),
            ("Aynalı", self.camera_mirror, Message::SetCameraMirror(true)),
        ]);
        ui::page(
            "Kamera",
            vec![ui::section(
                "Görüntü",
                vec![
                    ui::setting_row(
                        "Kamera görüntüm karşı tarafa",
                        "Kendi önizlemen her zaman aynalı görünür; bu seçim sadece diğerlerinin gördüğünü değiştirir.",
                        mirror,
                    ),
                    ui::note("Kamera cihazını bir odadayken Ayarlar > Kamera bölümünden seçebilirsin."),
                ],
            )],
        )
    }
}

fn app_page<'a>(update: UpdateStatus) -> Element<'a, Message> {
    let version = text(format!("v{}", env!("CARGO_PKG_VERSION"))).size(theme::BODY).style(theme::muted);
    ui::page(
        "Uygulama",
        vec![ui::section(
            "Sürüm",
            vec![ui::setting_row("Lumora sürümü", "Yüklü uygulama sürümü", version), update_row(update)],
        )],
    )
}

/// "Güncellemeler" row: check button + result, or the install button.
fn update_row<'a>(status: UpdateStatus) -> Element<'a, Message> {
    let check = |enabled: bool| {
        button(text("Güncellemeleri kontrol et").size(theme::BODY).font(theme::FONT_MEDIUM))
            .padding([7, 14])
            .on_press_maybe(enabled.then_some(Message::CheckUpdate))
            .style(theme::secondary_button)
    };
    let (hint, control): (String, Element<'a, Message>) = match status {
        UpdateStatus::Available(v) => (
            format!("Yeni sürüm v{v} hazır"),
            button(text("Güncelle").size(theme::BODY).font(theme::FONT_MEDIUM))
                .padding([7, 14])
                .on_press(Message::InstallUpdate)
                .style(theme::primary_button)
                .into(),
        ),
        UpdateStatus::Installing => ("Güncelleniyor…".to_string(), Space::new().into()),
        UpdateStatus::Checking => ("Kontrol ediliyor…".to_string(), check(false).into()),
        UpdateStatus::UpToDate => ("Güncelsin".to_string(), check(true).into()),
        UpdateStatus::CheckFailed => ("Kontrol edilemedi".to_string(), check(true).into()),
        UpdateStatus::InstallFailed => ("Güncelleme başarısız".to_string(), check(true).into()),
        UpdateStatus::Unchecked => ("Yeni sürüm olup olmadığına bak".to_string(), check(true).into()),
    };
    ui::setting_row("Güncellemeler", hint, control)
}
