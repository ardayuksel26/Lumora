//! Discord-style call controls: round mic / headphones / share buttons and a
//! red "leave" button, centered under the stage.

use iced::widget::{button, container, row, text, tooltip};
use iced::{Element, Length, alignment};

use crate::icons::{Icon, icon};
use crate::theme::{self, CallKind};

pub struct Controls<M> {
    pub muted: bool,
    pub deafened: bool,
    pub sharing: bool,
    pub camera_on: bool,
    /// The reaction popover is open.
    pub reactions_open: bool,
    pub on_mute: M,
    pub on_deafen: M,
    pub on_share: M,
    pub on_stop_share: M,
    pub on_camera: M,
    pub on_reactions: M,
    pub on_leave: M,
}

fn round<'a, M: Clone + 'a>(ic: Icon, kind: CallKind, tip: &'static str, msg: M, wide: bool) -> Element<'a, M> {
    let w = if wide { 64 } else { 48 };
    let btn = button(container(icon(ic, 22.0, theme::call_icon_color(kind))).center(Length::Fill))
        .width(w)
        .height(48)
        .padding(0)
        .on_press(msg)
        .style(theme::call_button(kind));
    tooltip(btn, container(text(tip).size(12)).padding([4, 8]).style(theme::pill), tooltip::Position::Top)
        .gap(8)
        .into()
}

pub fn view<'a, M: Clone + 'a>(c: Controls<M>) -> Element<'a, M> {
    let (mic, mic_kind, mic_tip) = if c.muted {
        (Icon::MicOff, CallKind::Alert, "Mikrofonu aç")
    } else {
        (Icon::Mic, CallKind::Normal, "Mikrofonu kapat")
    };
    let (phones, phones_kind, phones_tip) = if c.deafened {
        (Icon::HeadphonesOff, CallKind::Alert, "Kulaklığı aç")
    } else {
        (Icon::Headphones, CallKind::Normal, "Kulaklığı kapat")
    };
    let share = if c.sharing {
        round(Icon::ScreenShareOff, CallKind::Active, "Paylaşımı durdur", c.on_stop_share, false)
    } else {
        round(Icon::ScreenShare, CallKind::Normal, "Ekran paylaş", c.on_share, false)
    };
    let (cam, cam_kind, cam_tip) = if c.camera_on {
        (Icon::Video, CallKind::Active, "Kamerayı kapat")
    } else {
        (Icon::VideoOff, CallKind::Normal, "Kamerayı aç")
    };
    let react_kind = if c.reactions_open { CallKind::Active } else { CallKind::Normal };
    container(
        row![
            round(mic, mic_kind, mic_tip, c.on_mute, false),
            round(phones, phones_kind, phones_tip, c.on_deafen, false),
            round(cam, cam_kind, cam_tip, c.on_camera, false),
            share,
            round(Icon::Smile, react_kind, "Tepki gönder", c.on_reactions, false),
            round(Icon::PhoneOff, CallKind::Leave, "Ayrıl", c.on_leave, true),
        ]
        .spacing(12)
        .align_y(alignment::Vertical::Center),
    )
    .padding([12, 16])
    .center_x(Length::Fill)
    .into()
}
