//! Voice data plane: `lumora/voice/1`, a full mesh of QUIC connections (one per peer pair).
//!
//! # Protocol
//! * The peer with the smaller endpoint id dials, the other accepts (so there is never a
//!   duplicate connection). The dialer opens a bidirectional **handshake stream** and sends
//!   `"LMA1"` + the 32 byte room topic; the acceptor answers with one byte `0x00` once the
//!   dialer is a member of that room (short grace period for gossip ordering), otherwise it
//!   closes the connection.
//! * Every audio packet is one QUIC **datagram**: `kind u8 (0 voice, 1 stream) | seq u32 LE |
//!   pts_us u64 LE | opus payload`. Oversized packets (datagrams unsupported / too big) fall
//!   back to one uni stream carrying the same bytes.
//! * The same datagram format carries stream audio on the video connection (see `video/`).
//!
//! Connections are opened for peers we have seen a `Hello` from and closed when they leave
//! or we leave the room. A dropped connection is re-dialed with backoff while both remain.

use anyhow::{Context, Result, bail};
use bytes::Bytes;
use iroh::{
    Endpoint, PublicKey,
    endpoint::{Connection, VarInt},
    protocol::{AcceptError, ProtocolHandler},
};
use iroh_gossip::TopicId;
use lumora_proto::{AudioKind, AudioPacket, PeerId};
use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{sync::mpsc, task::JoinHandle};

pub const ALPN: &[u8] = b"lumora/voice/1";
const MAGIC: &[u8; 4] = b"LMA1";
const AUDIO_HDR: usize = 13;
const MAX_FALLBACK: usize = 16 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const CLOSE_NORMAL: u32 = 0;
const CLOSE_REJECTED: u32 = 2;

/// Number of live voice connections in this process (diagnostics / tests).
static LIVE_CONNS: AtomicUsize = AtomicUsize::new(0);

pub fn live_connections() -> usize {
    LIVE_CONNS.load(Ordering::Relaxed)
}

struct LiveGuard;
impl LiveGuard {
    fn new() -> Self {
        LIVE_CONNS.fetch_add(1, Ordering::Relaxed);
        Self
    }
}
impl Drop for LiveGuard {
    fn drop(&mut self) {
        LIVE_CONNS.fetch_sub(1, Ordering::Relaxed);
    }
}

pub fn encode_audio(p: &AudioPacket) -> Bytes {
    let mut v = Vec::with_capacity(AUDIO_HDR + p.data.len());
    v.push(match p.kind {
        AudioKind::Voice => 0,
        AudioKind::Stream => 1,
    });
    v.extend_from_slice(&p.seq.to_le_bytes());
    v.extend_from_slice(&p.pts_us.to_le_bytes());
    v.extend_from_slice(&p.data);
    Bytes::from(v)
}

pub fn decode_audio(b: &[u8]) -> Option<AudioPacket> {
    if b.len() < AUDIO_HDR {
        return None;
    }
    let kind = match b[0] {
        0 => AudioKind::Voice,
        1 => AudioKind::Stream,
        _ => return None,
    };
    Some(AudioPacket {
        kind,
        seq: u32::from_le_bytes(b[1..5].try_into().ok()?),
        pts_us: u64::from_le_bytes(b[5..13].try_into().ok()?),
        data: b[AUDIO_HDR..].to_vec(),
    })
}

/// Sends already-encoded audio as a datagram; falls back to a uni stream if it does not fit
/// (`allow_fallback`).
pub fn send_bytes(conn: &Connection, bytes: Bytes, allow_fallback: bool) {
    match conn.max_datagram_size() {
        Some(max) if bytes.len() <= max => {
            if let Err(e) = conn.send_datagram(bytes) {
                tracing::debug!("send_datagram: {e}");
            }
        }
        _ if allow_fallback => {
            let conn = conn.clone();
            tokio::spawn(async move {
                let r: Result<()> = async {
                    let mut s = conn.open_uni().await?;
                    s.write_all(&bytes).await?;
                    s.finish()?;
                    Ok(())
                }
                .await;
                if let Err(e) = r {
                    tracing::debug!("audio uni fallback: {e:#}");
                }
            });
        }
        _ => tracing::debug!("audio packet dropped (datagram unsupported or too big)"),
    }
}

struct ConnSlot {
    session: u64,
    conn: Connection,
}

#[derive(Default)]
struct State {
    topic: Option<TopicId>,
    members: HashSet<PublicKey>,
    deaf: HashSet<PublicKey>,
    dialers: HashMap<PublicKey, JoinHandle<()>>,
    conns: HashMap<PublicKey, ConnSlot>,
}

