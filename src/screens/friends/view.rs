//! Friends screen frame: welcome page, column layout and the profile modal.

use super::*;

use std::time::Instant;

use iced::widget::{
    Space, button, column, container, image, mouse_area, opaque, row, slider, stack, text, text_input,
};
use iced::{Element, Length, alignment, mouse};
use lumora_proto::PeerInfo;

use crate::components::social::{dialog_actions, dialog_button, dialog_head};
use crate::media::avatar;
use crate::components::splitter::Side;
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
            View::Friends => row![self.friends_main(&me), self.split_handle(Side::Right), self.room_panel(home)].into(),
            View::Dm(id) => match self.friend(id) {
                Some(f) => dm::view(
                    f,
                    self.convos.get(id).map(Vec::as_slice).unwrap_or(&[]),
                    &me,
                    &self.dm_input,
                    self.call_active,
                    self.avatar_handle(&f.id),
                    self.profile_avatar_handle.as_ref(),
                    self.center_width(),
                ),
                None => self.friends_main(&me),
            },
        };
        let base = container(row![self.sidebar(&me), self.split_handle(Side::Left), main])
            .width(Length::Fill)
            .height(Length::Fill)
            .style(theme::root);
        let base = self.with_drag_cursor(base.into());
        if self.profile_open {
            stack![base, self.profile_modal(&me, update)].into()
        } else {
            base
        }
    }

    pub(super) fn welcome_view(&self) -> Element<'_, Message> {
        let input = text_input("Görünen adın", &self.welcome_input)
            .on_input(Message::WelcomeInput)
            .on_submit(Message::WelcomeSubmit)
            .padding([10, 12])
            .size(theme::BODY)
            .style(theme::input);
        let head = column![
            crate::brand::logo(72.0),
            Space::new().height(theme::SPACE_1),
            text("Lumora’ya hoş geldin").size(theme::HEADING).font(theme::FONT_BOLD),
            text("Arkadaşlarının seni göreceği adı seç.").size(theme::BODY).style(theme::muted),
        ]
        .spacing(theme::SPACE_2)
        .width(Length::Fill)
        .align_x(alignment::Horizontal::Center);
        let mut form = column![components::section_label("Görünen ad"), input].spacing(theme::SPACE_2);
        if let Some(e) = self.welcome_error {
            form = form.push(text(e).size(theme::SMALL).style(theme::danger_text));
        }
        let go = button(text("Devam et").size(theme::BODY).font(theme::FONT_MEDIUM).width(Length::Fill).align_x(alignment::Horizontal::Center))
            .width(Length::Fill)
            .padding([10, 16])
            .on_press(Message::WelcomeSubmit)
            .style(theme::primary_button);
        let hint = text("Adını daha sonra ayarlardan değiştirebilirsin.")
            .size(theme::SMALL)
            .style(theme::muted)
            .width(Length::Fill)
            .align_x(alignment::Horizontal::Center);
        let card = column![head, form, go, hint].spacing(theme::SPACE_4);
        container(container(card).width(380).padding(theme::SPACE_6).style(theme::card))
            .center(Length::Fill)
            .style(theme::root)
            .into()
    }

    /// Centered modal over a dimmed backdrop; shows the crop editor while a photo is being
    /// adjusted, the settings panel otherwise.
    pub(super) fn profile_modal<'a>(&'a self, me: &PeerInfo, update: UpdateStatus) -> Element<'a, Message> {
        let Some(ed) = &self.avatar_editor else {
            return self.settings_modal(me, update);
        };
        let card = container(Self::crop_editor(ed)).padding(theme::SPACE_5).width(360).style(theme::card);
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
            dialog_head("Fotoğrafı ayarla", Message::CloseProfile),
            text("Sürükleyerek konumlandır, kaydırarak yakınlaştır.").size(theme::SMALL).style(theme::muted),
            container(container(preview).clip(true).style(theme::video_bg)).width(Length::Fill).center_x(Length::Fill),
            slider(1.0..=avatar::MAX_ZOOM, ed.view.zoom(), Message::CropZoom).step(0.01_f32).style(theme::slider_style),
            dialog_actions(vec![
                dialog_button("İptal", Some(Message::CloseProfile), false),
                dialog_button("Kaydet", Some(Message::CropSave), true),
            ]),
        ]
        .spacing(theme::SPACE_3)
        .into()
    }
}

pub(super) fn centered_note<'a>(msg: &'a str) -> Element<'a, Message> {
    container(text(msg).size(theme::BODY).style(theme::muted)).center(Length::Fill).style(theme::root).into()
}
