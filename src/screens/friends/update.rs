//! Friends screen state changes: network events, messages and subscriptions.

use super::*;

use std::time::{Duration, Instant};

use iced::widget::operation;
use iced::{Event, Subscription, Task, clipboard, keyboard, mouse};
use lumora_proto::{DirectMessage, FriendStatus, NetCommand, NetEvent, PeerInfo};

use crate::media::avatar;

impl State {
    // --- events ---------------------------------------------------------------

    /// Applies friend-related network events.
    pub fn on_event(&mut self, event: NetEvent, now: Instant) -> Task<Message> {
        match event {
            NetEvent::Profile { name, avatar } => {
                self.profile = Some(name);
                self.profile_avatar_handle = avatar.as_deref().and_then(decode_avatar);
                self.profile_avatar = avatar;
            }
            NetEvent::FriendsUpdated(list) => {
                self.friends = list;
                self.update_avatar_handles();
                self.request_sent_at = None;
                if let View::Dm(id) = self.view.clone() {
                    match self.friends.iter_mut().find(|f| f.id == id) {
                        Some(f) if f.status == FriendStatus::Friend => f.unread = 0,
                        _ => self.view = View::Friends,
                    }
                }
                if let Some(id) = &self.confirm_remove
                    && self.friend(id).is_none()
                {
                    self.confirm_remove = None;
                }
                if let Some((id, _)) = &self.nick_edit
                    && self.friend(id).is_none_or(|f| f.status != FriendStatus::Friend)
                {
                    self.nick_edit = None;
                }
            }
            NetEvent::FriendRequest { from } => self.push_toast(ToastKind::Request { from }, now),
            NetEvent::RoomInvite { from, ticket } => self.push_toast(ToastKind::Invite { from, ticket }, now),
            NetEvent::DirectMessage(m) => {
                let with = m.with.clone();
                let incoming = !m.outgoing;
                merge_dm(self.convos.entry(with.clone()).or_default(), m);
                if self.open_dm_id() == Some(&with) {
                    return operation::snap_to_end(DM_SCROLL);
                }
                if incoming && let Some(f) = self.friends.iter_mut().find(|f| f.id == with) {
                    f.unread += 1;
                }
            }
            NetEvent::Conversation { with, messages } => {
                let open = self.open_dm_id() == Some(&with);
                self.convos.insert(with, messages);
                if open {
                    return operation::snap_to_end(DM_SCROLL);
                }
            }
            _ => {}
        }
        Task::none()
    }

    // --- updates --------------------------------------------------------------

