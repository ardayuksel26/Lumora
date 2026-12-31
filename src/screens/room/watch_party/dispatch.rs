//! Entry points of the watch-party feature: `update`, `on_event` and `party_update`.

use super::*;

impl State {
    /// Wraps the room's update so the camera subscriptions always follow the
    /// visible tiles (fullscreen, peers coming and going, cameras on / off).
    pub fn update(
        &mut self,
        message: Message,
        commands: &UnboundedSender<NetCommand>,
        media: &mut Media,
    ) -> Task<Message> {
        let stats_tick = matches!(message, Message::StatsTick);
        if matches!(message, Message::Hover(false)) {
            // The pointer left the video while a button was held: the release would be lost.
            let evs = self.party.control.release_buttons();
            self.send_control(evs, media);
        }
        let task = self.update_inner(message, commands, media);
        let hide_chat_badge = self.chat_open();
        if hide_chat_badge {
            self.unread = 0;
        }
        if stats_tick {
            let total: u64 = self.cam_sinks().map(FrameSink::presented_count).sum();
            self.party.cam_fps.sample(total);
        }
        self.sync_cameras(media);
        task
    }

    /// Wrapper of the network-event handler, see [`State::update`].
    pub fn on_event(&mut self, event: NetEvent, media: &mut Media) -> Task<Message> {
        let task = match self.party_event(&event, media) {
            Some(task) => task,
            None => self.on_event_inner(event, media),
        };
        self.sync_cameras(media);
        task
    }

