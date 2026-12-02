//! Camera tiles and the watch-party extras of the room screen (reactions,
//! laser pointer, countdown, remote control, ambient mode). A child module of
//! `room` so it can reach the private `State`; `room.rs` only dispatches here.

use std::time::{Duration, Instant};

use super::*;
use crate::components::party::{PointerView, ReactionView};
use crate::watchparty::{self, Countdown, PointerMark, REACTIONS, Reaction};

/// Messages of the camera / watch-party features.
#[derive(Debug, Clone)]
pub enum PartyMsg {
    ToggleCamera,
    CamerasLoaded(Vec<CameraDevice>),
    PickCamera(CameraChoice),
    /// Show / hide the control bar's reaction popover.
    ToggleReactions,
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
pub struct CameraChoice(Option<CameraDevice>);

impl std::fmt::Display for CameraChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0.as_ref().map_or("Varsayılan", |d| d.name.as_str()))
    }
}

fn camera_choices(list: &[CameraDevice]) -> Vec<CameraChoice> {
    std::iter::once(CameraChoice(None)).chain(list.iter().cloned().map(|d| CameraChoice(Some(d)))).collect()
}

/// Sends a remote-access command to the net layer (MOCK-ONLY: the fake media backend answers instead).
/// Removes the keyboard focus from whatever Lumora widget (chat box) has it.
fn unfocus_all() -> Task<Message> {
    iced::advanced::widget::operate::<()>(iced::advanced::widget::operation::focusable::unfocus()).discard()
}

fn send_access(commands: &UnboundedSender<NetCommand>, media: &mut Media, cmd: NetCommand) {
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
fn remote_label(action: RemoteAction) -> &'static str {
    match action {
        RemoteAction::PlayPause => "oynat/durdur",
        RemoteAction::SeekBack => "10 sn geri",
        RemoteAction::SeekForward => "10 sn ileri",
    }
}

