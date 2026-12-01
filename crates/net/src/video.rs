//! Video data plane: `lumora/video/3` (screen share) and `lumora/camera/2` (cameras) over
//! direct QUIC connections. Both ALPNs share one implementation, selected by [`Kind`].
//!
//! # Protocol
//! The viewer dials a node and opens one bidirectional **control stream**:
//!
//! * viewer -> node: `"LMV2"`, 32 byte room topic, 32 byte streamer id, `n` (u8), `n` x 32
//!   byte ids the viewer does not want to be placed under. Later single ops: `0x01` ("I lost
//!   data, send a keyframe") and `0x02` + u16 count + count x 68 byte tree entries (subtree
//!   report, see below).
//! * node -> viewer: one ack byte: `0` accepted, `1` redirect (followed by the 32 byte id
//!   of the node to dial instead), `2` rejected (relay full / not ready). Afterwards the
//!   node sends a heartbeat byte (`0x10`) once per second so a dead parent is noticed fast.
//!   Hard refusals close the connection with an application code (see `CLOSE_*`).
//!
//! Every encoded packet then travels on **its own unidirectional stream**:
//! a 94 byte little-endian header (`seq u64, pts_us u64, flags u8, codec u8,
//! width u32, height u32, len u32, sig [u8; 64]`) followed by `len` bytes of payload. `seq` is a
//! per-child counter over the packets actually sent to that child, so any hole
//! seen by the child is real loss (or a reset stale frame), never a deliberate
//! drop on the sender. Stream audio travels as datagrams on the same connection.
//!
//! # End-to-end authentication
//! Relays are ordinary room members and must not be trusted with content. The streamer signs
//! every packet **once** (ed25519, its iroh key) where it enters the fan-out, over
//! `b"lumora-frame-v1/<screen|camera>" | topic[32] | pts_us u64 | flags u8 | codec u8 | width u32 | height u32 |
//! payload`. The per-child `seq` is deliberately *not* signed (relays renumber it). The
//! signature travels unchanged through relays; every node (relay or leaf) verifies it against
//! the streamer's public key and the room topic *before* forwarding or delivering, and drops
//! packets that fail (they behave like loss, i.e. a keyframe gets requested). Stream audio
//! datagrams are `kind u8 | seq u32 | pts_us u64 | opus | sig[64]`, signed over
//! `b"lumora-saudio-v1/<screen|camera>" | topic | kind | seq | pts_us | opus` and verified at every hop.
//! Tree reports from children are sanitised (known room members only, `free` clamped, unique
//! ids, bounded depth) and redirects are only followed to room members.
//!
//! # Relay tree (screen share only)
//! The streamer serves at most [`FANOUT`] direct children. When a further viewer says hello,
//! the streamer answers with a **redirect** to a viewer that has a free relay slot (lowest
//! depth, then lowest RTT, depth <= [`MAX_DEPTH`]). Relays (= viewers) forward the reassembled,
//! in-order packets and the audio datagrams as they are, to up to [`RELAY_SLOTS`] children of
//! their own, and forward keyframe requests upstream (coalesced). Every node reports its
//! subtree (id, parent, depth, free slots, RTT) upstream on change, so the streamer knows the
//! whole tree: placement decisions, the viewer count and the logged tree shape come from there.
//! If a relay disappears, its children keep their own children and simply say hello to the
//! streamer again (excluding their own subtree); they resume at the next keyframe.
//!
//! # Latency / congestion strategy
//! * One QUIC stream per frame: no head-of-line blocking between frames.
//! * Stream priority decreases with `seq` (oldest frame first).
//! * Each child owns a small queue and sender task. A slow child only ever loses its
//!   own frames; the fan-out never blocks.
//! * "In flight" = frames not yet acknowledged by the child. When more than
//!   `cap` (6 + RTT in frames) are outstanding, non-keyframes are dropped for that
//!   child and a keyframe is requested. Nothing but a keyframe is sent until it arrives.
//! * A new keyframe resets every older, still-unacknowledged frame of that child.

use anyhow::{Context, Result, bail};
use bytes::Bytes;
use iroh::{
    Endpoint, EndpointId, PublicKey, SecretKey, Signature,
    endpoint::{Connection, ConnectionError, RecvStream, SendStream, VarInt},
    protocol::{AcceptError, ProtocolHandler},
};
use iroh_gossip::TopicId;
use lumora_proto::{AudioKind, AudioPacket, EncodedPacket, NetEvent, PeerId, VideoCodec};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    sync::{Notify, Semaphore, TryAcquireError, mpsc, oneshot, watch},
    task::JoinHandle,
};

pub const ALPN: &[u8] = b"lumora/video/3";
pub const CAMERA_ALPN: &[u8] = b"lumora/camera/2";

/// Which data plane a [`Hub`] serves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Screen,
    Camera,
}

impl Kind {
    fn alpn(self) -> &'static [u8] {
        match self {
            Kind::Screen => ALPN,
            Kind::Camera => CAMERA_ALPN,
        }
    }
    /// Signature domain tag for video frames; differs per data plane so a screen-hub
    /// signature can never be replayed on a camera hub (or vice versa).
    fn frame_tag(self) -> &'static [u8] {
        match self {
            Kind::Screen => b"lumora-frame-v1/screen",
            Kind::Camera => b"lumora-frame-v1/camera",
        }
    }
    fn audio_tag(self) -> &'static [u8] {
        match self {
            Kind::Screen => b"lumora-saudio-v1/screen",
            Kind::Camera => b"lumora-saudio-v1/camera",
        }
    }
    fn relay_slots(self) -> usize {
        match self {
            Kind::Screen => RELAY_SLOTS,
            Kind::Camera => 0,
        }
    }
}

/// Maximum number of direct children of the streamer (beyond it viewers are redirected).
pub const FANOUT: usize = 2;
/// Number of children a viewer is willing to relay for. 0 disables relaying.
pub const RELAY_SLOTS: usize = 2;
/// Maximum tree depth (direct children of the streamer have depth 1).
pub const MAX_DEPTH: u8 = 4;

const MAGIC: &[u8; 4] = b"LMV2";
const HELLO_HEAD: usize = 4 + 32 + 32 + 1;
const MAX_EXCLUDE: usize = 16;
const MAX_REDIRECTS: u32 = 12;
/// Frame header: 30 byte fields + 64 byte streamer signature.
const HDR_LEN: usize = 30 + SIG_LEN;
const SIG_LEN: usize = 64;

const MAX_PACKET: usize = 8 * 1024 * 1024;
/// Largest accepted frame dimension (8K).
const MAX_DIM: u32 = 8192;
/// Maximum frame streams a viewer reads concurrently per connection. Must exceed the sender's
/// in-flight cap (`INFLIGHT_BASE + rtt_frames.min(60)`) so high-RTT links are not starved.
const MAX_CONCURRENT_FRAMES: usize = 96;
/// Time allowed to receive a frame header.
const FRAME_HEADER_TIMEOUT: Duration = Duration::from_secs(2);
/// Payload deadline = 2 s + len / this rate, capped at [`FRAME_PAYLOAD_MAX`].
const FRAME_MIN_RATE: u64 = 256 * 1024;
const FRAME_PAYLOAD_MAX: Duration = Duration::from_secs(20);

/// Deadline for reading a frame payload of `len` bytes (slow links get proportionally longer).
fn payload_timeout(len: usize) -> Duration {
    (Duration::from_secs(2) + Duration::from_millis(len as u64 * 1000 / FRAME_MIN_RATE)).min(FRAME_PAYLOAD_MAX)
}

const CLOSE_NORMAL: u32 = 0;
const CLOSE_ENDED: u32 = 1;
const CLOSE_REJECTED: u32 = 2;
/// A relay stopped (or is going away): its children should re-attach at the streamer.
const CLOSE_RELAY_GONE: u32 = 3;

const ACK_OK: u8 = 0;
const ACK_REDIRECT: u8 = 1;
const ACK_REJECT: u8 = 2;
const OP_KEY: u8 = 0x01;
const OP_REPORT: u8 = 0x02;
const OP_HEARTBEAT: u8 = 0x10;
const NODE_LEN: usize = 68;
const MAX_REPORT_NODES: usize = 64;

const HEARTBEAT: Duration = Duration::from_secs(1);
const STALL: Duration = Duration::from_secs(3);
const REPORT_MIN_INTERVAL: Duration = Duration::from_millis(50);
const PENDING_TTL: Duration = Duration::from_secs(4);

