//! Full-control input plane: `lumora/input/1`, a direct QUIC connection from the CONTROLLER
//! (viewer) to the STREAMER, carrying mouse / keyboard events.
//!
//! # Protocol
//! * The controller dials the streamer and opens one bidirectional stream. It sends
//!   `"LMI1"` + the 32 byte room topic; the streamer answers one byte `0x00` when it accepts.
//! * The streamer accepts only if the dialer is a current room member, we are streaming
//!   and the dialer currently holds a full-control grant. This is checked IMMEDIATELY when the
//!   connection arrives (before any handshake byte is read), so an unauthorised peer can never
//!   occupy a handshake slot; at most [`MAX_PREAUTH`] authorised-but-not-yet-handshaken
//!   connections exist at once. Otherwise the connection is closed (`CLOSE_REJECTED`). When a grant is revoked (or the stream / room ends) the streamer
//!   closes the connection at once (`CLOSE_REVOKED`).
//! * After the handshake the controller writes frames on its send stream: `u16 LE length |
//!   postcard(WireInput)`. A frame is at most [`MAX_FRAME`] bytes (larger ones close the
//!   connection). Received events are validated ([`sanitize`]), rate limited
//!   ([`MAX_EVENTS_PER_SEC`] per connection, excess dropped) and delivered through a bounded
//!   channel to the app, which injects them. Key-up / button-up events ([`is_release`]) are
//!   exempt from the rate limit and are never dropped: when the app channel is full the
//!   connection reader waits for room (back-pressure on the sender) instead.
//! * When a controller connection ends the streamer delivers `InputEvent::ReleaseAll` for
//!   that peer so held keys / buttons are released.

use anyhow::{Context, Result, bail};
use bytes::Bytes;
use iroh::{Endpoint, PublicKey, endpoint::{Connection, VarInt}, protocol::{AcceptError, ProtocolHandler}};
use iroh_gossip::TopicId;
use lumora_proto::{InputEvent, NetEvent, PeerId};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, atomic::{AtomicU64, AtomicUsize, Ordering}};
use std::time::{Duration, Instant};
use tokio::{sync::mpsc::{self, UnboundedSender}, task::JoinHandle};

mod frame;

pub use frame::*;

pub const ALPN: &[u8] = b"lumora/input/1";
const MAGIC: &[u8; 4] = b"LMI1";
/// Largest accepted frame payload.
pub const MAX_FRAME: usize = 1024;
/// Per connection; excess events are dropped.
pub const MAX_EVENTS_PER_SEC: u32 = 600;
/// Mouse moves are coalesced to at most this rate on the sending side (~120 Hz).
pub const MOVE_INTERVAL: Duration = Duration::from_millis(8);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
/// Max concurrent connections that passed the membership / grant check but have not finished
/// the handshake yet.
pub const MAX_PREAUTH: usize = 4;
/// How long the reader waits for room in the app channel for a key-up / button-up.
const RELEASE_SEND_TIMEOUT: Duration = Duration::from_secs(3);
const CLOSE_NORMAL: u32 = 0;
const CLOSE_REJECTED: u32 = 2;
const CLOSE_REVOKED: u32 = 3;
/// Wheel values are clamped to this many notches per event.
const MAX_WHEEL: f32 = 50.0;

// ---------------------------------------------------------------------------
// Hub
// ---------------------------------------------------------------------------

struct ConnSlot {
    session: u64,
    conn: Connection,
}

struct Control {
    target: PublicKey,
    session: u64,
    /// Set once the handshake succeeded.
    frames: Option<mpsc::Sender<Bytes>>,
    task: JoinHandle<()>,
}

#[derive(Default)]
struct State {
    topic: Option<TopicId>,
    members: HashSet<PublicKey>,
    /// Streamer side: viewers that currently hold a full-control grant.
    granted: HashSet<PublicKey>,
    streaming: bool,
    conns: HashMap<PublicKey, ConnSlot>,
    control: Option<Control>,
}

/// Counts connections between the authorisation check and the end of the handshake.
struct PreauthGuard<'a>(&'a AtomicUsize);

impl<'a> PreauthGuard<'a> {
    fn try_new(counter: &'a AtomicUsize) -> Option<Self> {
        if counter.fetch_add(1, Ordering::SeqCst) >= MAX_PREAUTH {
            counter.fetch_sub(1, Ordering::SeqCst);
            return None;
        }
        Some(Self(counter))
    }
}

