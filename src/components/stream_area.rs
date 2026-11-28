//! The large center stream surface and its states (placeholder, available
//! streams, "you are sharing", live video). Pure views: callers own the state
//! and pass the messages to emit.

use iced::widget::{Space, button, column, container, mouse_area, responsive, row, slider, stack, text};
use iced::{Element, Length, Size, alignment};

use crate::components::live_badge;
use crate::icons::{Icon, icon};
use crate::theme;
use crate::video::{self, FrameSink};

const ASPECT: f32 = 16.0 / 9.0;

/// Largest 16:9 size that fits in `available`.
fn fit_16_9(available: Size) -> Size {
    let w = available.width.min(available.height * ASPECT).max(0.0);
    Size::new(w, w / ASPECT)
}

/// Centers `content` in a 16:9 stage that fits the available area.
fn stage<'a, M: 'a>(content: impl Fn() -> Element<'a, M> + 'a) -> Element<'a, M> {
    responsive(move |available| {
        let size = fit_16_9(available);
        container(container(content()).center(Length::Fill).width(size.width).height(size.height).style(theme::stage))
            .center(Length::Fill)
            .into()
    })
    .into()
}

/// Nobody is streaming.
pub fn idle<'a, M: Clone + 'a>(on_share: M) -> Element<'a, M> {
    stage(move || {
        column![
            text("Henüz kimse yayın yapmıyor").size(20).font(theme::FONT_BOLD),
            text("Biri ekranını paylaştığında yayın burada görünecek.").size(14).style(theme::muted),
            button(text("Ekran paylaş").size(14)).padding([10, 20]).on_press(on_share.clone()).style(theme::primary_button),
        ]
        .spacing(12)
        .align_x(alignment::Horizontal::Center)
        .into()
    })
}

/// One streamer the user can start watching.
pub struct Streamer<'a, M> {
    pub name: &'a str,
    pub title: &'a str,
    /// `false` = the stream has no audio ("sessiz" hint).
    pub has_audio: bool,
    pub on_watch: M,
}

/// Someone is streaming and we are not watching: one card per streamer.
pub fn available<'a, M: Clone + 'a>(streamers: Vec<Streamer<'a, M>>) -> Element<'a, M> {
    stage(move || {
        let mut list = column![].spacing(12).align_x(alignment::Horizontal::Center);
        for s in &streamers {
            let mut subtitle = row![text(s.title).size(13).style(theme::muted)]
                .spacing(8)
                .align_y(alignment::Vertical::Center);
            if !s.has_audio {
                subtitle = subtitle.push(silent_hint());
            }
            let card = container(
                row![
                    column![
                        text(format!("{} ekranını paylaşıyor", s.name)).size(18).font(theme::FONT_BOLD),
                        subtitle,
                    ]
                    .spacing(4),
                    Space::new().width(24),
                    button(text("İzle").size(14))
                        .padding([10, 28])
                        .on_press(s.on_watch.clone())
                        .style(theme::primary_button),
                ]
                .spacing(12)
                .align_y(alignment::Vertical::Center),
            )
            .padding(18)
            .style(theme::card);
            list = list.push(card);
        }
        list.into()
    })
}

/// We are streaming and not watching anyone.
pub fn sharing<'a, M: Clone + 'a>(on_stop: M, stats: Option<Vec<String>>) -> Element<'a, M> {
    stage(move || {
        let mut col = column![
            container(text("CANLI").size(12).font(theme::FONT_BOLD)).padding([3, 10]).style(theme::live_badge),
            text("Ekranını paylaşıyorsun").size(20).font(theme::FONT_BOLD),
            text("Yayınını sadece izleyenler görür; kendi yayınını burada önizlemiyoruz.")
                .size(13)
                .style(theme::muted),
            button(text("Paylaşımı durdur").size(14))
                .padding([10, 20])
                .on_press(on_stop.clone())
                .style(theme::danger_button),
        ]
        .spacing(10)
        .align_x(alignment::Horizontal::Center);
        if let Some(lines) = &stats {
            col = col.push(text(lines.join("   |   ")).size(12).font(iced::Font::MONOSPACE).style(theme::muted));
        }
        col.into()
    })
}

