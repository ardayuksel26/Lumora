//! The live-video view with its hover overlay controls. Pure view: callers own
//! the state and pass the messages to emit.

use iced::widget::{Space, button, column, container, mouse_area, responsive, row, slider, stack, text, tooltip};
use iced::{Element, Length, Size, alignment, mouse};
use lumora_proto::{MouseButton, RemoteAction};

use crate::components::live_badge;
use crate::components::tile::possessive;
use crate::components::party::{self, PointerView};
use crate::icons::{Icon, icon};
use crate::theme;
use crate::video::{self, AMBIENT_INSET, FrameSink, VideoStyle};

/// How the viewer can use remote control of this stream.
#[derive(Clone)]
pub enum RemoteUi<M> {
    /// Not offered (and nothing to ask for).
    Hidden,
    /// Allowed (everyone, or I was granted): the media keys are shown.
    Controls,
    /// Not allowed yet: "Kontrol iste" button sending this message.
    Request(M),
    /// Request sent, waiting for the streamer.
    Pending,
}

/// How the viewer can use full control (mouse + keyboard) of this stream.
#[derive(Clone)]
pub enum FullUi<M> {
    /// Not offered.
    Hidden,
    /// "Tam kontrol iste" button sending this message.
    Request(M),
    /// Request sent, waiting for the streamer.
    Pending,
    /// Granted: the "Kontrol modu" toggle (`on` = currently on).
    Granted { on: bool },
}

/// Everything the live-video view needs.
#[derive(Clone)]
pub struct Watching<'a, M> {
    pub sink: &'a FrameSink,
    pub name: &'a str,
    /// The bottom control bar is shown (pointer moved recently / rests on it).
    pub bar_visible: bool,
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
    /// The pointer entered / left the control bar (keeps it open).
    pub on_bar_enter: M,
    pub on_bar_exit: M,
    pub on_toggle_fullscreen: M,
    pub on_toggle_stats: M,
    pub on_stop: M,
    // --- chat ---
    pub chat_open: bool,
    pub unread: u32,
    pub on_toggle_chat: M,
    /// Space reserved at the right edge (fullscreen chat overlay) so the bar stays reachable.
    pub inset_right: f32,
    // --- watch party ---
    /// Video size in pixels, for mapping pointers (letterbox aware).
    pub video: (f32, f32),
    /// Ambiyans modu: glow around the video.
    pub ambient: bool,
    /// The reaction popover is open (inline bar).
    pub reactions_open: bool,
    pub on_toggle_reactions: M,
    /// "İşaretçi" mode: a plain click sends a laser pointer.
    pub pointer_mode: bool,
    /// The streamer allows laser pointers on this stream.
    pub pointer_allowed: bool,
    pub remote: RemoteUi<M>,
    pub marks: Vec<PointerView>,
    /// Index into `watchparty::REACTIONS`.
    pub on_reaction: fn(usize) -> M,
    pub on_toggle_pointer: M,
    pub on_toggle_ambient: M,
    pub on_remote: fn(RemoteAction) -> M,
    /// Cursor position in normalized video coordinates (`None` = outside the video).
    pub on_cursor: fn(Option<(f32, f32)>) -> M,
    pub on_video_press: M,
    // --- full control ---
    pub full: FullUi<M>,
    /// `Some(connected)` while "Kontrol modu" is on: the bar is hidden and the mouse is
    /// forwarded to the streamer instead of acting as laser pointer / fullscreen toggle.
    pub control: Option<bool>,
    /// Seconds left while Esc is held in control mode (countdown shown in the banner).
    pub control_esc: Option<u32>,
    pub on_toggle_control: M,
    pub on_control_button: fn(MouseButton, bool) -> M,
    pub on_control_scroll: fn(mouse::ScrollDelta) -> M,
}

impl<M> Watching<'_, M> {
    /// Anything about remote control to show.
    pub(crate) fn has_remote(&self) -> bool {
        !matches!(self.remote, RemoteUi::Hidden) || !matches!(self.full, FullUi::Hidden)
    }
}

/// "Deniz'in yayını".
pub fn stream_title(name: &str) -> String {
    format!("{} yayını", possessive(name))
}

/// Widths of [`volume_control`] outside the narrow layout, and of the "sessiz" tag.
pub(crate) struct VolumeWidths {
    pub full: f32,
    pub silent: f32,
}
pub(crate) const VOLUME_W: VolumeWidths = VolumeWidths { full: 122.0, silent: 72.0 };

