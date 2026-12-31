//! Incoming gossip: peer expiry and handling of room messages.

use super::*;

use crate::{social::{self}, wire};
use iroh_gossip::Event;
use lumora_proto::{ChatMessage, NetEvent, PeerInfo, RemoteAction};
use lumora_proto::CameraMeta;
use std::time::Instant;

impl Node {
    pub(super) fn expire_peers(&mut self) {
        self.party.prune_stale(social::PARTY_STALE_AFTER);
        let Some(room) = &mut self.room else { return };
        let down = &room.guard.down;
        let dead: Vec<_> = room
            .peers
            .iter()
            .filter(|(k, p)| {
                p.last_seen.elapsed() > PEER_TIMEOUT
                    || down.get(*k).is_some_and(|t| t.elapsed() > moderation::DOWN_GRACE)
            })
            .map(|(k, _)| *k)
            .collect();
        for k in dead {
            self.peer_gone(&k);
        }
    }

    pub(super) fn peer_gone(&mut self, key: &iroh::PublicKey) {
        if self.forget_peer(key).is_some_and(|p| p.name.is_some()) {
            let _ = self.events.send(NetEvent::PeerLeft(pid(key)));
        }
    }

    /// Drops everything tied to `key` without a `PeerLeft` (stream / camera events are sent).
    pub(super) fn forget_peer(&mut self, key: &iroh::PublicKey) -> Option<Peer> {
        self.rc_granted.remove(key);
        self.fc_granted.remove(key);
        self.fc_access.remove(key);
        self.input.stop_controlling_peer(key);
        self.stream_gone(*key);
        self.camera_gone(*key);
        self.remote_voice.remove(key);
        let room = self.room.as_mut()?;
        room.guard.down.remove(key);
        room.peers.remove(key)
    }

    pub(super) async fn handle_gossip(&mut self, ev: Option<Result<Event, iroh_gossip::Error>>) {
        match ev {
            None | Some(Err(_)) => {
                tracing::warn!("gossip subscription closed");
                self.room = None;
                self.reset_room_state();
                self.emit(NetEvent::RoomLeft { reason: Some("Oda bağlantısı koptu".into()) });
            }
            Some(Ok(Event::NeighborUp(id))) => {
                if id != self.me {
                    if self.is_banned(&id) {
                        self.turn_away(id);
                        return;
                    }
                    if let Some(room) = &mut self.room {
                        room.guard.down.remove(&id);
                        room.peers
                            .entry(id)
                            .or_insert(Peer { name: None, last_seen: Instant::now() });
                    }
                    self.send_hello().await;
                    self.arrived(id).await;
                }
            }
            // Not removed at once: during a room move members leave the old topic before
            // everyone has followed (a graceful leave sends `Bye`, which is immediate).
            Some(Ok(Event::NeighborDown(id))) => {
                if let Some(room) = &mut self.room
                    && room.peers.contains_key(&id)
                {
                    room.guard.down.insert(id, Instant::now());
                }
            }
            Some(Ok(Event::Lagged)) => tracing::warn!("gossip receiver lagged"),
            Some(Ok(Event::Received(m))) => {
                let Some(room) = &self.room else { return };
                // Signature is bound to this room's topic; stale/future timestamps are rejected.
                let d = match wire::inspect(&room.topic, &m.content) {
                    Some(wire::Checked::Fresh(d)) => d,
                    Some(wire::Checked::OutOfWindow { from, ts_ms }) => {
                        self.note_skew(from, ts_ms);
                        return;
                    }
                    None => {
                        tracing::debug!("dropping undecodable/unsigned message");
                        return;
                    }
                };
                if d.from == self.me {
                    return;
                }
                if self.is_banned(&d.from) {
                    self.turn_away(d.from);
                    return;
                }
                let Some(room) = &mut self.room else { return };
                // Replay protection: each (sender, nonce) is honoured once (incl. Bye).
                if !room.replay.check_and_insert(&d.from, d.nonce, d.ts_ms, wire::now_ms()) {
                    tracing::debug!("dropping replayed message");
                    return;
                }
                room.guard.skew.accepted(d.from, d.ts_ms, Instant::now());
                room.guard.down.remove(&d.from);
                self.arrived(d.from).await;
                self.handle_msg(d.from, d.msg).await;
            }
            Some(Ok(_)) => {}
        }
    }

