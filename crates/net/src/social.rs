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
    // Direct calls (appended: postcard encodes the variant index).
    CallInvite { call_id: u64, ticket: String },
    CallCancel { call_id: u64 },
    CallDecline { call_id: u64, busy: bool },
    // Profile avatar (appended: postcard encodes the variant index). Sent once on connect
    // (not folded into `Presence`, which is a 5 s heartbeat) and once on each change.
    // `data.is_empty()` means "no avatar" (cleared); never decoded here, only length-checked.
    Avatar { data: Vec<u8> },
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
    chats: HashMap<PublicKey, Window>,
    typing: HashMap<PublicKey, Window>,
    countdowns: HashMap<PublicKey, Instant>,
    rc_actions: HashMap<PublicKey, Window>,
    voices: HashMap<PublicKey, Window>,
    hellos: HashMap<PublicKey, Window>,
    byes: HashMap<PublicKey, Instant>,
}

/// Per-peer limiter entries older than this are dropped by [`Party::prune_stale`].
/// Must be >= the longest limiter period (5 s) so pruning never loosens a limit.
pub const PARTY_STALE_AFTER: Duration = Duration::from_secs(30);

impl Party {
    pub fn new() -> Self {
        Self {
            reactions: HashMap::new(),
            pointers: HashMap::new(),
            last_pointer: None,
            rc_requests: HashMap::new(),
            chats: HashMap::new(),
            typing: HashMap::new(),
            countdowns: HashMap::new(),
            rc_actions: HashMap::new(),
            voices: HashMap::new(),
            hellos: HashMap::new(),
            byes: HashMap::new(),
        }
    }

    /// Drops per-peer limiter state not touched for `max_age`. Pruning is by age (not on
    /// `Bye`/disconnect) so a peer cannot reset its own limits by leaving and re-joining.
    pub fn prune_stale(&mut self, max_age: Duration) {
        fn win(m: &mut HashMap<PublicKey, Window>, max_age: Duration) {
            m.retain(|_, w| w.start.elapsed() < max_age);
        }
        fn inst(m: &mut HashMap<PublicKey, Instant>, max_age: Duration) {
            m.retain(|_, t| t.elapsed() < max_age);
        }
        win(&mut self.reactions, max_age);
        win(&mut self.pointers, max_age);
        win(&mut self.chats, max_age);
        win(&mut self.typing, max_age);
        win(&mut self.rc_actions, max_age);
        win(&mut self.voices, max_age);
        win(&mut self.hellos, max_age);
        inst(&mut self.rc_requests, max_age);
        inst(&mut self.countdowns, max_age);
        inst(&mut self.byes, max_age);
    }

    /// Receive side: at most 10 Hello per second per sender. (A node legitimately answers every
    /// NeighborUp and every first Hello with a Hello, so joins of many peers burst above 3/s;
    /// Hello handling is idempotent and cheap, the cap only bounds abuse.)
    pub fn allow_hello(&mut self, from: PublicKey) -> bool {
        allow(self.hellos.entry(from).or_insert_with(Window::new), 10, Duration::from_secs(1))
    }

    /// Receive side: at most one Bye per 2 s per sender (excess Byes are ignored).
    pub fn allow_bye(&mut self, from: PublicKey) -> bool {
        let now = Instant::now();
        match self.byes.get(&from) {
            Some(t) if now.duration_since(*t) < Duration::from_secs(2) => false,
            _ => {
                self.byes.insert(from, now);
                true
            }
        }
    }

    /// Receive side: at most 10 chat messages per 5 s per sender.
    pub fn allow_chat(&mut self, from: PublicKey) -> bool {
        allow(self.chats.entry(from).or_insert_with(Window::new), 10, Duration::from_secs(5))
    }

    /// Receive side: at most 5 typing updates per second per sender.
    pub fn allow_typing(&mut self, from: PublicKey) -> bool {
        allow(self.typing.entry(from).or_insert_with(Window::new), 5, Duration::from_secs(1))
    }

    /// Receive side: at most one countdown per 3 s per sender.
    pub fn allow_countdown(&mut self, from: PublicKey) -> bool {
        let now = Instant::now();
        match self.countdowns.get(&from) {
            Some(t) if now.duration_since(*t) < Duration::from_secs(3) => false,
            _ => {
                self.countdowns.insert(from, now);
                true
            }
        }
    }

    /// Receive side: at most 3 remote-control actions per second per sender.
    pub fn allow_rc_action(&mut self, from: PublicKey) -> bool {
        allow(self.rc_actions.entry(from).or_insert_with(Window::new), 3, Duration::from_secs(1))
    }