/// Reaction anchor of the n-th reaction: spread across the middle of the stage.
fn reaction_x(seq: u64) -> f32 {
    0.2 + 0.6 * watchparty::jitter(seq)
}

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

    pub(super) fn party_update(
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
            PartyMsg::ToggleReactions => self.party.reactions_open = !self.party.reactions_open,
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
                if let Some(target) = self.watching.clone()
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
                if let Some(target) = self.watching.clone()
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
                    self.party.toasts.push("Pencere odağını kaybetti — kontrol modu kapandı".into(), now);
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

    // --- full control: viewer ---------------------------------------------------------

    fn send_control(&self, events: Vec<lumora_proto::InputEvent>, media: &Media) {
        for ev in events {
            media.send_input(ev);
        }
    }

    /// Full-control access granted by the streamer I watch.
    pub(super) fn full_granted(&self) -> bool {
        self.watching.as_ref().is_some_and(|p| self.party.viewer_full.state(p) == AccessState::Granted)
    }

    fn toggle_control(&mut self, commands: &UnboundedSender<NetCommand>, media: &mut Media, now: Instant) -> Task<Message> {
        if self.party.control.on {
            self.leave_control(media);
            self.party.toasts.push("Kontrol modu kapandı".into(), now);
            return Task::none();
        }
        let Some(peer) = self.watching.clone().filter(|_| self.full_granted()) else { return Task::none() };
        self.party.control.on = true;
        if !self.party.control.connected {
            send_access(commands, media, NetCommand::StartControlling { target: peer });
        }
        self.party.toasts.push("Kontrol modu açık — çıkmak için Esc'yi 5 sn basılı tut".into(), now);
        // Keys must go to the remote machine, not into the chat box: drop its focus.
        unfocus_all()
    }

    /// Turns the mode off and releases everything still held on the remote machine.
    fn leave_control(&mut self, media: &Media) {
        self.party.control.on = false;
        let evs = self.party.control.release_all();
        self.send_control(evs, media);
        self.party.alt_down = false;
    }

    /// The input path is gone (revoked, stream ended, stopped watching).
    pub(super) fn drop_control(&mut self, media: &Media) {
        let was = self.party.control.on || self.party.control.connected;
        self.leave_control(media);
        self.party.control.connected = false;
        if was {
            self.party.outbox.push(NetCommand::StopControlling);
        }
    }

    fn raw_input(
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
    fn respond_full(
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
    pub(super) fn sync_full(&self, media: &mut Media) {
        media.set_full_control(self.party.host_full.granted());
    }

    /// Restarts the slide-in animation when the full-control prompt shows somebody new.
    fn sync_full_prompt(&mut self) {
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
    pub(super) fn full_controllers(&self) -> Vec<&PeerInfo> {
        self.party.host_full.granted().iter().filter_map(|id| self.peers.iter().find(|p| &p.id == id)).collect()
    }

    /// What the viewer's control bar offers for full control of the watched stream.
    pub(super) fn full_ui(&self) -> stream_area::FullUi<Message> {
        use stream_area::FullUi;
        let Some(peer) = self.watching.as_ref() else { return FullUi::Hidden };
        match self.party.viewer_full.state(peer) {
            AccessState::Granted => FullUi::Granted { on: self.party.control.on },
            AccessState::Pending => FullUi::Pending,
            AccessState::None => FullUi::Request(Message::Party(PartyMsg::RequestFull)),
        }
    }

    fn start_camera(&mut self, media: &mut Media) -> Result<(), String> {
        media.start_camera(self.settings.camera_device.clone())?;
        self.cams.on = true;
        self.cams.local = media.local_camera();
        Ok(())
    }

    fn send_reaction(&mut self, index: usize, now: Instant, commands: &UnboundedSender<NetCommand>) {
        let Some(emoji) = REACTIONS.get(index) else { return };
        self.party.reactions_open = false;
        if !self.party.limiter.allow(now) {
            return;
        }
        let _ = commands.send(NetCommand::SendReaction { emoji: (*emoji).to_string() });
        self.add_reaction((*emoji).to_string(), self.me.name.clone(), now);
    }

    fn add_reaction(&mut self, emoji: String, name: String, now: Instant) {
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
    fn respond_remote(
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
    fn sync_prompt(&mut self) {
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

    fn send_pointer(&mut self, now: Instant, commands: &UnboundedSender<NetCommand>) {
        if !(self.party.alt_down || self.party.pointer_mode) || !self.watched_pointer_allowed() {
            return;
        }
        let (Some(stream_of), Some((x, y))) = (self.watching.clone(), self.party.cursor) else { return };
        let _ = commands.send(NetCommand::SendPointer { stream_of: stream_of.clone(), x, y });
        self.set_pointer(self.me.id.clone(), stream_of, x, y, now);
    }

    fn set_pointer(&mut self, from: PeerId, stream_of: PeerId, x: f32, y: f32, now: Instant) {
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
    pub(super) fn watched_remote_target(&self) -> Option<PeerId> {
        let peer = self.watching.as_ref()?;
        let s = self.streamers.iter().find(|s| &s.peer == peer)?;
        self.party.viewer.can_control(peer, s.meta.remote_control).then(|| s.peer.clone())
    }

    /// What the control bar offers for remote control of the watched stream.
    pub(super) fn remote_ui(&self) -> stream_area::RemoteUi<Message> {
        use stream_area::RemoteUi;
        let Some(peer) = self.watching.as_ref() else { return RemoteUi::Hidden };
        if self.watched_remote_target().is_some() {
            return RemoteUi::Controls;
        }
        match self.party.viewer.state(peer) {
            AccessState::Pending => RemoteUi::Pending,
            _ => RemoteUi::Request(Message::Party(PartyMsg::RequestRemote)),
        }
    }

    /// The streamer I watch allows laser pointers (default for older streamers).
    pub(super) fn watched_pointer_allowed(&self) -> bool {
        self.watching
            .as_ref()
            .and_then(|p| self.streamers.iter().find(|s| &s.peer == p))
            .is_none_or(|s| s.meta.pointer_allowed)
    }

    /// Handles incoming watch-party / camera events. `Some` = fully handled.
    fn party_event(&mut self, event: &NetEvent, media: &mut Media) -> Option<Task<Message>> {
        let now = Instant::now();
        match event {
            NetEvent::Reaction { from, emoji } => {
                if !emoji.is_empty() && emoji.chars().count() <= 8 {
                    self.add_reaction(emoji.clone(), self.name_of(from), now);
                }
            }
            NetEvent::Pointer { from, stream_of, x, y } => {
                if self.watching.as_ref() == Some(stream_of)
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
                        if self.watching.as_ref() == Some(from) {
                            // Open the input connection right away; the mode is a separate switch.
                            self.party.outbox.push(NetCommand::StartControlling { target: from.clone() });
                        }
                        Some(format!("{name} sana tam kontrol izni verdi"))
                    }
                    Some(AccessOutcome::Denied) => Some(format!("{name} tam kontrol isteğini reddetti")),
                    Some(AccessOutcome::Revoked) => {
                        if self.watching.as_ref() == Some(from) {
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
                if self.watching.as_ref() == Some(peer) {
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
    fn visible_peers(&self) -> Vec<PeerId> {
        // The streamer's floating camera panel shows every camera regardless of the main view.
        if self.fullscreen && self.watching.is_some() && !self.cam_panel_active() {
            return Vec::new();
        }
        self.peers.iter().map(|p| p.id.clone()).collect()
    }

    /// The floating camera panel may be on screen (I share and did not hide it).
    fn cam_panel_active(&self) -> bool {
        self.hud_target().is_some() && !self.cam_panel_hidden
    }

    /// Subscribes to the cameras of visible tiles and drops the others.
    fn sync_cameras(&mut self, media: &mut Media) {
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
    fn cam_sinks(&self) -> impl Iterator<Item = &FrameSink> {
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

    /// Camera sink + mirroring of a participant tile.
    pub(super) fn camera_of(&self, peer: &PeerInfo, is_me: bool) -> (Option<&FrameSink>, bool) {
        if is_me {
            (self.cams.local.as_ref().filter(|_| self.cams.on), true)
        } else {
            (self.cams.sinks.get(&peer.id), false)
        }
    }

    pub(super) fn party_subscription(&self) -> Subscription<Message> {
        let anim = if self.party.animating() {
            iced::time::every(Duration::from_millis(33)).map(|_| Message::Party(PartyMsg::AnimTick))
        } else {
            Subscription::none()
        };
        let mut sinks: Vec<FrameSink> = self.cams.sinks.values().cloned().collect();
        if !(self.fullscreen && self.watching.is_some()) || self.cam_panel_active() {
            sinks.extend(self.cams.local.clone().filter(|_| self.cams.on));
        }
        sinks.sort_by_key(FrameSink::id);
        // Person-tile backdrops animate themselves (time-based redraw requests in
        // `video::backdrop`), so no timer is needed here.
        let cams = video::camera_wakeups(&sinks).map(|()| Message::Party(PartyMsg::CamFrame));
        // While the full-control prompt ignores clicks (arming) the view must redraw once it
        // is ready; while in control mode: heartbeat + leave when the window loses focus.
        let arming = if self.party.host_full.arming(Instant::now()) {
            iced::time::every(Duration::from_millis(100)).map(|_| Message::Party(PartyMsg::AnimTick))
        } else {
            Subscription::none()
        };
        let esc = if self.party.control.on && self.party.control.esc.holding() {
            iced::time::every(Duration::from_millis(100)).map(|_| Message::Party(PartyMsg::EscTick))
        } else {
            Subscription::none()
        };
        let control = if self.party.control.on {
            Subscription::batch([
                iced::time::every(Duration::from_secs(1)).map(|_| Message::Party(PartyMsg::ControlHeartbeat)),
                iced::event::listen_with(|event, _, _| match event {
                    iced::Event::Window(iced::window::Event::Unfocused) => {
                        Some(Message::Party(PartyMsg::WindowUnfocused))
                    }
                    _ => None,
                }),
            ])
        } else {
            Subscription::none()
        };
        Subscription::batch([anim, cams, arming, control, esc])
    }

    // --- views ----------------------------------------------------------------------------

    /// Size of the watched video in pixels (for letterbox-aware pointer mapping).
    pub(super) fn video_dims(&self) -> (f32, f32) {
        if let Some((_, f)) = self.sink.latest() {
            return (f.width as f32, f.height as f32);
        }
        self.watching
            .as_ref()
            .and_then(|p| self.streamers.iter().find(|s| &s.peer == p))
            .map_or((16.0, 9.0), |s| (s.meta.width.max(1) as f32, s.meta.height.max(1) as f32))
    }

    /// Pointers on the watched stream, resolved to their current pose.
    pub(super) fn pointer_views(&self) -> Vec<PointerView> {
        let now = Instant::now();
        self.party
            .pointers
            .marks
            .iter()
            .filter(|m| self.watching.as_ref() == Some(&m.stream_of))
            .filter_map(|m| {
                let (alpha, pulse) = watchparty::pointer_pose(now.saturating_duration_since(m.born))?;
                Some(PointerView {
                    name: m.name.clone(),
                    color: theme::avatar_color(m.color_idx),
                    x: m.x,
                    y: m.y,
                    alpha,
                    pulse,
                })
            })
            .collect()
    }

    /// Floating reactions, toasts and the countdown, when any is active.
    fn party_overlay(&self) -> Option<Element<'_, Message>> {
        if !self.has_stage_overlay() {
            return None;
        }
        let now = Instant::now();
        let reactions: Vec<ReactionView> = self
            .party
            .reactions
            .items
            .iter()
            .filter_map(|r| {
                let pose = watchparty::reaction_pose(now.saturating_duration_since(r.born), r.drift)?;
                Some(ReactionView {
                    emoji: r.emoji.clone(),
                    name: ellipsize(&r.name, 14),
                    x: r.x + pose.dx,
                    rise: pose.rise,
                    alpha: pose.alpha,
                })
            })
            .collect();
        let toasts = self.party.toasts.items.iter().map(|(t, _)| t.clone()).collect();
        let countdown = self.party.countdown.and_then(|c| c.frame(now));
        Some(party::stage_overlay(reactions, toasts, countdown))
    }

    fn has_stage_overlay(&self) -> bool {
        !self.party.reactions.is_empty() || !self.party.toasts.is_empty() || self.party.countdown.is_some()
    }

    /// `base` with the party overlay on top (fullscreen watching).
    pub(super) fn with_party_overlay<'a>(&'a self, base: Element<'a, Message>) -> Element<'a, Message> {
        match self.party_overlay() {
            Some(o) => stack![base, o].into(),
            None => base,
        }
    }

    /// The stage with reactions / toasts / countdown and the reaction popover on top.
    pub(super) fn stage(&self) -> Element<'_, Message> {
        let mut layers = stack![self.stage_base()];
        if let Some(o) = self.party_overlay() {
            layers = layers.push(o);
        }
        if self.party.reactions_open {
            let bar = container(party::emoji_row(|i| Message::Party(PartyMsg::React(i)), 22.0))
                .padding(6)
                .style(theme::popover);
            layers = layers.push(
                container(bar)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .align_x(alignment::Horizontal::Center)
                    .align_y(alignment::Vertical::Bottom)
                    .padding(10),
            );
        }
        layers.into()
    }

    /// Header buttons: the countdown (remote control lives in the streamer HUD / tile).
    pub(super) fn party_header_buttons<'a>(&self, bar: iced::widget::Row<'a, Message>) -> iced::widget::Row<'a, Message> {
        bar.push(header_button(Icon::Timer, false, "Geri sayım (3-2-1)", Message::Party(PartyMsg::StartCountdown)))
    }
}

/// "Kamera" field of the settings modal.
pub(super) fn camera_field<'a>(m: &'a AudioModal, selected: Option<&str>) -> Element<'a, Message> {
    let list = m.cameras.as_deref().unwrap_or_default();
    let current = selected.and_then(|id| list.iter().find(|d| d.id == id)).cloned();
    let picker = pick_list(camera_choices(list), Some(CameraChoice(current)), |c| Message::Party(PartyMsg::PickCamera(c)))
        .width(Length::Fill)
        .padding([9, 12])
        .text_size(14)
        .style(theme::pick_list_style)
        .menu_style(theme::menu_style);
    let label = if m.cameras.is_none() { "Kamera (yükleniyor…)" } else { "Kamera" };
    field(label, picker)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camera_choice_labels() {
        assert_eq!(CameraChoice(None).to_string(), "Varsayılan");
        let list = [CameraDevice { id: "a".into(), name: "USB Kamera".into() }];
        let c = camera_choices(&list);
        assert_eq!(c.len(), 2);
        assert_eq!(c[1].to_string(), "USB Kamera");
    }

    #[test]
    fn remote_labels_are_turkish() {
        assert_eq!(remote_label(RemoteAction::PlayPause), "oynat/durdur");
        assert_eq!(remote_label(RemoteAction::SeekBack), "10 sn geri");
    }

    #[test]
    fn reactions_spread_across_the_stage() {
        let xs: Vec<f32> = (1..40).map(reaction_x).collect();
        assert!(xs.iter().all(|x| (0.2..=0.8).contains(x)));
        let (lo, hi) = xs.iter().fold((1.0f32, 0.0f32), |(l, h), &x| (l.min(x), h.max(x)));
        assert!(hi - lo > 0.3, "{lo}..{hi}");
    }
}