impl Drop for PreauthGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

pub struct InputHub {
    endpoint: Endpoint,
    me: PublicKey,
    incoming: mpsc::Sender<(PeerId, InputEvent)>,
    events: UnboundedSender<NetEvent>,
    state: Mutex<State>,
    session_ctr: AtomicU64,
    preauth: AtomicUsize,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn pid(k: &PublicKey) -> PeerId {
    PeerId(k.to_string())
}

impl InputHub {
    pub fn new(
        endpoint: Endpoint,
        incoming: mpsc::Sender<(PeerId, InputEvent)>,
        events: UnboundedSender<NetEvent>,
    ) -> Arc<Self> {
        Arc::new(Self {
            me: endpoint.id(),
            endpoint,
            incoming,
            events,
            state: Mutex::new(State::default()),
            session_ctr: AtomicU64::new(1),
            preauth: AtomicUsize::new(0),
        })
    }

    /// Publishes room / grant state. Connections of peers that are no longer members, no
    /// longer granted, or while we are not streaming are closed immediately.
    pub fn set_state(
        &self,
        topic: Option<TopicId>,
        members: HashSet<PublicKey>,
        granted: HashSet<PublicKey>,
        streaming: bool,
    ) {
        let mut st = lock(&self.state);
        // A topic change while we stay in the room (the room moved to a new code) keeps the
        // connections: they are authenticated peer to peer and checked against members/grants.
        st.topic = topic;
        st.members = members;
        st.granted = granted;
        st.streaming = streaming;
        let revoke: Vec<_> = st
            .conns
            .keys()
            .filter(|k| !(st.streaming && st.members.contains(*k) && st.granted.contains(*k)))
            .copied()
            .collect();
        for k in revoke {
            if let Some(s) = st.conns.remove(&k) {
                s.conn.close(VarInt::from_u32(CLOSE_REVOKED), b"revoked");
            }
        }
        let drop_control = st
            .control
            .as_ref()
            .is_some_and(|c| topic.is_none() || !st.members.contains(&c.target));
        if drop_control && let Some(c) = st.control.take() {
            c.task.abort();
            let _ = self.events.send(NetEvent::ControlState { peer: pid(&c.target), connected: false });
        }
    }

    /// Controller: dials `target` and starts forwarding events to it.
    pub fn start_controlling(self: &Arc<Self>, target: PublicKey, topic: TopicId) {
        let session = self.session_ctr.fetch_add(1, Ordering::Relaxed);
        let mut st = lock(&self.state);
        if let Some(old) = st.control.take() {
            old.task.abort();
            if old.target != target {
                let _ = self.events.send(NetEvent::ControlState { peer: pid(&old.target), connected: false });
            }
        }
        let hub = self.clone();
        let task = tokio::spawn(async move { hub.control_session(target, topic, session).await });
        st.control = Some(Control { target, session, frames: None, task });
    }

    /// Controller: closes the input connection (if any).
    pub fn stop_controlling(&self) {
        if let Some(c) = lock(&self.state).control.take() {
            c.task.abort();
            let _ = self.events.send(NetEvent::ControlState { peer: pid(&c.target), connected: false });
        }
    }

    /// Controller: stops only if the current target is `peer`.
    pub fn stop_controlling_peer(&self, peer: &PublicKey) {
        let is_target = lock(&self.state).control.as_ref().is_some_and(|c| &c.target == peer);
        if is_target {
            self.stop_controlling();
        }
    }

    /// Controller: queues one event for the connected target (dropped when not connected / full).
    pub fn send_event(&self, ev: &InputEvent) {
        let Some(frame) = encode_frame(ev) else { return };
        let tx = lock(&self.state).control.as_ref().and_then(|c| c.frames.clone());
        let Some(tx) = tx else { return };
        match tx.try_send(Bytes::from(frame)) {
            Err(mpsc::error::TrySendError::Full(frame)) if is_release(ev) => {
                // A key-up / button-up must not be lost. The number of these is bounded by
                // what the user actually holds (a few keys + 3 buttons), so waiting for room
                // in a detached task cannot grow without limit.
                tokio::spawn(async move {
                    let _ = tokio::time::timeout(RELEASE_SEND_TIMEOUT * 2, tx.send(frame)).await;
                });
            }
            _ => {}
        }
    }

    // --- controller side -----------------------------------------------------

