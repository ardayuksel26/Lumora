//! Serverless friends system (`lumora/social/1`) and watch-party rate limiting.
//!
//! # Protocol
//! Friends talk over their own QUIC connections (ALPN [`ALPN`]); iroh authenticates the remote
//! endpoint id, so the connection's remote id *is* the sender. Every message is one uni stream
//! carrying a postcard-encoded [`SMsg`] (max 64 KiB). Friends are dialed by endpoint id only
//! (iroh discovery resolves the address).
//!
//! * Either side may dial. If two connections to the same peer exist, the one dialed by the
//!   smaller endpoint id wins; the other is closed (and does not count as going offline).
//! * On connect: a `Friend` gets `Presence`, queued DMs are flushed, an `OutgoingRequest`
//!   re-sends its `FriendRequest`. Connections from strangers are closed after 10 s unless the
//!   first message is a `FriendRequest`.
//! * Presence = "a live connection to a `Friend` exists". Each session sends a `Ping` every
//!   5 s and closes if nothing was received for 15 s; a closed connection means offline.
//!   Graceful shutdown (connection close frame) is detected immediately.
//! * Offline friends / outgoing requests are re-dialed every 30 s (5 s after a connection drop).
//!
//! All state is owned by a single actor task; [`Social`] is a cheap handle to it.

use crate::store::{MAX_HISTORY, Store, StoredDm, StoredFriend, StoredStatus};
use iroh::{
    Endpoint, EndpointAddr, PublicKey,
    address_lookup::memory::MemoryLookup,
    endpoint::{Connection, VarInt},
    protocol::{AcceptError, ProtocolHandler},
};
use lumora_proto::{DirectMessage, FriendInfo, FriendStatus, NetCommand, NetEvent, PeerId, PeerInfo};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::PathBuf,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::{mpsc, oneshot};

pub const ALPN: &[u8] = b"lumora/social/1";
const MAX_MSG: usize = 64 * 1024;
const MAX_TEXT: usize = 4000;
const MAX_NAME_CHARS: usize = 32;
const MAX_INCOMING_REQUESTS: usize = 20;
const DIAL_INTERVAL: Duration = Duration::from_secs(30);
const REDIAL_AFTER_DROP: Duration = Duration::from_secs(5);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const IO_TIMEOUT: Duration = Duration::from_secs(5);
const HEARTBEAT: Duration = Duration::from_secs(5);
const DEAD_AFTER: Duration = Duration::from_secs(15);
const STRANGER_TTL: Duration = Duration::from_secs(10);
const CLOSE_NORMAL: u32 = 0;

#[derive(Debug, Clone, Serialize, Deserialize)]
enum SMsg {
    FriendRequest { name: String },
    FriendAccept { name: String },
    FriendReject,
    FriendRemove,
    Presence { name: String, in_room: bool },
    Dm { id: u64, text: String, ts: u64 },
    DmAck { id: u64 },
    RoomInvite { ticket: String },
    Ping,
}

/// How the social layer is configured (storage + test hooks).
#[derive(Default, Clone)]
pub struct SocialInit {
    /// Where profile/friends/DMs live. `None` = in memory only.
    pub dir: Option<PathBuf>,
    /// Fixed identity (tests); `None` = persisted key (or random when ephemeral).
    pub secret: Option<[u8; 32]>,
    /// Publish/consult an in-process address registry instead of relying on iroh discovery.
    pub test_registry: bool,
}

static REGISTRY: LazyLock<Mutex<HashMap<PublicKey, EndpointAddr>>> = LazyLock::new(Default::default);

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn pid(k: &PublicKey) -> PeerId {
    PeerId(k.to_string())
}

// ---------------------------------------------------------------------------
// Rate limiting
// ---------------------------------------------------------------------------

struct Window {
    start: Instant,
    count: u32,
}

impl Window {
    fn new() -> Self {
        Self { start: Instant::now(), count: 0 }
    }
}

fn allow(w: &mut Window, max: u32, period: Duration) -> bool {
    if w.start.elapsed() >= period {
        *w = Window::new();
    }
    w.count += 1;
    w.count <= max
}

/// Rate limits for the room-wide watch-party messages.
pub struct Party {
    reactions: HashMap<PublicKey, Window>,
    pointers: HashMap<PublicKey, Window>,
    last_pointer: Option<Instant>,
    rc_requests: HashMap<PublicKey, Instant>,
}

