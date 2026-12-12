//! Camera, reactions, laser pointer and remote-control prompts.

use super::*;

impl State {
    pub(in crate::screens::room) fn start_camera(&mut self, media: &mut Media) -> Result<(), String> {
        media.set_camera_mirrored(self.settings.camera_mirror_for_others);
        media.start_camera(self.settings.camera_device.clone())?;
        self.cams.on = true;
        self.cams.local = media.local_camera();
        Ok(())
    }

    pub(in crate::screens::room) fn send_reaction(&mut self, index: usize, now: Instant, commands: &UnboundedSender<NetCommand>) {
        let Some(emoji) = REACTIONS.get(index) else { return };
        self.party.reactions_open = false;
        if !self.party.limiter.allow(now) {
            return;
        }
        let _ = commands.send(NetCommand::SendReaction { emoji: (*emoji).to_string() });
        self.add_reaction((*emoji).to_string(), self.me.name.clone(), now);
    }

    pub(in crate::screens::room) fn add_reaction(&mut self, emoji: String, name: String, now: Instant) {
        self.party.seq += 1;
        let seq = self.party.seq;
        self.party.reactions.push(Reaction {
            emoji,
            name,
            x: reaction_x(seq),
            drift: watchparty::jitter(seq + 991) * 2.0 - 1.0,
            born: now,
        });
    }

    /// Streamer: answers (or revokes) `to` and tells the media / net layer.
    pub(in crate::screens::room) fn respond_remote(
        &mut self,
        to: PeerId,
        granted: bool,
        commands: &UnboundedSender<NetCommand>,
        media: &mut Media,
    ) {
        self.party.host.respond(&to, granted);
        send_access(commands, media, NetCommand::RespondRemoteControl { to, granted });
        self.sync_prompt();
    }

    /// Restarts the slide-in animation when the prompt shows somebody new.
    pub(in crate::screens::room) fn sync_prompt(&mut self) {
        match self.party.host.current() {
            Some(id) if self.party.prompt_id.as_ref() != Some(id) => {
                self.party.prompt_id = Some(id.clone());
                self.party.prompt_since = Some(Instant::now());
            }
            Some(_) => {}
            None => {
                self.party.prompt_id = None;
                self.party.prompt_since = None;
            }
        }
    }

    pub(in crate::screens::room) fn send_pointer(&mut self, now: Instant, commands: &UnboundedSender<NetCommand>) {
        if !(self.party.alt_down || self.party.pointer_mode) || !self.watched_pointer_allowed() {
            return;
        }
        let (Some(stream_of), Some((x, y))) = (self.watching().cloned(), self.party.cursor) else { return };
        let _ = commands.send(NetCommand::SendPointer { stream_of: stream_of.clone(), x, y });
        self.set_pointer(self.me.id.clone(), stream_of, x, y, now);
    }

    pub(in crate::screens::room) fn set_pointer(&mut self, from: PeerId, stream_of: PeerId, x: f32, y: f32, now: Instant) {
        let name = self.name_of(&from);
        self.party.pointers.set(PointerMark {
            color_idx: chat::color_index(&from, 8),
            from,
            name,
            stream_of,
            x: x.clamp(0.0, 1.0),
            y: y.clamp(0.0, 1.0),
            born: now,
        });
    }

    /// The streamer I watch, when I may control them (everyone allowed, or I was granted).
    pub(in crate::screens::room) fn watched_remote_target(&self) -> Option<PeerId> {
        let peer = self.watching()?;
        let s = self.streamers.iter().find(|s| &s.peer == peer)?;
        self.party.viewer.can_control(peer, s.meta.remote_control).then(|| s.peer.clone())
    }

    /// What the control bar offers for remote control of the watched stream.
    pub(in crate::screens::room) fn remote_ui(&self) -> stream_area::RemoteUi<Message> {
        use stream_area::RemoteUi;
        let Some(peer) = self.watching() else { return RemoteUi::Hidden };
        if self.watched_remote_target().is_some() {
            return RemoteUi::Controls;
        }
        match self.party.viewer.state(peer) {
            AccessState::Pending => RemoteUi::Pending,
            _ => RemoteUi::Request(Message::Party(PartyMsg::RequestRemote)),
        }
    }

    /// The streamer I watch allows laser pointers (default for older streamers).
    pub(in crate::screens::room) fn watched_pointer_allowed(&self) -> bool {
        self.watching()
            .and_then(|p| self.streamers.iter().find(|s| &s.peer == p))
            .is_none_or(|s| s.meta.pointer_allowed)
    }
}