    async fn control_session(self: Arc<Self>, target: PublicKey, topic: TopicId, session: u64) {
        let result: Result<(Connection, mpsc::Receiver<Bytes>, iroh::endpoint::SendStream)> = async {
            let conn = tokio::time::timeout(CONNECT_TIMEOUT, self.endpoint.connect(target, ALPN))
                .await
                .context("connect timeout")??;
            let r: Result<iroh::endpoint::SendStream> = async {
                let (mut tx, mut rx) = conn.open_bi().await?;
                let mut hello = Vec::with_capacity(36);
                hello.extend_from_slice(MAGIC);
                hello.extend_from_slice(topic.as_bytes());
                tx.write_all(&hello).await?;
                let mut ack = [0u8; 1];
                tokio::time::timeout(HANDSHAKE_TIMEOUT, rx.read_exact(&mut ack))
                    .await
                    .context("handshake timeout")??;
                Ok(tx)
            }
            .await;
            match r {
                Ok(tx) => {
                    let (ftx, frx) = mpsc::channel::<Bytes>(512);
                    let mut st = lock(&self.state);
                    match st.control.as_mut() {
                        Some(c) if c.session == session => c.frames = Some(ftx),
                        _ => bail!("control session superseded"),
                    }
                    Ok((conn, frx, tx))
                }
                Err(e) => {
                    conn.close(VarInt::from_u32(CLOSE_NORMAL), b"handshake failed");
                    Err(e)
                }
            }
        }
        .await;
        match result {
            Ok((conn, mut frames, mut tx)) => {
                tracing::info!("input: controlling {}", target.fmt_short());
                let _ = self.events.send(NetEvent::ControlState { peer: pid(&target), connected: true });
                loop {
                    tokio::select! {
                        f = frames.recv() => match f {
                            Some(b) => {
                                if tx.write_all(&b).await.is_err() {
                                    break;
                                }
                            }
                            None => break,
                        },
                        _ = conn.closed() => break,
                    }
                }
                conn.close(VarInt::from_u32(CLOSE_NORMAL), b"bye");
            }
            Err(e) => tracing::debug!("input dial {}: {e:#}", target.fmt_short()),
        }
        // Clear our slot (unless a newer session replaced it) and tell the UI.
        let mine = {
            let mut st = lock(&self.state);
            if st.control.as_ref().is_some_and(|c| c.session == session) {
                st.control = None;
                true
            } else {
                false
            }
        };
        if mine {
            let _ = self.events.send(NetEvent::ControlState { peer: pid(&target), connected: false });
        }
    }

    // --- streamer side -------------------------------------------------------

    fn authorized(&self, remote: &PublicKey, topic: &TopicId) -> bool {
        let st = lock(&self.state);
        st.topic.as_ref() == Some(topic)
            && st.streaming
            && st.members.contains(remote)
            && st.granted.contains(remote)
    }

    /// Pre-handshake check: member + granted + we are streaming (topic is checked later).
    fn may_connect(&self, remote: &PublicKey) -> bool {
        let st = lock(&self.state);
        st.streaming && st.members.contains(remote) && st.granted.contains(remote)
    }

    fn still_granted(&self, remote: &PublicKey, session: u64) -> bool {
        let st = lock(&self.state);
        st.streaming
            && st.granted.contains(remote)
            && st.conns.get(remote).is_some_and(|s| s.session == session)
    }

