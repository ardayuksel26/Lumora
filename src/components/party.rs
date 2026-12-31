//! Watch-party overlays: floating reactions, countdown, toasts, laser pointers
//! and the emoji bar. Pure views; positions are computed from the pure
//! animation poses in `crate::watchparty`.

use iced::widget::{Space, button, column, container, responsive, row, stack, text};
use iced::{Color, Element, Length, Padding, Size, alignment};

use crate::theme;
use crate::video;
use crate::watchparty::{CountdownFrame, REACTIONS};

/// One floating reaction, already resolved to its current pose.
#[derive(Debug, Clone)]
pub struct ReactionView {
    pub emoji: String,
    pub name: String,
    /// Horizontal anchor, 0..1 of the stage width (drift already added).
    pub x: f32,
    /// 0 (bottom) .. 1 (top of its path).
    pub rise: f32,
    pub alpha: f32,
}

/// One laser pointer, already resolved to its current pose.
#[derive(Debug, Clone)]
pub struct PointerView {
    pub name: String,
    pub color: Color,
    /// Normalized video coordinates.
    pub x: f32,
    pub y: f32,
    pub alpha: f32,
    /// 0..1, repeating.
    pub pulse: f32,
}

fn at<'a, M: 'a>(el: Element<'a, M>, left: f32, top: f32) -> Element<'a, M> {
    container(el)
        .padding(Padding { top: top.max(0.0), right: 0.0, bottom: 0.0, left: left.max(0.0) })
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

/// Reactions + toasts + countdown, laid over the whole stage. Never captures input.
pub fn stage_overlay<'a, M: 'a>(
    reactions: Vec<ReactionView>,
    toasts: Vec<String>,
    countdown: Option<CountdownFrame>,
) -> Element<'a, M> {
    responsive(move |size| {
        let mut layers = stack![Space::new().width(Length::Fill).height(Length::Fill)];
        if let Some(c) = countdown {
            layers = layers.push(countdown_view(c, size));
        }
        for r in &reactions {
            layers = layers.push(reaction_view(r, size));
        }
        if !toasts.is_empty() {
            let mut col = column![].spacing(8).align_x(alignment::Horizontal::Center);
            for t in &toasts {
                col = col.push(container(text(t.clone()).size(theme::BODY).font(theme::FONT_SEMIBOLD)).padding([8, 14]).style(theme::toast));
            }
            layers = layers.push(container(col).padding(Padding::new(14.0)).center_x(Length::Fill));
        }
        layers.into()
    })
    .into()
}

fn reaction_view<'a, M: 'a>(r: &ReactionView, size: Size) -> Element<'a, M> {
    const COL_W: f32 = 96.0;
    let x = r.x.clamp(0.05, 0.95) * size.width;
    let travel = (size.height * 0.7).max(120.0);
    let y = size.height - 96.0 - r.rise * travel;
    let col = column![
        text(r.emoji.clone()).size(40).style(theme::faded(Color::WHITE, r.alpha)),
        text(r.name.clone()).size(theme::CAPTION).font(theme::FONT_SEMIBOLD).style(theme::faded(theme::TEXT, r.alpha * 0.9)),
    ]
    .spacing(2)
    .align_x(alignment::Horizontal::Center);
    at(container(col).width(COL_W).align_x(alignment::Horizontal::Center).into(), x - COL_W / 2.0, y)
}

fn countdown_view<'a, M: 'a>(c: CountdownFrame, _size: Size) -> Element<'a, M> {
    let base = if matches!(c.step, crate::watchparty::CountdownStep::Go) { 96.0 } else { 150.0 };
    let alpha = c.alpha();
    container(
        text(c.label())
            .size(base * c.scale())
            .font(theme::FONT_SEMIBOLD)
            .style(theme::faded(Color::WHITE, alpha)),
    )
    .center(Length::Fill)
    .style(move |_| container::Style {
        background: Some(theme::with_alpha(Color::BLACK, 0.38 * alpha).into()),
        ..Default::default()
    })
    .into()
}

/// Laser pointers mapped into the letterboxed video of a `size` widget.
pub fn pointers<'a, M: 'a>(marks: &[PointerView], size: Size, video_dims: (f32, f32), inset: f32) -> Element<'a, M> {
    let mut layers = stack![Space::new().width(Length::Fill).height(Length::Fill)];
    for m in marks {
        let (cx, cy) = video::video_to_widget((m.x, m.y), (size.width, size.height), video_dims, inset);
        let ring = 30.0 + 16.0 * m.pulse;
        let tag_w = 120.0;
        let col = column![
            container(Space::new().width(ring).height(ring)).style(theme::pointer_ring(m.color, m.alpha, ring)),
            container(text(m.name.clone()).size(theme::CAPTION).font(theme::FONT_SEMIBOLD))
                .padding([2, 7])
                .style(theme::pointer_tag(m.color, m.alpha)),
        ]
        .spacing(4)
        .align_x(alignment::Horizontal::Center);
        layers = layers.push(at(
            container(col).width(tag_w).align_x(alignment::Horizontal::Center).into(),
            cx - tag_w / 2.0,
            cy - ring / 2.0,
        ));
    }
    layers.into()
}

const EMOJI_CELL: f32 = 34.0;
const EMOJI_GAP: f32 = 2.0;
const POPUP_PAD: f32 = 6.0;
/// Width of [`emoji_popup`].
pub const EMOJI_POPUP_W: f32 = 8.0 * EMOJI_CELL + 7.0 * EMOJI_GAP + 2.0 * POPUP_PAD;

/// The floating reaction picker.
pub fn emoji_popup<'a, M: Clone + 'a>(on_pick: fn(usize) -> M) -> Element<'a, M> {
    container(emoji_row(on_pick, 20.0)).padding(POPUP_PAD).style(theme::popover).into()
}

/// A row of the eight reaction emoji; `on_pick` gets the index into [`REACTIONS`].
pub fn emoji_row<'a, M: Clone + 'a>(on_pick: fn(usize) -> M, size: f32) -> Element<'a, M> {
    let mut r = row![].spacing(EMOJI_GAP).align_y(alignment::Vertical::Center);
    for (i, e) in REACTIONS.iter().enumerate() {
        r = r.push(
            button(container(text(*e).size(size)).center(Length::Fill))
                .width(EMOJI_CELL)
                .height(EMOJI_CELL)
                .padding(0)
                .on_press(on_pick(i))
                .style(theme::emoji_button),
        );
    }
    r.into()
}
