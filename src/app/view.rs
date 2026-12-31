//! Window contents: main window, HUD, camera panel, update banner, photo modal.

use super::*;

use iced::widget::{Space, column, container, image, mouse_area, opaque, row, stack, text};
use iced::{Element, Length, alignment, window};

use crate::components::{call as call_ui, social};
use crate::icons::{Icon, icon};
use crate::screens::friends;
use crate::theme;

impl App {
    pub(super) fn view(&self, id: window::Id) -> Element<'_, Message> {
        if Some(id) == self.hud {
            return match &self.room {
                Some(room) => room.hud_view().map(Message::Room),
                None => Space::new().into(),
            };
        }
        if self.cams_win.is_some_and(|(c, _)| c == id) {
            return match &self.room {
                Some(room) => room.cams_view().map(Message::Room),
                None => Space::new().into(),
            };
        }
        let main = self.main_view();
        container(main).width(iced::Length::Fill).height(iced::Length::Fill).style(theme::root).into()
    }

    pub(super) fn main_view(&self) -> Element<'_, Message> {
        let base: Element<'_, Message> = match &self.room {
            Some(room) => room.view().map(Message::Room),
            None => self.friends.view(&self.home, self.me.as_ref(), self.update_status()).map(Message::Friends),
        };
        // Friends overlays: invite modal (room only) and notifications (any screen).
        let modal = (self.room.is_some() && self.friends.invite_open)
            .then(|| {
                let members: std::collections::HashSet<_> =
                    self.room.iter().flat_map(|r| r.peers.iter().map(|p| p.id.clone())).collect();
                social::invite_modal(&self.friends, &members).map(Message::Friends)
            });
        let toasts = social::toast_overlay(&self.friends).map(|t| t.map(Message::Friends));
        // Direct calls: banner while we ring, modal while someone rings us. The banner shares a
        // column with the update notice, just below the header bars, so neither covers the other.
        let calling = call_ui::outgoing_banner(&self.calls).map(|b| b.map(Message::Call));
        let update = self.update_banner();
        let banners = (calling.is_some() || update.is_some()).then(|| {
            let col = column![].spacing(theme::SPACE_2).align_x(alignment::Horizontal::Center);
            let col = update.into_iter().chain(calling).fold(col, |c, b| c.push(b));
            Element::from(
                container(col)
                    .width(Length::Fill)
                    .align_x(alignment::Horizontal::Center)
                    .padding(iced::Padding::new(theme::SPACE_4).top(theme::HEADER_H + theme::SPACE_2)),
            )
        });
        let photo = self.calls.incoming.as_ref().and_then(|i| self.friends.avatar_handle(&i.from.id));
        let incoming =
            call_ui::incoming_modal(&self.calls, self.room.is_some(), photo).map(|m| m.map(Message::Call));
        let avatar_cam = self.avatar_cam.as_ref().map(avatar_camera_modal);
        if modal.is_none() && toasts.is_none() && banners.is_none() && incoming.is_none() && avatar_cam.is_none() {
            return base;
        }
        stack(std::iter::once(base).chain(modal).chain(banners).chain(toasts).chain(incoming).chain(avatar_cam)).into()
    }

    /// What the profile panel shows about updates (banner state, else the last manual check).
    pub(super) fn update_status(&self) -> friends::UpdateStatus {
        match (&self.update, self.manual_check) {
            (UpdateState::Installing, _) => friends::UpdateStatus::Installing,
            (UpdateState::Available(u), _) => friends::UpdateStatus::Available(u.version.clone()),
            (_, ManualCheck::Checking) => friends::UpdateStatus::Checking,
            (_, ManualCheck::UpToDate) => friends::UpdateStatus::UpToDate,
            (_, ManualCheck::Failed) => friends::UpdateStatus::CheckFailed,
            (UpdateState::Failed(_), ManualCheck::Idle) => friends::UpdateStatus::InstallFailed,
            (_, ManualCheck::Idle) => friends::UpdateStatus::Unchecked,
        }
    }

    /// "Yeni sürüm hazır" pill (same look as `call_ui::outgoing_banner`).
    pub(super) fn update_banner(&self) -> Option<Element<'_, Message>> {
        let label = |t: String| text(t).size(theme::BODY).font(theme::FONT_SEMIBOLD);
        let content: Element<'_, Message> = match &self.update {
            UpdateState::Idle => return None,
            UpdateState::Available(u) => row![
                icon(Icon::Download, 16.0, theme::TEXT_MUTED),
                label(format!("Yeni sürüm hazır: v{}", u.version)),
                social::dialog_button("Daha sonra", Some(Message::UpdateDismissed), false),
                social::dialog_button("Güncelle", Some(Message::UpdateClicked), true),
            ]
            .spacing(theme::SPACE_2)
            .align_y(alignment::Vertical::Center)
            .into(),
            UpdateState::Installing => container(label("Güncelleniyor, uygulama birazdan yeniden başlayacak…".into()))
                .padding([6, 4])
                .into(),
            UpdateState::Failed(e) => row![
                icon(Icon::Info, 16.0, theme::DANGER_TEXT),
                label(format!("Güncelleme başarısız: {e}")).width(Length::Fill),
                social::dialog_button("Kapat", Some(Message::UpdateDismissed), false),
            ]
            .spacing(theme::SPACE_3)
            .align_y(alignment::Vertical::Center)
            .into(),
        };
        Some(container(content).padding([8, 12]).max_width(560).style(theme::toast_card).into())
    }
}

/// Modal with a live preview, "İptal" and "Çek", for taking a profile photo.
pub(super) fn avatar_camera_modal(state: &AvatarCamState) -> Element<'_, Message> {
    let preview: Element<'_, Message> = match &state.preview {
        Some(h) => image(h.clone()).width(320).height(240).content_fit(iced::ContentFit::Cover).into(),
        None => container(text("Kamera açılıyor…").size(theme::BODY).style(theme::muted))
            .center_x(320)
            .center_y(240)
            .into(),
    };
    let cancel = Message::AvatarCam(AvatarCamMsg::Cancel);
    let shoot = state.preview.is_some().then_some(Message::AvatarCam(AvatarCamMsg::Capture));
    let card = container(
        column![
            social::dialog_head("Profil fotoğrafı çek", cancel.clone()),
            container(preview).clip(true).style(theme::video_bg),
            social::dialog_actions(vec![
                social::dialog_button("İptal", Some(cancel.clone()), false),
                social::dialog_button("Çek", shoot, true),
            ]),
        ]
        .spacing(theme::SPACE_3),
    )
    .padding(theme::SPACE_5)
    .width(360)
    .style(theme::card);
    let backdrop = container(opaque(card)).center(Length::Fill).style(theme::scrim);
    opaque(mouse_area(backdrop).on_press(cancel))
}
