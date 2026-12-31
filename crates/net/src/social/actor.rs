//! The social actor: contacts, live connections, persistence, dialing and presence.

use super::*;

use crate::store::{MAX_HISTORY, Store, StoredDm, StoredFriend, StoredStatus};
use iroh::{Endpoint, PublicKey, address_lookup::memory::MemoryLookup, endpoint::{Connection, VarInt}};
use lumora_proto::{DirectMessage, FriendInfo, FriendStatus, NetEvent, PeerId};
use std::{collections::{BTreeMap, HashMap, HashSet}, time::{Duration, Instant}};
use tokio::sync::mpsc;

// ---------------------------------------------------------------------------
// Actor
// ---------------------------------------------------------------------------

pub(super) struct Contact {
    pub(super) name: String,
    pub(super) status: FriendStatus,
    pub(super) unread: u32,
    pub(super) in_room: bool,
    /// Last avatar this friend sent us (re-synced on each connection, never persisted).
    pub(super) avatar: Option<Vec<u8>>,
    /// Our local nickname for them (persisted, never sent).
    pub(super) nickname: Option<String>,
}

impl Contact {
    /// Nickname if we gave one, else their own name.
    pub(super) fn shown(&self) -> String {
        self.nickname.clone().unwrap_or_else(|| self.name.clone())
    }
}

pub(super) struct Live {
    pub(super) cid: usize,
    pub(super) conn: Connection,
    pub(super) out: mpsc::UnboundedSender<Out>,
    pub(super) dialed: bool,
    pub(super) since: Instant,
}

pub(super) struct Actor {
    pub(super) store: Store,
    pub(super) endpoint: Endpoint,
    pub(super) lookup: MemoryLookup,
    pub(super) me: PublicKey,
    pub(super) events: mpsc::UnboundedSender<NetEvent>,
    pub(super) tx: mpsc::UnboundedSender<In>,
    pub(super) my_name: String,
    pub(super) my_avatar: Option<Vec<u8>>,
    pub(super) contacts: BTreeMap<PublicKey, Contact>,
    pub(super) live: HashMap<PublicKey, Live>,
    pub(super) dialing: HashSet<PublicKey>,
    pub(super) next_dial: HashMap<PublicKey, Instant>,
    pub(super) dms: HashMap<PublicKey, Vec<StoredDm>>,
    pub(super) rates: HashMap<PublicKey, Window>,
    pub(super) ticket: Option<String>,
    pub(super) test_registry: bool,
    pub(super) started: bool,
}