/// Live video filling the area; the control bar fades in while the pointer moves.
pub fn watching<'a, M: Clone + 'a>(w: Watching<'a, M>) -> Element<'a, M> {
    responsive(move |size| watching_view(w.clone(), size)).into()
}

/// Below this width the overlay drops the volume slider and wraps the tools.
const NARROW: f32 = 620.0;
/// Below this free width the reactions get their own row in the fullscreen overlay.
const TOOLBAR_NARROW: f32 = 720.0;

pub(crate) fn tip<'a, M: 'a>(content: impl Into<Element<'a, M>>, label: &'static str) -> Element<'a, M> {
    tooltip(content, container(text(label).size(theme::SMALL)).padding([4, 8]).style(theme::tooltip), tooltip::Position::Top)
        .gap(8)
        .into()
}

/// 32x32 icon button of the control bar; `on` = neutral fill, `danger` = red.
pub(crate) fn bar_icon<'a, M: Clone + 'a>(ic: Icon, on: bool, danger: bool, label: &'static str, msg: M) -> Element<'a, M> {
    let color = if danger {
        theme::DANGER_HOVER
    } else {
        theme::TEXT
    };
    tip(
        button(container(icon(ic, 18.0, color)).center(Length::Fill))
            .width(32)
            .height(32)
            .padding(0)
            .on_press(msg)
            .style(theme::bar_button(on, danger)),
        label,
    )
}

pub(crate) fn group<'a, M: 'a>(content: impl Into<Element<'a, M>>) -> Element<'a, M> {
    container(content).padding(3).style(theme::overlay_bar).into()
}

/// Text button (icon + optional label); `msg = None` renders the disabled "waiting" look.
fn pill_button<'a, M: Clone + 'a>(ic: Icon, label: &'static str, labels: bool, on: bool, msg: Option<M>) -> Element<'a, M> {
    let color = if msg.is_some() { theme::TEXT } else { theme::TEXT_MUTED };
    let mut content = row![icon(ic, 16.0, color)].spacing(6).align_y(alignment::Vertical::Center);
    if labels {
        content = content.push(text(label).size(theme::SMALL).font(theme::FONT_MEDIUM));
    }
    button(container(content).center_y(Length::Fill))
        .height(32)
        .padding([0, if labels { 10 } else { 8 }])
        .on_press_maybe(msg)
        .style(theme::bar_pill_button(on))
        .into()
}

/// Remote-control items (media keys / "Kontrol iste" / "Tam kontrol iste" / "Kontrol modu")
/// pushed onto `left`. `labels = false` shows icon-only pills (narrow inline bar); the
/// tooltips keep the full explanation.
pub(crate) fn remote_items<'a, M: Clone + 'a>(
    w: &Watching<'a, M>,
    mut left: iced::widget::Row<'a, M>,
    labels: bool,
) -> iced::widget::Row<'a, M> {
    match &w.remote {
        RemoteUi::Controls => {
            left = left.push(
                row![
                    bar_icon(Icon::Rewind, false, false, "10 sn geri", (w.on_remote)(RemoteAction::SeekBack)),
                    bar_icon(Icon::Play, false, false, "Oynat / durdur (Boşluk)", (w.on_remote)(RemoteAction::PlayPause)),
                    bar_icon(Icon::FastForward, false, false, "10 sn ileri", (w.on_remote)(RemoteAction::SeekForward)),
                ]
                .spacing(2),
            );
        }
        RemoteUi::Request(msg) => {
            left = left.push(tip(
                pill_button(Icon::Gamepad, "Kontrol iste", labels, false, Some(msg.clone())),
                "Yayıncıdan uzaktan kontrol izni iste",
            ));
        }
        RemoteUi::Pending => {
            left = left.push(tip(pill_button(Icon::Clock, "İstek gönderildi…", labels, false, None), "Yayıncının yanıtı bekleniyor"));
        }
        RemoteUi::Hidden => {}
    }
    match &w.full {
        FullUi::Request(msg) => {
            left = left.push(tip(
                pill_button(Icon::Monitor, "Tam kontrol iste", labels, false, Some(msg.clone())),
                "Yayıncının bilgisayarını fare ve klavyeyle kontrol etmek için izin iste",
            ));
        }
        FullUi::Pending => {
            left = left.push(tip(
                pill_button(Icon::Clock, "Tam kontrol isteği gönderildi…", labels, false, None),
                "Yayıncının yanıtı bekleniyor",
            ));
        }
        FullUi::Granted { on } => {
            left = left.push(tip(
                pill_button(Icon::Monitor, "Kontrol modu", labels, *on, Some(w.on_toggle_control.clone())),
                "Fare ve klavyeni yayıncının bilgisayarına yönlendir (çıkış: Esc'yi 5 sn basılı tut)",
            ));
        }
        FullUi::Hidden => {}
    }
    left
}

/// Tools row: remote control, pointer + ambient toggles, reactions.
fn toolbar<'a, M: Clone + 'a>(w: &Watching<'a, M>, narrow: bool) -> Element<'a, M> {
    let mut left = remote_items(w, row![].spacing(8).align_y(alignment::Vertical::Center), true);
    let mut toggles = row![].spacing(2);
    if w.pointer_allowed {
        toggles = toggles.push(bar_icon(
            Icon::Crosshair,
            w.pointer_mode,
            false,
            "İşaretçi (Alt + tık)",
            w.on_toggle_pointer.clone(),
        ));
    }
    toggles = toggles.push(bar_icon(Icon::Sparkles, w.ambient, false, "Ambiyans modu", w.on_toggle_ambient.clone()));
    left = left.push(group(toggles));
    let emojis = group(party::emoji_row(w.on_reaction, 20.0));
    let rows: Element<'a, M> = if narrow {
        column![left, emojis].spacing(8).align_x(alignment::Horizontal::Center).into()
    } else {
        left.push(emojis).into()
    };
    container(rows).center_x(Length::Fill).into()
}

/// Bottom row: who + volume + info / chat / fullscreen / stop.
fn controls<'a, M: Clone + 'a>(w: &Watching<'a, M>, narrow: bool) -> Element<'a, M> {
    let chat = {
        let btn = bar_icon(
            Icon::MessageSquare,
            w.chat_open,
            false,
            if w.chat_open { "Sohbeti gizle" } else { "Sohbeti göster" },
            w.on_toggle_chat.clone(),
        );
        if w.unread > 0 && !w.chat_open {
            stack![btn, container(crate::components::unread_badge(w.unread)).align_right(Length::Fill).align_top(Length::Fill)]
                .width(32)
                .height(32)
                .into()
        } else {
            btn
        }
    };
    let (fs_icon, fs_tip) =
        if w.fullscreen { (Icon::Minimize, "Tam ekrandan çık (F)") } else { (Icon::Maximize, "Tam ekran (F)") };
    row![
        live_badge(),
        text(stream_title(w.name))
            .size(theme::BODY)
            .font(theme::FONT_SEMIBOLD)
            .width(Length::Fill)
            .wrapping(iced::widget::text::Wrapping::None),
        volume_control(w, narrow),
        bar_icon(Icon::Info, w.stats.is_some(), false, "İstatistikler (Ctrl+Shift+S)", w.on_toggle_stats.clone()),
        chat,
        bar_icon(fs_icon, false, false, fs_tip, w.on_toggle_fullscreen.clone()),
        bar_icon(Icon::LogOut, false, true, "İzlemeyi bırak", w.on_stop.clone()),
    ]
    .spacing(8)
    .align_y(alignment::Vertical::Center)
    .into()
}

fn watching_view<'a, M: Clone + 'a>(w: Watching<'a, M>, size: Size) -> Element<'a, M> {
    let narrow = size.width < NARROW;

    // The hover bar only exists in fullscreen; the normal view has the inline bar (`stream_bar`).
    let bottom: Element<'a, M> = if w.fullscreen && w.bar_visible && w.control.is_none() {
        let bar = container(column![toolbar(&w, size.width - w.inset_right < TOOLBAR_NARROW), controls(&w, narrow)].spacing(10))
            .padding(iced::Padding { top: 36.0, right: 14.0 + w.inset_right, bottom: 12.0, left: 14.0 })
            .width(Length::Fill)
            .style(theme::bar_gradient);
        mouse_area(bar).on_enter(w.on_bar_enter.clone()).on_exit(w.on_bar_exit.clone()).into()
    } else {
        Space::new().into()
    };

    let stats: Element<'a, M> = match &w.stats {
        Some(lines) => stats_table(lines),
        None => Space::new().into(),
    };

    // Separate layers: a tall stats box must never push the bar out of a short video.
    let stats = container(stats).padding(12).width(Length::Fill).height(Length::Fill);
    let bottom = container(bottom).width(Length::Fill).height(Length::Fill).align_y(alignment::Vertical::Bottom);

    let (style, inset) =
        if w.ambient { (VideoStyle::ambient(), AMBIENT_INSET) } else { (VideoStyle::fit(), 0.0) };
    let pointers = party::pointers(&w.marks, size, w.video, inset);
    let control_pill: Element<'a, M> = match w.control {
        Some(connected) => {
            let label = if let Some(n) = w.control_esc {
                format!("Çıkmak için Esc'yi basılı tut… {n}")
            } else if connected {
                "Kontrol modu açık. Çıkmak için Esc'yi 5 sn basılı tut".to_string()
            } else {
                "Kontrol bağlantısı kuruluyor…".to_string()
            };
            container(
                container(
                    row![
                        icon(Icon::Crosshair, 15.0, theme::ACCENT_HOVER),
                        text(label).size(theme::BODY).font(theme::FONT_SEMIBOLD),
                        button(text("Çık").size(theme::SMALL).font(theme::FONT_MEDIUM))
                            .padding([3, 10])
                            .on_press(w.on_toggle_control.clone())
                            .style(theme::stop_button),
                    ]
                    .spacing(10)
                    .align_y(alignment::Vertical::Center),
                )
                .padding([6, 12])
                .style(theme::overlay_bar),
            )
            .width(Length::Fill)
            .height(Length::Fill)
            .padding(10)
            .align_x(alignment::Horizontal::Center)
            .align_y(alignment::Vertical::Top)
            .into()
        }
        None => Space::new().into(),
    };
    let surface = container(stack![video::view_styled(w.sink, style), pointers, stats, bottom, control_pill])
        .width(Length::Fill)
        .height(Length::Fill)
        .style(theme::video_bg);

    let (on_cursor, video_dims) = (w.on_cursor, w.video);
    let area = mouse_area(surface)
        .on_enter(w.on_enter)
        .on_exit(w.on_exit)
        .on_move(move |p| on_cursor(video::widget_to_video((p.x, p.y), (size.width, size.height), video_dims, inset)));
    if w.control.is_some() {
        // Control mode: every mouse event goes to the streamer's computer.
        let btn = w.on_control_button;
        return area
            .on_press(btn(MouseButton::Left, true))
            .on_release(btn(MouseButton::Left, false))
            .on_right_press(btn(MouseButton::Right, true))
            .on_right_release(btn(MouseButton::Right, false))
            .on_middle_press(btn(MouseButton::Middle, true))
            .on_middle_release(btn(MouseButton::Middle, false))
            .on_scroll(w.on_control_scroll)
            .interaction(mouse::Interaction::Crosshair)
            .into();
    }
    area.on_press(w.on_video_press)
        .on_double_click(w.on_toggle_fullscreen)
        .interaction(if w.pointer_mode && w.pointer_allowed { mouse::Interaction::Crosshair } else { mouse::Interaction::None })
        .into()
}

/// Statistics box: the first line is the title, "label: value" lines become two aligned
/// columns (values in a monospace face, so the digits do not jitter).
fn stats_table<'a, M: 'a>(lines: &[String]) -> Element<'a, M> {
    let mut table = column![].spacing(3);
    for (i, line) in lines.iter().enumerate() {
        let entry: Element<'a, M> = match line.split_once(':') {
            Some((label, value)) => row![
                text(label.trim().to_string()).size(theme::CAPTION).style(theme::muted).width(92),
                text(value.trim().to_string()).size(theme::CAPTION).font(iced::Font::MONOSPACE),
            ]
            .spacing(8)
            .align_y(alignment::Vertical::Center)
            .into(),
            None if i == 0 => container(text(line.clone()).size(theme::SMALL).font(theme::FONT_SEMIBOLD))
                .padding(iced::Padding::new(0.0).bottom(2))
                .into(),
            None => text(line.clone()).size(theme::CAPTION).style(theme::muted).into(),
        };
        table = table.push(entry);
    }
    container(table).padding([8, 12]).style(theme::overlay_bar).into()
}