    pub fn update(&mut self, message: Message, me: Option<&PeerInfo>) -> (Task<Message>, Vec<Action>) {
        let mut actions = Vec::new();
        let task = match message {
            // Handled by the app (room create / join).
            Message::Home(_) => Task::none(),
            Message::ShowFriends => {
                self.view = View::Friends;
                Task::none()
            }
            Message::SetTab(tab) => {
                self.tab = tab;
                self.view = View::Friends;
                self.confirm_remove = None;
                self.nick_edit = None;
                Task::none()
            }
            Message::OpenDm(id) => {
                if let Some(f) = self.friends.iter_mut().find(|f| f.id == id) {
                    f.unread = 0;
                }
                self.view = View::Dm(id.clone());
                self.dm_input.clear();
                self.confirm_remove = None;
                actions.push(Action::Command(NetCommand::LoadConversation { with: id }));
                Task::batch([operation::snap_to_end(DM_SCROLL), operation::focus(DM_INPUT)])
            }
            Message::CodeChanged(v) => {
                self.code_input = v;
                self.feedback = None;
                Task::none()
            }
            Message::SendRequest => {
                match validate_code(&self.code_input, me.map(|m| m.id.0.as_str())) {
                    Ok(code) => {
                        let known = self.friends.iter().any(|f| f.id.0 == code);
                        if known {
                            self.feedback = Some((false, "Bu kişiyle zaten bir arkadaşlık kaydın var.".into()));
                        } else {
                            actions.push(Action::Command(NetCommand::SendFriendRequest { code }));
                            self.feedback = Some((true, "Arkadaşlık isteği gönderildi. Karşı taraf kabul edince burada görünecek.".into()));
                            self.request_sent_at = Some(Instant::now());
                            self.code_input.clear();
                        }
                    }
                    Err(e) => self.feedback = Some((false, e.to_string())),
                }
                Task::none()
            }
            Message::Accept(id) => {
                actions.push(Action::Command(NetCommand::AcceptFriend { id }));
                Task::none()
            }
            Message::Reject(id) => {
                actions.push(Action::Command(NetCommand::RejectFriend { id }));
                Task::none()
            }
            Message::AskRemove(id) => {
                self.confirm_remove = Some(id);
                Task::none()
            }
            Message::CancelRemove => {
                self.confirm_remove = None;
                Task::none()
            }
            Message::Remove(id) => {
                self.confirm_remove = None;
                if self.open_dm_id() == Some(&id) {
                    self.view = View::Friends;
                }
                actions.push(Action::Command(NetCommand::RemoveFriend { id }));
                Task::none()
            }
            Message::EditNickname(id) => {
                let current = self.friend(&id).and_then(|f| f.nickname.clone()).unwrap_or_default();
                self.confirm_remove = None;
                self.nick_edit = Some((id, current));
                operation::focus(NICK_INPUT)
            }
            Message::NicknameInput(v) => {
                if let Some((_, text)) = &mut self.nick_edit {
                    *text = v.chars().take(lumora_proto::MAX_NICKNAME_CHARS).collect();
                }
                Task::none()
            }
            Message::SaveNickname => {
                if let Some((id, text)) = self.nick_edit.take() {
                    let nick = text.trim().to_string();
                    let nickname = (!nick.is_empty()).then_some(nick);
                    // Optimistic: shown right away, confirmed by the next `FriendsUpdated`.
                    if let Some(f) = self.friends.iter_mut().find(|f| f.id == id) {
                        f.nickname = nickname.clone();
                    }
                    actions.push(Action::Command(NetCommand::SetFriendNickname { id, nickname }));
                }
                Task::none()
            }
            Message::CancelNickname => {
                self.nick_edit = None;
                Task::none()
            }
            Message::Hover(id) => {
                self.hovered = Some(id);
                Task::none()
            }
            Message::Unhover(id) => {
                if self.hovered.as_ref() == Some(&id) {
                    self.hovered = None;
                }
                Task::none()
            }
            Message::SearchChanged(v) => {
                self.search = v;
                Task::none()
            }
            Message::CopyCode => match me {
                Some(me) => {
                    self.copied_at = Some(Instant::now());
                    clipboard::write(me.id.0.clone())
                }
                None => Task::none(),
            },
            Message::ToggleProfile => {
                self.profile_open = !self.profile_open;
                if self.profile_open {
                    self.profile_tab = ProfileTab::default();
                    self.camera_mirror = crate::settings::load().camera_mirror_for_others;
                }
                self.profile_input = self.profile_name().to_string();
                Task::none()
            }
            Message::ProfileTab(tab) => {
                self.profile_tab = tab;
                Task::none()
            }
            Message::SetCameraMirror(on) => {
                self.camera_mirror = on;
                let mut s = crate::settings::load();
                s.camera_mirror_for_others = on;
                crate::settings::save(&s);
                Task::none()
            }
            Message::ProfileInput(v) => {
                self.profile_input = v;
                Task::none()
            }
            Message::SaveProfile => {
                let name = clean_name(&self.profile_input);
                if !name.is_empty() {
                    self.profile = Some(name.clone());
                    self.profile_open = false;
                    actions.push(Action::Command(NetCommand::SetProfileName { name }));
                }
                Task::none()
            }
            Message::OpenCamera => {
                actions.push(Action::OpenCameraModal);
                Task::none()
            }
            Message::OpenGallery => {
                actions.push(Action::OpenGalleryPicker);
                Task::none()
            }
            Message::RemoveAvatar => {
                self.profile_avatar = None;
                self.profile_avatar_handle = None;
                actions.push(Action::Command(NetCommand::SetProfileAvatar { data: None }));
                Task::none()
            }
            Message::AvatarPicked(src) => {
                if let Some(editor) = src.and_then(AvatarEditor::new) {
                    self.avatar_editor = Some(editor);
                    self.profile_open = true;
                }
                Task::none()
            }
            Message::CloseProfile => {
                if self.avatar_editor.take().is_none() {
                    self.profile_open = false;
                }
                Task::none()
            }
            Message::SplitPress(side) => {
                self.layout.press(side);
                Task::none()
            }
            Message::SplitMove(x) => {
                let right_shown = self.right_panel_shown();
                self.layout.moved(x, right_shown);
                Task::none()
            }
            Message::SplitRelease => {
                if self.layout.release() {
                    self.save_layout();
                }
                Task::none()
            }
            Message::SplitReset(side) => {
                self.layout.reset(side);
                self.save_layout();
                Task::none()
            }
            Message::SplitHover(side, on) => {
                self.layout.set_hover(side, on);
                Task::none()
            }
            Message::CropPress => {
                if let Some(ed) = &mut self.avatar_editor {
                    ed.dragging = true;
                    ed.last = None;
                }
                Task::none()
            }
            Message::CropMove(p) => {
                match self.avatar_editor.as_mut().filter(|ed| ed.dragging) {
                    Some(ed) => match ed.last.replace(p) {
                        Some(last) => {
                            ed.view.pan(p.x - last.x, p.y - last.y, avatar::PREVIEW as f32);
                            ed.refresh_throttled()
                        }
                        None => Task::none(),
                    },
                    None => Task::none(),
                }
            }
            Message::CropRelease => {
                if let Some(ed) = &mut self.avatar_editor {
                    ed.dragging = false;
                    if ed.dirty {
                        ed.refresh();
                    }
                }
                Task::none()
            }
            Message::CropFlush => {
                match &mut self.avatar_editor {
                    Some(ed) => {
                        ed.flush_pending = false;
                        if ed.dirty { ed.refresh_throttled() } else { Task::none() }
                    }
                    None => Task::none(),
                }
            }
            Message::CropZoom(z) => {
                if let Some(ed) = &mut self.avatar_editor {
                    ed.zoom_to(z);
                }
                Task::none()
            }
            Message::CropScroll(delta) => {
                if let Some(ed) = &mut self.avatar_editor {
                    let steps = match delta {
                        mouse::ScrollDelta::Lines { y, .. } => y,
                        mouse::ScrollDelta::Pixels { y, .. } => y / 40.0,
                    };
                    ed.zoom_to(ed.view.zoom() + steps * 0.15);
                }
                Task::none()
            }
            Message::CropSave => {
                match self.avatar_editor.as_mut().filter(|ed| !ed.saving) {
                    Some(ed) => {
                        ed.saving = true;
                        let (src, rect) = (ed.src.clone(), ed.view.rect());
                        Task::perform(
                            async move {
                                tokio::task::spawn_blocking(move || avatar::encode_avatar_crop(&src, rect)).await.ok().flatten()
                            },
                            Message::CropSaved,
                        )
                    }
                    None => Task::none(),
                }
            }
            Message::CropSaved(result) => {
                // The editor may have been cancelled while encoding: then the result is dropped.
                if self.avatar_editor.is_some() {
                    match result {
                        Some(bytes) => {
                            self.avatar_editor = None;
                            // Optimistic: decode immediately instead of waiting for the `Profile`
                            // echo, so the preview updates without a round trip / flicker.
                            self.profile_avatar_handle = decode_avatar(&bytes);
                            self.profile_avatar = Some(bytes.clone());
                            actions.push(Action::Command(NetCommand::SetProfileAvatar { data: Some(bytes) }));
                        }
                        None => {
                            if let Some(ed) = &mut self.avatar_editor {
                                ed.saving = false;
                            }
                            self.notice("Fotoğraf işlenemedi", Instant::now());
                        }
                    }
                }
                Task::none()
            }
            Message::CheckUpdate => {
                actions.push(Action::CheckForUpdates);
                Task::none()
            }
            Message::InstallUpdate => {
                actions.push(Action::InstallUpdate);
                Task::none()
            }
            Message::WelcomeInput(v) => {
                self.welcome_input = v;
                self.welcome_error = None;
                Task::none()
            }
            Message::WelcomeSubmit => {
                let name = clean_name(&self.welcome_input);
                if name.is_empty() {
                    self.welcome_error = Some("Lütfen bir görünen ad gir.");
                } else {
                    // Optimistic: the stored profile is echoed back via `Profile`.
                    self.profile = Some(name.clone());
                    actions.push(Action::Command(NetCommand::SetProfileName { name }));
                }
                Task::none()
            }
            Message::DmInput(v) => {
                self.dm_input = v;
                Task::none()
            }
            Message::DmSend => {
                let text = self.dm_input.trim().to_string();
                match self.open_dm_id().cloned() {
                    Some(to) if !text.is_empty() => {
                        self.dm_input.clear();
                        merge_dm(
                            self.convos.entry(to.clone()).or_default(),
                            DirectMessage {
                                with: to.clone(),
                                outgoing: true,
                                text: text.clone(),
                                timestamp_ms: now_ms(),
                                delivered: false,
                            },
                        );
                        actions.push(Action::Command(NetCommand::SendDirectMessage { to, text }));
                        Task::batch([operation::snap_to_end(DM_SCROLL), operation::focus(DM_INPUT)])
                    }
                    _ => Task::none(),
                }
            }
            Message::Tick => {
                let now = Instant::now();
                prune_toasts(&mut self.toasts, now);
                self.invite_cooldown.prune(now);
                if self.copied_at.is_some_and(|t| now.saturating_duration_since(t) >= COPIED_FOR) {
                    self.copied_at = None;
                }
                Task::none()
            }
            Message::DismissToast(id) => {
                self.toasts.retain(|t| t.id != id);
                Task::none()
            }
            Message::JoinInvite(id) => {
                if let Some(pos) = self.toasts.iter().position(|t| t.id == id)
                    && let ToastKind::Invite { ticket, .. } = self.toasts.remove(pos).kind
                {
                    actions.push(Action::JoinRoom { ticket });
                }
                Task::none()
            }
            Message::AcceptFromToast(id) => {
                if let Some(pos) = self.toasts.iter().position(|t| t.id == id)
                    && let ToastKind::Request { from } = self.toasts.remove(pos).kind
                {
                    actions.push(Action::Command(NetCommand::AcceptFriend { id: from.id }));
                }
                Task::none()
            }
            Message::OpenInvite => {
                self.invite_open = true;
                self.invite_cooldown.clear();
                Task::none()
            }
            Message::CloseInvite => {
                self.invite_open = false;
                Task::none()
            }
            Message::Call(to) => {
                // The invite list (in a room) makes way for the "aranıyor" banner.
                self.invite_open = false;
                actions.push(Action::Call { to });
                Task::none()
            }
            Message::InviteTo(to) => {
                let now = Instant::now();
                if self.invite_cooldown.is_cooling(&to, now) {
                    return (Task::none(), actions); // double click / spam
                }
                self.invite_cooldown.mark_sent(to.clone(), now);
                actions.push(Action::Command(NetCommand::InviteToRoom { to }));
                Task::none()
            }
        };
        (task, actions)
    }

    /// Ticks only while something time-dependent is on screen.
    pub fn subscription(&self) -> Subscription<Message> {
        let tick = if self.toasts.is_empty() && self.copied_at.is_none() && self.invite_cooldown.is_empty() {
            Subscription::none()
        } else {
            iced::time::every(Duration::from_secs(1)).map(|_| Message::Tick)
        };
        let esc = if self.profile_open {
            iced::event::listen_with(|event, _, _| match event {
                Event::Keyboard(keyboard::Event::KeyPressed {
                    key: keyboard::Key::Named(keyboard::key::Named::Escape), ..
                }) => Some(Message::CloseProfile),
                _ => None,
            })
        } else {
            Subscription::none()
        };
        // A crop drag follows the cursor even outside the preview, until the button is released.
        let drag = if self.avatar_editor.as_ref().is_some_and(|ed| ed.dragging) {
            iced::event::listen_with(|event, _, _| match event {
                Event::Mouse(mouse::Event::CursorMoved { position }) => Some(Message::CropMove(position)),
                Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => Some(Message::CropRelease),
                _ => None,
            })
        } else {
            Subscription::none()
        };
        Subscription::batch([tick, esc, drag, self.split_subscription()])
    }
}
