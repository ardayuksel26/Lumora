//! Room moderation control plane: `lumora/room/1`, direct QUIC from the HOST to one member.
//!
//! Never sent over gossip: a removed peer can read everything that goes through the old topic.
//!
//! # Protocol
//! The host dials the member, opens one bidirectional stream, writes one postcard [`RoomCtl`]
//! (at most [`MAX_CTL`] bytes) and finishes; the member answers one byte ([`ACK_OK`] once the
//! message was applied, anything else = try again). The member accepts a connection only when
//! its authenticated remote id is the host of the room it is currently in (checked before
//! anything is read), and every message names the topic(s) it applies to, so it cannot be used
//! on another room. The host retries for [`DELIVERY_WINDOW`].

use iroh::{
    Endpoint, PublicKey,
    endpoint::{Connection, VarInt},
    protocol::{AcceptError, ProtocolHandler},
};
use serde::{Deserialize, Serialize};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, oneshot};

pub const ALPN: &[u8] = b"lumora/room/1";
/// Largest accepted message.
pub const MAX_CTL: usize = 16 * 1024;
/// Largest ban list a room keeps (the oldest entry is dropped beyond it).
pub const MAX_BANNED: usize = 256;
/// How many earlier topics a move names, so a member that missed one move can still follow.
pub const MAX_PREV_TOPICS: usize = 8;
pub const ACK_OK: u8 = 0;
pub const ACK_NO: u8 = 1;

/// How long the host keeps trying to reach a member.
pub const DELIVERY_WINDOW: Duration = Duration::from_secs(20);
const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(6);
const RETRY_DELAY: Duration = Duration::from_millis(500);
const IO_TIMEOUT: Duration = Duration::from_secs(5);
/// Time the node has to apply a message (it may be busy for a few seconds).
const APPLY_TIMEOUT: Duration = Duration::from_secs(5);

/// Append-only (postcard encodes the variant index).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum RoomCtl {
    /// The room moved. Applies if the receiver's topic is one of `prev`.
    Move { prev: Vec<[u8; 32]>, ticket: String, banned: Vec<[u8; 32]>, kicked: Option<[u8; 32]> },
    /// The receiver was removed. Applies if its topic is one of `topics`.
    Kicked { topics: Vec<[u8; 32]> },
    /// Ban list of the room `topic` (for members that joined after a kick).
    Bans { topic: [u8; 32], banned: Vec<[u8; 32]> },
}

impl RoomCtl {
    pub fn encode(&self) -> Vec<u8> {
        postcard::to_allocvec(self).expect("room control serialization is infallible")
    }

    /// `None` if oversized, malformed or with over-long lists.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() > MAX_CTL {
            return None;
        }
        let m: Self = postcard::from_bytes(bytes).ok()?;
        let ok = match &m {
            Self::Move { prev, ticket, banned, .. } => {
                prev.len() <= MAX_PREV_TOPICS && ticket.len() <= 2048 && banned.len() <= MAX_BANNED
            }
            Self::Kicked { topics } => topics.len() <= MAX_PREV_TOPICS + 1,
            Self::Bans { banned, .. } => banned.len() <= MAX_BANNED,
        };
        ok.then_some(m)
    }
}

/// A message waiting for the node's verdict.
pub struct Request {
    pub from: PublicKey,
    pub msg: RoomCtl,
    pub reply: oneshot::Sender<bool>,
}

/// The host of the room we are in (`None` = not in a room); only it may connect.
pub type CurrentHost = Arc<Mutex<Option<PublicKey>>>;

#[derive(Clone)]
pub struct RoomCtlHandler {
    pub host: CurrentHost,
    pub requests: mpsc::Sender<Request>,
}

impl std::fmt::Debug for RoomCtlHandler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RoomCtlHandler")
    }
}

impl RoomCtlHandler {
    async fn serve(&self, conn: &Connection) -> Option<()> {
        let from = conn.remote_id();
        if *self.host.lock().unwrap_or_else(|e| e.into_inner()) != Some(from) {
            return None;
        }
        let (mut tx, mut rx) = tokio::time::timeout(IO_TIMEOUT, conn.accept_bi()).await.ok()?.ok()?;
        let bytes = tokio::time::timeout(IO_TIMEOUT, rx.read_to_end(MAX_CTL)).await.ok()?.ok()?;
        let msg = RoomCtl::decode(&bytes)?;
        let (reply, verdict) = oneshot::channel();
        self.requests.try_send(Request { from, msg, reply }).ok()?;
        let ok = tokio::time::timeout(APPLY_TIMEOUT, verdict).await.ok()?.ok()?;
        tx.write_all(&[if ok { ACK_OK } else { ACK_NO }]).await.ok()?;
        tx.finish().ok()?;
        // Let the dialer read the ack and close.
        let _ = tokio::time::timeout(IO_TIMEOUT, conn.closed()).await;
        Some(())
    }
}