/// Per-child queue between fan-out and sender task.
const VIEWER_QUEUE: usize = 4;
/// Minimum / maximum number of un-acked frames before deltas are dropped.
const INFLIGHT_BASE: usize = 6;
/// Minimum spacing between keyframe requests from one child's sender.
const KEY_REQ_MIN_INTERVAL: Duration = Duration::from_millis(300);
/// How long the viewer waits for a missing frame before giving up on the delta chain.
const GAP_TIMEOUT: Duration = Duration::from_millis(80);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Default)]
struct Allowed {
    topic: Option<TopicId>,
    peers: HashSet<PublicKey>,
}

// ---------------------------------------------------------------------------
// Tree bookkeeping
// ---------------------------------------------------------------------------

/// One node of a reported subtree. `depth` is relative to whoever holds the list.
#[derive(Clone, Debug, PartialEq, Eq)]
struct TreeNode {
    id: [u8; 32],
    parent: [u8; 32],
    depth: u8,
    free: u8,
    rtt_ms: u16,
}

fn write_report(nodes: &[TreeNode]) -> Vec<u8> {
    let mut v = Vec::with_capacity(3 + nodes.len() * NODE_LEN);
    v.push(OP_REPORT);
    v.extend_from_slice(&(nodes.len() as u16).to_le_bytes());
    for n in nodes {
        v.extend_from_slice(&n.id);
        v.extend_from_slice(&n.parent);
        v.push(n.depth);
        v.push(n.free);
        v.extend_from_slice(&n.rtt_ms.to_le_bytes());
    }
    v
}

fn parse_nodes(b: &[u8]) -> Vec<TreeNode> {
    b.as_chunks::<NODE_LEN>()
        .0
        .iter()
        .map(|c| TreeNode {
            id: c[0..32].try_into().unwrap(),
            parent: c[32..64].try_into().unwrap(),
            depth: c[64].min(8),
            free: c[65],
            rtt_ms: u16::from_le_bytes([c[66], c[67]]),
        })
        .collect()
}

/// A packet together with the streamer's signature over it (see the module docs).
/// Cloning is cheap (the payload is shared).
#[derive(Clone, Debug)]
pub(crate) struct SignedPacket {
    pkt: Arc<EncodedPacket>,
    sig: [u8; SIG_LEN],
}

/// The exact bytes the streamer signs for a video packet.
fn frame_message(kind: Kind, topic: &[u8; 32], p: &EncodedPacket) -> Vec<u8> {
    let tag = kind.frame_tag();
    let mut m = Vec::with_capacity(tag.len() + 32 + 8 + 2 + 8 + p.data.len());
    m.extend_from_slice(tag);
    m.extend_from_slice(topic);
    m.extend_from_slice(&p.pts_us.to_le_bytes());
    m.push(p.keyframe as u8);
    m.push(codec_to_u8(p.codec));
    m.extend_from_slice(&p.width.to_le_bytes());
    m.extend_from_slice(&p.height.to_le_bytes());
    m.extend_from_slice(&p.data);
    m
}

fn sign_packet(kind: Kind, sk: &SecretKey, topic: &TopicId, pkt: Arc<EncodedPacket>) -> SignedPacket {
    let sig = sk.sign(&frame_message(kind, topic.as_bytes(), &pkt)).to_bytes();
    SignedPacket { pkt, sig }
}

fn verify_packet(kind: Kind, streamer: &PublicKey, topic: &TopicId, pkt: &EncodedPacket, sig: &[u8; SIG_LEN]) -> bool {
    streamer
        .verify(&frame_message(kind, topic.as_bytes(), pkt), &Signature::from_bytes(sig))
        .is_ok()
}

/// Signs a stream-audio packet; returns the datagram (`encode_audio` bytes + signature).
fn sign_audio(kind: Kind, sk: &SecretKey, topic: &TopicId, pkt: &AudioPacket) -> Bytes {
    let body = crate::voice::encode_audio(pkt);
    let tag = kind.audio_tag();
    let mut msg = Vec::with_capacity(tag.len() + 32 + body.len());
    msg.extend_from_slice(tag);
    msg.extend_from_slice(topic.as_bytes());
    msg.extend_from_slice(&body);
    let sig = sk.sign(&msg).to_bytes();
    let mut out = Vec::with_capacity(body.len() + SIG_LEN);
    out.extend_from_slice(&body);
    out.extend_from_slice(&sig);
    Bytes::from(out)
}

/// Verifies a signed stream-audio datagram and decodes it.
fn verify_audio(kind: Kind, streamer: &PublicKey, topic: &TopicId, dgram: &[u8]) -> Option<AudioPacket> {
    let split = dgram.len().checked_sub(SIG_LEN)?;
    let (body, sig) = dgram.split_at(split);
    let sig: [u8; SIG_LEN] = sig.try_into().ok()?;
    let tag = kind.audio_tag();
    let mut msg = Vec::with_capacity(tag.len() + 32 + body.len());
    msg.extend_from_slice(tag);
    msg.extend_from_slice(topic.as_bytes());
    msg.extend_from_slice(body);
    streamer.verify(&msg, &Signature::from_bytes(&sig)).ok()?;
    crate::voice::decode_audio(body)
}

/// Sanitises a subtree report received from child `remote` (an untrusted peer): keeps only
/// current room members, clamps `free`, drops duplicates, impossible depths and impostors.
fn sanitize_report(
    nodes: Vec<TreeNode>,
    me: &PublicKey,
    remote: &PublicKey,
    members: &HashSet<[u8; 32]>,
    max_free: u8,
) -> Vec<TreeNode> {
    let mut seen: HashSet<[u8; 32]> = HashSet::new();
    let mut out = Vec::with_capacity(nodes.len());
    for mut n in nodes {
        if !members.contains(&n.id) || n.id == *me.as_bytes() || n.depth >= MAX_DEPTH {
            continue;
        }
        // Depth 0 is the reporting child itself and nobody else; it cannot appear deeper.
        if (n.depth == 0) != (n.id == *remote.as_bytes()) || n.parent == n.id {
            continue;
        }
        if !seen.insert(n.id) {
            continue;
        }
        n.free = n.free.min(max_free);
        out.push(n);
    }
    out
}

struct Child {
    session: u64,
    tx: mpsc::Sender<SignedPacket>,
    overflow: Arc<AtomicBool>,
    conn: Connection,
    /// Last subtree report of this child (child itself has depth 0). `None` = none yet.
    subtree: Option<Vec<TreeNode>>,
}

struct Pending {
    relay: [u8; 32],
    viewer: PublicKey,
    at: Instant,
}

enum Admit {
    Accepted(Option<Child>),
    Redirect(PublicKey),
    Reject,
}

/// Distributes one stream to its children (the streamer's own stream or a relay's).
struct Fanout {
    me: PublicKey,
    kind: Kind,
    root: bool,
    /// Where keyframe requests from children go (root: the encoder; relay: upstream).
    key_tx: mpsc::Sender<()>,
    /// Relay: attached to a parent (accepts children). Root: unused.
    active: AtomicBool,
    children: Mutex<HashMap<PublicKey, Child>>,
    pending: Mutex<Vec<Pending>>,
    /// Signalled on any change of the children / their subtrees.
    changed: Notify,
}

/// Debug view of the tree: owner -> its direct children (screen share only).
static TREE: Mutex<BTreeMap<String, Vec<String>>> = Mutex::new(BTreeMap::new());

pub fn debug_tree_edges() -> Vec<(String, String)> {
    lock(&TREE)
        .iter()
        .flat_map(|(p, cs)| cs.iter().map(move |c| (p.clone(), c.clone())))
        .collect()
}

impl Fanout {
    fn new(me: PublicKey, kind: Kind, root: bool, key_tx: mpsc::Sender<()>) -> Arc<Self> {
        Arc::new(Self {
            me,
            kind,
            root,
            key_tx,
            active: AtomicBool::new(false),
            children: Mutex::new(HashMap::new()),
            pending: Mutex::new(Vec::new()),
            changed: Notify::new(),
        })
    }

    fn limit(&self) -> usize {
        if self.root { FANOUT } else { self.kind.relay_slots() }
    }

    fn touched(&self) {
        self.changed.notify_one();
        if self.kind == Kind::Screen {
            let ids: Vec<String> = lock(&self.children).keys().map(|k| k.to_string()).collect();
            let mut t = lock(&TREE);
            if ids.is_empty() {
                t.remove(&self.me.to_string());
            } else {
                t.insert(self.me.to_string(), ids);
            }
        }
    }