impl Party {
    pub fn new() -> Self {
        Self { reactions: HashMap::new(), pointers: HashMap::new(), last_pointer: None, rc_requests: HashMap::new() }
    }

    /// Receive side: at most ~5 reactions per second per sender.
    pub fn allow_reaction(&mut self, from: PublicKey) -> bool {
        allow(self.reactions.entry(from).or_insert_with(Window::new), 5, Duration::from_secs(1))
    }

    /// Receive side: at most ~30 pointer updates per second per sender.
    pub fn allow_pointer(&mut self, from: PublicKey) -> bool {
        allow(self.pointers.entry(from).or_insert_with(Window::new), 30, Duration::from_secs(1))
    }

    /// Receive side: at most one remote-control access request per 5 s per sender.
    pub fn allow_rc_request(&mut self, from: PublicKey) -> bool {
        let now = Instant::now();
        match self.rc_requests.get(&from) {
            Some(t) if now.duration_since(*t) < Duration::from_secs(5) => false,
            _ => {
                self.rc_requests.insert(from, now);
                true
            }
        }
    }

    /// Send side: at most 20 pointer updates per second.
    pub fn may_send_pointer(&mut self) -> bool {
        let ok = self.last_pointer.is_none_or(|t| t.elapsed() >= Duration::from_millis(50));
        if ok {
            self.last_pointer = Some(Instant::now());
        }
        ok
    }
}

// ---------------------------------------------------------------------------
// Sessions (one per live connection)
// ---------------------------------------------------------------------------

enum Out {
    Msg(SMsg),
    Close,
}

enum In {
    Start,
    Cmd(NetCommand),
    Room(Option<String>),
    Conn { peer: PublicKey, conn: Connection, dialed: bool, out: mpsc::UnboundedSender<Out> },
    Msg { peer: PublicKey, cid: usize, msg: SMsg },
    Closed { peer: PublicKey, cid: usize },
    DialDone(PublicKey),
    Shutdown(oneshot::Sender<()>),
}

async fn send_msg(conn: &Connection, m: &SMsg) -> anyhow::Result<()> {
    let bytes = postcard::to_allocvec(m)?;
    tokio::time::timeout(IO_TIMEOUT, async {
        let mut s = conn.open_uni().await?;
        s.write_all(&bytes).await?;
        s.finish()?;
        anyhow::Ok(())
    })
    .await??;
    Ok(())
}

async fn run_session(conn: Connection, dialed: bool, tx: mpsc::UnboundedSender<In>) {
    let peer = conn.remote_id();
    let cid = conn.stable_id();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel();
    if tx.send(In::Conn { peer, conn: conn.clone(), dialed, out: out_tx }).is_err() {
        conn.close(VarInt::from_u32(CLOSE_NORMAL), b"shutdown");
        return;
    }
    let mut hb = tokio::time::interval(HEARTBEAT);
    let mut last_rx = Instant::now();
    let closed = conn.closed();
    tokio::pin!(closed);
    loop {
        tokio::select! {
            _ = &mut closed => break,
            r = conn.accept_uni() => match r {
                Ok(mut s) => {
                    if let Ok(Ok(b)) = tokio::time::timeout(IO_TIMEOUT, s.read_to_end(MAX_MSG)).await {
                        last_rx = Instant::now();
                        match postcard::from_bytes::<SMsg>(&b) {
                            Ok(SMsg::Ping) | Err(_) => {}
                            Ok(msg) => { let _ = tx.send(In::Msg { peer, cid, msg }); }
                        }
                    }
                }
                Err(_) => break,
            },
            o = out_rx.recv() => match o {
                Some(Out::Msg(m)) => {
                    if let Err(e) = send_msg(&conn, &m).await {
                        tracing::debug!("social send failed: {e}");
                        break;
                    }
                }
                Some(Out::Close) => {
                    // Let already written streams drain before closing.
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    break;
                }
                None => break,
            },
            _ = hb.tick() => {
                if last_rx.elapsed() > DEAD_AFTER {
                    tracing::debug!("social peer {} timed out", peer.fmt_short());
                    break;
                }
                if send_msg(&conn, &SMsg::Ping).await.is_err() { break; }
            }
        }
    }
    conn.close(VarInt::from_u32(CLOSE_NORMAL), b"bye");
    let _ = tx.send(In::Closed { peer, cid });
}

