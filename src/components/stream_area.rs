//! The live-video view with its hover overlay controls. Pure view: callers own
//! the state and pass the messages to emit.

use iced::widget::{Space, button, column, container, mouse_area, responsive, row, slider, stack, text};
use iced::{Element, Length, alignment};

use crate::components::live_badge;
use crate::icons::{Icon, icon};
use crate::theme;
use crate::video::{self, FrameSink};

/// Everything the live-video view needs.
#[derive(Clone)]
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
    responsive(move |size| watching_view(w.clone(), size.width < NARROW)).into()
}

/// Below this width the overlay uses icon buttons and drops the volume slider.
const NARROW: f32 = 620.0;

fn watching_view<'a, M: Clone + 'a>(w: Watching<'a, M>, narrow: bool) -> Element<'a, M> {
    let top: Element<'a, M> = if w.hovered {
        container(
            row![
                live_badge(),
                text(w.name.to_string()).size(14).font(theme::FONT_BOLD).width(Length::Fill).wrapping(iced::widget::text::Wrapping::None),
                volume_control(&w, narrow),
                button(text("i").size(13).font(theme::FONT_BOLD))
                    .padding([6, 11])
                    .on_press(w.on_toggle_stats.clone())
                    .style(theme::secondary_button),
                fullscreen_button(&w, narrow),
                button(text("İzlemeyi bırak").size(13).wrapping(iced::widget::text::Wrapping::None))
                    .padding([6, 12])
                    .on_press(w.on_stop.clone())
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
pub fn silent_hint<'a, M: 'a>() -> Element<'a, M> {
    row![icon(Icon::VolumeX, 14.0, theme::TEXT_MUTED), text("sessiz").size(12).style(theme::muted)]
        .spacing(4)
        .align_y(alignment::Vertical::Center)
        .into()
}

/// Speaker button + volume slider (0-200 %) of the watching overlay.
fn volume_control<'a, M: Clone + 'a>(w: &Watching<'a, M>, narrow: bool) -> Element<'a, M> {
    if !w.has_audio {
        return silent_hint();
    }
    if narrow {
        return button(container(icon(w.icon, 18.0, theme::TEXT)).center(Length::Fill))
            .width(30)
            .height(30)
            .padding(0)
            .on_press(w.on_mute_toggle.clone())
            .style(theme::icon_button(w.volume <= 0.0))
            .into();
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

/// "Tam ekran" text button, or a compact icon button when narrow.
fn fullscreen_button<'a, M: Clone + 'a>(w: &Watching<'a, M>, narrow: bool) -> Element<'a, M> {
    if narrow {
        let ic = if w.fullscreen { Icon::Minimize } else { Icon::Maximize };
        return button(container(icon(ic, 16.0, theme::TEXT)).center(Length::Fill))
            .width(30)
            .height(30)
            .padding(0)
            .on_press(w.on_toggle_fullscreen.clone())
            .style(theme::secondary_button)
            .into();
    }
    button(text(if w.fullscreen { "Tam ekrandan çık" } else { "Tam ekran" }).size(13))
        .padding([6, 12])
        .on_press(w.on_toggle_fullscreen.clone())
        .style(theme::secondary_button)
        .into()
}