    fn has_children(&self) -> bool {
        !lock(&self.children).is_empty()
    }

    fn push(&self, pkt: &SignedPacket) {
        let mut need_key = false;
        for c in lock(&self.children).values() {
            if let Err(mpsc::error::TrySendError::Full(_)) = c.tx.try_send(pkt.clone()) {
                c.overflow.store(true, Ordering::Relaxed);
                need_key = true;
            }
        }
        if need_key {
            let _ = self.key_tx.try_send(());
        }
    }

    fn push_audio(&self, bytes: &Bytes) {
        for c in lock(&self.children).values() {
            crate::voice::send_bytes(&c.conn, bytes.clone(), false);
        }
    }

    fn close_all(&self, code: u32, msg: &'static [u8]) {
        let all: Vec<Child> = lock(&self.children).drain().map(|(_, c)| c).collect();
        if all.is_empty() {
            return;
        }
        for c in all {
            c.conn.close(VarInt::from_u32(code), msg);
        }
        self.touched();
    }

    fn remove_child(&self, id: &PublicKey, session: u64) {
        let removed = {
            let mut ch = lock(&self.children);
            if ch.get(id).is_some_and(|c| c.session == session) {
                ch.remove(id);
                true
            } else {
                false
            }
        };
        if removed {
            self.touched();
        }
    }

    fn set_subtree(&self, id: &PublicKey, session: u64, nodes: Vec<TreeNode>) {
        if let Some(c) = lock(&self.children).get_mut(id)
            && c.session == session
        {
            c.subtree = Some(nodes);
        }
        self.touched();
    }

    /// All descendants, depth relative to us (direct children = 1). Children that have not
    /// reported yet appear as leaves with `unreported_free` free slots.
    fn collect(&self, ch: &HashMap<PublicKey, Child>, unreported_free: u8) -> Vec<TreeNode> {
        let me = *self.me.as_bytes();
        let mut out = Vec::new();
        for (cid, c) in ch {
            let own = *cid.as_bytes();
            let mut seen_self = false;
            if let Some(v) = &c.subtree {
                for n in v {
                    let mut n = n.clone();
                    n.depth = n.depth.saturating_add(1);
                    if n.id == own {
                        n.parent = me;
                        n.depth = 1;
                        seen_self = true;
                    }
                    out.push(n);
                }
            }
            if !seen_self {
                out.push(TreeNode { id: own, parent: me, depth: 1, free: unreported_free, rtt_ms: 0 });
            }
        }
        out.truncate(MAX_REPORT_NODES);
        out
    }

    /// Number of distinct viewers below us.
    fn count(&self) -> u32 {
        let ch = lock(&self.children);
        self.collect(&ch, 0).iter().map(|n| n.id).collect::<HashSet<_>>().len() as u32
    }

    fn subtree_ids(&self) -> Vec<PublicKey> {
        let ch = lock(&self.children);
        let ids: HashSet<[u8; 32]> = self.collect(&ch, 0).iter().map(|n| n.id).collect();
        ids.iter().filter_map(|b| PublicKey::from_bytes(b).ok()).take(MAX_EXCLUDE).collect()
    }

    /// Our subtree as reported to the parent (we are depth 0).
    fn report(&self, rtt_ms: u16) -> Vec<TreeNode> {
        let ch = lock(&self.children);
        let free = if self.active.load(Ordering::Relaxed) {
            self.limit().saturating_sub(ch.len()).min(255) as u8
        } else {
            0
        };
        let mut v = vec![TreeNode { id: *self.me.as_bytes(), parent: [0; 32], depth: 0, free, rtt_ms }];
        v.extend(self.collect(&ch, 0));
        v.truncate(MAX_REPORT_NODES);
        v
    }

    fn shape(&self) -> String {
        let ch = lock(&self.children);
        let nodes = self.collect(&ch, 0);
        fn render(parent: &[u8; 32], nodes: &[TreeNode], out: &mut String, guard: usize) {
            if guard > 8 {
                return;
            }
            let kids: Vec<&TreeNode> = nodes.iter().filter(|n| &n.parent == parent).collect();
            for (i, n) in kids.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(
                    &PublicKey::from_bytes(&n.id).map(|k| k.fmt_short().to_string()).unwrap_or_default(),
                );
                if nodes.iter().any(|m| m.parent == n.id) {
                    out.push_str("->[");
                    render(&n.id, nodes, out, guard + 1);
                    out.push(']');
                }
            }
        }
        let mut s = String::new();
        render(self.me.as_bytes(), &nodes, &mut s, 0);
        format!("{} -> [{s}]", self.me.fmt_short())
    }

    /// Decides what to do with a new child and, if accepted, inserts it atomically.
    fn admit(&self, remote: PublicKey, child: Child, exclude: &[PublicKey]) -> Admit {
        if !self.root && !self.active.load(Ordering::Relaxed) {
            return Admit::Reject;
        }
        let mut ch = lock(&self.children);
        let has = ch.contains_key(&remote);
        if self.kind == Kind::Camera || has || ch.len() < self.limit() {
            let old = ch.insert(remote, child);
            drop(ch);
            self.touched();
            return Admit::Accepted(old);
        }
        if !self.root {
            return Admit::Reject;
        }
        // Root and full: find the best relay below us.
        let mut pend = lock(&self.pending);
        let nodes = self.collect(&ch, self.kind.relay_slots().min(255) as u8);
        let known: HashSet<[u8; 32]> = nodes.iter().map(|n| n.id).collect();
        pend.retain(|p| p.at.elapsed() < PENDING_TTL && !known.contains(p.viewer.as_bytes()));
        let mut best: Option<(u8, u16, PublicKey, [u8; 32])> = None;
        for n in &nodes {
            if n.depth >= MAX_DEPTH {
                continue;
            }
            let Ok(id) = PublicKey::from_bytes(&n.id) else { continue };
            if id == remote || exclude.contains(&id) {
                continue;
            }
            let reserved = pend.iter().filter(|p| p.relay == n.id).count();
            if (n.free as usize) <= reserved {
                continue;
            }
            if best.as_ref().is_none_or(|b| (n.depth, n.rtt_ms) < (b.0, b.1)) {
                best = Some((n.depth, n.rtt_ms, id, n.id));
            }
        }
        match best {
            Some((_, _, id, raw)) => {
                pend.push(Pending { relay: raw, viewer: remote, at: Instant::now() });
                Admit::Redirect(id)
            }
            None => {
                tracing::warn!("relay tree full, accepting {} above the fan-out", remote.fmt_short());
                drop(pend);
                let old = ch.insert(remote, child);
                drop(ch);
                self.touched();
                Admit::Accepted(old)
            }
        }
    }
}

struct WatchHandle {
    session: u64,
    stop: oneshot::Sender<Option<String>>,
    task: JoinHandle<()>,
    fan: Arc<Fanout>,
}

/// Everything video related that lives for the whole node lifetime (one per [`Kind`]).
pub struct Hub {
    kind: Kind,
    me: PublicKey,
    endpoint: Endpoint,
    events: mpsc::UnboundedSender<NetEvent>,
    incoming: mpsc::Sender<(PeerId, EncodedPacket)>,
    audio_in: mpsc::Sender<(PeerId, AudioPacket)>,
    allowed: Mutex<Allowed>,
    streaming: AtomicBool,
    /// Our own stream and its direct children.
    root: Arc<Fanout>,
    watching: Mutex<HashMap<EndpointId, WatchHandle>>,
    session_ctr: AtomicU64,
}

impl std::fmt::Debug for Hub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("VideoHub")
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Waits (bounded) until the peer closed the connection, then closes it ourselves.
async fn linger(conn: &Connection) {
    let _ = tokio::time::timeout(Duration::from_secs(3), conn.closed()).await;
    conn.close(VarInt::from_u32(CLOSE_NORMAL), b"bye");
}

enum Outcome {
    /// We were asked to stop.
    Stop(Option<String>),
    /// The stream is over.
    Ended(String),
    /// The parent is gone (relay: re-attach at the streamer).
    Lost(String),
}

enum Attach {
    Accepted(Connection, SendStream, RecvStream),
    Redirect(PublicKey),
    Rejected,
}

impl Hub {
    /// Screen share hub.
    pub fn new(
        endpoint: Endpoint,
        events: mpsc::UnboundedSender<NetEvent>,
        incoming: mpsc::Sender<(PeerId, EncodedPacket)>,
        audio_in: mpsc::Sender<(PeerId, AudioPacket)>,
        key_tx: mpsc::Sender<()>,
    ) -> Arc<Self> {
        Self::build(Kind::Screen, endpoint, events, incoming, audio_in, key_tx)
    }

