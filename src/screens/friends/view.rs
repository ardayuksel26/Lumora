//! Friends screen frame: welcome page, sidebar, user panel and the profile modal.

use super::*;

use std::time::Instant;

use iced::widget::{
    Space, button, column, container, image, mouse_area, opaque, row, scrollable, slider, stack, text, text_input,
};
use iced::{Element, Length, alignment, mouse};
use lumora_proto::PeerInfo;

use crate::components::social::{avatar_status, count_badge, tip_button};
use crate::icons::{Icon, icon};
use crate::media::avatar;
use crate::screens::room::ellipsize;
use crate::screens::{dm, home};
use crate::theme;
use crate::components;

impl State {
    // --- views ----------------------------------------------------------------

    pub fn view<'a>(&'a self, home: &'a home::State, me: Option<&'a PeerInfo>, update: UpdateStatus) -> Element<'a, Message> {
        let Some(me) = me else {
            return centered_note("Ağa bağlanılıyor…");
        };
        let profile_missing = self.profile.as_deref().is_none_or(str::is_empty);
        if profile_missing {
            let waiting = self.profile.is_none()
                && self.ready_at.is_some_and(|t| Instant::now().saturating_duration_since(t) < PROFILE_WAIT);
            return if waiting { centered_note("Profil yükleniyor…") } else { self.welcome_view() };
        }
        let me = PeerInfo { id: me.id.clone(), name: self.profile_name().to_string() };

        let main: Element<'a, Message> = match &self.view {
            View::Friends => {
                let right = container(home::room_card(home, true).map(Message::Home))
                    .width(320)
                    .height(Length::Fill)
                    .padding(16)
                    .style(theme::panel);
                row![self.friends_main(&me), right].into()
            }
            View::Dm(id) => match self.friend(id) {
                Some(f) => dm::view(
                    f,
                    self.convos.get(id).map(Vec::as_slice).unwrap_or(&[]),
                    &me,
                    &self.dm_input,
                    !self.call_active,
                    self.avatar_handle(&f.id),
                ),
                None => self.friends_main(&me),
            },
        };
        let base = container(row![self.sidebar(&me), main])
            .width(Length::Fill)
            .height(Length::Fill)
            .style(theme::root);
        if self.profile_open {
            stack![base, self.profile_modal(&me, update)].into()
        } else {
            base.into()
        }
    }

    pub(super) fn welcome_view(&self) -> Element<'_, Message> {
        let input = text_input("Görünen adın", &self.welcome_input)
            .on_input(Message::WelcomeInput)
            .on_submit(Message::WelcomeSubmit)
            .padding(12)
            .size(15)
            .style(theme::input);
        let mut card = column![
            container(crate::brand::logo(112.0)).width(Length::Fill).align_x(alignment::Horizontal::Center),
            text("Lumora").size(40).font(theme::FONT_BOLD).style(theme::accent),
            text("Hoş geldin! Arkadaşlarının seni görebileceği bir ad seç.").size(15).style(theme::muted),
            Space::new().height(8),
            text("Görünen ad").size(13).style(theme::muted),
            input,
            Space::new().height(4),
            button(text("Devam et").size(15).width(Length::Fill).align_x(alignment::Horizontal::Center))
                .width(Length::Fill)
                .padding(12)
                .on_press(Message::WelcomeSubmit)
                .style(theme::primary_button),
            text("Adını daha sonra profil menüsünden değiştirebilirsin.").size(12).style(theme::muted),
        ]
        .spacing(10);
        if let Some(e) = self.welcome_error {
            card = card.push(components::error_banner(e));
        }
        container(container(card).width(420).padding(32).style(theme::card))
            .center(Length::Fill)
            .style(theme::root)
            .into()
    }

    // --- sidebar ----------------------------------------------------------------

    pub(super) fn sidebar<'a>(&'a self, me: &PeerInfo) -> Element<'a, Message> {
        let on_friends = self.view == View::Friends;
        let pending = incoming_count(&self.friends);
        let mut nav = row![
            icon(Icon::Users, 18.0, if on_friends { theme::TEXT } else { theme::TEXT_MUTED }),
            text("Arkadaşlar").size(15).font(theme::FONT_BOLD).width(Length::Fill),
        ]
        .spacing(12)
        .align_y(alignment::Vertical::Center);
        if pending > 0 {
            nav = nav.push(count_badge(pending));
        }
        let nav = button(nav)
            .width(Length::Fill)
            .padding([9, 12])
            .on_press(Message::ShowFriends)
            .style(theme::nav_item(on_friends));

        let mut dms = column![].spacing(2);
        let mut dm_friends = filter_friends(&self.friends, Tab::All);
        if dm_friends.is_empty() {
            dms = dms.push(
                container(text("Henüz arkadaşın yok. “Arkadaş ekle” ile başla.").size(12).style(theme::muted))
                    .padding([6, 8]),
            );
        }
        dm_friends.sort_by_key(|f| (std::cmp::Reverse(f.unread), !f.online, f.display_name().to_lowercase()));
        for f in dm_friends {
            let active = self.open_dm_id() == Some(&f.id);
            let peer = PeerInfo { id: f.id.clone(), name: f.display_name().to_string() };
            let ring = if active { theme::BG_2 } else { theme::BG_1 };
            let mut r = row![
                avatar_status(&peer, 32.0, Some(f.online), ring, self.avatar_handle(&f.id)),
                text(ellipsize(f.display_name(), 16)).size(14).width(Length::Fill),
            ]
            .spacing(10)
            .align_y(alignment::Vertical::Center);
            if f.unread > 0 {
                r = r.push(count_badge(f.unread));
            }
            let style = theme::nav_item(active);
            dms = dms.push(
                button(r)
                    .width(Length::Fill)
                    .padding([6, 8])
                    .on_press(Message::OpenDm(f.id.clone()))
                    .style(move |t, s| {
                        let mut st = style(t, s);
                        if !f.online && !active {
                            st.text_color = theme::TEXT_MUTED;
                        } else if !active {
                            st.text_color = theme::TEXT;
                        }
                        st
                    }),
            );
        }

        let mut col = column![
            row![crate::brand::logo(30.0), text("Lumora").size(20).font(theme::FONT_BOLD).style(theme::accent)]
                .spacing(8)
                .align_y(alignment::Vertical::Center),
            nav,
            components::divider(),
            text("ÖZEL MESAJLAR").size(11).font(theme::FONT_BOLD).style(theme::section),
            scrollable(dms).style(theme::scroll).height(Length::Fill),
        ]
        .spacing(10);
        col = col.push(self.user_panel(me));
        container(col).padding(14).width(272).height(Length::Fill).style(theme::panel).into()
    }

    pub(super) fn user_panel<'a>(&'a self, me: &PeerInfo) -> Element<'a, Message> {
        let copied = self.copied_at.is_some();
        let copy = tip_button(
            if copied { Icon::Check } else { Icon::Copy },
            if copied { "Kopyalandı" } else { "Arkadaşlık kodunu kopyala" },
            Message::CopyCode,
        );
        container(
            row![
                avatar_status(me, 32.0, Some(true), theme::BG_2, self.profile_avatar_handle.as_ref()),
                column![
                    text(ellipsize(&me.name, 12)).size(13).font(theme::FONT_BOLD),
                    text("Çevrimiçi").size(11).style(theme::success)
                ]
                .spacing(1)
                .width(Length::Fill),
                copy,
                tip_button(Icon::Settings, "Profil", Message::ToggleProfile),
            ]
            .spacing(4)
            .align_y(alignment::Vertical::Center),
        )
        .padding([8, 8])
        .width(Length::Fill)
        .style(theme::user_panel)
        .into()
    }

    /// Centered modal over a dimmed backdrop; shows the crop editor while a photo is being
    /// adjusted, the profile form otherwise.
    pub(super) fn profile_modal<'a>(&'a self, me: &PeerInfo, update: UpdateStatus) -> Element<'a, Message> {
        let content = match &self.avatar_editor {
            Some(ed) => Self::crop_editor(ed),
            None => self.profile_form(me, update),
        };
        let card = container(content).padding(22).width(360).style(theme::card);
        let backdrop = container(opaque(card)).center(Length::Fill).style(theme::scrim);
        opaque(mouse_area(backdrop).on_press(Message::CloseProfile))
    }

    pub(super) fn crop_editor(ed: &AvatarEditor) -> Element<'_, Message> {
        let side = avatar::PREVIEW as f32;
        let preview = mouse_area(image(ed.preview.clone()).width(side).height(side))
            .on_press(Message::CropPress)
            .on_scroll(Message::CropScroll)
            .interaction(mouse::Interaction::Grab);
        column![
            text("Fotoğrafı ayarla").size(16).font(theme::FONT_BOLD),
            text("Sürükleyerek konumlandır, kaydırarak yakınlaştır").size(12).style(theme::muted),
            container(container(preview).clip(true).style(theme::video_bg)).width(Length::Fill).center_x(Length::Fill),
            slider(1.0..=avatar::MAX_ZOOM, ed.view.zoom(), Message::CropZoom).step(0.01_f32).style(theme::slider_style),
            row![
                button(text("Kaydet").size(14).width(Length::Fill).align_x(alignment::Horizontal::Center))
                    .width(Length::FillPortion(1))
                    .padding([9, 20])
                    .on_press(Message::CropSave)
                    .style(theme::primary_button),
                button(text("İptal").size(14).width(Length::Fill).align_x(alignment::Horizontal::Center))
                    .width(Length::FillPortion(1))
                    .padding([9, 20])
                    .on_press(Message::CloseProfile)
                    .style(theme::secondary_button),
            ]
            .spacing(8),
        ]
        .spacing(12)
        .into()
    }

    pub(super) fn profile_form<'a>(&'a self, me: &PeerInfo, update: UpdateStatus) -> Element<'a, Message> {
        let input = text_input("Görünen adın", &self.profile_input)
            .on_input(Message::ProfileInput)
            .on_submit(Message::SaveProfile)
            .padding(9)
            .size(14)
            .style(theme::input);
        let mut photo_buttons = column![
            button(text("Kameradan çek").size(12))
                .padding([6, 10])
                .on_press(Message::OpenCamera)
                .style(theme::secondary_button),
            button(text("Galeriden seç").size(12))
                .padding([6, 10])
                .on_press(Message::OpenGallery)
                .style(theme::secondary_button),
        ]
        .spacing(6);
        if self.profile_avatar.is_some() {
            photo_buttons = photo_buttons.push(
                button(text("Kaldır").size(12))
                    .padding([6, 10])
                    .on_press(Message::RemoveAvatar)
                    .style(theme::danger_button),
            );
        }
        let photo_row = row![
            components::avatar_or_photo(me, 48.0, self.profile_avatar_handle.as_ref()),
            photo_buttons,
        ]
        .spacing(12)
        .align_y(alignment::Vertical::Center);
        column![
            text("Profil").size(16).font(theme::FONT_BOLD),
            text("Profil fotoğrafı").size(12).style(theme::muted),
            photo_row,
            text("Görünen ad").size(12).style(theme::muted),
            input,
            row![
                button(text("Kaydet").size(13))
                    .padding([7, 16])
                    .on_press_maybe((!clean_name(&self.profile_input).is_empty()).then_some(Message::SaveProfile))
                    .style(theme::primary_button),
                button(text("Vazgeç").size(13))
                    .padding([7, 16])
                    .on_press(Message::ToggleProfile)
                    .style(theme::secondary_button),
            ]
            .spacing(8),
            components::divider(),
            text(format!("Sürüm {}", env!("CARGO_PKG_VERSION"))).size(12).style(theme::muted),
            update_row(update),
        ]
        .spacing(8)
        .into()
    }
}

