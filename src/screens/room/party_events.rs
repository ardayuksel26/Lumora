//! Watch-party network events and camera subscriptions of the room.

use super::*;

use std::time::Instant;

use crate::watchparty::{self, Countdown};

impl State {
    /// Handles incoming watch-party / camera events. `Some` = fully handled.
    pub(super) fn party_event(&mut self, event: &NetEvent, media: &mut Media) -> Option<Task<Message>> {
        let now = Instant::now();
        match event {
            NetEvent::Reaction { from, emoji } => {
                if !emoji.is_empty() && emoji.chars().count() <= 8 {
                    self.add_reaction(emoji.clone(), self.name_of(from), now);
                }
            }
            NetEvent::Pointer { from, stream_of, x, y } => {
                if self.watching() == Some(stream_of)
                    && self.watched_pointer_allowed()
                    && x.is_finite()
                    && y.is_finite()
                {
                    self.set_pointer(from.clone(), stream_of.clone(), *x, *y, now);
                }
            }
            NetEvent::Countdown { seconds, .. } => {
                self.party.countdown = Some(Countdown { start: now, seconds: (*seconds).clamp(1, 10) });
            }
            NetEvent::RemoteControlRequested { from, action } => {
                if self.streaming && self.party.host.allows(from) {
                    media.execute_remote(*action);
                    self.party.toasts.push(format!("{}: {}", self.name_of(from), remote_label(*action)), now);
                }
            }
            NetEvent::RemoteControlAccessRequested { from } => {
                if self.streaming {
                    match self.party.host.on_request(from) {
                        RequestAction::Queued => self.sync_prompt(),
                        RequestAction::AutoDeny => {
                            self.party.outbox.push(NetCommand::RespondRemoteControl { to: from.clone(), granted: false });
                        }
                        RequestAction::Ignore => {}
                    }
                }
            }
            NetEvent::RemoteControlAccess { from, granted } => {
                let name = self.name_of(from);
                let text = match self.party.viewer.on_response(from, *granted) {
                    Some(AccessOutcome::Granted) => Some(format!("{name} sana kontrol izni verdi")),
                    Some(AccessOutcome::Denied) => Some(format!("{name} kontrol isteğini reddetti")),
                    Some(AccessOutcome::Revoked) => Some(format!("{name} kontrol iznini geri aldı")),
                    None => None,
                };
                if let Some(text) = text {
                    self.party.toasts.push(text, now);
                }
            }
            NetEvent::FullControlRequested { from } => {
                // Never auto-granted: always asks, whatever the Kumanda mode is. Only room
                // members can ask (an unknown peer would sit unanswerable at the queue head).
                if self.streaming && self.peers.iter().any(|p| &p.id == from) {
                    match self.party.host_full.on_request(from) {
                        RequestAction::Queued => self.sync_full_prompt(),
                        // Denied a moment ago: answer "no" without showing anything.
                        RequestAction::AutoDeny => {
                            self.party.outbox.push(NetCommand::RespondFullControl { to: from.clone(), granted: false });
                        }
                        RequestAction::Ignore => {}
                    }
                }
            }
            NetEvent::FullControlAccess { from, granted } => {
                let name = self.name_of(from);
                let text = match self.party.viewer_full.on_response(from, *granted) {
                    Some(AccessOutcome::Granted) => {
                        if self.watching() == Some(from) {
                            // Open the input connection right away; the mode is a separate switch.
                            self.party.outbox.push(NetCommand::StartControlling { target: from.clone() });
                        }
                        Some(format!("{name} sana tam kontrol izni verdi"))
                    }
                    Some(AccessOutcome::Denied) => Some(format!("{name} tam kontrol isteğini reddetti")),
                    Some(AccessOutcome::Revoked) => {
                        if self.watching() == Some(from) {
                            self.party.control.on = false;
                            self.party.control.connected = false;
                            self.party.control.release_all();
                        }
                        Some(format!("{name} tam kontrol iznini geri aldı"))
                    }
                    None => None,
                };
                if let Some(text) = text {
                    self.party.toasts.push(text, now);
                }
            }
            NetEvent::ControlState { peer, connected } => {
                if self.watching() == Some(peer) {
                    self.party.control.connected = *connected;
                    if !*connected {
                        if std::mem::take(&mut self.party.control.on) {
                            self.party.control.release_all();
                            self.party.toasts.push("Kontrol bağlantısı kesildi".into(), now);
                        }
                    }
                }
            }
            NetEvent::FullControlPanic => {
                self.party.host_full.revoke_all();
                self.sync_full(media);
                self.party.toasts.push("Tam kontrol durduruldu (Esc basılı tutuldu)".into(), now);
            }
            NetEvent::CameraAvailable { peer, .. } => {
                if peer != &self.me.id {
                    self.cams.available.insert(peer.clone());
                }
            }
            NetEvent::CameraEnded(peer) => {
                self.cams.available.remove(peer);
            }
            NetEvent::PeerLeft(id) => {
                self.cams.available.remove(id);
                self.party.host.forget(id);
                self.party.viewer.forget(id);
                self.party.host_full.forget(id);
                self.party.viewer_full.forget(id);
                self.sync_full(media);
                self.sync_full_prompt();
                self.sync_prompt();
                return None; // the room handles the rest
            }
            _ => return None,
        }
        Some(Task::none())
    }