    /// Camera hub: direct connections only, no audio, no viewer-count / watching events.
    pub fn new_camera(
        endpoint: Endpoint,
        events: mpsc::UnboundedSender<NetEvent>,
        incoming: mpsc::Sender<(PeerId, EncodedPacket)>,
        key_tx: mpsc::Sender<()>,
    ) -> Arc<Self> {
        let (audio_in, _) = mpsc::channel(1);
        Self::build(Kind::Camera, endpoint, events, incoming, audio_in, key_tx)
    }

    fn build(
        kind: Kind,
        endpoint: Endpoint,
        events: mpsc::UnboundedSender<NetEvent>,
        incoming: mpsc::Sender<(PeerId, EncodedPacket)>,
        audio_in: mpsc::Sender<(PeerId, AudioPacket)>,
        key_tx: mpsc::Sender<()>,
    ) -> Arc<Self> {
        let me = endpoint.id();
        let root = Fanout::new(me, kind, true, key_tx);
        if kind == Kind::Screen {
            // Viewer count + tree shape: debounced, on change only.
            let (root, events) = (root.clone(), events.clone());
            tokio::spawn(async move {
                let mut last = 0u32;
                loop {
                    root.changed.notified().await;
                    tokio::time::sleep(Duration::from_millis(40)).await;
                    let n = root.count();
                    if n != last {
                        last = n;
                        tracing::info!("viewer tree ({n} viewers): {}", root.shape());
                        let _ = events.send(NetEvent::ViewerCount(n));
                    }
                }
            });
        }
        Arc::new(Self {
            kind,
            me,
            endpoint,
            events,
            incoming,
            audio_in,
            allowed: Mutex::new(Allowed::default()),
            streaming: AtomicBool::new(false),
            root,
            watching: Mutex::new(HashMap::new()),
            session_ctr: AtomicU64::new(1),
        })
    }

    /// Spawns the task that fans packets from the encoder out to every direct child.
    pub fn spawn_fanout(self: &Arc<Self>, mut rx: mpsc::Receiver<Arc<EncodedPacket>>) {
        let hub = self.clone();
        tokio::spawn(async move {
            while let Some(pkt) = rx.recv().await {
                // Sign once here (no lock held); relays and viewers forward the signature.
                let Some(topic) = lock(&hub.allowed).topic else { continue };
                let signed = sign_packet(hub.kind, hub.endpoint.secret_key(), &topic, pkt);
                hub.root.push(&signed);
            }
        });
    }

    /// Streamer: sends stream audio to all current children as datagrams on their video
    /// connection (not subject to keyframe gating). Relays forward it down the tree.
    pub fn send_stream_audio(&self, pkt: &AudioPacket) {
        if !self.streaming.load(Ordering::Relaxed) {
            return;
        }
        let Some(topic) = lock(&self.allowed).topic else { return };
        self.root.push_audio(&sign_audio(self.kind, self.endpoint.secret_key(), &topic, pkt));
    }

    /// Room membership used to reject strangers.
    pub fn set_allowed(&self, topic: Option<TopicId>, peers: HashSet<PublicKey>) {
        let mut a = lock(&self.allowed);
        a.topic = topic;
        a.peers = peers;
    }

    // ---------------- serving side (streamer, or relay) ----------------

    pub fn start_stream(&self) {
        self.streaming.store(true, Ordering::Relaxed);
    }

    /// Stops streaming and closes every child connection.
    pub fn stop_stream(&self) {
        if !self.streaming.swap(false, Ordering::Relaxed) {
            return;
        }
        self.root.close_all(CLOSE_ENDED, b"stream ended");
    }

    fn fanout_for(&self, streamer: &PublicKey) -> Option<Arc<Fanout>> {
        if *streamer == self.me {
            return self.streaming.load(Ordering::Relaxed).then(|| self.root.clone());
        }
        if self.kind == Kind::Camera {
            return None;
        }
        lock(&self.watching).get(streamer).map(|h| h.fan.clone())
    }