/// Small "sessiz" tag: speaker-off icon + label.
pub fn silent_hint<'a, M: 'a>() -> Element<'a, M> {
    row![icon(Icon::VolumeX, 14.0, theme::TEXT_MUTED), text("sessiz").size(theme::SMALL).style(theme::muted)]
        .spacing(4)
        .align_y(alignment::Vertical::Center)
        .into()
}

/// Speaker button + volume slider (0-200 %) of the watching overlay.
pub(crate) fn volume_control<'a, M: Clone + 'a>(w: &Watching<'a, M>, narrow: bool) -> Element<'a, M> {
    if !w.has_audio {
        return container(silent_hint()).width(VOLUME_W.silent).center_x(VOLUME_W.silent).into();
    }
    if narrow {
        return button(container(icon(w.icon, 18.0, theme::TEXT)).center(Length::Fill))
            .width(32)
            .height(32)
            .padding(0)
            .on_press(w.on_mute_toggle.clone())
            .style(theme::bar_button(false, false))
            .into();
    }
    let pct = crate::voice::gain_to_pct(w.volume);
    let on_volume = w.on_volume;
    row![
        button(container(icon(w.icon, 18.0, theme::TEXT)).center(Length::Fill))
            .width(32)
            .height(32)
            .padding(0)
            .on_press(w.on_mute_toggle.clone())
            .style(theme::bar_button(false, false)),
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