/// Everything the live-video view needs.
pub struct Watching<'a, M> {
    pub sink: &'a FrameSink,
    pub name: &'a str,
    pub hovered: bool,
    pub fullscreen: bool,
    /// Stream gain 0.0..=2.0.
    pub volume: f32,
    /// `false` = the stream has no audio; the slider is replaced by a hint.
    pub has_audio: bool,
    pub icon: Icon,
    /// Receives the slider value in percent (0..=200).
    pub on_volume: fn(f32) -> M,
    pub on_volume_release: M,
    pub on_mute_toggle: M,
    /// `Some(lines)` while the stats overlay is on.
    pub stats: Option<Vec<String>>,
    pub on_enter: M,
    pub on_exit: M,
    pub on_toggle_fullscreen: M,
    pub on_toggle_stats: M,
    pub on_stop: M,
}

/// Live video filling the area; controls fade in on hover.
pub fn watching<'a, M: Clone + 'a>(w: Watching<'a, M>) -> Element<'a, M> {
    let top: Element<'a, M> = if w.hovered {
        container(
            row![
                live_badge(),
                text(w.name).size(14).font(theme::FONT_BOLD).width(Length::Fill).wrapping(iced::widget::text::Wrapping::None),
                volume_control(&w),
                button(text("i").size(13).font(theme::FONT_BOLD))
                    .padding([6, 11])
                    .on_press(w.on_toggle_stats)
                    .style(theme::secondary_button),
                button(text(if w.fullscreen { "Tam ekrandan çık" } else { "Tam ekran" }).size(13))
                    .padding([6, 12])
                    .on_press(w.on_toggle_fullscreen.clone())
                    .style(theme::secondary_button),
                button(text("İzlemeyi bırak").size(13).wrapping(iced::widget::text::Wrapping::None))
                    .padding([6, 12])
                    .on_press(w.on_stop)
                    .style(theme::danger_button),
            ]
            .spacing(10)
            .align_y(alignment::Vertical::Center),
        )
        .padding([8, 12])
        .width(Length::Fill)
        .style(theme::overlay_bar)
        .into()
    } else {
        Space::new().into()
    };

    let bottom: Element<'a, M> = match w.stats {
        Some(lines) => {
            let mut col = column![].spacing(2);
            for l in lines {
                col = col.push(text(l).size(12).font(iced::Font::MONOSPACE));
            }
            container(col).padding([8, 12]).style(theme::overlay_bar).into()
        }
        None => Space::new().into(),
    };

    let overlay = container(
        column![top, Space::new().height(Length::Fill), bottom]
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(alignment::Horizontal::Left),
    )
    .padding(12)
    .width(Length::Fill)
    .height(Length::Fill);

    let surface = container(stack![video::view(w.sink), overlay])
        .width(Length::Fill)
        .height(Length::Fill)
        .style(theme::video_bg);

    mouse_area(surface)
        .on_enter(w.on_enter)
        .on_exit(w.on_exit)
        .on_double_click(w.on_toggle_fullscreen)
        .into()
}

/// Small "sessiz" tag: speaker-off icon + label.
fn silent_hint<'a, M: 'a>() -> Element<'a, M> {
    row![icon(Icon::VolumeX, 14.0, theme::TEXT_MUTED), text("sessiz").size(12).style(theme::muted)]
        .spacing(4)
        .align_y(alignment::Vertical::Center)
        .into()
}

/// Speaker button + volume slider (0-200 %) of the watching overlay.
fn volume_control<'a, M: Clone + 'a>(w: &Watching<'a, M>) -> Element<'a, M> {
    if !w.has_audio {
        return silent_hint();
    }
    let pct = crate::voice::gain_to_pct(w.volume);
    let on_volume = w.on_volume;
    row![
        button(container(icon(w.icon, 18.0, theme::TEXT)).center(Length::Fill))
            .width(30)
            .height(30)
            .padding(0)
            .on_press(w.on_mute_toggle.clone())
            .style(theme::icon_button(w.volume <= 0.0)),
        slider(0.0..=200.0, pct, on_volume)
            .step(1.0_f32)
            .shift_step(10.0_f32)
            .width(84)
            .on_release(w.on_volume_release.clone())
            .style(theme::slider_style),
    ]
    .spacing(6)
    .align_y(alignment::Vertical::Center)
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fits_within_bounds() {
        let s = fit_16_9(Size::new(1600.0, 400.0));
        assert!((s.height - 400.0).abs() < 0.01 && s.width <= 1600.0);
        let s = fit_16_9(Size::new(800.0, 900.0));
        assert!((s.width - 800.0).abs() < 0.01 && s.height < 900.0);
    }
}
