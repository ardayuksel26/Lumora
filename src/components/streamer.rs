//! Streamer-side widgets: the "Kumanda" segmented switch, the pointer toggle,
//! the floating "Yayındasın" HUD (own always-on-top window) and the prompt
//! card shown when a viewer asks for remote control. Pure views.

use iced::widget::{Space, button, container, mouse_area, row, text, tooltip};
use iced::{Element, Length, Padding, alignment};
use lumora_proto::{PeerId, PeerInfo};

use crate::components::avatar;
use crate::icons::{Icon, icon};
use crate::remote_access::RemoteMode;
use crate::screens::room::ellipsize;
use crate::theme;

/// "Kapalı | Seçilenler | Herkes" segmented switch.
pub fn remote_segment<'a, M: Clone + 'a>(mode: RemoteMode, on_pick: fn(RemoteMode) -> M, size: u32) -> Element<'a, M> {
    let mut r = row![].spacing(2);
    for m in RemoteMode::ALL {
        r = r.push(
            button(text(m.label()).size(size).font(theme::FONT_BOLD))
                .padding([4, 10])
                .on_press(on_pick(m))
                .style(theme::segment_item(m == mode)),
        );
    }
    container(r).padding(2).style(theme::segment_track).into()
}

/// "İşaretçi: açık / kapalı" toggle.
pub fn pointer_toggle<'a, M: Clone + 'a>(allowed: bool, msg: M) -> Element<'a, M> {
    let (label, color) = if allowed { ("İşaretçi: açık", theme::ACCENT_HOVER) } else { ("İşaretçi: kapalı", theme::TEXT_MUTED) };
    let btn = button(
        row![icon(Icon::Crosshair, 15.0, color), text(label).size(12).font(theme::FONT_BOLD)]
            .spacing(6)
            .align_y(alignment::Vertical::Center),
    )
    .padding([6, 10])
    .on_press(msg)
    .style(theme::bar_button(allowed, false));
    tooltip(
        btn,
        container(text("İzleyiciler lazer işaretçi kullanabilsin").size(12)).padding([4, 8]).style(theme::pill),
        tooltip::Position::Bottom,
    )
    .gap(6)
    .into()
}

/// Data of the floating HUD.
pub struct Hud<'a, M> {
    pub viewers: u32,
    pub muted: bool,
    pub mode: RemoteMode,
    pub pointer_allowed: bool,
    /// Viewers that may control, in grant order.
    pub granted: Vec<&'a PeerInfo>,
    /// Open request (viewer name, how many wait behind it).
    pub request: Option<(&'a str, usize)>,
    pub on_drag: M,
    pub on_mute: M,
    pub on_mode: fn(RemoteMode) -> M,
    pub on_pointer: M,
    pub on_revoke: fn(PeerId) -> M,
    /// Answer to the open request: `true` = allow.
    pub on_respond: fn(bool) -> M,
    pub on_stop: M,
}

fn separator<'a, M: 'a>() -> Element<'a, M> {
    container(Space::new())
        .width(1)
        .height(22)
        .style(|_: &iced::Theme| container::Style {
            background: Some(theme::with_alpha(iced::Color::WHITE, 0.14).into()),
            ..Default::default()
        })
        .into()
}

