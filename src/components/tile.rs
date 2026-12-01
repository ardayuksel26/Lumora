//! Tiles of the participant grid: a person, a screen share, or the
//! "invite your friends" card. Pure views sized by the caller.

use iced::widget::{button, column, container, row, stack, text};
use iced::{Element, Length, alignment};
use lumora_proto::PeerInfo;

use crate::components::{live_badge, streamer};
use crate::remote_access::RemoteMode;
use crate::icons::{Icon, icon};
use crate::video::{self, FrameSink, VideoStyle};
use crate::{chat, theme};

/// Tiles narrower than this use the compact look (focus-mode strip).
const COMPACT_W: f32 = 230.0;

#[derive(Debug, Clone)]
pub struct PersonTile<'a> {
    pub peer: &'a PeerInfo,
    pub speaking: bool,
    pub muted: bool,
    pub deafened: bool,
    /// The person is sharing their screen ("CANLI").
    pub live: bool,
    /// Live camera video of this person (replaces the avatar once a frame arrived).
    pub camera: Option<&'a FrameSink>,
    /// Mirror the camera (my own preview).
    pub mirror: bool,
}

#[derive(Debug, Clone)]
pub struct StreamTile<'a, M> {
    pub name: &'a str,
    pub has_audio: bool,
    /// `None` = my own stream (nothing to watch).
    pub on_watch: Option<M>,
    pub viewers: u32,
    pub stats: Option<Vec<String>>,
    /// My own stream only: remote-control mode and pointer switches.
    pub host: Option<HostControls<M>>,
}

#[derive(Debug, Clone)]
pub struct HostControls<M> {
    pub mode: RemoteMode,
    pub on_mode: fn(RemoteMode) -> M,
    pub pointer_allowed: bool,
    pub on_pointer: M,
}

#[derive(Debug, Clone)]
pub struct InviteTile<'a, M> {
    pub code: &'a str,
    pub copied: bool,
    pub on_copy: M,
}

/// Turkish possessive for "<name>'in ekranı" with vowel harmony.
pub fn possessive(name: &str) -> String {
    let last_vowel = name.chars().rev().find(|c| "aeıioöuüAEIİOÖUÜ".contains(*c));
    let ends_vowel = name.chars().last().is_some_and(|c| "aeıioöuüAEIİOÖUÜ".contains(c));
    let v = match last_vowel {
        Some('a' | 'ı' | 'A' | 'I') => "ı",
        Some('o' | 'u' | 'O' | 'U') => "u",
        Some('ö' | 'ü' | 'Ö' | 'Ü') => "ü",
        _ => "i",
    };
    let buffer = if ends_vowel { "'n" } else { "'" };
    format!("{name}{buffer}{v}n")
}

fn pill<'a, M: 'a>(content: Element<'a, M>) -> Element<'a, M> {
    container(content).padding([4, 8]).style(theme::tile_label).into()
}

/// Bottom-left name label with optional voice-state icons.
fn name_label<'a, M: 'a>(name: &str, small: bool, muted: bool, deafened: bool) -> Element<'a, M> {
    let size = if small { 12 } else { 14 };
    let mut r = row![text(crate::screens::room::ellipsize(name, 22)).size(size).font(theme::FONT_BOLD)]
        .spacing(6)
        .align_y(alignment::Vertical::Center);
    let isz = if small { 13.0 } else { 16.0 };
    if deafened {
        r = r.push(icon(Icon::HeadphonesOff, isz, theme::DANGER_HOVER));
    } else if muted {
        r = r.push(icon(Icon::MicOff, isz, theme::DANGER_HOVER));
    }
    pill(r.into())
}

/// Lays `body` (centered) with `label` bottom-left and `corner` top-left, all inside a fixed-size tile.
fn frame<'a, M: 'a>(
    w: f32,
    h: f32,
    style: impl Fn(&iced::Theme) -> container::Style + 'a,
    body: Element<'a, M>,
    label: Option<Element<'a, M>>,
    corner: Option<Element<'a, M>>,
) -> Element<'a, M> {
    let margin = if w < COMPACT_W { 6 } else { 10 };
    let mut layers = stack![container(body).center(Length::Fill)];
    if let Some(label) = label {
        layers = layers.push(
            container(label)
                .padding(margin)
                .width(Length::Fill)
                .height(Length::Fill)
                .align_x(alignment::Horizontal::Left)
                .align_y(alignment::Vertical::Bottom),
        );
    }
    if let Some(corner) = corner {
        layers = layers.push(
            container(corner)
                .padding(margin)
                .width(Length::Fill)
                .height(Length::Fill)
                .align_x(alignment::Horizontal::Left)
                .align_y(alignment::Vertical::Top),
        );
    }
    container(layers).width(w).height(h).clip(true).style(style).into()
}

