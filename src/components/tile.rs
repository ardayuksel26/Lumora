//! Tiles of the participant grid: a person, a screen share, or the
//! "invite your friends" card. Pure views sized by the caller.

use iced::widget::{button, column, container, row, stack, text};
use iced::{Element, Length, alignment};
use lumora_proto::PeerInfo;

use crate::components::{live_badge, speaking_avatar};
use crate::icons::{Icon, icon};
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
}

#[derive(Debug, Clone)]
pub struct StreamTile<'a, M> {
    pub name: &'a str,
    pub has_audio: bool,
    /// `None` = my own stream (nothing to watch).
    pub on_watch: Option<M>,
    pub viewers: u32,
    pub stats: Option<Vec<String>>,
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
    let avatar_size = (h * 0.42).clamp(32.0, 112.0).floor();
    let tint = theme::avatar_color(chat::color_index(&t.peer.id, 8));
    let corner = (t.live && !small).then(live_badge);
    frame(
        w,
        h,
        theme::tile(t.speaking, tint),
        speaking_avatar(t.peer, avatar_size, t.speaking),
        Some(name_label(&t.peer.name, small, t.muted, t.deafened)),
        corner,
    )
}

pub fn stream<'a, M: Clone + 'a>(t: &StreamTile<'a, M>, w: f32, h: f32) -> Element<'a, M> {
    let small = w < COMPACT_W;
    let icon_size = (h * 0.24).clamp(26.0, 64.0);
    let mut body = column![].spacing(10).align_x(alignment::Horizontal::Center);
    if h >= 170.0 {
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