fn hud_icon<'a, M: Clone + 'a>(ic: Icon, alert: bool, tip: &'static str, msg: M) -> Element<'a, M> {
    let btn = button(container(icon(ic, 17.0, if alert { theme::DANGER_HOVER } else { theme::TEXT })).center(Length::Fill))
        .width(30)
        .height(30)
        .padding(0)
        .on_press(msg)
        .style(theme::icon_button(alert));
    tooltip(btn, container(text(tip).size(12)).padding([4, 8]).style(theme::pill), tooltip::Position::Bottom)
        .gap(8)
        .into()
}

fn granted_chip<'a, M: Clone + 'a>(p: &'a PeerInfo, on_revoke: fn(PeerId) -> M) -> Element<'a, M> {
    let x = button(container(icon(Icon::X, 12.0, theme::TEXT_MUTED)).center(Length::Fill))
        .width(18)
        .height(18)
        .padding(0)
        .on_press(on_revoke(p.id.clone()))
        .style(theme::icon_button(false));
    let chip = container(
        row![avatar(p, 18.0), text(ellipsize(&p.name, 8)).size(12), x].spacing(6).align_y(alignment::Vertical::Center),
    )
    .padding(Padding { top: 3.0, right: 4.0, bottom: 3.0, left: 4.0 })
    .style(theme::chip);
    tooltip(
        chip,
        container(text(format!("{} kontrol edebiliyor (x: izni kaldır)", p.name)).size(12))
            .padding([4, 8])
            .style(theme::pill),
        tooltip::Position::Bottom,
    )
    .gap(8)
    .into()
}

/// The streamer toolbar floating over the shared screen.
pub fn hud<'a, M: Clone + 'a>(h: Hud<'a, M>) -> Element<'a, M> {
    let live = row![
        container(Space::new()).width(9).height(9).style(theme::live_dot),
        text("Yayındasın").size(14).font(theme::FONT_BOLD),
    ]
    .spacing(8)
    .align_y(alignment::Vertical::Center);

    let viewers = row![icon(Icon::Eye, 15.0, theme::TEXT_MUTED), text(h.viewers.to_string()).size(13)]
        .spacing(5)
        .align_y(alignment::Vertical::Center);
    let viewers = tooltip(
        viewers,
        container(text(format!("{} izleyici", h.viewers)).size(12)).padding([4, 8]).style(theme::pill),
        tooltip::Position::Bottom,
    )
    .gap(8);

    let (mic, tip) = if h.muted { (Icon::MicOff, "Sesi aç") } else { (Icon::Mic, "Sustur") };

    let mut access = row![].spacing(8).align_y(alignment::Vertical::Center);
    match h.request {
        Some((name, waiting)) => {
            let mut label = format!("{} kontrol istiyor", ellipsize(name, 12));
            if waiting > 0 {
                label.push_str(&format!(" (+{waiting})"));
            }
            access = access
                .push(icon(Icon::Gamepad, 16.0, theme::ACCENT_HOVER))
                .push(text(label).size(13).font(theme::FONT_BOLD))
                .push(
                    button(text("İzin ver").size(12).font(theme::FONT_BOLD))
                        .padding([5, 12])
                        .on_press((h.on_respond)(true))
                        .style(theme::allow_button),
                )
                .push(
                    button(text("Reddet").size(12))
                        .padding([5, 11])
                        .on_press((h.on_respond)(false))
                        .style(theme::secondary_button),
                );
        }
        None => {
            access = access
                .push(icon(Icon::Gamepad, 16.0, theme::TEXT_MUTED))
                .push(text("Kumanda").size(12).style(theme::muted))
                .push(remote_segment(h.mode, h.on_mode, 12));
        }
    }
    for p in h.granted.iter().take(1) {
        access = access.push(granted_chip(p, h.on_revoke));
    }
    if h.granted.len() > 1 {
        access = access.push(more_pill(h.granted.len() - 1));
    }

    let stop = button(
        row![icon(Icon::ScreenShareOff, 15.0, iced::Color::WHITE), text("Paylaşımı durdur").size(13).font(theme::FONT_BOLD)]
            .spacing(7)
            .align_y(alignment::Vertical::Center),
    )
    .padding([6, 13])
    .on_press(h.on_stop)
    .style(theme::stop_button);

    let content = row![
        live,
        viewers,
        separator(),
        hud_icon(mic, h.muted, tip, h.on_mute),
        separator(),
        access,
        separator(),
        pointer_toggle(h.pointer_allowed, h.on_pointer),
        Space::new().width(Length::Fill),
        stop,
    ]
    .spacing(11)
    .align_y(alignment::Vertical::Center);

    // The whole body drags the window; buttons capture their own presses.
    mouse_area(
        container(content)
            .padding([0, 14])
            .width(Length::Fill)
            .height(Length::Fill)
            .align_y(alignment::Vertical::Center)
            .style(theme::hud_pill),
    )
    .on_press(h.on_drag)
    .interaction(iced::mouse::Interaction::Grab)
    .into()
}

/// "+N" pill after the visible chips.
fn more_pill<'a, M: 'a>(n: usize) -> Element<'a, M> {
    container(text(format!("+{n}")).size(12).font(theme::FONT_BOLD)).padding([4, 8]).style(theme::chip).into()
}

/// Prompt card: "<name> ekranını uzaktan kontrol etmek istiyor".
/// `slide` = 0..1 entry animation progress.
pub fn request_prompt<'a, M: Clone + 'a>(
    peer: &'a PeerInfo,
    waiting: usize,
    slide: f32,
    on_allow: M,
    on_deny: M,
) -> Element<'a, M> {
    let mut info = iced::widget::column![
        text(format!("{} ekranını uzaktan kontrol etmek istiyor", peer.name)).size(14).font(theme::FONT_BOLD),
        text("Oynat / durdur ve ileri-geri sarma tuşlarını kullanabilir").size(12).style(theme::muted),
    ]
    .spacing(2);
    if waiting > 0 {
        info = info.push(text(format!("{waiting} istek daha bekliyor")).size(11).style(theme::accent));
    }
    let card = container(
        row![
            container(icon(Icon::Gamepad, 20.0, theme::ACCENT_HOVER)).padding(8).style(theme::pill),
            info.width(Length::Fill),
            button(text("Reddet").size(13)).padding([7, 14]).on_press(on_deny).style(theme::secondary_button),
            button(text("İzin ver").size(13).font(theme::FONT_BOLD)).padding([7, 16]).on_press(on_allow).style(theme::allow_button),
        ]
        .spacing(12)
        .align_y(alignment::Vertical::Center),
    )
    .padding([12, 14])
    .width(560)
    .style(theme::request_card);
    // Slides down from above the window edge.
    let eased = 1.0 - (1.0 - slide.clamp(0.0, 1.0)).powi(3);
    let top = 14.0 - (1.0 - eased) * 96.0;
    container(card)
        .width(Length::Fill)
        .align_x(alignment::Horizontal::Center)
        .padding(Padding { top: top.max(-96.0), ..Padding::ZERO })
        .into()
}
