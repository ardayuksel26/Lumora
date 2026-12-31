//! Floating camera panel and docked / fullscreen chat state of the room `State`.

use super::*;

/// The stage keeps at least this much room next to the docked chat.
const MIN_STAGE_W: f32 = 390.0;

impl State {
    /// The camera panel window was closed by the system (Alt+F4): same as its close button.
    pub fn hide_cam_panel(&mut self) {
        self.cam_panel_hidden = true;
    }

    /// Tiles of the floating camera panel: my camera (when on) and every received camera.
    pub(super) fn cam_tiles(&self) -> Vec<PersonTile<'_>> {
        std::iter::once(self.person_tile(&self.me, true))
            .chain(self.peers.iter().map(|p| self.person_tile(p, false)))
            .filter(|t| t.camera.is_some())
            .collect()
    }

    /// Camera panel window wanted right now: what I share (monitor to float on) and how many
    /// cameras it shows. `None` = no panel (not sharing, hidden, or no camera on).
    pub fn cams_panel(&self) -> Option<(CaptureTarget, usize)> {
        let target = self.hud_target().filter(|_| !self.cam_panel_hidden)?;
        let n = self.cam_tiles().len();
        (n > 0).then_some((target, n))
    }

    /// Any camera (mine or received) is on while I share: the HUD offers the panel toggle.
    pub fn cams_available(&self) -> bool {
        self.hud_target().is_some() && !self.cam_tiles().is_empty()
    }

    /// Content of the camera panel window (see `app/windows.rs`).
    pub fn cams_view(&self) -> Element<'_, Message> {
        components::streamer::cams_panel(self.cam_tiles(), Message::CloseCamPanel, Message::CamsDrag)
    }

    /// Chat panel currently visible (docked, or the fullscreen overlay).
    pub(super) fn chat_open(&self) -> bool {
        if self.fullscreen && self.is_watching() { self.fs_chat } else { self.show_chat }
    }

    /// Chat width as drawn: never wider than half the window.
    pub(super) fn chat_w(&self) -> f32 {
        let room_left = (self.win_w - sidebar::SIDEBAR_W - MIN_STAGE_W - SPLIT_W).max(room_ui::CHAT_MIN);
        room_ui::clamp_chat_width(self.chat_width, self.win_w).min(room_left)
    }

    pub(super) fn set_chat_open(&mut self, open: bool) {
        if self.fullscreen && self.is_watching() {
            self.fs_chat = open;
        } else {
            self.show_chat = open;
            self.settings.chat_visible = open;
            self.persist();
        }
        if open {
            self.unread = 0;
        }
    }
}
