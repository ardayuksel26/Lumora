//! Resizable side panels of the home screen: drag state, clamping and persistence.
//! The pure width rules live in `components::splitter`.

use super::*;

use iced::widget::{Space, column, container, mouse_area, stack};
use iced::{Element, Event, Length, Subscription, mouse};

use crate::components::splitter::{self, Side};
use crate::{components, settings, theme};

/// Height of the sidebar profile bar below its hairline.
pub(super) const PROFILE_BAR_H: f32 = 60.0;

/// An active handle drag. The first cursor event after the press becomes the anchor
/// (`mouse_area::on_press` carries no position): `(cursor x, panel width at that moment)`.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Drag {
    side: Side,
    anchor: Option<(f32, f32)>,
}

/// Stored widths (the user's wish) plus drag / hover state. Effective widths are re-clamped
/// against the window on every `view`, so resizing the window never needs a write-back.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct PanelLayout {
    left: f32,
    right: f32,
    win_w: f32,
    drag: Option<Drag>,
    hover: Option<Side>,
    /// A drag changed a width since the last save.
    dirty: bool,
}

impl Default for PanelLayout {
    fn default() -> Self {
        Self::new(splitter::DEFAULT_LEFT, splitter::DEFAULT_RIGHT)
    }
}

impl PanelLayout {
    pub(super) fn new(left: f32, right: f32) -> Self {
        // Matches the initial window size of the app until the first resize event.
        Self { left, right, win_w: 1280.0, drag: None, hover: None, dirty: false }
    }

    pub(super) fn set_window_width(&mut self, w: f32) {
        if w.is_finite() && w > 0.0 {
            self.win_w = w;
        }
    }

    /// Effective `(left, right)` widths now.
    pub(super) fn resolved(&self, right_shown: bool) -> (f32, f32) {
        splitter::resolve(self.left, self.right, self.win_w, right_shown)
    }

    pub(super) fn is_dragging(&self) -> bool {
        self.drag.is_some()
    }

    fn active(&self, side: Side) -> bool {
        self.hover == Some(side) || self.drag.is_some_and(|d| d.side == side)
    }

    pub(super) fn press(&mut self, side: Side) {
        self.drag = Some(Drag { side, anchor: None });
    }

    /// Cursor moved (window x). Only updates one width; cheap enough for every mouse move.
    pub(super) fn moved(&mut self, x: f32, right_shown: bool) {
        let Some(drag) = self.drag else { return };
        let (l, r) = self.resolved(right_shown);
        let (own, other) = match drag.side {
            Side::Left => (l, r),
            Side::Right => (r, l),
        };
        let Some((start_x, start_w)) = drag.anchor else {
            self.drag = Some(Drag { anchor: Some((x, own)), ..drag });
            return;
        };
        let w = splitter::dragged_width(drag.side, start_w, start_x, x, self.win_w, other);
        let slot = match drag.side {
            Side::Left => &mut self.left,
            Side::Right => &mut self.right,
        };
        if (*slot - w).abs() > f32::EPSILON {
            *slot = w;
            self.dirty = true;
        }
    }

    /// Ends a drag; `true` when the widths should be saved now.
    pub(super) fn release(&mut self) -> bool {
        self.drag = None;
        std::mem::take(&mut self.dirty)
    }

    /// Double click: back to the default width (the caller saves).
    pub(super) fn reset(&mut self, side: Side) {
        self.drag = None;
        self.dirty = false;
        match side {
            Side::Left => self.left = splitter::DEFAULT_LEFT,
            Side::Right => self.right = splitter::DEFAULT_RIGHT,
        }
    }

    pub(super) fn set_hover(&mut self, side: Side, on: bool) {
        if on {
            self.hover = Some(side);
        } else if self.hover == Some(side) {
            self.hover = None;
        }
    }

    pub(super) fn stored(&self) -> (f32, f32) {
        (self.left, self.right)
    }
}

impl State {
    /// Loads the remembered widths (call once at startup).
    pub fn apply_settings(&mut self, s: &settings::Settings) {
        self.layout = PanelLayout::new(s.home_left_width, s.home_right_width);
    }

    /// Keeps the panel clamping in step with the main window.
    pub fn set_window_width(&mut self, w: f32) {
        self.layout.set_window_width(w);
    }

    pub(super) fn right_panel_shown(&self) -> bool {
        self.view == View::Friends
    }

    pub(super) fn left_width(&self) -> f32 {
        self.layout.resolved(self.right_panel_shown()).0
    }

    pub(super) fn right_width(&self) -> f32 {
        self.layout.resolved(self.right_panel_shown()).1
    }

