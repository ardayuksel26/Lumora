//! Camera tiles and the watch-party extras of the room screen (reactions,
//! laser pointer, countdown, remote control, ambient mode). A child module of
//! `room` so it can reach the private `State`; `room/mod.rs` only dispatches here.

use std::time::Instant;

use super::*;
use crate::watchparty::{self, Countdown, PointerMark, REACTIONS, Reaction};

mod control;
mod dispatch;
mod extras;
#[cfg(test)]
mod tests;


/// Messages of the camera / watch-party features.
#[derive(Debug, Clone)]
pub enum PartyMsg {
    ToggleCamera,
    CamerasLoaded(Vec<CameraDevice>),
    PickCamera(CameraChoice),
    /// "Kamera görüntüm karşı tarafa": `true` = Aynalı, `false` = Normal.
    SetCameraMirror(bool),
    /// Show / hide the control bar's reaction popover.
    ToggleReactions,
    /// The same popover, opened from the stream bar.
    ToggleStreamReactions,
    /// Index into [`REACTIONS`].
    React(usize),
    StartCountdown,
    TogglePointer,
    ToggleAmbient,
    /// Viewer: ask the streamer for remote-control access ("Kontrol iste").
    RequestRemote,
    /// Streamer: switch the "Kumanda" mode (Kapalı / Seçilenler / Herkes).
    SetRemoteMode(RemoteMode),
    /// Streamer: answer the open request (`true` = allow).
    RespondCurrent(bool),
    /// Streamer: take a granted viewer's access back.
    Revoke(PeerId),
    /// Streamer: laser pointers on / off for my stream.
    TogglePointerAllowed,
    Remote(RemoteAction),
    /// Cursor over the watched video (normalized video coordinates).
    Cursor(Option<(f32, f32)>),
    /// A press on the watched video (laser pointer when Alt / pointer mode).
    VideoPressed,
    /// ~30 Hz while something animates.
    AnimTick,
    /// A camera frame arrived (only forces a redraw).
    CamFrame,
    // --- full control ("Tam kontrol": mouse + keyboard) ---
    /// Viewer: ask the streamer for full control ("Tam kontrol iste").
    RequestFull,
    /// Viewer: "Kontrol modu" on / off.
    ToggleControl,
    /// Streamer: answer the open full-control request (`true` = allow).
    RespondFull(bool),
    /// Streamer: take everybody's full control back.
    RevokeAllFull,
    /// Viewer: mouse button over the watched video (forwarded in control mode).
    ControlButton(lumora_proto::MouseButton, bool),
    /// Viewer: wheel over the watched video (forwarded in control mode).
    ControlScroll(mouse::ScrollDelta),
    /// Keyboard input: forwarded to the streamer in control mode, otherwise room shortcuts.
    Raw(RawInput),
    /// Streamer: the Kumanda selector was clicked while somebody controls this computer.
    ControlLockedHint,
    /// Viewer: keep-alive for the streamer's stuck-key watchdog (1 Hz in control mode).
    ControlHeartbeat,
    /// Viewer: timer while Esc is held in control mode (countdown + 5 s detection).
    EscTick,
    /// The Lumora window lost the focus: control mode ends and everything held is released.
    WindowUnfocused,
}

/// Keyboard events as delivered by the app's key subscription.
#[derive(Debug, Clone)]
pub enum RawInput {
    Pressed { key: keyboard::Key, physical: keyboard::key::Physical, modifiers: keyboard::Modifiers, text: Option<String>, captured: bool },
    Released { key: keyboard::Key, physical: keyboard::key::Physical },
    Modifiers(keyboard::Modifiers),
}

/// An entry of the camera pick list; `None` = first / default camera.
#[derive(Debug, Clone, PartialEq)]
pub struct CameraChoice(pub(super) Option<CameraDevice>);

impl std::fmt::Display for CameraChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0.as_ref().map_or("Varsayılan", |d| d.name.as_str()))
    }
}

pub(super) fn camera_choices(list: &[CameraDevice]) -> Vec<CameraChoice> {
    std::iter::once(CameraChoice(None)).chain(list.iter().cloned().map(|d| CameraChoice(Some(d)))).collect()
}

/// Sends a remote-access command to the net layer (MOCK-ONLY: the fake media backend answers instead).
/// Removes the keyboard focus from whatever Lumora widget (chat box) has it.
pub(super) fn unfocus_all() -> Task<Message> {
    iced::advanced::widget::operate::<()>(iced::advanced::widget::operation::focusable::unfocus()).discard()
}

pub(super) fn send_access(commands: &UnboundedSender<NetCommand>, media: &mut Media, cmd: NetCommand) {
    #[cfg(feature = "mock-media")]
    {
        let _ = commands;
        media.mock_access_command(&cmd);
    }
    #[cfg(not(feature = "mock-media"))]
    {
        let _ = media;
        let _ = commands.send(cmd);
    }
}

/// Label of a remote-control request, as shown to the streamer.
pub(super) fn remote_label(action: RemoteAction) -> &'static str {
    match action {
        RemoteAction::PlayPause => "oynat/durdur",
        RemoteAction::SeekBack => "10 sn geri",
        RemoteAction::SeekForward => "10 sn ileri",
    }
}

/// Reaction anchor of the n-th reaction: spread across the middle of the stage.
pub(super) fn reaction_x(seq: u64) -> f32 {
    0.2 + 0.6 * watchparty::jitter(seq)
}
