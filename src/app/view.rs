//! Window contents: main window, HUD, camera panel, update banner, photo modal.

use super::*;

use iced::widget::{Space, button, column, container, image, mouse_area, opaque, row, stack, text};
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
        // Direct calls: banner while we ring, modal while someone rings us.
        let banner = call_ui::outgoing_banner(&self.calls).map(|b| b.map(Message::Call));
        let incoming = call_ui::incoming_modal(&self.calls, self.room.is_some()).map(|m| m.map(Message::Call));
        let update = self.update_banner();
        let avatar_cam = self.avatar_cam.as_ref().map(avatar_camera_modal);
        if modal.is_none() && toasts.is_none() && banner.is_none() && incoming.is_none() && update.is_none() && avatar_cam.is_none() {
            return base;
        }
        stack(std::iter::once(base).chain(modal).chain(banner).chain(toasts).chain(incoming).chain(update).chain(avatar_cam)).into()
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

    /// "Yeni sürüm mevcut" pill at the top, mirroring `call_ui::outgoing_banner`'s look.
    pub(super) fn update_banner(&self) -> Option<Element<'_, Message>> {
        let content: Element<'_, Message> = match &self.update {
            UpdateState::Idle => return None,
            UpdateState::Available(u) => row![
                icon(Icon::Download, 16.0, theme::TEXT),
                text(format!("Yeni sürüm mevcut: v{}", u.version)).size(14).font(theme::FONT_BOLD),
                button(text("Güncelle").size(13)).padding([6, 14]).on_press(Message::UpdateClicked).style(theme::primary_button),
                button(text("Daha sonra").size(13)).padding([6, 14]).on_press(Message::UpdateDismissed).style(theme::secondary_button),
            ]
            .spacing(12)
            .align_y(alignment::Vertical::Center)
            .into(),
            UpdateState::Installing => {
                text("Güncelleniyor, uygulama birazdan yeniden başlayacak…").size(14).font(theme::FONT_BOLD).into()
            }
            UpdateState::Failed(e) => row![
                text(format!("Güncelleme başarısız: {e}")).size(14).font(theme::FONT_BOLD),
                button(text("Kapat").size(13)).padding([6, 14]).on_press(Message::UpdateDismissed).style(theme::secondary_button),
            ]
            .spacing(12)
            .align_y(alignment::Vertical::Center)
            .into(),
        };
        let pill = container(content).padding([8, 14]).style(theme::toast_card);
        Some(
            container(pill)
                .width(iced::Length::Fill)
                .align_x(alignment::Horizontal::Center)
                .padding(iced::Padding::new(0.0).top(14))
                .into(),
        )
    }
}

/// Modal with a live preview, "Çek" and "İptal", for taking a profile photo.
pub(super) fn avatar_camera_modal(state: &AvatarCamState) -> Element<'_, Message> {
    let preview: Element<'_, Message> = match &state.preview {
        Some(h) => image(h.clone()).width(320).height(240).content_fit(iced::ContentFit::Cover).into(),
        None => container(text("Kamera açılıyor…").size(14).style(theme::muted))
            .center(Length::Fill)
            .width(320)
            .height(240)
            .into(),
    };
    let head = row![
        text("Profil fotoğrafı çek").size(16).font(theme::FONT_BOLD).width(Length::Fill),
        button(container(icon(Icon::X, 16.0, theme::TEXT_MUTED)).center(Length::Fill))
            .width(28)
            .height(28)
            .padding(0)
            .on_press(Message::AvatarCam(AvatarCamMsg::Cancel))
            .style(theme::icon_button(false)),
    ]
    .align_y(alignment::Vertical::Center);
    let actions = row![
        button(text("Çek").size(14).width(Length::Fill).align_x(alignment::Horizontal::Center))
            .width(Length::FillPortion(1))
            .padding([10, 20])
            .on_press_maybe(state.preview.is_some().then_some(Message::AvatarCam(AvatarCamMsg::Capture)))
            .style(theme::primary_button),
        button(text("İptal").size(14).width(Length::Fill).align_x(alignment::Horizontal::Center))
            .width(Length::FillPortion(1))
            .padding([10, 20])
            .on_press(Message::AvatarCam(AvatarCamMsg::Cancel))
            .style(theme::secondary_button),
    ]
    .spacing(8);
    let card = container(
        column![head, container(preview).clip(true).style(theme::video_bg), actions]
            .spacing(14),
    )
    .padding(22)
    .width(360)
    .style(theme::card);
    let backdrop = container(opaque(card)).center(Length::Fill).style(theme::scrim);
    opaque(mouse_area(backdrop).on_press(Message::AvatarCam(AvatarCamMsg::Cancel)))
}