    async fn serve(self: &Arc<Self>, conn: Connection) -> Result<()> {
        let remote = conn.remote_id();
        let (mut ctl_tx, mut ctl_rx) = tokio::time::timeout(HANDSHAKE_TIMEOUT, conn.accept_bi())
            .await
            .context("no control stream")??;
        let mut head = [0u8; HELLO_HEAD];
        tokio::time::timeout(HANDSHAKE_TIMEOUT, ctl_rx.read_exact(&mut head))
            .await
            .context("hello timeout")??;
        if &head[..4] != MAGIC {
            conn.close(VarInt::from_u32(CLOSE_REJECTED), b"bad hello");
            bail!("bad hello");
        }
        let mut topic = [0u8; 32];
        topic.copy_from_slice(&head[4..36]);
        let topic = TopicId::from_bytes(topic);
        let streamer = PublicKey::from_bytes(head[36..68].try_into().unwrap())
            .map_err(|e| anyhow::anyhow!("bad streamer id: {e}"))?;
        let n = (head[68] as usize).min(MAX_EXCLUDE);
        let mut raw = vec![0u8; n * 32];
        tokio::time::timeout(HANDSHAKE_TIMEOUT, ctl_rx.read_exact(&mut raw))
            .await
            .context("hello timeout")??;
        let exclude: Vec<PublicKey> = raw
            .as_chunks::<32>()
            .0
            .iter()
            .filter_map(|c| PublicKey::from_bytes(c).ok())
            .collect();

        // The viewer may have learned about the stream a moment before we learned about
        // the viewer (gossip ordering), so allow a short grace period.
        let deadline = Instant::now() + Duration::from_secs(2);
        let authorized = loop {
            let ok = {
                let a = lock(&self.allowed);
                a.topic == Some(topic) && a.peers.contains(&remote)
            };
            if ok {
                break true;
            }
            if Instant::now() >= deadline {
                break false;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        let fan = if authorized { self.fanout_for(&streamer) } else { None };
        let Some(fan) = fan else {
            conn.close(VarInt::from_u32(CLOSE_REJECTED), b"rejected");
            bail!("viewer {} rejected (authorized={authorized})", remote.fmt_short());
        };

        let session = self.session_ctr.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel(VIEWER_QUEUE);
        let overflow = Arc::new(AtomicBool::new(false));
        let child =
            Child { session, tx, overflow: overflow.clone(), conn: conn.clone(), subtree: None };
        match fan.admit(remote, child, &exclude) {
            Admit::Reject => {
                ctl_tx.write_all(&[ACK_REJECT]).await?;
                linger(&conn).await;
                return Ok(());
            }
            Admit::Redirect(target) => {
                tracing::debug!("redirecting {} to {}", remote.fmt_short(), target.fmt_short());
                let mut msg = vec![ACK_REDIRECT];
                msg.extend_from_slice(target.as_bytes());
                ctl_tx.write_all(&msg).await?;
                linger(&conn).await;
                return Ok(());
            }
            Admit::Accepted(old) => {
                if let Some(old) = old {
                    old.conn.close(VarInt::from_u32(CLOSE_NORMAL), b"replaced");
                }
            }
        }
        if let Err(e) = ctl_tx.write_all(&[ACK_OK]).await {
            fan.remove_child(&remote, session);
            return Err(e.into());
        }
        log_path(if fan.root { "streamer" } else { "relay" }, &conn);
        let _ = fan.key_tx.try_send(());

        let sender = tokio::spawn(viewer_send_loop(conn.clone(), rx, overflow, fan.key_tx.clone()));

        // Control loop: keyframe requests, subtree reports, heartbeats.
        let mut hb = tokio::time::interval(HEARTBEAT);
        hb.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut op = [0u8; 1];
        loop {
            tokio::select! {
                r = ctl_rx.read_exact(&mut op) => match r {
                    Ok(()) => match op[0] {
                        OP_KEY => { let _ = fan.key_tx.try_send(()); }
                        OP_REPORT => {
                            let nodes = tokio::time::timeout(HANDSHAKE_TIMEOUT, read_report(&mut ctl_rx)).await;
                            match nodes {
                                Ok(Ok(nodes)) => {
                                    let members = self.member_ids();
                                    let nodes = sanitize_report(
                                        nodes, &self.me, &remote, &members, self.kind.relay_slots() as u8,
                                    );
                                    fan.set_subtree(&remote, session, nodes)
                                }
                                _ => break,
                            }
                        }
                        _ => {}
                    },
                    Err(_) => break,
                },
                _ = conn.closed() => break,
                _ = hb.tick() => {
                    if ctl_tx.write_all(&[OP_HEARTBEAT]).await.is_err() { break; }
                }
            }
        }
        sender.abort();
        fan.remove_child(&remote, session);
        conn.close(VarInt::from_u32(CLOSE_NORMAL), b"bye");
        Ok(())
    }

    fn member_ids(&self) -> HashSet<[u8; 32]> {
        lock(&self.allowed).peers.iter().map(|p| *p.as_bytes()).collect()
    }

    /// True if `id` is (soon) an allowed room member; waits briefly for gossip ordering.
    async fn is_member_soon(&self, id: &PublicKey) -> bool {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if lock(&self.allowed).peers.contains(id) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    // ---------------- viewer side ----------------

    pub fn watch(self: &Arc<Self>, peer: PublicKey, topic: TopicId) {
        let mut w = lock(&self.watching);
        if w.get(&peer).is_some_and(|h| !h.task.is_finished()) {
            return;
        }
        let session = self.session_ctr.fetch_add(1, Ordering::Relaxed);
        let (stop_tx, stop_rx) = oneshot::channel();
        // Keyframe requests of our own children, to be forwarded upstream.
        let (kreq_tx, kreq_rx) = mpsc::channel(1);
        let fan = Fanout::new(self.me, self.kind, false, kreq_tx);
        let hub = self.clone();
        let task_fan = fan.clone();
        let task = tokio::spawn(async move {
            let (reason, ended) = hub.run_viewer(peer, topic, &task_fan, kreq_rx, stop_rx).await;
            task_fan.active.store(false, Ordering::Relaxed);
            if ended {
                task_fan.close_all(CLOSE_ENDED, b"stream ended");
            } else {
                task_fan.close_all(CLOSE_RELAY_GONE, b"relay stopped");
            }
            if hub.kind == Kind::Screen {
                let _ = hub
                    .events
                    .send(NetEvent::StoppedWatching { peer: PeerId(peer.to_string()), reason });
            }
            let mut w = lock(&hub.watching);
            if w.get(&peer).is_some_and(|h| h.session == session) {
                w.remove(&peer);
            }
        });
        w.insert(peer, WatchHandle { session, stop: stop_tx, task, fan });
    }

    /// Stops watching `peer`. `reason` is reported in `StoppedWatching`.
    pub fn stop_watching(&self, peer: &PublicKey, reason: Option<String>) {
        let h = lock(&self.watching).remove(peer);
        if let Some(h) = h {
            let _ = h.stop.send(reason);
        }
    }

    pub fn stop_all_watching(&self, reason: Option<String>) {
        let all: Vec<_> = lock(&self.watching).drain().map(|(_, h)| h).collect();
        for h in all {
            let _ = h.stop.send(reason.clone());
        }
    }

    async fn attach(
        &self,
        target: PublicKey,
        streamer: PublicKey,
        topic: TopicId,
        exclude: &[PublicKey],
    ) -> Result<Attach> {
        let conn = tokio::time::timeout(CONNECT_TIMEOUT, self.endpoint.connect(target, self.kind.alpn()))
            .await
            .context("connect timeout")??;
        let (mut tx, mut rx) = conn.open_bi().await?;
        let ex = &exclude[..exclude.len().min(MAX_EXCLUDE)];
        let mut hello = Vec::with_capacity(HELLO_HEAD + ex.len() * 32);
        hello.extend_from_slice(MAGIC);
        hello.extend_from_slice(topic.as_bytes());
        hello.extend_from_slice(streamer.as_bytes());
        hello.push(ex.len() as u8);
        for e in ex {
            hello.extend_from_slice(e.as_bytes());
        }
        tx.write_all(&hello).await?;
        let mut ack = [0u8; 1];
        tokio::time::timeout(HANDSHAKE_TIMEOUT, rx.read_exact(&mut ack))
            .await
            .context("handshake timeout")??;
        match ack[0] {
            ACK_OK => Ok(Attach::Accepted(conn, tx, rx)),
            ACK_REDIRECT => {
                let mut id = [0u8; 32];
                tokio::time::timeout(HANDSHAKE_TIMEOUT, rx.read_exact(&mut id))
                    .await
                    .context("redirect timeout")??;
                conn.close(VarInt::from_u32(CLOSE_NORMAL), b"redirected");
                Ok(Attach::Redirect(PublicKey::from_bytes(&id).map_err(|e| anyhow::anyhow!("{e}"))?))
            }
            _ => {
                conn.close(VarInt::from_u32(CLOSE_NORMAL), b"rejected");
                Ok(Attach::Rejected)
            }
        }
    }

    /// Returns (reason the watch ended (None = we asked for it), whether the stream ended).
    async fn run_viewer(
        &self,
        peer: PublicKey,
        topic: TopicId,
        fan: &Arc<Fanout>,
        mut kreq_rx: mpsc::Receiver<()>,
        mut stop: oneshot::Receiver<Option<String>>,
    ) -> (Option<String>, bool) {
        let mut target = peer;
        let mut exclude: Vec<PublicKey> = Vec::new();
        let mut announced = false;
        let mut attempts = 0u32;
        loop {
            attempts += 1;
            if attempts > MAX_REDIRECTS * 2 {
                return (Some("Yayına katılınamadı".into()), false);
            }
            let att = tokio::select! {
                r = self.attach(target, peer, topic, &exclude) => r,
                s = &mut stop => return (s.unwrap_or(None), false),
            };
            match att {
                Err(e) => {
                    tracing::warn!("watch {} via {}: {e:#}", peer.fmt_short(), target.fmt_short());
                    if target != peer {
                        exclude.push(target);
                        target = peer;
                        continue;
                    }
                    if announced && attempts < 6 {
                        tokio::select! {
                            _ = tokio::time::sleep(Duration::from_millis(250)) => continue,
                            s = &mut stop => return (s.unwrap_or(None), false),
                        }
                    }
                    let msg = if announced { "Yayına yeniden bağlanılamadı" } else { "Yayıncıya bağlanılamadı" };
                    return (Some(msg.into()), false);
                }
                Ok(Attach::Redirect(next)) => {
                    // Only follow redirects to room members (never to ourselves).
                    let ok = next != self.me
                        && tokio::select! {
                            m = self.is_member_soon(&next) => m,
                            s = &mut stop => return (s.unwrap_or(None), false),
                        };
                    if !ok {
                        tracing::warn!("ignoring redirect to non-member {}", next.fmt_short());
                        if target != peer {
                            exclude.push(target);
                            target = peer;
                            continue;
                        }
                        return (Some("Yayına katılım reddedildi".into()), false);
                    }
                    target = next;
                    continue;
                }
                Ok(Attach::Rejected) => {
                    if target != peer {
                        exclude.push(target);
                        target = peer;
                        continue;
                    }
                    return (Some("Yayına katılım reddedildi".into()), false);
                }
                Ok(Attach::Accepted(conn, mut ctl_tx, mut ctl_rx)) => {
                    attempts = 0;
                    log_path("viewer", &conn);
                    fan.active.store(true, Ordering::Relaxed);
                    if !announced {
                        announced = true;
                        if self.kind == Kind::Screen {
                            let _ = self.events.send(NetEvent::Watching { peer: PeerId(peer.to_string()) });
                        }
                    }
                    let parent = conn.remote_id();
                    let outcome = self
                        .view_loop(&conn, peer, topic, &mut ctl_tx, &mut ctl_rx, &mut stop, fan, &mut kreq_rx)
                        .await;
                    fan.active.store(false, Ordering::Relaxed);
                    conn.close(VarInt::from_u32(CLOSE_NORMAL), b"bye");
                    match outcome {
                        Outcome::Stop(r) => return (r, false),
                        Outcome::Ended(r) => return (Some(r), true),
                        Outcome::Lost(r) => {
                            if parent == peer {
                                return (Some(r), false);
                            }
                            tracing::info!(
                                "relay {} lost ({r}), re-attaching at streamer {}",
                                parent.fmt_short(),
                                peer.fmt_short()
                            );
                            exclude = fan.subtree_ids();
                            exclude.push(parent);
                            target = peer;
                        }
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn view_loop(
        &self,
        conn: &Connection,
        streamer: PublicKey,
        topic: TopicId,
        ctl_tx: &mut SendStream,
        ctl_rx: &mut RecvStream,
        stop: &mut oneshot::Receiver<Option<String>>,
        fan: &Arc<Fanout>,
        kreq_rx: &mut mpsc::Receiver<()>,
    ) -> Outcome {
        let pid = PeerId(streamer.to_string());
        let (rd_tx, mut rd_rx) = mpsc::channel::<(u64, SignedPacket)>(64);
        let frame_slots = Arc::new(Semaphore::new(MAX_CONCURRENT_FRAMES));
        let mut re = Reassembler::new();
        let mut key_req = KeyRequester::new();
        let mut tick = tokio::time::interval(Duration::from_millis(20));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut ctl_buf = [0u8; 1];
        let mut last_rx = Instant::now();
        let mut report_due = true;
        let mut last_report = Instant::now() - REPORT_MIN_INTERVAL;
        let mut child_key = false;
        let mut last_up_key = Instant::now() - Duration::from_secs(1);
        loop {
            tokio::select! {
                s = &mut *stop => return Outcome::Stop(s.unwrap_or(None)),
                err = conn.closed() => return closed_outcome(&err),
                r = ctl_rx.read_exact(&mut ctl_buf) => match r {
                    Ok(()) => last_rx = Instant::now(),
                    Err(_) => {
                        // The parent finished/reset the control stream: it is going away.
                        return match tokio::time::timeout(Duration::from_millis(300), conn.closed()).await {
                            Ok(err) => closed_outcome(&err),
                            Err(_) => Outcome::Lost("Bağlantı koptu".into()),
                        };
                    }
                },
                st = conn.accept_uni() => {
                    let Ok(mut rs) = st else { continue };
                    // Bound concurrent reads: no free slot means the frame is dropped
                    // (the reassembler requests a keyframe for the gap).
                    let permit = match frame_slots.clone().try_acquire_owned() {
                        Ok(p) => p,
                        Err(TryAcquireError::NoPermits | TryAcquireError::Closed) => {
                            let _ = rs.stop(VarInt::from_u32(0));
                            continue;
                        }
                    };
                    let tx = rd_tx.clone();
                    let kind = self.kind;
                    tokio::spawn(async move {
                        let _permit = permit;
                        match read_frame(kind, &mut rs, &streamer, &topic).await {
                            Ok(item) => {
                                let _ = tx.send(item).await;
                            }
                            Err(_) => {
                                let _ = rs.stop(VarInt::from_u32(0));
                            }
                        }
                    });
                }
                Some((seq, pkt)) = rd_rx.recv() => {
                    last_rx = Instant::now();
                    re.push(seq, pkt);
                }
                d = conn.read_datagram() => {
                    last_rx = Instant::now();
                    if self.kind == Kind::Screen
                        && let Ok(b) = d
                        && let Some(p) = verify_audio(self.kind, &streamer, &topic, &b)
                        && p.kind == AudioKind::Stream
                    {
                        fan.push_audio(&b);
                        let _ = self.audio_in.try_send((pid.clone(), p));
                    }
                }
                Some(()) = kreq_rx.recv() => child_key = true,
                _ = fan.changed.notified() => report_due = true,
                _ = tick.tick() => {}
            }
            // Deliver whatever is deliverable, handle gaps / full consumer.
            match re.advance(&self.incoming, &pid, fan) {
                Advance::ConsumerGone => return Outcome::Stop(Some("Alıcı kapandı".into())),
                Advance::Ok { delivered_key } => {
                    if delivered_key {
                        key_req.on_keyframe();
                    }
                }
            }
            if last_rx.elapsed() > STALL {
                return Outcome::Lost("Yayıncıdan veri gelmiyor".into());
            }
            let mut want_key = false;
            if (re.check_gap() || (re.waiting_key && key_req.due())) && key_req.fire() {
                want_key = true;
            }
            if child_key && last_up_key.elapsed() >= Duration::from_millis(100) {
                child_key = false;
                want_key = true;
            }
            if want_key {
                last_up_key = Instant::now();
                let _ = ctl_tx.write_all(&[OP_KEY]).await;
            }
            if report_due && last_report.elapsed() >= REPORT_MIN_INTERVAL {
                report_due = false;
                last_report = Instant::now();
                let rtt = selected_rtt(conn).as_millis().min(65_000) as u16;
                let _ = ctl_tx.write_all(&write_report(&fan.report(rtt))).await;
            }
        }
    }
}

async fn read_report(rx: &mut RecvStream) -> Result<Vec<TreeNode>> {
    let mut n = [0u8; 2];
    rx.read_exact(&mut n).await?;
    let n = (u16::from_le_bytes(n) as usize).min(MAX_REPORT_NODES);
    let mut buf = vec![0u8; n * NODE_LEN];
    rx.read_exact(&mut buf).await?;
    Ok(parse_nodes(&buf))
}

fn closed_outcome(e: &ConnectionError) -> Outcome {
    if let ConnectionError::ApplicationClosed(c) = e
        && u64::from(c.error_code) as u32 == CLOSE_ENDED
    {
        return Outcome::Ended("Yayın sona erdi".into());
    }
    Outcome::Lost(close_reason(e))
}

/// Newtype so the router can hold an `Arc<Hub>` while `serve` takes `self: &Arc<Hub>`.
#[derive(Clone)]
pub struct HubHandler(pub Arc<Hub>);

impl std::fmt::Debug for HubHandler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("VideoHandler")
    }
}

impl ProtocolHandler for HubHandler {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        if let Err(e) = self.0.serve(conn).await {
            tracing::warn!("video serve ended: {e:#}");
        }
        Ok(())
    }
}

fn close_reason(e: &ConnectionError) -> String {
    match e {
        ConnectionError::ApplicationClosed(c) => match u64::from(c.error_code) as u32 {
            CLOSE_ENDED => "Yayın sona erdi".into(),
            CLOSE_REJECTED => "Yayına katılım reddedildi".into(),
            CLOSE_RELAY_GONE => "Aktarıcı ayrıldı".into(),
            _ => "Bağlantı kapandı".into(),
        },
        ConnectionError::TimedOut => "Bağlantı zaman aşımına uğradı".into(),
        _ => "Bağlantı koptu".into(),
    }
}

fn log_path(role: &str, conn: &Connection) {
    fn describe(conn: &Connection) -> String {
        let paths = conn.paths();
        match paths.iter().find(|p| p.is_selected()) {
            Some(p) => format!(
                "{} rtt={:?}",
                if p.is_relay() { "RELAY" } else { "DIRECT" },
                p.rtt()
            ),
            None => "unknown".into(),
        }
    }
    let remote = conn.remote_id().fmt_short();
    tracing::info!("video {role} connected to {remote} via {}", describe(conn));
    let conn = conn.clone();
    let role = role.to_string();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(3)).await;
        if conn.close_reason().is_none() {
            tracing::info!("video {role} path to {remote} after 3s: {}", describe(&conn));
        }
    });
}

fn selected_rtt(conn: &Connection) -> Duration {
    conn.paths()
        .iter()
        .find(|p| p.is_selected())
        .map(|p| p.rtt())
        .unwrap_or(Duration::from_millis(20))
}

// ---------------------------------------------------------------------------
// Framing
// ---------------------------------------------------------------------------

fn codec_to_u8(c: VideoCodec) -> u8 {
    match c {
        VideoCodec::H264 => 0,
        VideoCodec::Hevc => 1,
        VideoCodec::Av1 => 2,
    }
}

fn codec_from_u8(b: u8) -> Option<VideoCodec> {
    Some(match b {
        0 => VideoCodec::H264,
        1 => VideoCodec::Hevc,
        2 => VideoCodec::Av1,
        _ => return None,
    })
}

fn encode_header(seq: u64, sp: &SignedPacket) -> [u8; HDR_LEN] {
    let p = &*sp.pkt;
    let mut h = [0u8; HDR_LEN];
    h[0..8].copy_from_slice(&seq.to_le_bytes());
    h[8..16].copy_from_slice(&p.pts_us.to_le_bytes());
    h[16] = p.keyframe as u8;
    h[17] = codec_to_u8(p.codec);
    h[18..22].copy_from_slice(&p.width.to_le_bytes());
    h[22..26].copy_from_slice(&p.height.to_le_bytes());
    h[26..30].copy_from_slice(&(p.data.len() as u32).to_le_bytes());
    h[30..].copy_from_slice(&sp.sig);
    h
}

/// Validates the untrusted frame header; returns the declared payload length.
fn validate_header(h: &[u8; HDR_LEN]) -> Result<usize> {
    let u32_at = |i: usize| u32::from_le_bytes(h[i..i + 4].try_into().unwrap());
    let len = u32_at(26) as usize;
    if len > MAX_PACKET {
        bail!("packet too large");
    }
    let (w, hgt) = (u32_at(18), u32_at(22));
    if w == 0 || hgt == 0 || w > MAX_DIM || hgt > MAX_DIM {
        bail!("bad frame dimensions");
    }
    codec_from_u8(h[17]).context("unknown codec")?;
    Ok(len)
}

/// Reads one frame and verifies the streamer's signature (runs in a per-frame task, so the
/// verification of concurrent frames happens in parallel and off the connection loop).
async fn read_frame(
    kind: Kind,
    rs: &mut iroh::endpoint::RecvStream,
    streamer: &PublicKey,
    topic: &TopicId,
) -> Result<(u64, SignedPacket)> {
    let mut h = [0u8; HDR_LEN];
    tokio::time::timeout(FRAME_HEADER_TIMEOUT, rs.read_exact(&mut h))
        .await
        .map_err(|_| anyhow::anyhow!("frame header timeout"))??;
    let u64_at = |i: usize| u64::from_le_bytes(h[i..i + 8].try_into().unwrap());
    let u32_at = |i: usize| u32::from_le_bytes(h[i..i + 4].try_into().unwrap());
    let len = validate_header(&h)?;
    let codec = codec_from_u8(h[17]).context("unknown codec")?;
    // Grow as data actually arrives; never allocate from the peer-claimed length.
    // The deadline scales with the declared length so slow-but-live links are not cut off.
    let data = tokio::time::timeout(payload_timeout(len), rs.read_to_end(len))
        .await
        .map_err(|_| anyhow::anyhow!("frame payload timeout"))?
        .map_err(|e| anyhow::anyhow!("frame read: {e}"))?;
    if data.len() != len {
        bail!("frame length mismatch");
    }
    let pkt = EncodedPacket {
        codec,
        data,
        pts_us: u64_at(8),
        keyframe: h[16] & 1 != 0,
        width: u32_at(18),
        height: u32_at(22),
    };
    let sig: [u8; SIG_LEN] = h[30..30 + SIG_LEN].try_into().unwrap();
    if !verify_packet(kind, streamer, topic, &pkt, &sig) {
        bail!("bad frame signature");
    }
    Ok((u64_at(0), SignedPacket { pkt: Arc::new(pkt), sig }))
}

// ---------------------------------------------------------------------------
// Streamer: per-viewer sender
// ---------------------------------------------------------------------------

struct InflightGuard(Arc<AtomicUsize>);
impl Drop for InflightGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

async fn viewer_send_loop(
    conn: Connection,
    mut rx: mpsc::Receiver<SignedPacket>,
    overflow: Arc<AtomicBool>,
    key_tx: mpsc::Sender<()>,
) {
    let inflight = Arc::new(AtomicUsize::new(0));
    let (epoch_tx, epoch_rx) = watch::channel(0u64);
    let mut need_key = true; // never send deltas before the first keyframe
    let mut last_key_req = Instant::now() - KEY_REQ_MIN_INTERVAL;
    let mut cap = INFLIGHT_BASE + 2;
    let mut cap_at = Instant::now() - Duration::from_secs(1);
    let mut seq = 0u64;
    let mut dropped = 0u64;

    while let Some(pkt) = rx.recv().await {
        if overflow.swap(false, Ordering::Relaxed) {
            need_key = true;
        }
        if cap_at.elapsed() > Duration::from_millis(250) {
            cap_at = Instant::now();
            let rtt_frames = (selected_rtt(&conn).as_millis() as usize * 60) / 1000;
            cap = INFLIGHT_BASE + rtt_frames.min(60);
        }
        if pkt.pkt.keyframe {
            need_key = false;
            // Everything older is obsolete now: reset it so the keyframe is not stuck behind it.
            epoch_tx.send_modify(|e| *e += 1);
        } else if need_key {
            dropped += 1;
        } else if inflight.load(Ordering::Relaxed) >= cap {
            need_key = true;
            dropped += 1;
            tracing::debug!("viewer congested ({} in flight), dropping until keyframe", cap);
        }
        if need_key {
            if last_key_req.elapsed() >= KEY_REQ_MIN_INTERVAL {
                last_key_req = Instant::now();
                let _ = key_tx.try_send(());
            }
            continue;
        }
        let my_seq = seq;
        seq += 1;
        inflight.fetch_add(1, Ordering::Relaxed);
        let guard = InflightGuard(inflight.clone());
        let conn = conn.clone();
        let mut epoch = epoch_rx.clone();
        let my_epoch = *epoch.borrow_and_update();
        tokio::spawn(async move {
            let _guard = guard;
            if let Err(e) = send_frame(&conn, my_seq, &pkt, my_epoch, epoch).await {
                tracing::debug!("send frame {my_seq}: {e:#}");
            }
        });
    }
    if dropped > 0 {
        tracing::debug!("viewer sender ended, {dropped} frames dropped for congestion");
    }
}

async fn send_frame(
    conn: &Connection,
    seq: u64,
    pkt: &SignedPacket,
    my_epoch: u64,
    mut epoch: watch::Receiver<u64>,
) -> Result<()> {
    if *epoch.borrow() != my_epoch {
        return Ok(()); // superseded before it even started
    }
    let mut s = conn.open_uni().await?;
    // Older frames first (higher priority); wraps harmlessly after ~1M frames.
    let _ = s.set_priority(1_000_000 - (seq % 1_000_000) as i32);
    let hdr = encode_header(seq, pkt);
    let stopped = s.stopped();
    let work = async {
        s.write_all(&hdr).await?;
        s.write_all(&pkt.pkt.data).await?;
        s.finish()?;
        // Completes once the viewer acknowledged everything: this is what "in flight" means.
        let _ = stopped.await;
        anyhow::Ok(())
    };
    tokio::select! {
        r = work => r,
        _ = async { while epoch.changed().await.is_ok() { if *epoch.borrow() != my_epoch { break; } } } => {
            // `work` is dropped before this arm runs, so the stream can be reset here.
            let _ = s.reset(VarInt::from_u32(1));
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------
// Viewer: reassembly
// ---------------------------------------------------------------------------

enum Advance {
    Ok { delivered_key: bool },
    ConsumerGone,
}

struct Reassembler {
    next: u64,
    buf: BTreeMap<u64, SignedPacket>,
    waiting_key: bool,
    gap_since: Option<Instant>,
}

impl Reassembler {
    fn new() -> Self {
        Self { next: 0, buf: BTreeMap::new(), waiting_key: true, gap_since: None }
    }

    fn push(&mut self, seq: u64, pkt: SignedPacket) {
        if !self.waiting_key && seq < self.next {
            return; // late duplicate / already skipped
        }
        if self.buf.len() > 256 {
            self.buf.clear();
            self.waiting_key = true;
        }
        self.buf.insert(seq, pkt);
    }

    /// Delivers everything that is in order. A buffered keyframe lets us jump over a hole.
    fn advance(
        &mut self,
        out: &mpsc::Sender<(PeerId, EncodedPacket)>,
        pid: &PeerId,
        fwd: &Fanout,
    ) -> Advance {
        let mut delivered_key = false;
        loop {
            if self.waiting_key {
                let Some(k) = self.buf.iter().rev().find(|(_, p)| p.pkt.keyframe).map(|(s, _)| *s)
                else {
                    break;
                };
                self.buf.retain(|s, _| *s >= k);
                self.next = k;
                self.waiting_key = false;
            }
            if let Some(p) = self.buf.remove(&self.next) {
                let key = p.pkt.keyframe;
                if fwd.has_children() {
                    fwd.push(&p); // original signature, shared payload
                }
                // Zero-copy unless a child still holds the payload.
                let pkt = Arc::try_unwrap(p.pkt).unwrap_or_else(|a| (*a).clone());
                match out.try_send((pid.clone(), pkt)) {
                    Ok(()) => {
                        self.next += 1;
                        delivered_key |= key;
                    }
                    Err(mpsc::error::TrySendError::Full(_)) => {
                        // Consumer is too slow: drop everything and resync at a keyframe.
                        tracing::debug!("consumer slow, dropping until next keyframe");
                        self.buf.clear();
                        self.waiting_key = true;
                        self.gap_since = None;
                        break;
                    }
                    Err(mpsc::error::TrySendError::Closed(_)) => return Advance::ConsumerGone,
                }
                continue;
            }
            // `next` is missing. If a newer keyframe is already here, skip to it.
            let latest_key = self
                .buf
                .iter()
                .rev()
                .find(|(s, p)| p.pkt.keyframe && **s > self.next)
                .map(|(s, _)| *s);
            if let Some(k) = latest_key {
                self.buf.retain(|s, _| *s >= k);
                self.next = k;
                continue;
            }
            break;
        }
        if self.waiting_key || self.buf.is_empty() {
            self.gap_since = None;
        } else {
            self.gap_since.get_or_insert_with(Instant::now);
        }
        Advance::Ok { delivered_key }
    }

    /// True if a gap has persisted long enough that we give up on the delta chain.
    fn check_gap(&mut self) -> bool {
        if let Some(t) = self.gap_since
            && t.elapsed() >= GAP_TIMEOUT
        {
            tracing::debug!("gap before seq {}, waiting for keyframe", self.next);
            self.buf.clear();
            self.waiting_key = true;
            self.gap_since = None;
            return true;
        }
        false
    }
}

/// Rate limiting with backoff for keyframe requests sent to the streamer.
struct KeyRequester {
    last: Instant,
    backoff: Duration,
}

impl KeyRequester {
    fn new() -> Self {
        // The streamer already sends a keyframe on connect; do not ask again for a while.
        Self { last: Instant::now(), backoff: Duration::from_millis(1500) }
    }
    fn due(&self) -> bool {
        self.last.elapsed() >= self.backoff
    }
    /// Returns true if a request should be sent now.
    fn fire(&mut self) -> bool {
        if !self.due() {
            return false;
        }
        self.last = Instant::now();
        self.backoff = (self.backoff * 2).min(Duration::from_secs(2));
        true
    }
    fn on_keyframe(&mut self) {
        self.backoff = Duration::from_millis(250);
    }
}

#[cfg(test)]
mod header_tests {
    use super::*;

    fn hdr(len: u32, w: u32, h: u32) -> [u8; HDR_LEN] {
        let mut b = [0u8; HDR_LEN];
        b[17] = codec_to_u8(VideoCodec::H264);
        b[18..22].copy_from_slice(&w.to_le_bytes());
        b[22..26].copy_from_slice(&h.to_le_bytes());
        b[26..30].copy_from_slice(&len.to_le_bytes());
        b
    }

    #[test]
    fn header_validation() {
        assert_eq!(validate_header(&hdr(1000, 1920, 1080)).unwrap(), 1000);
        assert!(validate_header(&hdr(MAX_PACKET as u32 + 1, 1920, 1080)).is_err());
        assert!(validate_header(&hdr(1, 0, 1080)).is_err());
        assert!(validate_header(&hdr(1, 1920, 0)).is_err());
        assert!(validate_header(&hdr(1, 8193, 1080)).is_err());
        assert!(validate_header(&hdr(1, 1920, 8193)).is_err());
        assert!(validate_header(&hdr(1, 8192, 8192)).is_ok());
    }

    fn pkt() -> Arc<EncodedPacket> {
        Arc::new(EncodedPacket {
            codec: VideoCodec::H264,
            data: vec![1, 2, 3, 4, 5],
            pts_us: 1234,
            keyframe: true,
            width: 640,
            height: 480,
        })
    }

    #[test]
    fn signature_detects_tampering() {
        const K: Kind = Kind::Screen;
        let sk = SecretKey::generate();
        let pk = sk.public();
        let topic = TopicId::from_bytes([7; 32]);
        let sp = sign_packet(K, &sk, &topic, pkt());
        assert!(verify_packet(K, &pk, &topic, &sp.pkt, &sp.sig));
        // header round trip keeps the signature
        assert_eq!(&encode_header(9, &sp)[30..], &sp.sig[..]);
        let mut t = (*sp.pkt).clone();
        t.data[0] ^= 1;
        assert!(!verify_packet(K, &pk, &topic, &t, &sp.sig));
        let mut t = (*sp.pkt).clone();
        t.pts_us += 1;
        assert!(!verify_packet(K, &pk, &topic, &t, &sp.sig));
        let mut t = (*sp.pkt).clone();
        t.keyframe = false;
        assert!(!verify_packet(K, &pk, &topic, &t, &sp.sig));
        let mut t = (*sp.pkt).clone();
        t.width += 1;
        assert!(!verify_packet(K, &pk, &topic, &t, &sp.sig));
        assert!(!verify_packet(K, &pk, &TopicId::from_bytes([8; 32]), &sp.pkt, &sp.sig));
        let other = SecretKey::generate().public();
        assert!(!verify_packet(K, &other, &topic, &sp.pkt, &sp.sig));
    }

    #[test]
    fn audio_signature_detects_tampering() {
        const K: Kind = Kind::Screen;
        let sk = SecretKey::generate();
        let pk = sk.public();
        let topic = TopicId::from_bytes([7; 32]);
        let a = AudioPacket { kind: AudioKind::Stream, seq: 5, pts_us: 99, data: vec![9; 100] };
        let d = sign_audio(K, &sk, &topic, &a);
        let got = verify_audio(K, &pk, &topic, &d).expect("valid");
        assert_eq!((got.seq, got.pts_us, got.data.len()), (5, 99, 100));
        let mut bad = d.to_vec();
        bad[20] ^= 1;
        assert!(verify_audio(K, &pk, &topic, &bad).is_none());
        let mut bad = d.to_vec();
        bad[1] ^= 1; // seq
        assert!(verify_audio(K, &pk, &topic, &bad).is_none());
        assert!(verify_audio(K, &pk, &TopicId::from_bytes([1; 32]), &d).is_none());
        assert!(verify_audio(K, &pk, &topic, &d[..10]).is_none());
    }

    #[test]
    fn signatures_are_bound_to_hub_kind() {
        let sk = SecretKey::generate();
        let pk = sk.public();
        let topic = TopicId::from_bytes([7; 32]);
        let sp = sign_packet(Kind::Screen, &sk, &topic, pkt());
        assert!(verify_packet(Kind::Screen, &pk, &topic, &sp.pkt, &sp.sig));
        assert!(!verify_packet(Kind::Camera, &pk, &topic, &sp.pkt, &sp.sig));
        let a = AudioPacket { kind: AudioKind::Stream, seq: 5, pts_us: 99, data: vec![9; 100] };
        let d = sign_audio(Kind::Screen, &sk, &topic, &a);
        assert!(verify_audio(Kind::Screen, &pk, &topic, &d).is_some());
        assert!(verify_audio(Kind::Camera, &pk, &topic, &d).is_none());
    }

    #[test]
    fn payload_timeout_scales_and_caps() {
        assert_eq!(payload_timeout(0), Duration::from_secs(2));
        assert_eq!(payload_timeout(256 * 1024), Duration::from_secs(3));
        assert_eq!(payload_timeout(1024 * 1024), Duration::from_secs(6));
        assert_eq!(payload_timeout(MAX_PACKET), Duration::from_secs(20));
    }

    #[test]
    fn report_sanitising() {
        let me = SecretKey::generate().public();
        let child = SecretKey::generate().public();
        let m1 = SecretKey::generate().public();
        let stranger = SecretKey::generate().public();
        let members: HashSet<[u8; 32]> = [*child.as_bytes(), *m1.as_bytes()].into();
        let n = |id: &PublicKey, parent: &PublicKey, depth, free| TreeNode {
            id: *id.as_bytes(),
            parent: *parent.as_bytes(),
            depth,
            free,
            rtt_ms: 1,
        };
        let out = sanitize_report(
            vec![
                n(&child, &child, 0, 200),         // self-parent: rejected
                TreeNode { parent: [0; 32], ..n(&child, &child, 0, 200) }, // ok, clamped
                n(&m1, &child, 1, 255),            // ok, clamped
                n(&m1, &child, 1, 1),              // duplicate
                n(&stranger, &child, 1, 2),        // non member
                n(&me, &child, 1, 2),              // the streamer itself
                n(&m1, &child, MAX_DEPTH, 1),      // too deep (also dup)
            ],
            &me,
            &child,
            &members,
            RELAY_SLOTS as u8,
        );
        assert_eq!(out.len(), 2);
        assert!(out.iter().all(|x| x.free as usize <= RELAY_SLOTS));
        assert!(out.iter().any(|x| x.id == *m1.as_bytes()));
    }
}
