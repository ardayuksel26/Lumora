//! Messages received from friends (and strangers).

use super::*;

use crate::store::StoredDm;
use iroh::PublicKey;
use lumora_proto::{FriendStatus, NetEvent, PeerInfo};
use std::time::Duration;

impl Actor {
    pub(super) fn on_msg(&mut self, from: PublicKey, msg: SMsg) {
        let status = self.contacts.get(&from).map(|c| c.status);
        match msg {
            SMsg::FriendRequest { name } => {
                let name = clean_name(&name, &from);
                match status {
                    None => {
                        let incoming = self
                            .contacts
                            .values()
                            .filter(|c| c.status == FriendStatus::IncomingRequest)
                            .count();
                        if incoming >= MAX_INCOMING_REQUESTS {
                            self.close_peer(&from);
                            return;
                        }
                        self.contacts.insert(
                            from,
                            Contact {
                                name: name.clone(),
                                status: FriendStatus::IncomingRequest,
                                unread: 0,
                                in_room: false,
                                avatar: None,
                                nickname: None,
                            },
                        );
                        self.emit(NetEvent::FriendRequest { from: PeerInfo { id: pid(&from), name } });
                        self.changed();
                    }
                    Some(FriendStatus::OutgoingRequest) => {
                        // Both asked each other: that is an acceptance.
                        self.send(&from, SMsg::FriendAccept { name: self.my_name.clone() });
                        self.become_friend(from, Some(name));
                    }
                    Some(FriendStatus::IncomingRequest) => {
                        if let Some(c) = self.contacts.get_mut(&from) {
                            c.name = name;
                        }
                        self.changed();
                    }
                    Some(FriendStatus::Friend) => {
                        // They lost their state; re-confirm.
                        self.send(&from, SMsg::FriendAccept { name: self.my_name.clone() });
                        self.send(&from, self.presence());
                    }
                }
            }
            SMsg::FriendAccept { name } => {
                if status == Some(FriendStatus::OutgoingRequest) {
                    self.become_friend(from, Some(clean_name(&name, &from)));
                }
            }
            SMsg::FriendReject => {
                if status == Some(FriendStatus::OutgoingRequest) {
                    self.contacts.remove(&from);
                    self.changed();
                }
            }
            SMsg::FriendRemove => {
                if status.is_some() {
                    self.contacts.remove(&from);
                    self.changed();
                }
            }
            SMsg::Presence { name, in_room } => match status {
                None => self.reject_stranger(&from),
                Some(FriendStatus::IncomingRequest) => {}
                Some(s) => {
                    // A presence from our outgoing request implies they accepted.
                    if s == FriendStatus::OutgoingRequest {
                        self.become_friend(from, None);
                    }
                    let name = clean_name(&name, &from);
                    if let Some(c) = self.contacts.get_mut(&from)
                        && (c.name != name || c.in_room != in_room)
                    {
                        c.name = name;
                        c.in_room = in_room;
                        self.changed();
                    }
                }
            },
            SMsg::Dm { id, text, ts } => {
                if status.is_none() {
                    return self.reject_stranger(&from);
                }
                if status == Some(FriendStatus::OutgoingRequest) {
                    self.become_friend(from, None);
                } else if status != Some(FriendStatus::Friend) {
                    return;
                }
                if !self.within_rate(from) || text.len() > MAX_TEXT {
                    return;
                }
                self.send(&from, SMsg::DmAck { id });
                if self.dm_list(from).iter().any(|d| !d.outgoing && d.id == id) {
                    return; // duplicate of an already stored message
                }
                let rec = StoredDm { id, outgoing: false, text, ts: ts.min(now_ms()), delivered: true };
                self.dm_list(from).push(rec.clone());
                self.save_dm(from);
                if let Some(c) = self.contacts.get_mut(&from) {
                    c.unread += 1;
                }
                self.emit(NetEvent::DirectMessage(Self::dm_of(&from, &rec)));
                self.changed();
            }
            SMsg::DmAck { id } => {
                let list = self.dm_list(from);
                if let Some(d) = list.iter_mut().find(|d| d.outgoing && d.id == id && !d.delivered) {
                    d.delivered = true;
                    let ev = Self::dm_of(&from, d);
                    self.save_dm(from);
                    self.emit(NetEvent::DirectMessage(ev));
                }
            }
            SMsg::RoomInvite { ticket } => match status {
                None => self.reject_stranger(&from),
                Some(FriendStatus::Friend) if ticket.len() <= 2048 && self.within_rate(from) => {
                    let name = self.contacts[&from].shown();
                    self.emit(NetEvent::RoomInvite { from: PeerInfo { id: pid(&from), name }, ticket });
                }
                _ => {}
            },
            SMsg::Ping => {}
            SMsg::Avatar { data } => {
                if data.len() > lumora_proto::MAX_AVATAR_BYTES {
                    tracing::warn!(
                        "ignoring oversized avatar from {} ({} bytes)",
                        from.fmt_short(),
                        data.len()
                    );
                    return;
                }
                match status {
                    None => self.reject_stranger(&from),
                    Some(FriendStatus::IncomingRequest) => {}
                    Some(_) => {
                        if let Some(c) = self.contacts.get_mut(&from) {
                            c.avatar = if data.is_empty() { None } else { Some(data) };
                        }
                        self.emit_friends();
                    }
                }
            }
            SMsg::CallInvite { call_id, ticket } => match call_gate(status) {
                Gate::Stranger => self.reject_stranger(&from),
                Gate::Allow if ticket.len() <= 2048 && self.within_rate(from) => {
                    let name = self.contacts[&from].shown();
                    self.emit(NetEvent::IncomingCall { from: PeerInfo { id: pid(&from), name }, call_id, ticket });
                }
                _ => {}
            },
            SMsg::CallCancel { call_id } => match call_gate(status) {
                Gate::Stranger => self.reject_stranger(&from),
                Gate::Allow if self.within_rate(from) => {
                    self.emit(NetEvent::CallCancelled { from: pid(&from), call_id });
                }
                _ => {}
            },
            SMsg::CallDecline { call_id, busy } => match call_gate(status) {
                Gate::Stranger => self.reject_stranger(&from),
                Gate::Allow if self.within_rate(from) => {
                    let name = self.contacts[&from].shown();
                    self.emit(NetEvent::CallDeclined { by: PeerInfo { id: pid(&from), name }, call_id, busy });
                }
                _ => {}
            },
        }
    }

    /// Up to 20 DMs/invites per 10 s per peer.
    pub(super) fn within_rate(&mut self, p: PublicKey) -> bool {
        allow(self.rates.entry(p).or_insert_with(Window::new), 20, Duration::from_secs(10))
    }

    /// A non-contact sent something other than a friend request: tell it to forget us.
    pub(super) fn reject_stranger(&self, p: &PublicKey) {
        self.send(p, SMsg::FriendRemove);
        self.close_peer(p);
    }
}