    /// Receive side: at most 10 voice-state updates per second per sender.
    pub fn allow_voice(&mut self, from: PublicKey) -> bool {
        allow(self.voices.entry(from).or_insert_with(Window::new), 10, Duration::from_secs(1))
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
                contacts.insert(k, Contact { name: f.name, status, unread: f.unread, in_room: false, avatar: None });
            }
        }
        let actor = Actor {
            my_name: store.load_profile(),
            my_avatar: store.load_avatar(),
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
    /// Last avatar this friend sent us (re-synced on each connection, never persisted).
    avatar: Option<Vec<u8>>,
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
    my_avatar: Option<Vec<u8>>,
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

/// Who may send call messages: only mutual friends; non-contacts are told to forget us.
#[derive(Debug, PartialEq, Eq)]
enum Gate {
    Stranger,
    Allow,
    Ignore,
}

fn call_gate(status: Option<FriendStatus>) -> Gate {
    match status {
        None => Gate::Stranger,
        Some(FriendStatus::Friend) => Gate::Allow,
        Some(_) => Gate::Ignore,
    }
}

/// Bidi embedding/override/isolate characters (reorder displayed text, used for spoofing).
pub(crate) fn is_bidi_override(c: char) -> bool {
    matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

/// Bidi overrides plus zero-width characters (names only; chat keeps ZWJ for emoji).
pub(crate) fn is_spoofy(c: char) -> bool {
    is_bidi_override(c) || matches!(c, '\u{200B}'..='\u{200F}' | '\u{FEFF}')
}

pub(crate) fn clean_name(name: &str, fallback: &PublicKey) -> String {
    let n: String = name
        .chars()
        .filter(|c| !c.is_control() && !is_spoofy(*c))
        .collect::<String>()
        .trim()
        .chars()
        .take(MAX_NAME_CHARS)
        .collect();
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

    fn call_failed(&self, to: PeerId, reason: &str) {
        self.emit(NetEvent::CallFailed { to, reason: reason.to_string() });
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
                    avatar: c.avatar.clone(),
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
            self.send_avatar(&peer);
            self.flush_dms(peer);
        }
        self.changed();
    }

    /// Sends our current avatar to `peer` if we have one set (called once on connect /
    /// becoming friends, and on broadcast when it changes — never folded into `Presence`).
    fn send_avatar(&self, peer: &PublicKey) {
        if let Some(data) = self.my_avatar.clone() {
            self.send(peer, SMsg::Avatar { data });
        }
    }

    /// Sends our current avatar (or the "cleared" empty-data form) to every connected friend.
    fn broadcast_avatar(&self) {
        let data = self.my_avatar.clone().unwrap_or_default();
        for k in self.live.keys().filter(|k| self.is_online(k)) {
            self.send(k, SMsg::Avatar { data: data.clone() });
        }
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
                                avatar: None,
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
                    let name = self.contacts[&from].name.clone();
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
                    let name = self.contacts[&from].name.clone();
                    self.emit(NetEvent::CallDeclined { by: PeerInfo { id: pid(&from), name }, call_id, busy });
                }
                _ => {}
            },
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
                            Contact { name, status: FriendStatus::OutgoingRequest, unread: 0, in_room: false, avatar: None },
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

#[cfg(test)]
mod name_tests {
    use super::*;

    fn key() -> PublicKey {
        iroh::SecretKey::generate().public()
    }

    #[test]
    fn call_messages_only_from_friends() {
        assert_eq!(call_gate(None), Gate::Stranger);
        assert_eq!(call_gate(Some(FriendStatus::Friend)), Gate::Allow);
        assert_eq!(call_gate(Some(FriendStatus::IncomingRequest)), Gate::Ignore);
        assert_eq!(call_gate(Some(FriendStatus::OutgoingRequest)), Gate::Ignore);
    }

    #[test]
    fn call_messages_roundtrip_and_append_only() {
        // `Ping` keeps its wire index: new variants were appended after it.
        let ping = postcard::to_stdvec(&SMsg::Ping).unwrap();
        assert_eq!(ping, vec![8]);
        let m = SMsg::CallInvite { call_id: 7, ticket: "t".into() };
        let bytes = postcard::to_stdvec(&m).unwrap();
        assert_eq!(bytes[0], 9);
        assert!(matches!(postcard::from_bytes::<SMsg>(&bytes), Ok(SMsg::CallInvite { call_id: 7, .. })));
    }

    #[test]
    fn clean_name_strips_spoofing_and_control() {
        let k = key();
        assert_eq!(clean_name("  Ali\u{202E}evil\u{200B}\n ", &k), "Alievil");
        assert_eq!(clean_name("a\u{2066}b\u{FEFF}c\u{200F}", &k), "abc");
    }

    #[test]
    fn clean_name_limits_and_falls_back() {
        let k = key();
        assert_eq!(clean_name(&"x".repeat(100), &k).chars().count(), MAX_NAME_CHARS);
        assert_eq!(clean_name(" \u{202E}\u{200B}\t ", &k), k.fmt_short().to_string());
    }

    #[test]
    fn party_limits_survive_until_pruned_by_age() {
        let (mut p, k) = (Party::new(), key());
        for _ in 0..5 {
            assert!(p.allow_typing(k));
        }
        assert!(!p.allow_typing(k));
        assert!(p.allow_countdown(k));
        // fresh entries are not pruned: the limit still applies
        p.prune_stale(PARTY_STALE_AFTER);
        assert!(!p.allow_typing(k));
        assert!(!p.allow_countdown(k));
        // zero max age prunes everything
        p.prune_stale(Duration::ZERO);
        assert!(p.allow_typing(k));
        assert!(p.allow_countdown(k));
    }

    #[test]
    fn party_limits_hello_and_bye() {
        let (mut p, k) = (Party::new(), key());
        for _ in 0..10 {
            assert!(p.allow_hello(k));
        }
        assert!(!p.allow_hello(k));
        assert!(p.allow_hello(key()));
        assert!(p.allow_bye(k));
        assert!(!p.allow_bye(k));
        assert!(p.allow_bye(key()));
    }
}
