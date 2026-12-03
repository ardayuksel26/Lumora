//! Routing of network events to the friends screen, the calls and the room.

use super::*;

use std::time::Instant;

use iced::Task;
use lumora_proto::{NetCommand, NetEvent, PeerInfo};

use crate::call;
use crate::screens::room;
use crate::settings;

impl App {
    pub(super) fn on_net_event(&mut self, event: NetEvent) -> Task<Message> {
        if let NetEvent::PeerJoined(p) = &event {
            // The friend we rang came in: the call is answered (banner disappears).
            self.calls.peer_joined(&p.id);
        }
        match event {
            NetEvent::OutgoingCall { .. }
            | NetEvent::IncomingCall { .. }
            | NetEvent::CallCancelled { .. }
            | NetEvent::CallFailed { .. }
            | NetEvent::CallDeclined { .. } => self.on_call_event(event),
            // Our own CreateRoom failed. The node reports it as this exact generic error (it has
            // no call-specific event), and the only room command we have in flight while the call
            // is `AwaitingRoom` is that CreateRoom; any other error is not a call failure.
            NetEvent::Error(e) if e == ERR_CREATE_ROOM && (self.calls.awaiting_room() || self.room_drop.is_pending()) => {
                self.home.busy = false;
                self.room_drop.clear();
                match self.calls.room_failed() {
                    Some(f) => {
                        self.friends.notice(e, Instant::now());
                        self.finish_call(f)
                    }
                    // The call was abandoned already: nothing to tell anybody.
                    None => Task::none(),
                }
            }
            NetEvent::Profile { .. }
            | NetEvent::FriendsUpdated(_)
            | NetEvent::FriendRequest { .. }
            | NetEvent::DirectMessage(_)
            | NetEvent::Conversation { .. }
            | NetEvent::RoomInvite { .. } => {
                let task = self.friends.on_event(event, Instant::now()).map(Message::Friends);
                self.home.name = self.friends.profile_name().to_string();
                self.sync_room_friends();
                task
            }
            NetEvent::Ready { me } => {
                self.me = Some(me);
                self.friends.on_ready();
                if self.autoplay.is_some() && self.room.is_none() {
                    // DEV-ONLY: skip the home screen.
                    self.display_name = "Test".into();
                    let _ = self.commands.send(NetCommand::CreateRoom { display_name: "Test".into() });
                }
                Task::none()
            }
            NetEvent::RoomJoined { ticket, is_host, peers } => {
                // The room of a call that was abandoned meanwhile (only a host room qualifies).
                match self.room_drop.on_room_joined(is_host, Instant::now()) {
                    Some(call::DropAction::Leave) => {
                        self.home.busy = false;
                        let _ = self.commands.send(NetCommand::LeaveRoom);
                        return Task::none();
                    }
                    Some(call::DropAction::Skip) => return Task::none(),
                    None => {}
                }
                self.room_used = false;
                let mut me = self.me.clone().unwrap_or_else(|| PeerInfo {
                    id: lumora_proto::PeerId("me".into()),
                    name: String::new(),
                });
                me.name = self.display_name.clone();
                self.home.busy = false;
                self.home.error = None;
                let mut room = room::State::new(ticket, is_host, me, peers, self.sink.clone(), settings::load());
                room.set_main_window(self.main, self.main_size.width);
                room.apply_saved(&mut self.media);
                self.room = Some(room);
                self.sync_room_friends();
                // Room created for a call: now ring the friend.
                if let Some(to) = self.calls.room_joined(Instant::now()) {
                    self.send_friend_command(NetCommand::CallFriend { to });
                }
                Task::none()
            }
            NetEvent::RoomLeft { reason } => {
                if let Some(f) = self.calls.room_left() {
                    let _ = self.finish_call(f);
                }
                self.friends.invite_open = false;
                self.home.busy = false;
                self.home.error = reason;
                match self.room.take() {
                    Some(mut room) => room.teardown(&mut self.media).map(Message::Room),
                    None => Task::none(),
                }
            }
            NetEvent::Error(e) if self.room.is_none() => {
                if !self.friends.take_error(&e, Instant::now()) {
                    self.home.busy = false;
                    self.home.error = Some(e);
                }
                Task::none()
            }
            other => match &mut self.room {
                Some(room) => room.on_event(other, &mut self.media).map(Message::Room),
                None => Task::none(),
            },
        }
    }
}
