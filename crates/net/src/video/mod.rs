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
//! # Room move
//! Signatures and hellos are bound to the room topic. When the topic changes, every serving
//! node closes its children (`CLOSE_MOVED`) and every watcher re-attaches at the streamer with
//! the new topic inside the same watch session (no new `Watching` / `StoppedWatching` events).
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

use anyhow::Result;
use iroh::{Endpoint, EndpointId, PublicKey};
use iroh::endpoint::{Connection, ConnectionError, RecvStream, SendStream, VarInt};
use iroh::protocol::{AcceptError, ProtocolHandler};
use iroh_gossip::TopicId;
use lumora_proto::{AudioPacket, EncodedPacket, NetEvent, PeerId};
use std::{collections::{HashMap, HashSet}, sync::{Arc, Mutex, atomic::{AtomicBool, AtomicU64}}, time::Duration};
use tokio::{sync::{mpsc, oneshot}, task::JoinHandle};

mod framing;
mod hub;
mod reassembly;
mod sender;
mod sign;
mod tree;

pub use tree::debug_tree_edges;
#[allow(unused_imports)]
use {framing::*, hub::*, reassembly::*, sender::*, sign::*, tree::*};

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
/// The room moved to a new code: re-attach at the streamer with the new topic.
const CLOSE_MOVED: u32 = 4;
/// How long a watcher keeps retrying after (or waiting for) a room move.
const MOVE_GRACE: Duration = Duration::from_secs(20);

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
    /// The room topic, for watchers: it changes when the room moves to a new code.
    topic_tx: tokio::sync::watch::Sender<Option<TopicId>>,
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
    /// The room moved to a new topic (ours, or the parent's first).
    Moved,
}

enum Attach {
    Accepted(Connection, SendStream, RecvStream),
    Redirect(PublicKey),
    Rejected,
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

#[cfg(test)]
mod header_tests;
