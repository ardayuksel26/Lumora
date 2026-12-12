//! Shared building blocks of the settings dialogs: centered modal shell with a left category
//! nav, grouped sections, "label + hint on the left, control on the right" rows, toggles and
//! segmented choices. Generic over the message type so every screen can reuse them.

use iced::widget::{Column, Space, button, column, container, mouse_area, opaque, row, scrollable, text, toggler};
use iced::{Element, Length, alignment};

use crate::icons::{Icon, icon};
use crate::{components, theme};

/// The panel never grows beyond this, and shrinks (keeping a margin) in small windows.
pub const PANEL_MAX_W: f32 = 760.0;
pub const PANEL_MAX_H: f32 = 560.0;
/// Width of the left category nav.
pub const NAV_W: f32 = 176.0;
/// Width of the right-hand control column of every row.
pub const CONTROL_W: f32 = 260.0;

/// Centered dialog over a dimmed backdrop: header ("title" + close button), category `nav` on
/// the left and the scrollable `body` on the right. Clicking the backdrop sends `on_close`.
pub fn modal<'a, M: Clone + 'a>(
    title: &'a str,
    nav: Element<'a, M>,
    body: Element<'a, M>,
    on_close: M,
) -> Element<'a, M> {
    let close = button(container(icon(Icon::X, 18.0, theme::TEXT_MUTED)).center(Length::Fill))
        .width(32)
        .height(32)
        .padding(0)
        .on_press(on_close.clone())
        .style(theme::icon_button(false));
    let header = container(
        row![text(title).size(18).font(theme::FONT_BOLD), Space::new().width(Length::Fill), close]
            .align_y(alignment::Vertical::Center),
    )
    .padding([12, 20]);
    let content = scrollable(container(body).padding([20, 24]).width(Length::Fill))
        .style(theme::scroll)
        .width(Length::Fill)
        .height(Length::Fill);
    let main = row![
        container(nav).width(NAV_W).height(Length::Fill).padding([16, 12]),
        container(Space::new()).width(1).height(Length::Fill).style(theme::divider),
        content,
    ]
    .height(Length::Fill);
    let card = container(column![header, components::divider(), main])
        .width(Length::Fill)
        .height(Length::Fill)
        .max_width(PANEL_MAX_W)
        .max_height(PANEL_MAX_H)
        .style(theme::card);
    let backdrop = container(opaque(card)).center(Length::Fill).padding(24).style(theme::scrim);
    opaque(mouse_area(backdrop).on_press(on_close))
}

/// Vertical category list; each item is (label, selected, message).
pub fn nav<'a, M: Clone + 'a>(items: Vec<(&'static str, bool, M)>) -> Element<'a, M> {
    let mut c = column![].spacing(4);
    for (label, active, msg) in items {
        c = c.push(
            button(text(label).size(14))
                .width(Length::Fill)
                .padding([9, 12])
                .on_press(msg)
                .style(theme::settings_nav(active)),
        );
    }
    c.into()
}

/// A page of the right-hand side: big title followed by its sections.
pub fn page<'a, M: 'a>(title: &'static str, sections: Vec<Element<'a, M>>) -> Element<'a, M> {
    column![
        text(title).size(20).font(theme::FONT_BOLD),
        Column::with_children(sections).spacing(24).width(Length::Fill),
    ]
    .spacing(20)
    .width(Length::Fill)
    .into()
}

/// Titled group of rows on a subtle card, rows separated by hairlines.
pub fn section<'a, M: 'a>(title: &'static str, rows: Vec<Element<'a, M>>) -> Element<'a, M> {
    let mut group = column![].width(Length::Fill);
    for (i, r) in rows.into_iter().enumerate() {
        if i > 0 {
            group = group.push(components::divider());
        }
        group = group.push(container(r).padding([12, 0]).width(Length::Fill));
    }
    column![
        text(title).size(11).font(theme::FONT_BOLD).style(theme::section),
        container(group).padding([4, 16]).width(Length::Fill).style(theme::settings_group),
    ]
    .spacing(8)
    .into()
}

/// One setting: label + muted hint (may be empty) on the left, `control` in a fixed-width,
/// right-aligned column on the right.
pub fn setting_row<'a, M: 'a>(
    label: impl Into<String>,
    hint: impl Into<String>,
    control: impl Into<Element<'a, M>>,
) -> Element<'a, M> {
    let hint: String = hint.into();
    let mut info = column![text(label.into()).size(14)].spacing(2).width(Length::Fill);
    if !hint.is_empty() {
        info = info.push(text(hint).size(12).style(theme::muted));
    }
    row![info, container(control).width(CONTROL_W).align_x(alignment::Horizontal::Right)]
        .spacing(16)
        .align_y(alignment::Vertical::Center)
        .into()
}

/// A setting with an on/off switch.
pub fn toggle_row<'a, M: 'a>(
    label: &'static str,
    hint: &'static str,
    on: bool,
    msg: impl Fn(bool) -> M + 'a,
) -> Element<'a, M> {
    setting_row(label, hint, toggler(on).on_toggle(msg).size(22).style(theme::toggler_style))
}

/// Equal-width segmented choice; each option is (label, selected, message).
pub fn choice<'a, M: Clone + 'a>(options: Vec<(&'static str, bool, M)>) -> Element<'a, M> {
    let mut r = row![].spacing(8);
    for (label, active, msg) in options {
        r = r.push(
            button(text(label).size(13).width(Length::Fill).align_x(alignment::Horizontal::Center))
                .width(Length::Fill)
                .padding([7, 12])
                .on_press(msg)
                .style(theme::segment_button(active)),
        );
    }
    r.width(Length::Fill).into()
}

/// Muted free-standing paragraph inside a section.
pub fn note<'a, M: 'a>(t: &'static str) -> Element<'a, M> {
    text(t).size(12).style(theme::muted).into()
}
