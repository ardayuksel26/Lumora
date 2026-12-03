//! MOCK-ONLY fake friends backend (compiled with `--features mock-media`).
//! Stands in for the network layer's profile / friends / direct-message
//! handling: friend commands are answered here instead of being sent to `net`.
//!
//! Env switches (DEV-ONLY): `LUMORA_MOCK_NEW_USER=1` starts with an empty profile
//! (welcome card), `LUMORA_MOCK_QUIET=1` suppresses the request / invite toasts.

use std::collections::HashMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use lumora_proto::{DirectMessage, FriendInfo, FriendStatus, NetCommand, NetEvent, PeerId, PeerInfo};

enum Item {
    Event(NetEvent),
    /// The other side accepts our outgoing request.
    Accepted(PeerId),
}

pub struct MockFriends {
    friends: Vec<FriendInfo>,
    convos: HashMap<PeerId, Vec<DirectMessage>>,
    queue: Vec<(Instant, Item)>,
    next_call: u64,
    name: String,
    avatar: Option<Vec<u8>>,
}

fn id(s: &str) -> PeerId {
    PeerId(s.into())
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn friend(i: &str, name: &str, status: FriendStatus, online: bool, in_room: bool, unread: u32) -> FriendInfo {
    FriendInfo { id: id(i), name: name.into(), status, online, in_room, unread, avatar: None, nickname: None }
}

impl MockFriends {
    pub fn new() -> Self {
        let now = Instant::now();
        let friends = vec![
            friend("mock-deniz", "Deniz", FriendStatus::Friend, true, false, 2),
            friend("mock-elif", "Elif Kaya", FriendStatus::Friend, true, true, 0),
            friend("mock-selin", "Selin", FriendStatus::Friend, true, false, 0),
            friend("mock-mert", "Mert", FriendStatus::Friend, false, false, 0),
            friend("mock-ayse", "Ayşe Demir", FriendStatus::Friend, false, false, 0),
            friend("mock-can", "Can", FriendStatus::IncomingRequest, false, false, 0),
            friend("mock-zeynep", "Zeynep", FriendStatus::OutgoingRequest, false, false, 0),
        ];
        let name = if std::env::var_os("LUMORA_MOCK_NEW_USER").is_some() { "" } else { "Ada" };
        let mut m = Self { friends, convos: HashMap::new(), queue: Vec::new(), next_call: 1, name: name.into(), avatar: None };
        m.queue.push((now, Item::Event(NetEvent::Profile { name: m.name.clone(), avatar: None })));
        m.queue.push((now, Item::Event(NetEvent::FriendsUpdated(m.friends.clone()))));
        if std::env::var_os("LUMORA_MOCK_QUIET").is_none() {
            let can = PeerInfo { id: id("mock-can"), name: "Can".into() };
            m.queue.push((now + Duration::from_secs(5), Item::Event(NetEvent::FriendRequest { from: can })));
            let deniz = PeerInfo { id: id("mock-deniz"), name: "Deniz".into() };
            m.queue.push((
                now + Duration::from_secs(8),
                Item::Event(NetEvent::RoomInvite { from: deniz, ticket: "mock-room-ticket".into() }),
            ));
            // An incoming call (modal on any screen); a second one while it rings gets "meşgul".
            let selin = PeerInfo { id: id("mock-selin"), name: "Selin".into() };
            m.queue.push((
                now + Duration::from_secs(14),
                Item::Event(NetEvent::IncomingCall { from: selin, call_id: 900, ticket: "mock-room-ticket".into() }),
            ));
        }
        m
    }

    fn after(&mut self, secs: f32, ev: NetEvent) {
        self.queue.push((Instant::now() + Duration::from_secs_f32(secs), Item::Event(ev)));
    }

    fn push_friends(&mut self) {
        let list = self.friends.clone();
        self.after(0.0, NetEvent::FriendsUpdated(list));
    }

    fn seed(with: &PeerId) -> Vec<DirectMessage> {
        if with.0 != "mock-deniz" {
            return Vec::new();
        }
        let t = now_ms();
        let m = |outgoing, text: &str, ago_min: u64| DirectMessage {
            with: with.clone(),
            outgoing,
            text: text.into(),
            timestamp_ms: t - ago_min * 60_000,
            delivered: true,
        };
        vec![
            m(false, "Selam! Akşam film izleyelim mi?", 42),
            m(false, "Geçen konuştuğumuz filmi buldum, 4K.", 41),
            m(true, "Olur, 9 gibi odayı açarım.", 30),
            m(false, "Süper, ben hazırım.", 28),
        ]
    }

    pub fn handle(&mut self, cmd: NetCommand) {
        match cmd {
            NetCommand::SetProfileName { name } => {
                self.name = name;
                let (name, avatar) = (self.name.clone(), self.avatar.clone());
                self.after(0.1, NetEvent::Profile { name, avatar });
            }
            NetCommand::SetProfileAvatar { data } => {
                self.avatar = data;
                let (name, avatar) = (self.name.clone(), self.avatar.clone());
                self.after(0.1, NetEvent::Profile { name, avatar });
            }
            NetCommand::SendFriendRequest { code } => {
                if code.starts_with("bad") {
                    self.after(0.4, NetEvent::Error("Bu arkadaşlık koduna ulaşılamadı. Kodu kontrol edip tekrar dene.".into()));
                    return;
                }
                let name = format!("Arkadaş {}", code.chars().take(4).collect::<String>());
                self.friends.push(friend(&code, &name, FriendStatus::OutgoingRequest, false, false, 0));
                self.push_friends();
                self.queue.push((Instant::now() + Duration::from_secs(6), Item::Accepted(PeerId(code))));
            }
            NetCommand::SetFriendNickname { id, nickname } => {
                if let Some(f) = self.friends.iter_mut().find(|f| f.id == id) {
                    f.nickname = nickname.map(|n| n.trim().to_string()).filter(|n| !n.is_empty());
                }
                self.push_friends();
            }
            NetCommand::AcceptFriend { id } => {
                if let Some(f) = self.friends.iter_mut().find(|f| f.id == id) {
                    f.status = FriendStatus::Friend;
                    f.online = true;
                }
                self.push_friends();
            }
            NetCommand::RejectFriend { id } | NetCommand::RemoveFriend { id } => {
                self.friends.retain(|f| f.id != id);
                self.convos.remove(&id);
                self.push_friends();
            }
            NetCommand::LoadConversation { with } => {
                let msgs = self.convos.entry(with.clone()).or_insert_with(|| Self::seed(&with)).clone();
                if let Some(f) = self.friends.iter_mut().find(|f| f.id == with) {
                    f.unread = 0;
                }
                self.after(0.1, NetEvent::Conversation { with, messages: msgs });
                self.push_friends();
            }
            NetCommand::SendDirectMessage { to, text } => {
                let online = self.friends.iter().find(|f| f.id == to).is_some_and(|f| f.online);
                let sent = DirectMessage {
                    with: to.clone(),
                    outgoing: true,
                    text,
                    timestamp_ms: now_ms(),
                    delivered: online,
                };
                self.convos.entry(to.clone()).or_default().push(sent.clone());
                self.after(0.4, NetEvent::DirectMessage(sent));
                if online {
                    let reply = DirectMessage {
                        with: to.clone(),
                        outgoing: false,
                        text: "Tamamdır, birazdan odadayım!".into(),
                        timestamp_ms: now_ms() + 2000,
                        delivered: true,
                    };
                    self.convos.entry(to).or_default().push(reply.clone());
                    self.after(2.0, NetEvent::DirectMessage(reply));
                }
            }
            // Calls: Deniz picks up, Selin declines, everyone else does not answer.
            NetCommand::CallFriend { to } => {
                let call_id = self.next_call;
                self.next_call += 1;
                self.after(0.2, NetEvent::OutgoingCall { to: to.clone(), call_id });
                let name = self.friends.iter().find(|f| f.id == to).map(|f| f.name.clone()).unwrap_or_default();
                let peer = PeerInfo { id: to.clone(), name };
                match to.0.as_str() {
                    "mock-deniz" => self.after(3.0, NetEvent::PeerJoined(peer)),
                    "mock-selin" => self.after(3.0, NetEvent::CallDeclined { by: peer, call_id, busy: false }),
                    _ => {}
                }
            }
            _ => {}
        }
    }

    /// Events that became due since the last poll.
    pub fn poll(&mut self, now: Instant) -> Vec<NetEvent> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < self.queue.len() {
            if self.queue[i].0 <= now {
                match self.queue.remove(i).1 {
                    Item::Event(e) => out.push(e),
                    Item::Accepted(pid) => {
                        if let Some(f) = self.friends.iter_mut().find(|f| f.id == pid) {
                            f.status = FriendStatus::Friend;
                            f.online = true;
                            out.push(NetEvent::FriendsUpdated(self.friends.clone()));
                        }
                    }
                }
            } else {
                i += 1;
            }
        }
        out
    }
}
