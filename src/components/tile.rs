//! Tiles of the participant grid: a person, a screen share, or the
//! "invite your friends" card. Pure views sized by the caller.

use iced::widget::{button, column, container, mouse_area, row, stack, text, tooltip};
use iced::{Element, Length, alignment, mouse};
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

/// A stream I watch, shown in the multi view (split cell or thumbnail).
#[derive(Debug, Clone)]
pub struct WatchedTile<'a, M> {
    pub sink: &'a FrameSink,
    pub name: &'a str,
    pub has_audio: bool,
    /// This is the enlarged stream (only possible in the thumbnail strip's sibling view).
    pub focused: bool,
    /// Click on the video / the enlarge button.
    pub on_focus: M,
    /// "İzlemeyi bırak": stops this stream only.
    pub on_close: M,
}

#[derive(Debug, Clone)]
pub struct HostControls<M> {
    pub mode: RemoteMode,
    pub on_mode: fn(RemoteMode) -> M,
    pub pointer_allowed: bool,
    pub on_pointer: M,
}

#[derive(Debug, Clone)]
pub struct InviteTile<M> {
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
    let mut r = row![text(crate::screens::room::ellipsize(name, 22)).size(size).font(theme::FONT_SEMIBOLD)]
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
            const BW: f32 = theme::SPEAKING_W;
            container(video::view_styled(sink, VideoStyle::camera(t.mirror, theme::RADIUS - BW)))
                .padding(BW)
                .width(Length::Fill)
                .height(Length::Fill)
                .into()
        }
        None => {
            let key = t.peer.id.0.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
            const BW: f32 = theme::SPEAKING_W;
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
                button(text("Yayını izle").size(if small { theme::SMALL } else { theme::BODY }).font(theme::FONT_MEDIUM))
                    .padding(if small { [5, 12] } else { [8, 20] })
                    .on_press(msg.clone())
                    .style(theme::primary_button),
            );
            if !t.has_audio && h >= 150.0 {
                body = body.push(crate::components::stream_area::silent_hint());
            }
        }
        None => {
            body = body.push(text("Ekranını paylaşıyorsun").size(theme::BODY).font(theme::FONT_SEMIBOLD));
            body = body.push(text(format!("{} izleyici", t.viewers)).size(theme::SMALL).style(theme::muted));
            if let Some(host) = &t.host
                && h >= 150.0
            {
                body = body.push(
                    row![
                        text("Kumanda").size(theme::SMALL).style(theme::muted),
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
                body = body.push(text(lines.join("  |  ")).size(theme::CAPTION).font(iced::Font::MONOSPACE).style(theme::muted));
            }
        }
    }
    let label = pill(
        row![icon(Icon::Monitor, 14.0, theme::TEXT), text(format!("{} ekranı", possessive(t.name))).size(theme::BODY).font(theme::FONT_SEMIBOLD)]
            .spacing(6)
            .align_y(alignment::Vertical::Center)
            .into(),
    );
    frame(w, h, theme::stream_tile(true), body.into(), Some(label), Some(live_badge()))
}

/// Small icon button over a watched tile (`danger` = red).
fn corner_button<'a, M: Clone + 'a>(ic: Icon, danger: bool, label: &'static str, msg: M, size: f32) -> Element<'a, M> {
    let color = if danger { theme::DANGER_HOVER } else { theme::TEXT };
    tooltip(
        button(container(icon(ic, size * 0.58, color)).center(Length::Fill))
            .width(size)
            .height(size)
            .padding(0)
            .on_press(msg)
            .style(theme::bar_button(false, danger)),
        container(text(label).size(theme::SMALL)).padding([4, 8]).style(theme::tooltip),
        tooltip::Position::Bottom,
    )
    .gap(6)
    .into()
}

/// Live video of a watched stream with the streamer's name bottom-left and the
/// enlarge / "İzlemeyi bırak" buttons top-right. Clicking the video enlarges it (or returns to
/// the split view when it already is the enlarged one). `compact` = thumbnail look.
pub fn watched<'a, M: Clone + 'a>(t: &WatchedTile<'a, M>, w: Length, h: Length, compact: bool) -> Element<'a, M> {
    let margin = if compact { 5 } else { 10 };
    let video = mouse_area(
        container(video::view_styled(t.sink, VideoStyle::fit())).width(Length::Fill).height(Length::Fill).style(theme::video_bg),
    )
    .on_press(t.on_focus.clone())
    .interaction(mouse::Interaction::Pointer);

    let mut label = row![text(crate::screens::room::ellipsize(t.name, 22)).size(if compact { theme::SMALL } else { theme::BODY }).font(theme::FONT_SEMIBOLD)]
        .spacing(6)
        .align_y(alignment::Vertical::Center);
    if !t.has_audio {
        label = label.push(icon(Icon::VolumeX, if compact { 13.0 } else { 15.0 }, theme::TEXT_MUTED));
    }
    let (focus_icon, focus_tip) =
        if t.focused { (Icon::Minimize, "Bölünmüş görünüme dön") } else { (Icon::Maximize, "Büyüt") };
    let size = if compact { 24.0 } else { 30.0 };
    let buttons = container(
        row![
            corner_button(focus_icon, false, focus_tip, t.on_focus.clone(), size),
            corner_button(Icon::LogOut, true, "İzlemeyi bırak", t.on_close.clone(), size),
        ]
        .spacing(2),
    )
    .padding(2)
    .style(theme::overlay_bar);

    let layers = stack![
        video,
        container(buttons).padding(margin).width(Length::Fill).height(Length::Fill).align_x(alignment::Horizontal::Right).align_y(alignment::Vertical::Top),
        container(pill(label.into()))
            .padding(margin)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(alignment::Horizontal::Left)
            .align_y(alignment::Vertical::Bottom),
    ];
    container(layers).width(w).height(h).clip(true).into()
}

/// "Bölünmüş görünüme dön" button floating over the enlarged stream.
pub fn back_to_split<'a, M: Clone + 'a>(msg: M) -> Element<'a, M> {
    container(corner_button(Icon::Minimize, false, "Bölünmüş görünüme dön", msg, 30.0))
        .padding(2)
        .style(theme::overlay_bar)
        .into()
}

/// The lone host's second tile: what to do next, without shouting.
pub fn invite<'a, M: Clone + 'a>(t: &InviteTile<M>, w: f32, h: f32) -> Element<'a, M> {
    let small = h < 190.0;
    let (ic, label) = if t.copied { (Icon::Check, "Kopyalandı") } else { (Icon::Copy, "Kodu kopyala") };
    let btn = button(
        row![icon(ic, 16.0, theme::TEXT), text(label).size(theme::BODY).font(theme::FONT_MEDIUM)]
            .spacing(8)
            .align_y(alignment::Vertical::Center),
    )
    .padding([7, 14])
    .on_press(t.on_copy.clone())
    .style(theme::secondary_button);
    let mut body = column![].spacing(8).align_x(alignment::Horizontal::Center);
    if !small {
        body = body.push(icon(Icon::UserPlus, 28.0, theme::TEXT_FAINT));
    }
    body = body.push(text("Arkadaşlarını davet et").size(if small { theme::BODY } else { theme::TITLE }).font(theme::FONT_SEMIBOLD));
    if !small && w >= 300.0 {
        body = body.push(text("Oda kodunu gönder, arkadaşların katılsın.").size(theme::BODY).style(theme::muted));
    }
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
