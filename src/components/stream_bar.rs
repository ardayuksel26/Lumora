//! Permanent control bar under the video in the normal (non-fullscreen) room view. It never
//! hides and never covers the picture. Left to right: title, then remote control | pointer,
//! reactions, ambient | volume, statistics, fullscreen | leave. Pure view: callers own the
//! state and pass the messages to emit.

use iced::widget::text::Wrapping;
use iced::widget::{Space, column, container, row, text};
use iced::{Element, Length, alignment};

use crate::components::stream_area::{VOLUME_W, Watching, bar_icon, remote_items, volume_control};
use crate::icons::Icon;
use crate::theme;

/// Below this width the bar drops the volume slider and the pill labels.
const NARROW: f32 = 780.0;
/// The title keeps at least this much room; else it gets a row of its own.
const TITLE_MIN: f32 = 130.0;
const PAD: f32 = 8.0;
const GAP: f32 = 2.0;
/// Room on each side of a group divider.
const SEP_PAD: f32 = 5.0;
const BUTTON: f32 = 32.0;

/// Height of the bar with everything in one row, and with the title above the buttons.
const ONE_ROW_H: f32 = 44.0;
const TWO_ROWS_H: f32 = 72.0;

/// What decides how the bar lays out, besides its width.
#[derive(Debug, Clone, Copy)]
pub struct BarShape {
    pub has_audio: bool,
    pub pointer_allowed: bool,
    /// Number of remote-control items (media keys count as three).
    pub remote: usize,
}

fn narrow(bar_w: f32) -> bool {
    bar_w - 2.0 * PAD < NARROW
}

fn volume_w(bar_w: f32, has_audio: bool) -> f32 {
    match (has_audio, narrow(bar_w)) {
        (false, _) => VOLUME_W.silent,
        (true, true) => BUTTON,
        (true, false) => VOLUME_W.full,
    }
}

/// Width of everything but the title, for a bar of `bar_w`.
fn buttons_w(bar_w: f32, shape: BarShape) -> f32 {
    let item = BUTTON + GAP;
    let sep = 2.0 * SEP_PAD + 1.0 + GAP;
    let remote = if shape.remote > 0 { shape.remote as f32 * item + sep } else { 0.0 };
    // (pointer) reaction ambient | volume statistics fullscreen | leave
    let toggles = if shape.pointer_allowed { 3.0 } else { 2.0 };
    remote + (toggles + 3.0) * item + sep + volume_w(bar_w, shape.has_audio) + GAP + sep
}

fn two_rows(bar_w: f32, shape: BarShape) -> bool {
    bar_w - 2.0 * PAD < buttons_w(bar_w, shape) + TITLE_MIN
}

/// Height of the bar at this width.
pub fn height(bar_w: f32, shape: BarShape) -> f32 {
    if two_rows(bar_w, shape) { TWO_ROWS_H } else { ONE_ROW_H }
}

/// Distance from the bar's right edge to the centre of the reaction button, for a bar of
/// `bar_w` (outer width).
pub fn react_from_right(bar_w: f32, shape: BarShape) -> f32 {
    let item = BUTTON + GAP;
    let sep = 2.0 * SEP_PAD + 1.0 + GAP;
    // Leave | fullscreen, statistics, volume | ambient, then the reaction button.
    PAD + BUTTON + GAP + sep + 2.0 * item + volume_w(bar_w, shape.has_audio) + GAP + sep + item + BUTTON / 2.0
}

/// The bar for the watched stream `w`, `bar_w` wide; `title` says whose stream it controls.
pub fn inline<'a, M: Clone + 'a>(w: Watching<'a, M>, title: String, bar_w: f32, shape: BarShape) -> Element<'a, M> {
    let name = container(text(title).size(theme::BODY).font(theme::FONT_SEMIBOLD).wrapping(Wrapping::None))
        .padding([0, 4])
        .width(Length::Fill)
        .clip(true);
    let narrow = narrow(bar_w);
    let mut buttons = row![].spacing(GAP).align_y(alignment::Vertical::Center);

    // Remote control: media keys / request buttons / "Kontrol modu".
    buttons = remote_items(&w, buttons, !narrow);
    if w.has_remote() {
        buttons = buttons.push(separator());
    }

    if w.pointer_allowed {
        buttons = buttons.push(bar_icon(
            Icon::Crosshair,
            w.pointer_mode,
            false,
            "İşaretçi (Alt + tık)",
            w.on_toggle_pointer.clone(),
        ));
    }
    buttons = buttons
        .push(bar_icon(Icon::Smile, w.reactions_open, false, "Tepki gönder", w.on_toggle_reactions.clone()))
        .push(bar_icon(Icon::Sparkles, w.ambient, false, "Ambiyans modu", w.on_toggle_ambient.clone()))
        .push(separator())
        .push(volume_control(&w, narrow))
        .push(bar_icon(
            Icon::Info,
            w.stats.is_some(),
            false,
            "İstatistikler (Ctrl+Shift+S)",
            w.on_toggle_stats.clone(),
        ))
        .push(bar_icon(Icon::Maximize, false, false, "Tam ekran (F)", w.on_toggle_fullscreen.clone()))
        .push(separator())
        .push(bar_icon(Icon::LogOut, false, true, "İzlemeyi bırak", w.on_stop.clone()));

    let content: Element<'a, M> = if two_rows(bar_w, shape) {
        column![name, container(buttons).align_right(Length::Fill)].spacing(6).into()
    } else {
        row![name, buttons].spacing(GAP).align_y(alignment::Vertical::Center).into()
    };
    container(content)
        .width(Length::Fill)
        .height(height(bar_w, shape))
        .padding([0.0, PAD])
        .align_y(alignment::Vertical::Center)
        .style(theme::surface)
        .into()
}

fn separator<'a, M: 'a>() -> Element<'a, M> {
    container(container(Space::new()).width(1).height(20).style(theme::divider)).padding([0.0, SEP_PAD]).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_moves_to_its_own_row_when_the_bar_is_full() {
        let shape = BarShape { has_audio: true, pointer_allowed: true, remote: 2 };
        assert_eq!(height(700.0, shape), ONE_ROW_H);
        assert_eq!(height(366.0, shape), TWO_ROWS_H);
        // Both rows fit the narrowest stage.
        assert!(buttons_w(366.0, shape) <= 366.0 - 2.0 * PAD);
    }
}