    /// Width of the middle column (friend list or conversation).
    pub(super) fn center_width(&self) -> f32 {
        let (left, right) = self.layout.resolved(self.right_panel_shown());
        let handles = if self.right_panel_shown() { 2.0 } else { 1.0 };
        self.layout.win_w - left - right - handles * splitter::HANDLE_W
    }

    /// The splitter, with the header hairline carried across its hit area so the lines of
    /// neighbouring columns meet.
    pub(super) fn split_handle<'a>(&self, side: Side) -> Element<'a, Message> {
        let handle = splitter::handle(
            side,
            self.layout.active(side),
            Message::SplitPress(side),
            Message::SplitRelease,
            Message::SplitReset(side),
            move |on| Message::SplitHover(side, on),
        );
        let mut hairline = column![Space::new().height(theme::HEADER_H), components::divider()].width(splitter::HANDLE_W);
        if side == Side::Left {
            // Continue the line above the sidebar's profile bar up to the panel edge.
            let half = container(components::divider()).width(splitter::HANDLE_W / 2.0);
            hairline = hairline.push(Space::new().height(Length::Fill)).push(half).push(Space::new().height(PROFILE_BAR_H));
        }
        stack![handle, hairline].width(splitter::HANDLE_W).height(Length::Fill).into()
    }

    /// While a handle is dragged the resize cursor follows the pointer over the whole screen.
    /// The wrapper is always present so the widget tree (focus, scroll) stays stable.
    pub(super) fn with_drag_cursor<'a>(&self, content: Element<'a, Message>) -> Element<'a, Message> {
        let mut area = mouse_area(container(content).width(Length::Fill).height(Length::Fill));
        if self.layout.is_dragging() {
            area = area.interaction(mouse::Interaction::ResizingHorizontally);
        }
        area.into()
    }

    /// Persists the stored widths (drag end / reset only, never per mouse move).
    pub(super) fn save_layout(&self) {
        let (left, right) = self.layout.stored();
        let mut s = settings::load();
        s.home_left_width = left;
        s.home_right_width = right;
        settings::save(&s);
    }

    pub(super) fn split_subscription(&self) -> Subscription<Message> {
        if !self.layout.is_dragging() {
            return Subscription::none();
        }
        // Follows the cursor anywhere in the window and ends on release (even off the handle)
        // or when the window loses focus.
        iced::event::listen_with(|event, _, _| match event {
            Event::Mouse(mouse::Event::CursorMoved { position }) => Some(Message::SplitMove(position.x)),
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => Some(Message::SplitRelease),
            Event::Window(iced::window::Event::Unfocused) => Some(Message::SplitRelease),
            _ => None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drag_anchors_on_first_move_and_widens() {
        let mut l = PanelLayout::default();
        l.set_window_width(1600.0);
        l.press(Side::Left);
        l.moved(272.0, true);
        assert_eq!(l.resolved(true).0, 272.0);
        l.moved(332.0, true);
        assert_eq!(l.resolved(true).0, 332.0);
        assert!(l.release());
        assert!(!l.release());
        assert_eq!(l.stored().0, 332.0);
    }

    #[test]
    fn right_panel_grows_when_dragged_left() {
        let mut l = PanelLayout::default();
        l.set_window_width(1600.0);
        l.press(Side::Right);
        l.moved(1280.0, true);
        l.moved(1200.0, true);
        assert_eq!(l.resolved(true).1, 400.0);
    }

    #[test]
    fn drag_is_clamped_and_moves_without_press_are_ignored() {
        let mut l = PanelLayout::default();
        l.set_window_width(1000.0);
        l.moved(50.0, true);
        assert_eq!(l.stored(), (splitter::DEFAULT_LEFT, splitter::DEFAULT_RIGHT));
        l.press(Side::Left);
        l.moved(0.0, true);
        l.moved(-900.0, true);
        assert_eq!(l.resolved(true).0, splitter::MIN_PANEL);
        l.moved(5000.0, true);
        let (a, b) = l.resolved(true);
        assert!(1000.0 - a - b - 2.0 * splitter::HANDLE_W >= splitter::MIN_CENTER - 0.001);
    }

    #[test]
    fn reset_restores_default_and_ends_drag() {
        let mut l = PanelLayout::new(450.0, 450.0);
        l.press(Side::Right);
        l.reset(Side::Right);
        assert!(!l.is_dragging());
        assert_eq!(l.stored(), (450.0, splitter::DEFAULT_RIGHT));
    }

    #[test]
    fn no_right_panel_means_only_ratio_limits_left() {
        let mut l = PanelLayout::new(2000.0, 320.0);
        l.set_window_width(1280.0);
        assert_eq!(l.resolved(false), (512.0, 0.0));
    }
}
