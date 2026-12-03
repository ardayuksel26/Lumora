//! Streamer overlay windows: the HUD bar and the floating, draggable camera panel.

use super::*;

use iced::{Point, Size, Task, window};

use crate::native;

impl App {
    /// Opens the HUD while I share (on the shared monitor) and closes it afterwards.
    pub(super) fn sync_hud(&mut self) -> Task<Message> {
        let target = self.room.as_ref().and_then(|r| r.hud_target());
        match (target, self.hud) {
            (Some(target), None) if !self.hud_dismissed => {
                let mon = native::monitor_of(target);
                let size = native::hud_size(mon);
                let position = match mon {
                    Some(m) => {
                        let (x, y) = native::hud_position(m, size);
                        window::Position::Specific(Point::new(x as f32 / m.scale, y as f32 / m.scale))
                    }
                    None => window::Position::Centered,
                };
                let (id, open) = window::open(window::Settings {
                    size: Size::new(size.0, size.1),
                    position,
                    decorations: false,
                    transparent: true,
                    resizable: false,
                    minimizable: false,
                    level: window::Level::AlwaysOnTop,
                    exit_on_close_request: false,
                    ..Default::default()
                });
                self.hud = Some(id);
                // Once the window exists: hide it from screen capture and pin it exactly.
                open.then(move |id| window::run(id, move |w| native::setup_hud(w, mon, size))).map(|_| Message::Noop)
            }
            (None, Some(id)) => {
                self.hud = None;
                self.hud_dismissed = false;
                window::close(id)
            }
            (None, None) => {
                self.hud_dismissed = false;
                Task::none()
            }
            _ => Task::none(),
        }
    }

    /// Opens the camera panel (right edge of the shared monitor) while I share and at least one
    /// camera is on, keeps its height in step with the camera count, closes it otherwise.
    pub(super) fn sync_cams(&mut self) -> Task<Message> {
        let want = self.room.as_ref().and_then(|r| r.cams_panel());
        match (want, self.cams_win) {
            (Some((target, n)), None) => {
                let mon = native::monitor_of(target);
                let size = native::cams_size(n, mon);
                // Back where the user dragged it last time, if it is the same monitor.
                let saved = self.cams_saved.filter(|(m, _)| Some(*m) == mon).map(|(_, p)| p);
                let position = match (saved, mon) {
                    (Some(p), _) => window::Position::Specific(p),
                    (None, Some(m)) => {
                        let (x, y) = native::cams_position(m, size);
                        window::Position::Specific(Point::new(x as f32 / m.scale, y as f32 / m.scale))
                    }
                    (None, None) => window::Position::Centered,
                };
                self.cams_mon = mon;
                self.cams_custom = saved.is_some();
                let keep = saved.is_some();
                let (id, open) = window::open(window::Settings {
                    size: Size::new(size.0, size.1),
                    position,
                    decorations: false,
                    transparent: true,
                    resizable: false,
                    minimizable: false,
                    level: window::Level::AlwaysOnTop,
                    exit_on_close_request: false,
                    ..Default::default()
                });
                self.cams_win = Some((id, n));
                open.then(move |id| window::run(id, move |w| native::setup_cams(w, mon, size, keep))).map(|_| Message::Noop)
            }
            (Some((target, n)), Some((id, old))) if n != old => {
                self.cams_win = Some((id, n));
                let mon = native::monitor_of(target);
                let size = native::cams_size(n, mon);
                let resize = window::resize(id, Size::new(size.0, size.1));
                match mon {
                    _ if self.cams_custom => resize,
                    Some(m) => {
                        let (x, y) = native::cams_position(m, size);
                        Task::batch([resize, window::move_to(id, Point::new(x as f32 / m.scale, y as f32 / m.scale))])
                    }
                    None => resize,
                }
            }
            (None, Some((id, _))) => {
                self.cams_win = None;
                self.cams_custom = false;
                window::close(id)
            }
            _ => Task::none(),
        }
    }
}