pub(super) fn section_label<'a>(label: String) -> Element<'a, Message> {
    container(text(label).size(11).font(theme::FONT_BOLD).style(theme::section)).padding([14, 14]).into()
}

pub(super) fn centered_note<'a>(msg: &'a str) -> Element<'a, Message> {
    container(text(msg).size(14).style(theme::muted)).center(Length::Fill).style(theme::root).into()
}

pub(super) fn empty_state<'a>(ic: Icon, title: &'a str, hint: &'a str) -> Element<'a, Message> {
    container(
        column![
            icon(ic, 40.0, theme::OFFLINE),
            text(title).size(16).font(theme::FONT_BOLD),
            text(hint).size(13).style(theme::muted),
        ]
        .spacing(10)
        .align_x(alignment::Horizontal::Center),
    )
    .center(Length::Fill)
    .into()
}

/// The profile panel's update line: check button + result, or the install button.
pub(super) fn update_row<'a>(status: UpdateStatus) -> Element<'a, Message> {
    let check = |enabled: bool| {
        button(text("Güncellemeleri kontrol et").size(12))
            .padding([6, 10])
            .on_press_maybe(enabled.then_some(Message::CheckUpdate))
            .style(theme::secondary_button)
    };
    let note = |t: &'static str| text(t).size(12).style(theme::muted);
    let line = match status {
        UpdateStatus::Available(v) => row![
            text(format!("Yeni sürüm v{v}")).size(12).style(theme::success),
            button(text("Güncelle").size(12))
                .padding([6, 10])
                .on_press(Message::InstallUpdate)
                .style(theme::primary_button),
        ],
        UpdateStatus::Installing => row![note("Güncelleniyor…")],
        UpdateStatus::Checking => row![check(false), note("Kontrol ediliyor…")],
        UpdateStatus::UpToDate => row![check(true), note("Güncelsin")],
        UpdateStatus::CheckFailed => row![check(true), note("Kontrol edilemedi")],
        UpdateStatus::InstallFailed => row![check(true), note("Güncelleme başarısız")],
        UpdateStatus::Unchecked => row![check(true)],
    };
    line.spacing(10).align_y(alignment::Vertical::Center).into()
}