    async fn serve(&self, conn: Connection) -> Result<()> {
        let remote = conn.remote_id();
        if remote == self.me {
            conn.close(VarInt::from_u32(CLOSE_REJECTED), b"self");
            bail!("input connection from ourselves");
        }
        // Authorise BEFORE reading anything: only a current member that holds a grant while we
        // stream may even open the handshake (the grant is always recorded before the viewer
        // is told about it, so there is no race to wait out).
        if !self.may_connect(&remote) {
            conn.close(VarInt::from_u32(CLOSE_REJECTED), b"rejected");
            bail!("input peer {} rejected (not granted)", remote.fmt_short());
        }
        let Some(_slot) = PreauthGuard::try_new(&self.preauth) else {
            conn.close(VarInt::from_u32(CLOSE_REJECTED), b"busy");
            bail!("too many pending input handshakes");
        };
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
        if !self.authorized(&remote, &topic) {
            conn.close(VarInt::from_u32(CLOSE_REJECTED), b"rejected");
            bail!("input peer {} rejected", remote.fmt_short());
        }
        let session = self.session_ctr.fetch_add(1, Ordering::Relaxed);
        {
            let mut st = lock(&self.state);
            // Re-check under the lock so a revoke between the check and now is honoured.
            if !(st.streaming && st.granted.contains(&remote)) {
                drop(st);
                conn.close(VarInt::from_u32(CLOSE_REJECTED), b"rejected");
                bail!("input peer {} rejected", remote.fmt_short());
            }
            if let Some(old) = st.conns.insert(remote, ConnSlot { session, conn: conn.clone() }) {
                old.conn.close(VarInt::from_u32(CLOSE_NORMAL), b"replaced");
            }
        }
        if tx.write_all(&[0]).await.is_err() {
            self.unregister(&remote, session);
            bail!("ack failed");
        }
        drop(_slot);
        tracing::info!("input: {} may control us", remote.fmt_short());
        self.read_frames(&conn, &mut rx, remote, session).await;
        self.unregister(&remote, session);
        conn.close(VarInt::from_u32(CLOSE_NORMAL), b"bye");
        // Whatever the peer still held must be released.
        let _ = tokio::time::timeout(
            Duration::from_secs(1),
            self.incoming.send((pid(&remote), InputEvent::ReleaseAll)),
        )
        .await;
        Ok(())
    }

    fn unregister(&self, peer: &PublicKey, session: u64) {
        let mut st = lock(&self.state);
        if st.conns.get(peer).is_some_and(|s| s.session == session) {
            st.conns.remove(peer);
        }
    }

    async fn read_frames(
        &self,
        conn: &Connection,
        rx: &mut iroh::endpoint::RecvStream,
        remote: PublicKey,
        session: u64,
    ) {
        let from = pid(&remote);
        let mut limiter = RateLimiter::new(MAX_EVENTS_PER_SEC);
        let mut buf = [0u8; MAX_FRAME];
        loop {
            let mut len = [0u8; 2];
            if rx.read_exact(&mut len).await.is_err() {
                break;
            }
            let n = u16::from_le_bytes(len) as usize;
            if n == 0 || n > MAX_FRAME {
                conn.close(VarInt::from_u32(CLOSE_REJECTED), b"bad frame");
                break;
            }
            if rx.read_exact(&mut buf[..n]).await.is_err() {
                break;
            }
            if !self.still_granted(&remote, session) {
                break;
            }
            let Some(ev) = decode_payload(&buf[..n]) else { continue };
            if is_release(&ev) {
                // Never rate limited, never dropped: wait for room (back-pressure on the
                // sender). If the consumer is stuck for seconds the connection is dropped,
                // which makes the app release everything of this peer anyway.
                let sent = tokio::time::timeout(
                    RELEASE_SEND_TIMEOUT,
                    self.incoming.send((from.clone(), ev)),
                )
                .await;
                if !matches!(sent, Ok(Ok(()))) {
                    conn.close(VarInt::from_u32(CLOSE_REJECTED), b"consumer stuck");
                    break;
                }
                continue;
            }
            if !limiter.allow_at(Instant::now()) {
                continue;
            }
            if self.incoming.try_send((from.clone(), ev)).is_err() {
                tracing::debug!("input consumer full, dropping event");
            }
        }
    }
}

#[derive(Clone)]
pub struct InputHandler(pub Arc<InputHub>);

impl std::fmt::Debug for InputHandler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("InputHandler")
    }
}

impl ProtocolHandler for InputHandler {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        if let Err(e) = self.0.serve(conn).await {
            tracing::debug!("input serve ended: {e:#}");
        }
        Ok(())
    }
}

/// Spawns the sender-side pump: drains the app's bounded event channel, coalesces mouse moves
/// to ~120 Hz and forwards to the current control connection.
pub fn spawn_pump(hub: Arc<InputHub>, mut rx: mpsc::Receiver<InputEvent>) {
    tokio::spawn(async move {
        let mut co = MoveCoalescer::default();
        loop {
            let ev = match co.wait(Instant::now()) {
                Some(wait) => tokio::select! {
                    e = rx.recv() => match e { Some(e) => Some(e), None => break },
                    _ = tokio::time::sleep(wait) => None,
                },
                None => match rx.recv().await {
                    Some(e) => Some(e),
                    None => break,
                },
            };
            let now = Instant::now();
            let out = match ev {
                Some(e) => co.push(e, now),
                None => co.flush(now).into_iter().collect(),
            };
            for e in out {
                hub.send_event(&e);
            }
        }
    });
}

#[cfg(test)]
mod tests;