impl ProtocolHandler for RoomCtlHandler {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        if self.serve(&conn).await.is_none() {
            tracing::debug!("room control from {} refused or failed", conn.remote_id().fmt_short());
        }
        conn.close(VarInt::from_u32(0), b"done");
        Ok(())
    }
}

async fn send_once(endpoint: &Endpoint, to: PublicKey, bytes: &[u8]) -> Option<bool> {
    let conn = endpoint.connect(to, ALPN).await.ok()?;
    let (mut tx, mut rx) = conn.open_bi().await.ok()?;
    tx.write_all(bytes).await.ok()?;
    tx.finish().ok()?;
    let mut ack = [0u8; 1];
    rx.read_exact(&mut ack).await.ok()?;
    conn.close(VarInt::from_u32(0), b"done");
    Some(ack[0] == ACK_OK)
}

/// Delivers `msg` to `to`, retrying until it is acknowledged or [`DELIVERY_WINDOW`] is over.
pub async fn deliver(endpoint: Endpoint, to: PublicKey, msg: RoomCtl) {
    let bytes = msg.encode();
    let started = Instant::now();
    while started.elapsed() < DELIVERY_WINDOW {
        let sent = tokio::time::timeout(ATTEMPT_TIMEOUT, send_once(&endpoint, to, &bytes)).await;
        if matches!(sent, Ok(Some(true))) {
            return;
        }
        tokio::time::sleep(RETRY_DELAY).await;
    }
    tracing::warn!("room control to {} not delivered", to.fmt_short());
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn endpoint(lookup: &iroh::address_lookup::memory::MemoryLookup) -> Endpoint {
        Endpoint::builder(iroh::endpoint::presets::N0).address_lookup(lookup.clone()).bind().await.unwrap()
    }

    /// The transport gate: a perfectly formed message from anybody but the host is dropped
    /// before it reaches the node.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn only_the_current_host_gets_through() {
        let lookup = iroh::address_lookup::memory::MemoryLookup::new();
        let (member, host, stranger) = (endpoint(&lookup).await, endpoint(&lookup).await, endpoint(&lookup).await);
        lookup.add_endpoint_info(member.addr());
        let current = CurrentHost::default();
        let (tx, mut rx) = mpsc::channel(4);
        let router = iroh::protocol::Router::builder(member.clone())
            .accept(ALPN, RoomCtlHandler { host: current.clone(), requests: tx })
            .spawn();
        tokio::spawn(async move {
            while let Some(r) = rx.recv().await {
                assert!(matches!(r.msg, RoomCtl::Kicked { .. }));
                let _ = r.reply.send(true);
            }
        });
        let bytes = RoomCtl::Kicked { topics: vec![[1; 32]] }.encode();
        let send = |ep: Endpoint| {
            let (bytes, to) = (bytes.clone(), member.id());
            async move { tokio::time::timeout(ATTEMPT_TIMEOUT, send_once(&ep, to, &bytes)).await.ok().flatten() }
        };
        // Not in a room: nobody gets through.
        assert_eq!(send(host.clone()).await, None);
        *current.lock().unwrap() = Some(host.id());
        assert_eq!(send(stranger.clone()).await, None);
        assert_eq!(send(host.clone()).await, Some(true));
        router.shutdown().await.unwrap();
    }

    #[test]
    fn decode_is_bounded() {
        let ok = RoomCtl::Bans { topic: [1; 32], banned: vec![[2; 32]; MAX_BANNED] };
        assert!(RoomCtl::decode(&ok.encode()).is_some());
        let long = RoomCtl::Bans { topic: [1; 32], banned: vec![[2; 32]; MAX_BANNED + 1] };
        assert!(RoomCtl::decode(&long.encode()).is_none());
        let long = RoomCtl::Kicked { topics: vec![[2; 32]; MAX_PREV_TOPICS + 2] };
        assert!(RoomCtl::decode(&long.encode()).is_none());
        assert!(RoomCtl::decode(&vec![0; MAX_CTL + 1]).is_none());
        assert!(RoomCtl::decode(b"\xff\xff").is_none());
    }
}
