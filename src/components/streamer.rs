//! Streamer-side widgets: the "Kumanda" segmented switch, the pointer toggle,
//! the floating "Yayındasın" HUD (own always-on-top window) and the prompt
//! card shown when a viewer asks for remote control. Pure views.

use iced::widget::{Space, button, container, mouse_area, row, scrollable, text, tooltip};
use iced::{Element, Length, Padding, alignment};
use lumora_proto::{PeerId, PeerInfo};

use crate::components::avatar;
use crate::components::tile::{PersonTile, person as person_tile};
use crate::native;
use crate::icons::{Icon, icon};
use crate::remote_access::RemoteMode;
use crate::screens::room::ellipsize;
use crate::theme;

/// "Kapalı | Seçilenler | Herkes" segmented switch.
pub fn remote_segment<'a, M: Clone + 'a>(mode: RemoteMode, on_pick: fn(RemoteMode) -> M, size: u32) -> Element<'a, M> {
    let mut r = row![].spacing(2);
    for m in RemoteMode::ALL {
        r = r.push(
            button(text(m.label()).size(size).font(theme::FONT_MEDIUM))
                .padding([4, 10])
                .on_press(on_pick(m))
                .style(theme::segment_item(m == mode)),
        );
    }
    container(r).padding(2).style(theme::segment_track).into()
}

/// "İşaretçi: açık / kapalı" toggle.
pub fn pointer_toggle<'a, M: Clone + 'a>(allowed: bool, msg: M) -> Element<'a, M> {
    let (label, color) = if allowed { ("İşaretçi: açık", theme::TEXT) } else { ("İşaretçi: kapalı", theme::TEXT_MUTED) };
    let btn = button(
        row![icon(Icon::Crosshair, 15.0, color), text(label).size(theme::SMALL).font(theme::FONT_SEMIBOLD)]
            .spacing(6)
            .align_y(alignment::Vertical::Center),
    )
    .padding([6, 10])
    .on_press(msg)
    .style(theme::bar_button(allowed, false));
    tooltip(
        btn,
        container(text("İzleyiciler lazer işaretçi kullanabilsin").size(theme::SMALL)).padding([4, 8]).style(theme::tooltip),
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
    /// Open full-control ("Tam kontrol") request (viewer name with key suffix, how many wait
    /// behind it).
    pub full_request: Option<(String, usize)>,
    /// The request may be answered (not within the first moments after it appeared, and no
    /// full-control session is running).
    pub full_answerable: bool,
    /// Names of the viewers that control the computer right now.
    pub full_active: Vec<&'a str>,
    pub on_full_respond: fn(bool) -> M,
    pub on_full_revoke_all: M,
    pub on_stop: M,
    /// Cameras are on: show the camera panel toggle. `cams_shown` = the panel is open.
    pub cams_available: bool,
    pub cams_shown: bool,
    pub on_cams: M,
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
    tooltip(btn, container(text(tip).size(theme::SMALL)).padding([4, 8]).style(theme::tooltip), tooltip::Position::Bottom)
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
        row![avatar(p, 18.0), text(ellipsize(&p.name, 8)).size(theme::SMALL), x].spacing(6).align_y(alignment::Vertical::Center),
    )
    .padding(Padding { top: 3.0, right: 4.0, bottom: 3.0, left: 4.0 })
    .style(theme::chip);
    tooltip(
        chip,
        container(text(format!("{} kontrol edebiliyor (x: izni kaldır)", p.name)).size(theme::SMALL))
            .padding([4, 8])
            .style(theme::tooltip),
        tooltip::Position::Bottom,
    )
    .gap(8)
    .into()
}

