//! The live-video view with its hover overlay controls. Pure view: callers own
//! the state and pass the messages to emit.

use iced::widget::{Space, button, column, container, mouse_area, responsive, row, slider, stack, text, tooltip};
use iced::{Element, Length, Size, alignment, mouse};
use lumora_proto::RemoteAction;

use crate::components::live_badge;
use crate::components::party::{self, PointerView};
use crate::icons::{Icon, icon};
use crate::theme;
use crate::video::{self, AMBIENT_INSET, FrameSink, VideoStyle};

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
    // --- watch party ---
    /// Video size in pixels, for mapping pointers (letterbox aware).
    pub video: (f32, f32),
    /// Ambiyans modu: glow around the video.
    pub ambient: bool,
    /// "İşaretçi" mode: a plain click sends a laser pointer.
    pub pointer_mode: bool,
    /// The streamer allowed remote control.
    pub remote: bool,
    pub marks: Vec<PointerView>,
    /// Index into `watchparty::REACTIONS`.
    pub on_reaction: fn(usize) -> M,
    pub on_toggle_pointer: M,
    pub on_toggle_ambient: M,
    pub on_remote: fn(RemoteAction) -> M,
    /// Cursor position in normalized video coordinates (`None` = outside the video).
    pub on_cursor: fn(Option<(f32, f32)>) -> M,
    pub on_video_press: M,
}

/// Live video filling the area; controls fade in on hover.
pub fn watching<'a, M: Clone + 'a>(w: Watching<'a, M>) -> Element<'a, M> {
    responsive(move |size| watching_view(w.clone(), size)).into()
}

/// Below this width the overlay uses icon buttons and drops the volume slider.
const NARROW: f32 = 620.0;

fn tip<'a, M: 'a>(content: impl Into<Element<'a, M>>, label: &'static str) -> Element<'a, M> {
    tooltip(content, container(text(label).size(12)).padding([4, 8]).style(theme::pill), tooltip::Position::Top)
        .gap(6)
        .into()
}

fn tool_button<'a, M: Clone + 'a>(ic: Icon, on: bool, label: &'static str, msg: M) -> Element<'a, M> {
    let color = if on { theme::ACCENT_HOVER } else { theme::TEXT };
    tip(
        button(container(icon(ic, 18.0, color)).center(Length::Fill))
            .width(32)
            .height(32)
            .padding(0)
            .on_press(msg)
            .style(theme::toggle_icon_button(on)),
        label,
    )
}

fn bar<'a, M: 'a>(content: impl Into<Element<'a, M>>) -> Element<'a, M> {
    container(content).padding(4).style(theme::overlay_bar).into()
}

/// Bottom toolbar: remote control, reactions, pointer + ambient toggles.
fn toolbar<'a, M: Clone + 'a>(w: &Watching<'a, M>, narrow: bool) -> Element<'a, M> {
    let mut left = row![].spacing(8).align_y(alignment::Vertical::Center);
    if w.remote {
        left = left.push(bar(
            row![
                tool_button(Icon::Rewind, false, "10 sn geri", (w.on_remote)(RemoteAction::SeekBack)),
                tool_button(Icon::Play, false, "Oynat / durdur (Boşluk)", (w.on_remote)(RemoteAction::PlayPause)),
                tool_button(Icon::FastForward, false, "10 sn ileri", (w.on_remote)(RemoteAction::SeekForward)),
            ]
            .spacing(2),
        ));
    }
    left = left.push(bar(
        row![
            tool_button(Icon::Crosshair, w.pointer_mode, "İşaretçi (Alt + tık)", w.on_toggle_pointer.clone()),
            tool_button(Icon::Sparkles, w.ambient, "Ambiyans modu", w.on_toggle_ambient.clone()),
        ]
        .spacing(2),
    ));
    let emojis = bar(party::emoji_row(w.on_reaction, 20.0));
    let rows: Element<'a, M> = if narrow {
        column![left, emojis].spacing(8).align_x(alignment::Horizontal::Center).into()
    } else {
        left.push(emojis).into()
    };
    container(rows).center_x(Length::Fill).into()
}

fn watching_view<'a, M: Clone + 'a>(w: Watching<'a, M>, size: Size) -> Element<'a, M> {
    let narrow = size.width < NARROW;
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

    let tools: Element<'a, M> = if w.hovered { toolbar(&w, narrow) } else { Space::new().into() };

    let stats: Element<'a, M> = match &w.stats {
        Some(lines) => {
            let mut col = column![].spacing(2);
            for l in lines {
                col = col.push(text(l.clone()).size(12).font(iced::Font::MONOSPACE));
            }
            container(col).padding([8, 12]).style(theme::overlay_bar).into()
        }
        None => Space::new().into(),
    };

    let overlay = container(
        column![top, Space::new().height(Length::Fill), tools, Space::new().height(8), stats]
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(alignment::Horizontal::Left),
    )
    .padding(12)
    .width(Length::Fill)
    .height(Length::Fill);

    let (style, inset) =
        if w.ambient { (VideoStyle::ambient(), AMBIENT_INSET) } else { (VideoStyle::fit(), 0.0) };
    let pointers = party::pointers(&w.marks, size, w.video, inset);
    let surface = container(stack![video::view_styled(w.sink, style), pointers, overlay])
        .width(Length::Fill)
        .height(Length::Fill)
        .style(theme::video_bg);

    let (on_cursor, video_dims) = (w.on_cursor, w.video);
    mouse_area(surface)
        .on_enter(w.on_enter)
        .on_exit(w.on_exit)
        .on_move(move |p| on_cursor(video::widget_to_video((p.x, p.y), (size.width, size.height), video_dims, inset)))
        .on_press(w.on_video_press)
        .on_double_click(w.on_toggle_fullscreen)
        .interaction(if w.pointer_mode { mouse::Interaction::Crosshair } else { mouse::Interaction::None })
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