    /// Peers whose tile is on screen right now (everyone, except in fullscreen).
    pub(super) fn visible_peers(&self) -> Vec<PeerId> {
        // The streamer's floating camera panel shows every camera regardless of the main view.
        if self.fullscreen && self.is_watching() && !self.cam_panel_active() {
            return Vec::new();
        }
        self.peers.iter().map(|p| p.id.clone()).collect()
    }

    /// The floating camera panel may be on screen (I share and did not hide it).
    pub(super) fn cam_panel_active(&self) -> bool {
        self.hud_target().is_some() && !self.cam_panel_hidden
    }

    /// Subscribes to the cameras of visible tiles and drops the others.
    pub(super) fn sync_cameras(&mut self, media: &mut Media) {
        let wanted = watchparty::wanted_cameras(&self.visible_peers(), &self.cams.available);
        let subscribed: std::collections::HashSet<PeerId> = self.cams.sinks.keys().cloned().collect();
        if wanted.len() == subscribed.len() && wanted.iter().all(|p| subscribed.contains(p)) {
            return;
        }
        let (watch, stop) = watchparty::camera_diff(&wanted, &subscribed);
        for peer in stop {
            media.stop_watching_camera(&peer);
            self.cams.sinks.remove(&peer);
        }
        for peer in watch {
            let sink = media.watch_camera(peer.clone());
            self.cams.sinks.insert(peer, sink);
        }
    }

    /// Room teardown: turn my camera off and release received cameras.
    pub(super) fn party_teardown(&mut self, media: &mut Media) {
        media.stop_camera();
        for (peer, _) in self.cams.sinks.drain() {
            media.stop_watching_camera(&peer);
        }
        self.cams.on = false;
        self.cams.local = None;
        self.cams.available.clear();
        self.party.host.clear();
        self.party.viewer = Default::default();
        self.party.prompt_since = None;
        self.party.prompt_id = None;
        self.party.host_full.clear();
        self.party.viewer_full = Default::default();
        self.party.full_prompt_since = None;
        self.party.full_prompt_id = None;
        let evs = self.party.control.release_all();
        self.send_control(evs, media);
        self.party.control = Default::default();
        media.set_full_control(&[]);
        media.set_remote_control(false);
    }

    /// Every camera sink currently drawn (received + my preview).
    pub(super) fn cam_sinks(&self) -> impl Iterator<Item = &FrameSink> {
        self.cams.sinks.values().chain(self.cams.local.iter().filter(|_| self.cams.on))
    }

    /// Adds the camera frame rate to the stats overlay while cameras are live.
    pub(super) fn with_cam_stats(&self, mut lines: Vec<String>) -> Vec<String> {
        let n = self.cam_sinks().count();
        if n > 0 {
            lines.insert(lines.len().min(4), format!("FPS (kamera): {:.0} x {n}", self.party.cam_fps.fps / n as f32));
        }
        lines
    }

    /// Camera sink + mirroring of a participant tile. My own preview always looks mirrored:
    /// with the sender-side mirror on, the preview frames are already flipped, so the UI must
    /// not flip them again. Remote tiles show what arrives as is.
    pub(super) fn camera_of(&self, peer: &PeerInfo, is_me: bool) -> (Option<&FrameSink>, bool) {
        if is_me {
            (self.cams.local.as_ref().filter(|_| self.cams.on), !self.settings.camera_mirror_for_others)
        } else {
            (self.cams.sinks.get(&peer.id), false)
        }
    }
}