impl Actor {
    pub(super) async fn run(mut self, mut rx: mpsc::UnboundedReceiver<In>) {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        let registry_task = self.test_registry.then(|| {
            let (ep, me) = (self.endpoint.clone(), self.me);
            tokio::spawn(async move {
                loop {
                    REGISTRY.lock().unwrap().insert(me, ep.addr());
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
            })
        });
        loop {
            tokio::select! {
                m = rx.recv() => match m {
                    None => break,
                    Some(In::Shutdown(ack)) => {
                        for l in self.live.values() {
                            l.conn.close(VarInt::from_u32(CLOSE_NORMAL), b"shutdown");
                        }
                        // Before the ack: the caller may exit right after it.
                        self.store.flush();
                        let _ = ack.send(());
                        break;
                    }
                    Some(m) => self.handle(m),
                },
                _ = tick.tick() => self.on_tick(),
            }
        }
        self.store.flush();
        if let Some(t) = registry_task {
            t.abort();
            REGISTRY.lock().unwrap().remove(&self.me);
        }
    }

    pub(super) fn emit(&self, ev: NetEvent) {
        let _ = self.events.send(ev);
    }

    pub(super) fn err(&self, m: &str) {
        self.emit(NetEvent::Error(m.to_string()));
    }

    pub(super) fn call_failed(&self, to: PeerId, reason: &str) {
        self.emit(NetEvent::CallFailed { to, reason: reason.to_string() });
    }

    pub(super) fn is_online(&self, p: &PublicKey) -> bool {
        self.contacts.get(p).is_some_and(|c| c.status == FriendStatus::Friend) && self.live.contains_key(p)
    }

    pub(super) fn emit_friends(&self) {
        let list = self
            .contacts
            .iter()
            .map(|(k, c)| {
                let online = self.is_online(k);
                FriendInfo {
                    id: pid(k),
                    name: c.name.clone(),
                    status: c.status,
                    online,
                    in_room: online && c.in_room,
                    unread: c.unread,
                    avatar: c.avatar.clone(),
                    nickname: c.nickname.clone(),
                }
            })
            .collect();
        self.emit(NetEvent::FriendsUpdated(list));
    }

    pub(super) fn persist_friends(&self) {
        let list: Vec<StoredFriend> = self
            .contacts
            .iter()
            .map(|(k, c)| StoredFriend {
                id: k.to_string(),
                name: c.name.clone(),
                status: match c.status {
                    FriendStatus::Friend => StoredStatus::Friend,
                    FriendStatus::OutgoingRequest => StoredStatus::Outgoing,
                    FriendStatus::IncomingRequest => StoredStatus::Incoming,
                },
                unread: c.unread,
                nickname: c.nickname.clone(),
            })
            .collect();
        self.store.save_friends(list);
    }

    /// Persist + notify the UI.
    pub(super) fn changed(&self) {
        self.persist_friends();
        self.emit_friends();
    }

    pub(super) fn dm_list(&mut self, p: PublicKey) -> &mut Vec<StoredDm> {
        let store = &self.store;
        self.dms.entry(p).or_insert_with(|| store.load_dm(&p.to_string()))
    }

    pub(super) fn save_dm(&mut self, p: PublicKey) {
        let id = p.to_string();
        let list = self.dm_list(p);
        if list.len() > MAX_HISTORY {
            let extra = list.len() - MAX_HISTORY;
            list.drain(..extra);
        }
        if let Some(list) = self.dms.get(&p) {
            self.store.save_dm(&id, list);
        }
    }

    pub(super) fn dm_of(p: &PublicKey, d: &StoredDm) -> DirectMessage {
        DirectMessage {
            with: pid(p),
            outgoing: d.outgoing,
            text: d.text.clone(),
            timestamp_ms: d.ts,
            delivered: d.delivered,
        }
    }

    pub(super) fn send(&self, p: &PublicKey, m: SMsg) -> bool {
        self.live.get(p).is_some_and(|l| l.out.send(Out::Msg(m)).is_ok())
    }

    pub(super) fn close_peer(&self, p: &PublicKey) {
        if let Some(l) = self.live.get(p) {
            let _ = l.out.send(Out::Close);
        }
    }

    pub(super) fn presence(&self) -> SMsg {
        SMsg::Presence { name: self.my_name.clone(), in_room: self.ticket.is_some() }
    }

    pub(super) fn broadcast_presence(&self) {
        let p = self.presence();
        for k in self.live.keys().filter(|k| self.is_online(k)) {
            self.send(k, p.clone());
        }
    }

    pub(super) fn handle(&mut self, m: In) {
        match m {
            In::Start => {
                self.started = true;
                self.emit(NetEvent::Profile { name: self.my_name.clone(), avatar: self.my_avatar.clone() });
                self.emit_friends();
                self.on_tick();
            }
            In::Cmd(c) => self.command(c),
            In::Room(t) => {
                let changed = t.is_some() != self.ticket.is_some();
                self.ticket = t;
                if changed {
                    self.broadcast_presence();
                }
            }
            In::Conn { peer, conn, dialed, out } => self.on_conn(peer, conn, dialed, out),
            In::Msg { peer, cid, msg } => {
                if self.live.get(&peer).is_some_and(|l| l.cid == cid) {
                    self.on_msg(peer, msg);
                }
            }
            In::Closed { peer, cid } => {
                if self.live.get(&peer).is_some_and(|l| l.cid == cid) {
                    let was_online = self.is_online(&peer);
                    self.live.remove(&peer);
                    self.next_dial.insert(peer, Instant::now() + REDIAL_AFTER_DROP);
                    if let Some(c) = self.contacts.get_mut(&peer) {
                        c.in_room = false;
                    }
                    if was_online {
                        self.emit_friends();
                    }
                }
            }
            In::DialDone(p) => {
                self.dialing.remove(&p);
            }
            In::Shutdown(_) => {}
        }
    }

    pub(super) fn on_tick(&mut self) {
        if !self.started {
            return;
        }
        let now = Instant::now();
        let targets: Vec<PublicKey> = self
            .contacts
            .iter()
            .filter(|(k, c)| {
                c.status != FriendStatus::IncomingRequest
                    && !self.live.contains_key(*k)
                    && !self.dialing.contains(*k)
                    && self.next_dial.get(*k).is_none_or(|t| now >= *t)
            })
            .map(|(k, _)| *k)
            .collect();
        for peer in targets {
            self.dialing.insert(peer);
            self.next_dial.insert(peer, now + DIAL_INTERVAL);
            let (ep, lookup, tx, reg) =
                (self.endpoint.clone(), self.lookup.clone(), self.tx.clone(), self.test_registry);
            tokio::spawn(async move {
                if reg {
                    let addr = REGISTRY.lock().unwrap().get(&peer).cloned();
                    if let Some(a) = addr {
                        lookup.add_endpoint_info(a);
                    }
                }
                match tokio::time::timeout(CONNECT_TIMEOUT, ep.connect(peer, ALPN)).await {
                    Ok(Ok(conn)) => run_session(conn, true, tx.clone()).await,
                    Ok(Err(e)) => tracing::debug!("social dial {} failed: {e}", peer.fmt_short()),
                    Err(_) => tracing::debug!("social dial {} timed out", peer.fmt_short()),
                }
                let _ = tx.send(In::DialDone(peer));
            });
        }
        let stale: Vec<PublicKey> = self
            .live
            .iter()
            .filter(|(k, l)| !self.contacts.contains_key(*k) && l.since.elapsed() > STRANGER_TTL)
            .map(|(k, _)| *k)
            .collect();
        for k in stale {
            self.close_peer(&k);
        }
    }

    pub(super) fn on_conn(&mut self, peer: PublicKey, conn: Connection, dialed: bool, out: mpsc::UnboundedSender<Out>) {
        if peer == self.me {
            let _ = out.send(Out::Close);
            return;
        }
        let dialer = if dialed { self.me } else { peer };
        let good = dialer == self.me.min(peer);
        let was_online = self.is_online(&peer);
        if let Some(old) = self.live.get(&peer) {
            let old_dialer = if old.dialed { self.me } else { peer };
            if old_dialer == self.me.min(peer) && !good {
                let _ = out.send(Out::Close);
                return;
            }
            let _ = old.out.send(Out::Close);
        }
        let cid = conn.stable_id();
        self.live.insert(peer, Live { cid, conn, out, dialed, since: Instant::now() });
        match self.contacts.get(&peer).map(|c| c.status) {
            Some(FriendStatus::Friend) => {
                self.send(&peer, self.presence());
                self.send_avatar(&peer);
                self.flush_dms(peer);
                if !was_online {
                    self.emit_friends();
                }
            }
            Some(FriendStatus::OutgoingRequest) => {
                self.send(&peer, SMsg::FriendRequest { name: self.my_name.clone() });
            }
            _ => {}
        }
    }

    pub(super) fn flush_dms(&mut self, peer: PublicKey) {
        let pending: Vec<SMsg> = self
            .dm_list(peer)
            .iter()
            .filter(|d| d.outgoing && !d.delivered)
            .map(|d| SMsg::Dm { id: d.id, text: d.text.clone(), ts: d.ts })
            .collect();
        for m in pending {
            self.send(&peer, m);
        }
    }

    pub(super) fn become_friend(&mut self, peer: PublicKey, name: Option<String>) {
        if let Some(c) = self.contacts.get_mut(&peer) {
            c.status = FriendStatus::Friend;
            if let Some(n) = name {
                c.name = n;
            }
        }
        if self.live.contains_key(&peer) {
            self.send(&peer, self.presence());
            self.send_avatar(&peer);
            self.flush_dms(peer);
        }
        self.changed();
    }

    /// Sends our current avatar to `peer` if we have one set (called once on connect /
    /// becoming friends, and on broadcast when it changes — never folded into `Presence`).
    pub(super) fn send_avatar(&self, peer: &PublicKey) {
        if let Some(data) = self.my_avatar.clone() {
            self.send(peer, SMsg::Avatar { data });
        }
    }

    /// Sends our current avatar (or the "cleared" empty-data form) to every connected friend.
    pub(super) fn broadcast_avatar(&self) {
        let data = self.my_avatar.clone().unwrap_or_default();
        for k in self.live.keys().filter(|k| self.is_online(k)) {
            self.send(k, SMsg::Avatar { data: data.clone() });
        }
    }
}
