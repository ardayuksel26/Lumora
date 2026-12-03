//! `NetCommand`s from the UI handled by the social actor.

use super::*;

use crate::store::StoredDm;
use iroh::PublicKey;
use lumora_proto::{FriendStatus, NetCommand, NetEvent, PeerId};

impl Actor {
    pub(super) fn command(&mut self, c: NetCommand) {
        let key = |id: &PeerId| id.0.parse::<PublicKey>().ok();
        match c {
            NetCommand::SetProfileName { name } => {
                self.my_name = name.chars().filter(|c| !c.is_control() && !is_spoofy(*c)).collect::<String>().trim().chars().take(MAX_NAME_CHARS).collect();
                self.store.save_profile(&self.my_name);
                self.emit(NetEvent::Profile { name: self.my_name.clone(), avatar: self.my_avatar.clone() });
                self.broadcast_presence();
            }
            NetCommand::SetProfileAvatar { data } => {
                // The UI is responsible for cropping/encoding under MAX_AVATAR_BYTES (like
                // `SetProfileName` trusts the UI's char-count trim); the wire-level cap below
                // in `on_msg`'s `SMsg::Avatar` arm is what protects us against a peer that
                // does not.
                self.my_avatar = data;
                self.store.save_avatar(self.my_avatar.as_deref());
                self.emit(NetEvent::Profile { name: self.my_name.clone(), avatar: self.my_avatar.clone() });
                self.broadcast_avatar();
            }
            NetCommand::SendFriendRequest { code } => {
                let Ok(peer) = code.trim().parse::<PublicKey>() else {
                    return self.err("Geçersiz arkadaş kodu");
                };
                if peer == self.me {
                    return self.err("Kendinize arkadaşlık isteği gönderemezsiniz");
                }
                match self.contacts.get(&peer).map(|c| c.status) {
                    Some(FriendStatus::Friend) => return self.err("Zaten arkadaşsınız"),
                    Some(FriendStatus::IncomingRequest) => {
                        return self.command(NetCommand::AcceptFriend { id: pid(&peer) });
                    }
                    Some(FriendStatus::OutgoingRequest) => {}
                    None => {
                        let name = peer.fmt_short().to_string();
                        self.contacts.insert(
                            peer,
                            Contact {
                                name,
                                status: FriendStatus::OutgoingRequest,
                                unread: 0,
                                in_room: false,
                                avatar: None,
                                nickname: None,
                            },
                        );
                        self.changed();
                    }
                }
                // Deliver now if connected, otherwise dial immediately.
                if !self.send(&peer, SMsg::FriendRequest { name: self.my_name.clone() }) {
                    self.next_dial.remove(&peer);
                    self.on_tick();
                }
            }
            NetCommand::AcceptFriend { id } => {
                let Some(peer) = key(&id) else { return };
                if self.contacts.get(&peer).map(|c| c.status) == Some(FriendStatus::IncomingRequest) {
                    self.send(&peer, SMsg::FriendAccept { name: self.my_name.clone() });
                    self.become_friend(peer, None);
                    if !self.live.contains_key(&peer) {
                        self.next_dial.remove(&peer);
                        self.on_tick();
                    }
                }
            }
            NetCommand::RejectFriend { id } => {
                let Some(peer) = key(&id) else { return };
                if self.contacts.get(&peer).map(|c| c.status) == Some(FriendStatus::IncomingRequest) {
                    self.send(&peer, SMsg::FriendReject);
                    self.contacts.remove(&peer);
                    self.changed();
                }
            }
            NetCommand::RemoveFriend { id } => {
                let Some(peer) = key(&id) else { return };
                if self.contacts.remove(&peer).is_some() {
                    self.send(&peer, SMsg::FriendRemove);
                    self.close_peer(&peer);
                    self.changed();
                }
            }
            NetCommand::SetFriendNickname { id, nickname } => {
                let Some(peer) = key(&id) else { return };
                let nickname = nickname.map(|n| clean_nickname(&n)).filter(|n| !n.is_empty());
                if let Some(c) = self.contacts.get_mut(&peer)
                    && c.nickname != nickname
                {
                    c.nickname = nickname;
                    self.changed();
                }
            }
            NetCommand::SendDirectMessage { to, text } => {
                let Some(peer) = key(&to) else { return };
                if self.contacts.get(&peer).map(|c| c.status) != Some(FriendStatus::Friend) {
                    return self.err("Bu kişi arkadaşınız değil");
                }
                if text.trim().is_empty() {
                    return;
                }
                if text.len() > MAX_TEXT {
                    return self.err("Mesaj çok uzun");
                }
                let rec = StoredDm { id: rand::random(), outgoing: true, text, ts: now_ms(), delivered: false };
                self.dm_list(peer).push(rec.clone());
                self.save_dm(peer);
                self.emit(NetEvent::DirectMessage(Self::dm_of(&peer, &rec)));
                if self.is_online(&peer) {
                    self.send(&peer, SMsg::Dm { id: rec.id, text: rec.text, ts: rec.ts });
                }
            }
            NetCommand::LoadConversation { with } => {
                let Some(peer) = key(&with) else { return };
                let messages = self.dm_list(peer).iter().map(|d| Self::dm_of(&peer, d)).collect();
                self.emit(NetEvent::Conversation { with, messages });
                if let Some(c) = self.contacts.get_mut(&peer)
                    && c.unread > 0
                {
                    c.unread = 0;
                    self.changed();
                }
            }
            NetCommand::InviteToRoom { to } => {
                let Some(peer) = key(&to) else { return };
                if self.contacts.get(&peer).map(|c| c.status) != Some(FriendStatus::Friend) {
                    return self.err("Bu kişi arkadaşınız değil");
                }
                let Some(ticket) = self.ticket.clone() else {
                    return self.err("Bir odada değilsiniz");
                };
                if !self.is_online(&peer) || !self.send(&peer, SMsg::RoomInvite { ticket }) {
                    self.err("Arkadaşınız çevrimdışı");
                }
            }
            NetCommand::CallFriend { to } => {
                let Some(peer) = key(&to) else { return self.call_failed(to, "Bu kişi arkadaşınız değil") };
                if self.contacts.get(&peer).map(|c| c.status) != Some(FriendStatus::Friend) {
                    return self.call_failed(to, "Bu kişi arkadaşınız değil");
                }
                let Some(ticket) = self.ticket.clone() else {
                    return self.call_failed(to, "Bir odada değilsiniz");
                };
                let call_id: u64 = rand::random();
                if !self.is_online(&peer) || !self.send(&peer, SMsg::CallInvite { call_id, ticket }) {
                    return self.call_failed(to, "Arkadaşın çevrimdışı");
                }
                self.emit(NetEvent::OutgoingCall { to, call_id });
            }
            NetCommand::CancelCall { to, call_id } => {
                if let Some(peer) = key(&to) {
                    self.send(&peer, SMsg::CallCancel { call_id });
                }
            }
            NetCommand::DeclineCall { from, call_id, busy } => {
                if let Some(peer) = key(&from) {
                    self.send(&peer, SMsg::CallDecline { call_id, busy });
                }
            }
            _ => {}
        }
    }
}