    pub(super) async fn handle_msg(&mut self, from: iroh::PublicKey, msg: wire::Msg) {
        match &msg {
            wire::Msg::Bye => {
                // A rate-limited Bye is simply ignored.
                if self.party.allow_bye(from) {
                    self.peer_gone(&from);
                }
                return;
            }
            wire::Msg::Hello { .. } if !self.party.allow_hello(from) => return,
            _ => {}
        }
        let Some(room) = &mut self.room else { return };
        let entry = room
            .peers
            .entry(from)
            .or_insert(Peer { name: None, last_seen: Instant::now() });
        entry.last_seen = Instant::now();
        match msg {
            wire::Msg::Hello { name, stream, voice, seq, .. } => {
                let first = entry.name.is_none();
                let name = social::clean_name(&name, &from);
                entry.name = Some(name.clone());
                if first {
                    let _ = self
                        .events
                        .send(NetEvent::PeerJoined(PeerInfo { id: pid(&from), name }));
                    // They are new to us, so they probably missed our name too.
                    self.send_hello().await;
                    self.share_bans(from);
                }
                if self.fresh_media(from, seq) {
                    self.note_stream(from, stream.map(Into::into));
                }
                self.note_voice(from, voice);
            }
            wire::Msg::Voice { muted, deafened, .. } => {
                if self.party.allow_voice(from) {
                    self.note_voice(from, (muted, deafened))
                }
            }
            wire::Msg::Chat { text, timestamp_ms, .. } => {
                if text.chars().count() > MAX_CHAT_CHARS || text.len() > MAX_CHAT_BYTES || text.trim().is_empty() || !self.party.allow_chat(from) {
                    return;
                }
                // Only bidi overrides are stripped here: zero-width joiners are needed by emoji sequences.
                let text: String = text.chars().filter(|c| !social::is_bidi_override(*c)).collect();
                let timestamp_ms = timestamp_ms.min(now_ms());
                let name = entry
                    .name
                    .clone()
                    .unwrap_or_else(|| from.fmt_short().to_string());
                let _ = self.events.send(NetEvent::Chat(ChatMessage {
                    from: PeerInfo { id: pid(&from), name },
                    text,
                    timestamp_ms,
                }));
            }
            wire::Msg::Typing { typing, .. } => {
                if !self.party.allow_typing(from) {
                    return;
                }
                let _ = self.events.send(NetEvent::Typing { peer: pid(&from), typing });
            }
            wire::Msg::StreamStart { meta, seq, .. } => {
                if self.fresh_media(from, seq) {
                    self.note_stream(from, Some(meta.into()));
                }
            }
            wire::Msg::StreamStop { seq, .. } => {
                if self.fresh_media(from, seq) {
                    self.note_stream(from, None);
                }
            }
            wire::Msg::CameraStart { meta, seq, .. } if self.fresh_media(from, seq) => {
                self.note_camera(from, Some(CameraMeta { width: meta.0, height: meta.1, fps: meta.2 }))
            }
            wire::Msg::CameraStop { seq, .. } if self.fresh_media(from, seq) => self.note_camera(from, None),
            wire::Msg::CameraStart { .. } | wire::Msg::CameraStop { .. } => {}
            wire::Msg::Bye => {}
            wire::Msg::Reaction { emoji, .. } => {
                if !emoji.is_empty() && emoji.len() <= 16 && self.party.allow_reaction(from) {
                    let _ = self.events.send(NetEvent::Reaction { from: pid(&from), emoji });
                }
            }
            wire::Msg::Pointer { stream_of, x, y, .. } => {
                if x.is_finite() && y.is_finite() && self.pointer_allowed(&stream_of) && self.party.allow_pointer(from) {
                    let _ = self.events.send(NetEvent::Pointer {
                        from: pid(&from),
                        stream_of: pid(&stream_of),
                        x: x.clamp(0.0, 1.0),
                        y: y.clamp(0.0, 1.0),
                    });
                }
            }
            wire::Msg::Countdown { seconds, .. } => {
                if (1..=10).contains(&seconds) && self.party.allow_countdown(from) {
                    let _ = self.events.send(NetEvent::Countdown { from: pid(&from), seconds });
                }
            }
            wire::Msg::RemoteControl { target, action, .. } => {
                let allowed = self.local_stream.as_ref().is_some_and(|m| m.remote_control) || (self.local_stream.is_some() && self.rc_granted.contains(&from));
                let action = match action {
                    0 => Some(RemoteAction::PlayPause),
                    1 => Some(RemoteAction::SeekBack),
                    2 => Some(RemoteAction::SeekForward),
                    _ => None,
                };
                if let (true, true, Some(action)) = (target == self.me, allowed, action)
                    && self.party.allow_rc_action(from)
                {
                    let _ = self.events.send(NetEvent::RemoteControlRequested { from: pid(&from), action });
                }
            }
            wire::Msg::RequestRemoteControl { target, .. } => {
                if target == self.me && self.local_stream.is_some() && self.party.allow_rc_request(from) {
                    let _ = self.events.send(NetEvent::RemoteControlAccessRequested { from: pid(&from) });
                }
            }
            wire::Msg::RespondRemoteControl { to, granted, .. } => {
                if to == self.me {
                    let _ = self.events.send(NetEvent::RemoteControlAccess { from: pid(&from), granted });
                }
            }
            wire::Msg::RequestFullControl { target, .. } => {
                // Never auto-granted: the streamer's UI always asks.
                if target == self.me && self.local_stream.is_some() && self.fc_requests.allow(from) {
                    let _ = self.events.send(NetEvent::FullControlRequested { from: pid(&from) });
                }
            }
            wire::Msg::RespondFullControl { to, granted, .. } => {
                if to == self.me {
                    if granted {
                        // Only a streamer can grant control of its screen.
                        if !self.remote_streams.contains_key(&from) {
                            return;
                        }
                        self.fc_access.insert(from);
                    } else {
                        self.fc_access.remove(&from);
                        self.input.stop_controlling_peer(&from);
                    }
                    let _ = self.events.send(NetEvent::FullControlAccess { from: pid(&from), granted });
                }
            }
        }
    }
}
