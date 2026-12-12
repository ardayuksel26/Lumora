//! Permanent control bar under the video in the normal (non-fullscreen) room view. It carries
//! the same controls as the fullscreen hover overlay (`stream_area`), but never hides and
//! never covers the picture. Pure view: callers own the state and pass the messages to emit.

use iced::widget::text::Wrapping;
use iced::widget::{container, responsive, row, text};
use iced::{Element, Length, alignment};

use crate::components::party;
use crate::components::stream_area::{Watching, bar_icon, group, remote_items, volume_control};
use crate::icons::Icon;
use crate::theme;

/// Below this width the bar drops the reaction emojis, the volume slider and the pill labels.
const NARROW: f32 = 780.0;

/// Height of the bar (one row).
pub const BAR_H: f32 = 44.0;

/// The bar for the watched stream `w`; `title` says whose stream it controls.
pub fn inline<'a, M: Clone + 'a>(w: Watching<'a, M>, title: String) -> Element<'a, M> {
    container(responsive(move |size| content(w.clone(), title.clone(), size.width < NARROW)))
        .width(Length::Fill)
        .height(BAR_H)
        .padding([0, 10])
        .style(theme::pill)
        .into()
}

fn content<'a, M: Clone + 'a>(w: Watching<'a, M>, title: String, narrow: bool) -> Element<'a, M> {
    let name = container(text(title).size(14).font(theme::FONT_BOLD).wrapping(Wrapping::None))
        .width(Length::Fill)
        .clip(true);
    let mut bar = row![name].spacing(8).align_y(alignment::Vertical::Center);

    // Remote control: media keys / request pills / "Kontrol modu".
    bar = remote_items(&w, bar, !narrow);

    // Pointer + ambient toggles, then the reactions.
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
    bar = bar.push(group(toggles));
    if !narrow {
        bar = bar.push(group(party::emoji_row(w.on_reaction, 17.0)));
    }

    // Stream settings and leaving.
    bar = bar.push(volume_control(&w, narrow));
    bar = bar.push(bar_icon(
        Icon::Info,
        w.stats.is_some(),
        false,
        "İstatistikler (Ctrl+Shift+S)",
        w.on_toggle_stats.clone(),
    ));
    bar = bar.push(bar_icon(Icon::Maximize, false, false, "Tam ekran (F)", w.on_toggle_fullscreen.clone()));
    bar = bar.push(bar_icon(Icon::LogOut, false, true, "İzlemeyi bırak", w.on_stop.clone()));

    container(bar).width(Length::Fill).height(Length::Fill).align_y(alignment::Vertical::Center).into()
}