pub fn person<'a, M: 'a>(t: &PersonTile<'a>, w: f32, h: f32) -> Element<'a, M> {
    let small = w < COMPACT_W;
    let tint = theme::avatar_color(chat::color_index(&t.peer.id, 8));
    let corner = (t.live && !small).then(live_badge);
    let body: Element<'a, M> = match t.camera.filter(|s| s.latest().is_some()) {
        // Padding stays fixed at the speaking-border width so the video never resizes when
        // `speaking` flips; the border itself is drawn by theme::tile() on the outer frame.
        Some(sink) => {
            const BW: f32 = 3.0;
            container(video::view_styled(sink, VideoStyle::camera(t.mirror, theme::RADIUS - BW)))
                .padding(BW)
                .width(Length::Fill)
                .height(Length::Fill)
                .into()
        }
        None => {
            let key = t.peer.id.0.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
            const BW: f32 = 3.0;
            container(video::person_backdrop(key, tint, t.speaking, theme::RADIUS - BW))
                .padding(BW)
                .width(Length::Fill)
                .height(Length::Fill)
                .into()
        }
    };
    frame(
        w,
        h,
        theme::tile(t.speaking, tint),
        body,
        Some(name_label(&t.peer.name, small, t.muted, t.deafened)),
        corner,
    )
}

pub fn stream<'a, M: Clone + 'a>(t: &StreamTile<'a, M>, w: f32, h: f32) -> Element<'a, M> {
    let small = w < COMPACT_W;
    let icon_size = (h * 0.24).clamp(26.0, 64.0);
    let mut body = column![].spacing(if t.host.is_some() { 6 } else { 10 }).align_x(alignment::Horizontal::Center);
    if h >= 170.0 && !(t.host.is_some() && h < 330.0) {
        body = body.push(icon(Icon::Monitor, icon_size, theme::TEXT_MUTED));
    }
    match &t.on_watch {
        Some(msg) => {
            body = body.push(
                button(text("Yayını izle").size(if small { 12 } else { 14 }).font(theme::FONT_BOLD))
                    .padding(if small { [5, 12] } else { [8, 20] })
                    .on_press(msg.clone())
                    .style(theme::primary_button),
            );
            if !t.has_audio && h >= 150.0 {
                body = body.push(crate::components::stream_area::silent_hint());
            }
        }
        None => {
            body = body.push(text("Ekranını paylaşıyorsun").size(14).font(theme::FONT_BOLD));
            body = body.push(text(format!("{} izleyici", t.viewers)).size(12).style(theme::muted));
            if let Some(host) = &t.host
                && h >= 150.0
            {
                body = body.push(
                    row![
                        text("Kumanda").size(12).style(theme::muted),
                        streamer::remote_segment(host.mode, host.on_mode, 12),
                    ]
                    .spacing(8)
                    .align_y(alignment::Vertical::Center),
                );
                body = body.push(streamer::pointer_toggle(host.pointer_allowed, host.on_pointer.clone()));
            }
            if let Some(lines) = &t.stats
                && h >= 230.0
            {
                body = body.push(text(lines.join("  |  ")).size(11).font(iced::Font::MONOSPACE).style(theme::muted));
            }
        }
    }
    let label = pill(
        row![icon(Icon::Monitor, 14.0, theme::TEXT), text(format!("{} ekranı", possessive(t.name))).size(13).font(theme::FONT_BOLD)]
            .spacing(6)
            .align_y(alignment::Vertical::Center)
            .into(),
    );
    frame(w, h, theme::stream_tile(true), body.into(), Some(label), Some(live_badge()))
}

pub fn invite<'a, M: Clone + 'a>(t: &InviteTile<'a, M>, w: f32, h: f32) -> Element<'a, M> {
    let small = h < 170.0;
    let (ic, label) = if t.copied { (Icon::Check, "Kopyalandı") } else { (Icon::Copy, "Kodu kopyala") };
    let btn = button(
        row![icon(ic, 15.0, iced::Color::WHITE), text(label).size(13).font(theme::FONT_BOLD)]
            .spacing(8)
            .align_y(alignment::Vertical::Center),
    )
    .padding([8, 16])
    .on_press(t.on_copy.clone())
    .style(theme::primary_button);
    let mut body = column![text("Arkadaşlarını davet et").size(if small { 15 } else { 18 }).font(theme::FONT_BOLD)]
        .spacing(8)
        .align_x(alignment::Horizontal::Center);
    if !small {
        body = body.push(
            text("Oda kodunu kopyala ve arkadaşlarına gönder.")
                .size(13)
                .style(theme::muted)
                .align_x(alignment::Horizontal::Center),
        );
    }
    body = body.push(
        container(text(chat::truncate_code(t.code)).size(12).font(iced::Font::MONOSPACE))
            .padding([5, 10])
            .style(theme::pill),
    );
    body = body.push(btn);
    frame(w, h, theme::invite_tile, body.into(), None, None)
}

#[cfg(test)]
mod tests {
    use super::possessive;

    #[test]
    fn possessive_follows_vowel_harmony() {
        assert_eq!(possessive("Deniz"), "Deniz'in");
        assert_eq!(possessive("Elif"), "Elif'in");
        assert_eq!(possessive("Arda"), "Arda'nın");
        assert_eq!(possessive("Ali"), "Ali'nin");
        assert_eq!(possessive("Mehmet"), "Mehmet'in");
        assert_eq!(possessive("Okan"), "Okan'ın");
        assert_eq!(possessive("Onur"), "Onur'un");
        assert_eq!(possessive("Zeynep"), "Zeynep'in");
        assert_eq!(possessive("Ece"), "Ece'nin");
        assert_eq!(possessive("Özgür"), "Özgür'ün");
        assert_eq!(possessive("Su"), "Su'nun");
    }
}