/// The streamer toolbar floating over the shared screen.
pub fn hud<'a, M: Clone + 'a>(h: Hud<'a, M>) -> Element<'a, M> {
    let live = row![
        container(Space::new()).width(9).height(9).style(theme::live_dot),
        text("Yayındasın").size(theme::BODY).font(theme::FONT_SEMIBOLD),
    ]
    .spacing(8)
    .align_y(alignment::Vertical::Center);

    let viewers = row![icon(Icon::Eye, 15.0, theme::TEXT_MUTED), text(h.viewers.to_string()).size(theme::BODY)]
        .spacing(5)
        .align_y(alignment::Vertical::Center);
    let viewers = tooltip(
        viewers,
        container(text(format!("{} izleyici", h.viewers)).size(theme::SMALL)).padding([4, 8]).style(theme::tooltip),
        tooltip::Position::Bottom,
    )
    .gap(8);

    let (mic, tip) = if h.muted { (Icon::MicOff, "Sesi aç") } else { (Icon::Mic, "Sustur") };

    let mut access = row![].spacing(8).align_y(alignment::Vertical::Center);
    let full_request_open = h.full_request.is_some();
    if let Some((name, waiting)) = h.full_request {
        let mut label = format!("{} TAM kontrol istiyor", ellipsize(&name, 22));
        if waiting > 0 {
            label.push_str(&format!(" (+{waiting})"));
        }
        let allow = button(text("İzin ver").size(theme::SMALL).font(theme::FONT_MEDIUM)).padding([5, 12]).style(theme::allow_button);
        let deny = button(text("Reddet").size(theme::SMALL).font(theme::FONT_MEDIUM)).padding([5, 11]).style(theme::secondary_button);
        let (allow, deny) = if h.full_answerable {
            (allow.on_press((h.on_full_respond)(true)), deny.on_press((h.on_full_respond)(false)))
        } else {
            (allow, deny)
        };
        access = access
            .push(icon(Icon::Crosshair, 16.0, theme::DANGER_HOVER))
            .push(text(label).size(theme::BODY).font(theme::FONT_SEMIBOLD))
            .push(deny)
            .push(allow);
    } else if !h.full_active.is_empty() {
        access = access
            .push(icon(Icon::Crosshair, 16.0, theme::DANGER_HOVER))
            .push(text(control_label(&h.full_active)).size(theme::SMALL).font(theme::FONT_SEMIBOLD))
            .push(
                button(text("Durdur").size(theme::SMALL).font(theme::FONT_MEDIUM))
                    .padding([5, 11])
                    .on_press(h.on_full_revoke_all.clone())
                    .style(theme::stop_button),
            );
    } else {
    match h.request {
        Some((name, waiting)) => {
            let mut label = format!("{} kontrol istiyor", ellipsize(name, 12));
            if waiting > 0 {
                label.push_str(&format!(" (+{waiting})"));
            }
            access = access
                .push(icon(Icon::Gamepad, 16.0, theme::ACCENT_HOVER))
                .push(text(label).size(theme::BODY).font(theme::FONT_SEMIBOLD))
                .push(
                    button(text("Reddet").size(theme::SMALL).font(theme::FONT_MEDIUM))
                        .padding([5, 11])
                        .on_press((h.on_respond)(false))
                        .style(theme::secondary_button),
                )
                .push(
                    button(text("İzin ver").size(theme::SMALL).font(theme::FONT_MEDIUM))
                        .padding([5, 12])
                        .on_press((h.on_respond)(true))
                        .style(theme::allow_button),
                );
        }
        None => {
            access = access
                .push(icon(Icon::Gamepad, 16.0, theme::TEXT_MUTED))
                .push(text("Kumanda").size(theme::SMALL).style(theme::muted))
                .push(remote_segment(h.mode, h.on_mode, 12));
        }
    }
    for p in h.granted.iter().take(1) {
        access = access.push(granted_chip(p, h.on_revoke));
    }
    if h.granted.len() > 1 {
        access = access.push(more_pill(h.granted.len() - 1));
    }
    }

    let stop = button(
        row![icon(Icon::ScreenShareOff, 15.0, iced::Color::WHITE), text("Paylaşımı durdur").size(theme::BODY).font(theme::FONT_SEMIBOLD).wrapping(iced::widget::text::Wrapping::None)]
            .spacing(7)
            .align_y(alignment::Vertical::Center),
    )
    .padding([6, 13])
    .on_press(h.on_stop)
    .style(theme::stop_button);

    let cams_toggle: Element<'a, M> = if h.cams_available {
        hud_icon(if h.cams_shown { Icon::Video } else { Icon::VideoOff }, false, "Kameraları göster/gizle", h.on_cams)
    } else {
        Space::new().into()
    };

    // A full-control request or session needs the width: the less urgent controls step aside.
    let full = full_request_open || !h.full_active.is_empty();
    let pointer: Element<'a, M> =
        if full { Space::new().into() } else { pointer_toggle(h.pointer_allowed, h.on_pointer) };
    let content = row![
        live,
        viewers,
        separator(),
        hud_icon(mic, h.muted, tip, h.on_mute),
        separator(),
        access,
        separator(),
        pointer,
        cams_toggle,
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

/// Content of the floating camera panel: header with a close button and the camera tiles
/// (own camera mirrored first), scrolling when they do not fit. Pressing anywhere but the close
/// button (`on_drag`) moves the window.
pub fn cams_panel<'a, M: Clone + 'a>(tiles: Vec<PersonTile<'a>>, on_close: M, on_drag: M) -> Element<'a, M> {
    let close = button(container(icon(Icon::X, 14.0, theme::TEXT_MUTED)).center(Length::Fill))
        .width(24)
        .height(24)
        .padding(0)
        .on_press(on_close)
        .style(theme::icon_button(false));
    let close = tooltip(close, container(text("Kapat").size(theme::SMALL)).padding([4, 8]).style(theme::tooltip), tooltip::Position::Left).gap(6);
    let header = row![
        icon(Icon::Video, 15.0, theme::TEXT_MUTED),
        text("Kameralar").size(theme::BODY).font(theme::FONT_SEMIBOLD),
        text("· sürükle").size(theme::CAPTION).style(theme::muted).width(Length::Fill),
        close,
    ]
    .spacing(8)
    .height(30)
    .align_y(alignment::Vertical::Center);
    let (w, h) = native::CAMS_TILE;
    let list = iced::widget::column(tiles.iter().map(|t| person_tile(t, w, h))).spacing(8);
    mouse_area(
        container(
            iced::widget::column![header, scrollable(list).direction(theme::scrollbar()).style(theme::scroll).height(Length::Fill)].spacing(8),
        )
        .padding(10)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(theme::hud_pill),
    )
    .on_press(on_drag)
    .interaction(iced::mouse::Interaction::Grab)
    .into()
}

/// "+N" pill after the visible chips.
fn more_pill<'a, M: 'a>(n: usize) -> Element<'a, M> {
    container(text(format!("+{n}")).size(theme::SMALL).font(theme::FONT_SEMIBOLD)).padding([4, 8]).style(theme::chip).into()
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
        text(format!("{} ekranını uzaktan kontrol etmek istiyor", peer.name)).size(theme::BODY).font(theme::FONT_SEMIBOLD),
        text("Oynat / durdur ve ileri-geri sarma tuşlarını kullanabilir").size(theme::SMALL).style(theme::muted),
    ]
    .spacing(2);
    if waiting > 0 {
        info = info.push(text(format!("{waiting} istek daha bekliyor")).size(theme::CAPTION).style(theme::accent));
    }
    let card = container(
        row![
            container(icon(Icon::Gamepad, 20.0, theme::ACCENT_HOVER)).padding(8).style(theme::pill),
            info.width(Length::Fill),
            button(text("Reddet").size(theme::BODY).font(theme::FONT_MEDIUM)).padding([7, 14]).on_press(on_deny).style(theme::secondary_button),
            button(text("İzin ver").size(theme::BODY).font(theme::FONT_MEDIUM)).padding([7, 16]).on_press(on_allow).style(theme::allow_button),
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

/// "<ad> bilgisayarını kontrol ediyor. Durdurmak için Esc'yi 5 sn basılı tut" (several names are summarized).
pub fn control_label(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => format!("{} bilgisayarını kontrol ediyor. Durdurmak için Esc'yi 5 sn basılı tut", ellipsize(one, 14)),
        [first, rest @ ..] => format!(
            "{} ve {} kişi daha bilgisayarını kontrol ediyor. Durdurmak için Esc'yi 5 sn basılı tut",
            ellipsize(first, 14),
            rest.len()
        ),
    }
}

/// Banner of the room window while somebody controls my computer.
pub fn control_banner<'a, M: Clone + 'a>(names: &[&str], on_stop: M) -> Element<'a, M> {
    let bar = container(
        row![
            icon(Icon::Crosshair, 17.0, iced::Color::WHITE),
            text(control_label(names)).size(theme::BODY).font(theme::FONT_SEMIBOLD).width(Length::Fill),
            button(text("Kontrolü durdur").size(theme::SMALL).font(theme::FONT_MEDIUM))
                .padding([5, 12])
                .on_press(on_stop)
                .style(theme::secondary_button),
        ]
        .spacing(10)
        .align_y(alignment::Vertical::Center),
    )
    .padding([8, 14])
    .width(Length::Fill)
    .style(|_: &iced::Theme| container::Style {
        background: Some(theme::DANGER_PRESSED.into()),
        text_color: Some(iced::Color::WHITE),
        ..Default::default()
    });
    bar.into()
}

/// What the full-control prompt tells and allows.
pub struct FullPrompt {
    /// Short suffix of the requester's key, so a look-alike name cannot pass for a friend.
    pub short_id: String,
    /// `Some(true)` = in my friends list, `Some(false)` = not, `None` = unknown here.
    pub friend: Option<bool>,
    /// A whole monitor is shared (the controller gets the entire computer), not one window.
    pub whole_screen: bool,
    /// The buttons work (the prompt has been visible long enough and nobody controls yet).
    pub armed: bool,
    /// Somebody already controls this computer: no new grant before that is stopped.
    pub locked: bool,
}

/// The sentence that tells what a grant allows.
pub fn full_scope_warning(whole_screen: bool) -> &'static str {
    if whole_screen {
        "Tüm ekranını paylaşıyorsan bilgisayarını tamamen kullanabilir (program açabilir, dosyalara erişebilir). Sadece güvendiğin kişilere izin ver."
    } else {
        "Sadece paylaştığın pencereyi kullanabilir."
    }
}

/// "Arkadaşın" / "Arkadaş listende değil" + key suffix.
pub fn requester_label(friend: Option<bool>, short_id: &str) -> String {
    match friend {
        Some(true) => format!("Arkadaşın · …{short_id}"),
        Some(false) => format!("Arkadaş listende değil · …{short_id}"),
        None => format!("Anahtar: …{short_id}"),
    }
}

/// Prompt card: "<name> bilgisayarını TAM kontrol etmek istiyor" (separate from Kumanda).
/// `slide` = 0..1 entry animation progress, `top_extra` pushes it below another prompt.
/// The buttons are inert until `info.armed` (click-jacking guard).
pub fn full_request_prompt<'a, M: Clone + 'a>(
    peer: &'a PeerInfo,
    waiting: usize,
    slide: f32,
    top_extra: f32,
    info: FullPrompt,
    on_allow: M,
    on_deny: M,
) -> Element<'a, M> {
    let who = requester_label(info.friend, &info.short_id);
    let mut lines = iced::widget::column![
        text(format!("{} bilgisayarını tam kontrol etmek istiyor", peer.name)).size(theme::BODY).font(theme::FONT_SEMIBOLD),
        text(who).size(theme::SMALL).style(if info.friend == Some(true) { theme::accent } else { theme::muted }),
        text(full_scope_warning(info.whole_screen)).size(theme::SMALL).style(theme::muted),
        text("İstediğin an Esc'yi 5 sn basılı tutarak durdurabilirsin").size(theme::SMALL).style(theme::muted),
    ]
    .spacing(2);
    if info.locked {
        lines = lines.push(text("Önce mevcut kontrolü durdur").size(theme::SMALL).font(theme::FONT_SEMIBOLD).style(theme::accent));
    }
    if waiting > 0 {
        lines = lines.push(text(format!("{waiting} istek daha bekliyor")).size(theme::CAPTION).style(theme::accent));
    }
    let deny = button(text("Reddet").size(theme::BODY).font(theme::FONT_MEDIUM)).padding([7, 14]).style(theme::secondary_button);
    let allow = button(text("İzin ver").size(theme::BODY).font(theme::FONT_MEDIUM)).padding([7, 16]).style(theme::allow_button);
    let deny = if info.armed { deny.on_press(on_deny) } else { deny };
    let allow = if info.armed && !info.locked { allow.on_press(on_allow) } else { allow };
    let card = container(
        row![
            container(icon(Icon::Crosshair, 20.0, theme::DANGER_HOVER)).padding(8).style(theme::pill),
            lines.width(Length::Fill),
            deny,
            allow,
        ]
        .spacing(12)
        .align_y(alignment::Vertical::Center),
    )
    .padding([12, 14])
    .width(620)
    .style(theme::request_card);
    let eased = 1.0 - (1.0 - slide.clamp(0.0, 1.0)).powi(3);
    let top = 14.0 + top_extra - (1.0 - eased) * 96.0;
    container(card)
        .width(Length::Fill)
        .align_x(alignment::Horizontal::Center)
        .padding(Padding { top: top.max(-96.0), ..Padding::ZERO })
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_texts_warn_by_share_kind_and_identify_the_requester() {
        assert!(full_scope_warning(true).contains("Tüm ekranını paylaşıyorsan bilgisayarını tamamen kullanabilir"));
        assert!(full_scope_warning(true).contains("Sadece güvendiğin kişilere izin ver"));
        assert_eq!(full_scope_warning(false), "Sadece paylaştığın pencereyi kullanabilir.");
        assert_eq!(requester_label(Some(true), "ab12cd"), "Arkadaşın · …ab12cd");
        assert_eq!(requester_label(Some(false), "ab12cd"), "Arkadaş listende değil · …ab12cd");
        assert!(requester_label(None, "ab12cd").ends_with("…ab12cd"));
        assert!(!control_label(&["x"]).contains("Ctrl+Alt"));
    }

    #[test]
    fn control_label_names_the_controller() {
        assert_eq!(control_label(&["Deniz"]), "Deniz bilgisayarını kontrol ediyor. Durdurmak için Esc'yi 5 sn basılı tut");
        assert!(control_label(&["Deniz", "Elif", "Mert"]).contains("2 kişi daha"));
        assert_eq!(control_label(&[]), "");
    }
}