#[derive(Clone, Debug)]
pub struct SocialHandler(Social);

impl ProtocolHandler for SocialHandler {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        run_session(conn, false, self.0.tx.clone()).await;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Public handle
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct Social {
    tx: mpsc::UnboundedSender<In>,
}

impl std::fmt::Debug for In {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("In")
    }
}

impl Social {
    pub fn new(
        endpoint: Endpoint,
        lookup: MemoryLookup,
        events: mpsc::UnboundedSender<NetEvent>,
        init: &SocialInit,
    ) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let store = Store::new(init.dir.clone());
        let me = endpoint.id();
        let mut contacts = BTreeMap::new();
        for f in store.load_friends() {
            if let Ok(k) = f.id.parse::<PublicKey>()
                && k != me
            {
                let status = match f.status {
                    StoredStatus::Friend => FriendStatus::Friend,
                    StoredStatus::Outgoing => FriendStatus::OutgoingRequest,
                    StoredStatus::Incoming => FriendStatus::IncomingRequest,
                };
                contacts.insert(k, Contact { name: f.name, status, unread: f.unread, in_room: false });
            }
        }
        let actor = Actor {
            my_name: store.load_profile(),
            store,
            endpoint,
            lookup,
            me,
            events,
            tx: tx.clone(),
            contacts,
            live: HashMap::new(),
            dialing: HashSet::new(),
            next_dial: HashMap::new(),
            dms: HashMap::new(),
            rates: HashMap::new(),
            ticket: None,
            test_registry: init.test_registry,
            started: false,
        };
        tokio::spawn(actor.run(rx));
        Social { tx }
    }

    pub fn handler(&self) -> SocialHandler {
        SocialHandler(self.clone())
    }

    /// Call right after `Ready` was emitted: loads/emits profile and friends, starts dialing.
    pub fn start(&self) {
        let _ = self.tx.send(In::Start);
    }

    pub fn command(&self, c: NetCommand) {
        let _ = self.tx.send(In::Cmd(c));
    }

    /// Current room ticket (None when not in a room); drives presence `in_room` and invites.
    pub fn set_room(&self, ticket: Option<String>) {
        let _ = self.tx.send(In::Room(ticket));
    }

    pub async fn shutdown(&self) {
        let (ack, wait) = oneshot::channel();
        if self.tx.send(In::Shutdown(ack)).is_ok() {
            let _ = tokio::time::timeout(Duration::from_secs(2), wait).await;
        }
    }
}

// ---------------------------------------------------------------------------
// Actor
// ---------------------------------------------------------------------------

struct Contact {
    name: String,
    status: FriendStatus,
    unread: u32,
    in_room: bool,
}

struct Live {
    cid: usize,
    conn: Connection,
    out: mpsc::UnboundedSender<Out>,
    dialed: bool,
    since: Instant,
}

struct Actor {
    store: Store,
    endpoint: Endpoint,
    lookup: MemoryLookup,
    me: PublicKey,
    events: mpsc::UnboundedSender<NetEvent>,
    tx: mpsc::UnboundedSender<In>,
    my_name: String,
    contacts: BTreeMap<PublicKey, Contact>,
    live: HashMap<PublicKey, Live>,
    dialing: HashSet<PublicKey>,
    next_dial: HashMap<PublicKey, Instant>,
    dms: HashMap<PublicKey, Vec<StoredDm>>,
    rates: HashMap<PublicKey, Window>,
    ticket: Option<String>,
    test_registry: bool,
    started: bool,
}

fn clean_name(name: &str, fallback: &PublicKey) -> String {
    let n: String = name.trim().chars().filter(|c| !c.is_control()).take(MAX_NAME_CHARS).collect();
    if n.is_empty() { fallback.fmt_short().to_string() } else { n }
}

