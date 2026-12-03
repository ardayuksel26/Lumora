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

use crate::store::{Store, StoredStatus};
use iroh::{Endpoint, EndpointAddr, PublicKey, address_lookup::memory::MemoryLookup};
use lumora_proto::{FriendStatus, NetCommand, NetEvent, PeerId};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{mpsc, oneshot};

mod actor;
mod commands;
mod incoming;
mod names;
mod rate;
mod session;

pub use rate::{PARTY_STALE_AFTER, Party};
pub use session::SocialHandler;
pub(crate) use names::{clean_name, is_bidi_override, is_spoofy};
#[allow(unused_imports)]
use {actor::*, names::*, rate::*, session::*};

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
                let nickname = f.nickname.map(|n| clean_nickname(&n)).filter(|n| !n.is_empty());
                contacts.insert(k, Contact { name: f.name, status, unread: f.unread, in_room: false, avatar: None, nickname });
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

#[cfg(test)]
mod name_tests;
