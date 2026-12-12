//! Full control ("Tam kontrol"): viewer input and streamer grants.

use super::*;

impl State {
    // --- full control: viewer ---------------------------------------------------------

    pub(in crate::screens::room) fn send_control(&self, events: Vec<lumora_proto::InputEvent>, media: &Media) {
        for ev in events {
            media.send_input(ev);
        }
    }

    /// Full-control access granted by the streamer I watch.
    pub(in crate::screens::room) fn full_granted(&self) -> bool {
        self.watching().is_some_and(|p| self.party.viewer_full.state(p) == AccessState::Granted)
    }

    pub(in crate::screens::room) fn toggle_control(&mut self, commands: &UnboundedSender<NetCommand>, media: &mut Media, now: Instant) -> Task<Message> {
        if self.party.control.on {
            self.leave_control(media);
            self.party.toasts.push("Kontrol modu kapandı".into(), now);
            return Task::none();
        }
        let Some(peer) = self.watching().cloned().filter(|_| self.full_granted()) else { return Task::none() };
        self.party.control.on = true;
        if !self.party.control.connected {
            send_access(commands, media, NetCommand::StartControlling { target: peer });
        }
        self.party.toasts.push("Kontrol modu açık — çıkmak için Esc'yi 5 sn basılı tut".into(), now);
        // Keys must go to the remote machine, not into the chat box: drop its focus.
        unfocus_all()
    }

    /// Turns the mode off and releases everything still held on the remote machine.
    pub(in crate::screens::room) fn leave_control(&mut self, media: &Media) {
        self.party.control.on = false;
        let evs = self.party.control.release_all();
        self.send_control(evs, media);
        self.party.alt_down = false;
    }

    /// The input path is gone (revoked, stream ended, stopped watching).
    pub(in crate::screens::room) fn drop_control(&mut self, media: &Media) {
        let was = self.party.control.on || self.party.control.connected;
        self.leave_control(media);
        self.party.control.connected = false;
        if was {
            self.party.outbox.push(NetCommand::StopControlling);
        }
    }

    pub(in crate::screens::room) fn raw_input(
        &mut self,
        raw: RawInput,
        commands: &UnboundedSender<NetCommand>,
        media: &mut Media,
        now: Instant,
    ) -> Task<Message> {
        match raw {
            RawInput::Modifiers(m) => {
                self.party.alt_down = m.alt();
                let evs = self.party.control.on_modifiers(m);
                self.send_control(evs, media);
            }
            RawInput::Released { key, .. } if matches!(key, keyboard::Key::Named(keyboard::key::Named::Escape)) => {
                // Esc was held back on press: a short tap is forwarded now, a 5 s hold already
                // left the mode (or leaves it right here) and forwards nothing.
                match self.party.control.esc.release(now) {
                    crate::remote_input::EscRelease::Tap => {
                        let evs = self.party.control.esc_tap();
                        self.send_control(evs, media);
                    }
                    crate::remote_input::EscRelease::Held if self.party.control.on => {
                        self.leave_control(media);
                        self.party.toasts.push("Kontrol modu kapandı".into(), now);
                    }
                    _ => {}
                }
            }
            RawInput::Released { key, physical } => {
                let evs = self.party.control.on_release(&key, &physical);
                self.send_control(evs, media);
            }
            RawInput::Pressed { key, physical, modifiers, text, captured } => {
                if self.party.control.on {
                    // Control mode swallows every key: no room shortcut (space = play / pause ...).
                    if captured {
                        // A text field of Lumora (the chat box) took the key: the user is
                        // typing here, not on the remote machine. Leave control mode.
                        self.leave_control(media);
                        self.party.toasts.push("Sohbete yazıyorsun — kontrol modu kapandı".into(), now);
                    } else if matches!(key, keyboard::Key::Named(keyboard::key::Named::Escape)) {
                        // Not forwarded yet: held 5 s = exit, tapped = forwarded on release.
                        self.party.control.esc.press(now);
                    } else {
                        let evs = self.party.control.on_press(&key, &physical, modifiers, text.as_deref());
                        self.send_control(evs, media);
                    }
                    return Task::none();
                }
                if self.party.control.esc.is_down() && matches!(key, keyboard::Key::Named(keyboard::key::Named::Escape)) {
                    // Auto-repeat of the Esc that just left control mode must not act as a shortcut.
                    return Task::none();
                }
                if let Some(action) = key_action(&key, modifiers, captured) {
                    return self.update_inner(Message::Key(action), commands, media);
                }
            }
        }
        Task::none()
    }

    // --- full control: streamer -------------------------------------------------------

    /// Streamer: answers (or revokes) `to`'s full-control request and tells the media / net layer.
    pub(in crate::screens::room) fn respond_full(
        &mut self,
        to: PeerId,
        granted: bool,
        commands: &UnboundedSender<NetCommand>,
        media: &mut Media,
        now: Instant,
    ) {
        let had = self.party.host_full.allows(&to);
        let granted = granted && self.streaming && self.peers.iter().any(|p| p.id == to);
        self.party.host_full.respond(&to, granted);
        // The injector learns about the grant first, then the network opens the door.
        self.sync_full(media);
        send_access(commands, media, NetCommand::RespondFullControl { to: to.clone(), granted });
        let name = self.name_of(&to);
        if granted {
            self.party.toasts.push(format!("{name} bilgisayarını kontrol edebilir — durdurmak için Esc'yi 5 sn basılı tut"), now);
        } else if had {
            self.party.toasts.push(format!("{name} artık bilgisayarını kontrol edemiyor"), now);
        }
        self.sync_full_prompt();
    }

    /// Tells the media layer who holds full control (it watches for Esc held for 5 s meanwhile).
    pub(in crate::screens::room) fn sync_full(&self, media: &mut Media) {
        media.set_full_control(self.party.host_full.granted());
    }

    /// Restarts the slide-in animation when the full-control prompt shows somebody new.
    pub(in crate::screens::room) fn sync_full_prompt(&mut self) {
        let known: Vec<PeerId> = self.peers.iter().map(|p| p.id.clone()).collect();
        self.party.host_full.prune(|p| known.contains(p));
        match self.party.host_full.current() {
            Some(id) if self.party.full_prompt_id.as_ref() != Some(id) => {
                self.party.full_prompt_id = Some(id.clone());
                self.party.full_prompt_since = Some(Instant::now());
            }
            Some(_) => {}
            None => {
                self.party.full_prompt_id = None;
                self.party.full_prompt_since = None;
            }
        }
    }

    /// Someone controls my computer right now (for the HUD / banner).
    pub(in crate::screens::room) fn full_controllers(&self) -> Vec<&PeerInfo> {
        self.party.host_full.granted().iter().filter_map(|id| self.peers.iter().find(|p| &p.id == id)).collect()
    }

    /// What the viewer's control bar offers for full control of the watched stream.
    pub(in crate::screens::room) fn full_ui(&self) -> stream_area::FullUi<Message> {
        use stream_area::FullUi;
        let Some(peer) = self.watching() else { return FullUi::Hidden };
        match self.party.viewer_full.state(peer) {
            AccessState::Granted => FullUi::Granted { on: self.party.control.on },
            AccessState::Pending => FullUi::Pending,
            AccessState::None => FullUi::Request(Message::Party(PartyMsg::RequestFull)),
        }
    }
}