impl Actor {
    async fn run(mut self, mut rx: mpsc::UnboundedReceiver<In>) {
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
                        let _ = ack.send(());
                        break;
                    }
                    Some(m) => self.handle(m),
                },
                _ = tick.tick() => self.on_tick(),
            }
        }
        if let Some(t) = registry_task {
            t.abort();
            REGISTRY.lock().unwrap().remove(&self.me);
        }
    }

    fn emit(&self, ev: NetEvent) {
        let _ = self.events.send(ev);
    }

    fn err(&self, m: &str) {
        self.emit(NetEvent::Error(m.to_string()));
    }

    fn is_online(&self, p: &PublicKey) -> bool {
        self.contacts.get(p).is_some_and(|c| c.status == FriendStatus::Friend) && self.live.contains_key(p)
    }

    fn emit_friends(&self) {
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
                }
            })
            .collect();
        self.emit(NetEvent::FriendsUpdated(list));
    }

    fn persist_friends(&self) {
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
            })
            .collect();
        self.store.save_friends(&list);
    }

    /// Persist + notify the UI.
    fn changed(&self) {
        self.persist_friends();
        self.emit_friends();
    }

    fn dm_list(&mut self, p: PublicKey) -> &mut Vec<StoredDm> {
        let store = &self.store;
        self.dms.entry(p).or_insert_with(|| store.load_dm(&p.to_string()))
    }

    fn save_dm(&mut self, p: PublicKey) {
        let id = p.to_string();
        let list = self.dm_list(p);
        if list.len() > MAX_HISTORY {
            let extra = list.len() - MAX_HISTORY;
            list.drain(..extra);
        }
        let snapshot = list.clone();
        self.store.save_dm(&id, &snapshot);
    }

    fn dm_of(p: &PublicKey, d: &StoredDm) -> DirectMessage {
        DirectMessage {
            with: pid(p),
            outgoing: d.outgoing,
            text: d.text.clone(),
            timestamp_ms: d.ts,
            delivered: d.delivered,
        }
    }

    fn send(&self, p: &PublicKey, m: SMsg) -> bool {
        self.live.get(p).is_some_and(|l| l.out.send(Out::Msg(m)).is_ok())
    }

    fn close_peer(&self, p: &PublicKey) {
        if let Some(l) = self.live.get(p) {
            let _ = l.out.send(Out::Close);
        }
    }

    fn presence(&self) -> SMsg {
        SMsg::Presence { name: self.my_name.clone(), in_room: self.ticket.is_some() }
    }

    fn broadcast_presence(&self) {
        let p = self.presence();
        for k in self.live.keys().filter(|k| self.is_online(k)) {
            self.send(k, p.clone());
        }
    }

    fn handle(&mut self, m: In) {
        match m {
            In::Start => {
                self.started = true;
                self.emit(NetEvent::Profile { name: self.my_name.clone() });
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

    fn on_tick(&mut self) {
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

    fn on_conn(&mut self, peer: PublicKey, conn: Connection, dialed: bool, out: mpsc::UnboundedSender<Out>) {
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

    fn flush_dms(&mut self, peer: PublicKey) {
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

    fn become_friend(&mut self, peer: PublicKey, name: Option<String>) {
        if let Some(c) = self.contacts.get_mut(&peer) {
            c.status = FriendStatus::Friend;
            if let Some(n) = name {
                c.name = n;
            }
        }
        if self.live.contains_key(&peer) {
            self.send(&peer, self.presence());
            self.flush_dms(peer);
        }
        self.changed();
    }

    fn on_msg(&mut self, from: PublicKey, msg: SMsg) {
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
                    let name = self.contacts[&from].name.clone();
                    self.emit(NetEvent::RoomInvite { from: PeerInfo { id: pid(&from), name }, ticket });
                }
                _ => {}
            },
            SMsg::Ping => {}
        }
    }

    /// Up to 20 DMs/invites per 10 s per peer.
    fn within_rate(&mut self, p: PublicKey) -> bool {
        allow(self.rates.entry(p).or_insert_with(Window::new), 20, Duration::from_secs(10))
    }

    /// A non-contact sent something other than a friend request: tell it to forget us.
    fn reject_stranger(&self, p: &PublicKey) {
        self.send(p, SMsg::FriendRemove);
        self.close_peer(p);
    }

    fn command(&mut self, c: NetCommand) {
        let key = |id: &PeerId| id.0.parse::<PublicKey>().ok();
        match c {
            NetCommand::SetProfileName { name } => {
                self.my_name = name.trim().chars().filter(|c| !c.is_control()).take(MAX_NAME_CHARS).collect();
                self.store.save_profile(&self.my_name);
                self.emit(NetEvent::Profile { name: self.my_name.clone() });
                self.broadcast_presence();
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
                            Contact { name, status: FriendStatus::OutgoingRequest, unread: 0, in_room: false },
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
            _ => {}
        }
    }
}