pub struct VoiceHub {
    endpoint: Endpoint,
    me: PublicKey,
    incoming: mpsc::Sender<(PeerId, AudioPacket)>,
    state: Mutex<State>,
    session_ctr: AtomicU64,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl VoiceHub {
    pub fn new(endpoint: Endpoint, incoming: mpsc::Sender<(PeerId, AudioPacket)>) -> Arc<Self> {
        Arc::new(Self {
            me: endpoint.id(),
            endpoint,
            incoming,
            state: Mutex::new(State::default()),
            session_ctr: AtomicU64::new(1),
        })
    }

    /// Publishes room state. `members` maps every room member to `(known, deafened)` where
    /// `known` means we have seen their Hello (only those are dialed).
    pub fn set_room(
        self: &Arc<Self>,
        topic: Option<TopicId>,
        members: HashMap<PublicKey, (bool, bool)>,
    ) {
        let mut st = lock(&self.state);
        if st.topic != topic {
            for (_, h) in st.dialers.drain() {
                h.abort();
            }
            for (_, s) in st.conns.drain() {
                s.conn.close(VarInt::from_u32(CLOSE_NORMAL), b"left");
            }
        }
        st.topic = topic;
        let Some(topic) = topic else {
            st.members.clear();
            st.deaf.clear();
            return;
        };
        st.members = members.keys().copied().collect();
        st.deaf = members.iter().filter(|(_, v)| v.1).map(|(k, _)| *k).collect();
        // Stop dialing / close connections to peers that are gone.
        let gone: Vec<_> =
            st.dialers.keys().filter(|k| !members.contains_key(*k)).copied().collect();
        for k in gone {
            if let Some(h) = st.dialers.remove(&k) {
                h.abort();
            }
        }
        let gone: Vec<_> =
            st.conns.keys().filter(|k| !members.contains_key(*k)).copied().collect();
        for k in gone {
            if let Some(s) = st.conns.remove(&k) {
                s.conn.close(VarInt::from_u32(CLOSE_NORMAL), b"peer left");
            }
        }
        for (peer, (known, _)) in &members {
            if !*known || self.me.as_bytes() >= peer.as_bytes() {
                continue;
            }
            if st.dialers.get(peer).is_some_and(|h| !h.is_finished()) {
                continue;
            }
            let hub = self.clone();
            let peer = *peer;
            st.dialers.insert(peer, tokio::spawn(async move { hub.dial_loop(peer, topic).await }));
        }
    }

    /// Sends a voice packet to every connected peer that is not deafened.
    pub fn send_voice(&self, pkt: &AudioPacket) {
        let bytes = encode_audio(pkt);
        let st = lock(&self.state);
        for (peer, slot) in &st.conns {
            if !st.deaf.contains(peer) {
                send_bytes(&slot.conn, bytes.clone(), true);
            }
        }
    }

    fn register(&self, peer: PublicKey, conn: &Connection) -> u64 {
        let session = self.session_ctr.fetch_add(1, Ordering::Relaxed);
        let old = {
            let mut st = lock(&self.state);
            // The peer may have been removed while the handshake was running.
            if !st.members.contains(&peer) {
                conn.close(VarInt::from_u32(CLOSE_REJECTED), b"removed");
                return session;
            }
            st.conns.insert(peer, ConnSlot { session, conn: conn.clone() })
        };
        if let Some(old) = old {
            old.conn.close(VarInt::from_u32(CLOSE_NORMAL), b"replaced");
        }
        session
    }

    fn unregister(&self, peer: &PublicKey, session: u64) {
        let mut st = lock(&self.state);
        if st.conns.get(peer).is_some_and(|s| s.session == session) {
            st.conns.remove(peer);
        }
    }

    async fn dial_loop(self: Arc<Self>, peer: PublicKey, topic: TopicId) {
        let mut backoff = Duration::from_millis(200);
        loop {
            let started = Instant::now();
            match self.dial_once(peer, topic).await {
                Ok(conn) => {
                    log_path("dialer", &conn);
                    let _live = LiveGuard::new();
                    let session = self.register(peer, &conn);
                    self.run_conn(&conn, peer).await;
                    self.unregister(&peer, session);
                    conn.close(VarInt::from_u32(CLOSE_NORMAL), b"bye");
                    if started.elapsed() > Duration::from_secs(10) {
                        backoff = Duration::from_millis(200);
                    }
                }
                Err(e) => tracing::debug!("voice dial {}: {e:#}", peer.fmt_short()),
            }
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(Duration::from_secs(5));
        }
    }

    async fn dial_once(&self, peer: PublicKey, topic: TopicId) -> Result<Connection> {
        let conn = tokio::time::timeout(CONNECT_TIMEOUT, self.endpoint.connect(peer, ALPN))
            .await
            .context("connect timeout")??;
        let r: Result<()> = async {
            let (mut tx, mut rx) = conn.open_bi().await?;
            let mut hello = Vec::with_capacity(36);
            hello.extend_from_slice(MAGIC);
            hello.extend_from_slice(topic.as_bytes());
            tx.write_all(&hello).await?;
            let mut ack = [0u8; 1];
            tokio::time::timeout(HANDSHAKE_TIMEOUT, rx.read_exact(&mut ack))
                .await
                .context("handshake timeout")??;
            Ok(())
        }
        .await;
        if let Err(e) = r {
            conn.close(VarInt::from_u32(CLOSE_NORMAL), b"handshake failed");
            return Err(e);
        }
        Ok(conn)
    }

    async fn serve(&self, conn: Connection) -> Result<()> {
        let remote = conn.remote_id();
        if remote.as_bytes() >= self.me.as_bytes() {
            conn.close(VarInt::from_u32(CLOSE_REJECTED), b"wrong direction");
            bail!("unexpected dial direction from {}", remote.fmt_short());
        }
        let (mut tx, mut rx) = tokio::time::timeout(HANDSHAKE_TIMEOUT, conn.accept_bi())
            .await
            .context("no handshake stream")??;
        let mut hello = [0u8; 36];
        tokio::time::timeout(HANDSHAKE_TIMEOUT, rx.read_exact(&mut hello))
            .await
            .context("hello timeout")??;
        if &hello[..4] != MAGIC {
            conn.close(VarInt::from_u32(CLOSE_REJECTED), b"bad hello");
            bail!("bad hello");
        }
        let mut t = [0u8; 32];
        t.copy_from_slice(&hello[4..]);
        let topic = TopicId::from_bytes(t);
        let deadline = Instant::now() + Duration::from_secs(2);
        let authorized = loop {
            let ok = {
                let st = lock(&self.state);
                st.topic == Some(topic) && st.members.contains(&remote)
            };
            if ok {
                break true;
            }
            if Instant::now() >= deadline {
                break false;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        if !authorized {
            conn.close(VarInt::from_u32(CLOSE_REJECTED), b"rejected");
            bail!("voice peer {} rejected", remote.fmt_short());
        }
        tx.write_all(&[0]).await?;
        log_path("acceptor", &conn);
        let _live = LiveGuard::new();
        let session = self.register(remote, &conn);
        self.run_conn(&conn, remote).await;
        self.unregister(&remote, session);
        conn.close(VarInt::from_u32(CLOSE_NORMAL), b"bye");
        Ok(())
    }

    /// Receives audio until the connection ends.
    async fn run_conn(&self, conn: &Connection, peer: PublicKey) {
        let pid = PeerId(peer.to_string());
        loop {
            tokio::select! {
                d = conn.read_datagram() => match d {
                    Ok(b) => self.deliver(&pid, &b),
                    Err(_) => break,
                },
                s = conn.accept_uni() => match s {
                    Ok(mut rs) => {
                        let tx = self.incoming.clone();
                        let pid = pid.clone();
                        tokio::spawn(async move {
                            if let Ok(b) = rs.read_to_end(MAX_FALLBACK).await
                                && let Some(p) = decode_audio(&b)
                                && p.kind == AudioKind::Voice
                            {
                                let _ = tx.try_send((pid, p));
                            }
                        });
                    }
                    Err(_) => break,
                },
            }
        }
    }

    fn deliver(&self, pid: &PeerId, b: &[u8]) {
        if let Some(p) = decode_audio(b)
            && p.kind == AudioKind::Voice
            && self.incoming.try_send((pid.clone(), p)).is_err()
        {
            tracing::debug!("voice consumer full, dropping packet");
        }
    }
}

#[derive(Clone)]
pub struct VoiceHandler(pub Arc<VoiceHub>);

impl std::fmt::Debug for VoiceHandler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("VoiceHandler")
    }
}

impl ProtocolHandler for VoiceHandler {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        if let Err(e) = self.0.serve(conn).await {
            tracing::debug!("voice serve ended: {e:#}");
        }
        Ok(())
    }
}

/// Logs whether a connection is direct or relayed, with its RTT (now and after 3 s).
pub fn log_path(role: &str, conn: &Connection) {
    fn describe(conn: &Connection) -> String {
        match conn.paths().iter().find(|p| p.is_selected()) {
            Some(p) => {
                format!("{} rtt={:?}", if p.is_relay() { "RELAY" } else { "DIRECT" }, p.rtt())
            }
            None => "unknown".into(),
        }
    }
    let remote = conn.remote_id().fmt_short();
    tracing::info!("voice {role} connected to {remote} via {}", describe(conn));
    let conn = conn.clone();
    let role = role.to_string();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(3)).await;
        if conn.close_reason().is_none() {
            tracing::info!("voice {role} path to {remote} after 3s: {}", describe(&conn));
        }
    });
}
