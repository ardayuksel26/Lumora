//! The call controls docked under the stage: mic, headphones, camera, screen share,
//! reactions and, set apart by a divider, leave.

use iced::widget::{Space, button, container, row, tooltip};
use iced::{Element, Length, alignment};

use crate::components::with_tooltip;
use crate::icons::{Icon, icon};
use crate::theme::{self, CallKind};

const BUTTON: f32 = 44.0;
const LEAVE_W: f32 = 56.0;
const GAP: f32 = 4.0;
const PAD: f32 = 6.0;
/// The divider before "Ayrıl": a hairline with this much room on each side.
const SEP_PAD: f32 = 4.0;

/// Horizontal distance of the reaction button's centre from the centre of the group.
pub const fn reactions_offset() -> f32 {
    let row = 5.0 * BUTTON + (2.0 * SEP_PAD + 1.0) + LEAVE_W + 6.0 * GAP;
    4.0 * (BUTTON + GAP) + BUTTON / 2.0 - row / 2.0
}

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

fn control<'a, M: Clone + 'a>(ic: Icon, kind: CallKind, tip: &'static str, msg: M) -> Element<'a, M> {
    let w = if kind == CallKind::Leave { LEAVE_W } else { BUTTON };
    let btn = button(container(icon(ic, 20.0, theme::call_icon_color(kind))).center(Length::Fill))
        .width(w)
        .height(BUTTON)
        .padding(0)
        .on_press(msg)
        .style(theme::call_button(kind));
    with_tooltip(btn, tip, tooltip::Position::Top)
}

pub fn view<'a, M: Clone + 'a>(c: Controls<M>) -> Element<'a, M> {
    let (mic, mic_kind, mic_tip) = if c.muted {
        (Icon::MicOff, CallKind::Alert, "Mikrofonu aç (Ctrl+Shift+M)")
    } else {
        (Icon::Mic, CallKind::Normal, "Mikrofonu kapat (Ctrl+Shift+M)")
    };
    let (phones, phones_kind, phones_tip) = if c.deafened {
        (Icon::HeadphonesOff, CallKind::Alert, "Kulaklığı aç (Ctrl+Shift+D)")
    } else {
        (Icon::Headphones, CallKind::Normal, "Kulaklığı kapat (Ctrl+Shift+D)")
    };
    let share = if c.sharing {
        control(Icon::ScreenShareOff, CallKind::Active, "Paylaşımı durdur", c.on_stop_share)
    } else {
        control(Icon::ScreenShare, CallKind::Normal, "Ekran paylaş", c.on_share)
    };
    let (cam, cam_kind, cam_tip) = if c.camera_on {
        (Icon::Video, CallKind::Active, "Kamerayı kapat")
    } else {
        (Icon::VideoOff, CallKind::Normal, "Kamerayı aç")
    };
    let react_kind = if c.reactions_open { CallKind::Active } else { CallKind::Normal };
    let separator = container(container(Space::new()).width(1).height(24).style(theme::divider)).padding([0.0, SEP_PAD]);
    let group = container(
        row![
            control(mic, mic_kind, mic_tip, c.on_mute),
            control(phones, phones_kind, phones_tip, c.on_deafen),
            control(cam, cam_kind, cam_tip, c.on_camera),
            share,
            control(Icon::Smile, react_kind, "Tepki gönder", c.on_reactions),
            separator,
            control(Icon::PhoneOff, CallKind::Leave, "Odadan ayrıl", c.on_leave),
        ]
        .spacing(GAP)
        .align_y(alignment::Vertical::Center),
    )
    .padding(PAD)
    .style(theme::call_dock);
    container(group).center_x(Length::Fill).height(crate::screens::room::DOCK_H).align_y(alignment::Vertical::Center).into()
}