    pub(in crate::screens::room) fn party_update(
        &mut self,
        msg: PartyMsg,
        commands: &UnboundedSender<NetCommand>,
        media: &mut Media,
    ) -> Task<Message> {
        let now = Instant::now();
        match msg {
            PartyMsg::ToggleCamera => {
                if self.cams.on {
                    media.stop_camera();
                    self.cams.on = false;
                    self.cams.local = None;
                } else if let Err(e) = self.start_camera(media) {
                    self.push_item(ChatItem::System(format!("Kamera açılamadı: {e}")));
                    return scroll_to_end();
                }
            }
            PartyMsg::CamerasLoaded(list) => {
                if let Some(m) = &mut self.audio_modal {
                    m.cameras = Some(list);
                }
            }
            PartyMsg::PickCamera(CameraChoice(device)) => {
                self.settings.camera_device = device.map(|d| d.id);
                self.persist();
                if self.cams.on {
                    media.stop_camera();
                    if let Err(e) = self.start_camera(media) {
                        self.cams.on = false;
                        self.cams.local = None;
                        self.push_item(ChatItem::System(format!("Kamera açılamadı: {e}")));
                        return scroll_to_end();
                    }
                }
            }
            PartyMsg::SetCameraMirror(on) => {
                self.settings.camera_mirror_for_others = on;
                self.persist();
                media.set_camera_mirrored(on);
            }
            PartyMsg::ToggleReactions | PartyMsg::ToggleStreamReactions => {
                // Pressing the other button while open just moves the popover there.
                let from_stream = matches!(msg, PartyMsg::ToggleStreamReactions);
                self.party.reactions_open = !self.party.reactions_open || self.react_above_stream != from_stream;
                self.react_above_stream = from_stream;
            }
            PartyMsg::React(i) => self.send_reaction(i, now, commands),
            PartyMsg::StartCountdown => {
                if self.party.countdown.is_none_or(|c| c.frame(now).is_none()) {
                    let _ = commands.send(NetCommand::StartCountdown { seconds: 3 });
                    self.party.countdown = Some(Countdown { start: now, seconds: 3 });
                }
            }
            PartyMsg::TogglePointer => self.party.pointer_mode = !self.party.pointer_mode,
            PartyMsg::ToggleAmbient => {
                self.settings.ambient = !self.settings.ambient;
                self.persist();
            }
            PartyMsg::RequestRemote => {
                if let Some(target) = self.watching().cloned()
                    && self.party.viewer.request(&target)
                {
                    send_access(commands, media, NetCommand::RequestRemoteControl { target });
                }
            }
            PartyMsg::SetRemoteMode(mode) => {
                // While somebody controls this computer the mode cannot be changed (the
                // controller could click it): stop the control first.
                if self.party.host.mode != mode && !self.party.host_full.is_active() {
                    for peer in self.party.host.set_mode(mode) {
                        send_access(commands, media, NetCommand::RespondRemoteControl { to: peer, granted: false });
                    }
                    if self.streaming {
                        media.set_remote_control(mode == RemoteMode::Everyone);
                    }
                    self.sync_prompt();
                }
            }
            PartyMsg::RespondCurrent(granted) => {
                if let Some(to) = self.party.host.current().cloned() {
                    self.respond_remote(to, granted, commands, media);
                }
            }
            PartyMsg::Revoke(peer) => self.respond_remote(peer, false, commands, media),
            PartyMsg::TogglePointerAllowed => {
                self.party.pointer_off = !self.party.pointer_off;
                if self.party.pointer_off {
                    self.party.pointers.marks.clear();
                }
                media.set_pointer_allowed(!self.party.pointer_off);
            }
            PartyMsg::Remote(action) => {
                if let Some(target) = self.watched_remote_target() {
                    let _ = commands.send(NetCommand::RemoteControl { target, action });
                }
            }
            PartyMsg::Cursor(c) => {
                self.party.cursor = c;
                self.overlay.moved(now);
                if let Some(ev) = self.party.control.on_move(c) {
                    media.send_input(ev);
                }
            }
            PartyMsg::VideoPressed => self.send_pointer(now, commands),
            PartyMsg::AnimTick => self.party.prune(now),
            PartyMsg::CamFrame => {}
            PartyMsg::RequestFull => {
                if let Some(target) = self.watching().cloned()
                    && self.party.viewer_full.request(&target)
                {
                    send_access(commands, media, NetCommand::RequestFullControl { target });
                }
            }
            PartyMsg::ToggleControl => return self.toggle_control(commands, media, now),
            PartyMsg::RespondFull(granted) => {
                // Clicks on a prompt that has not armed yet are ignored (click-jacking guard);
                // so is a new grant while somebody already controls this computer.
                if let Some(to) = self.party.host_full.current().cloned()
                    && self.party.host_full.armed(now)
                    && !(granted && self.party.host_full.is_active())
                {
                    self.respond_full(to, granted, commands, media, now);
                }
            }
            PartyMsg::ControlLockedHint => {
                self.party.toasts.push("Önce mevcut kontrolü durdur".into(), now);
            }
            PartyMsg::ControlHeartbeat => {
                if self.party.control.active() {
                    media.send_input(lumora_proto::InputEvent::Heartbeat);
                }
            }
            PartyMsg::EscTick => {
                if self.party.control.on && self.party.control.esc.tick(now) {
                    self.leave_control(media);
                    self.party.toasts.push("Kontrol modu kapandı".into(), now);
                }
            }
            PartyMsg::WindowUnfocused => {
                // The Esc release may never arrive while unfocused: do not keep swallowing.
                self.party.control.esc.reset();
                if self.party.control.on {
                    self.leave_control(media);
                    self.party.toasts.push("Pencere odağını kaybetti, kontrol modu kapandı".into(), now);
                }
            }
            PartyMsg::RevokeAllFull => {
                for peer in self.party.host_full.granted().to_vec() {
                    self.respond_full(peer, false, commands, media, now);
                }
            }
            PartyMsg::ControlButton(button, down) => {
                let evs = self.party.control.on_button(button, down, self.party.cursor);
                self.send_control(evs, media);
            }
            PartyMsg::ControlScroll(delta) => {
                if let Some(ev) = self.party.control.on_scroll(delta, self.party.cursor) {
                    media.send_input(ev);
                }
            }
            PartyMsg::Raw(raw) => return self.raw_input(raw, commands, media, now),
        }
        Task::none()
    }
}
