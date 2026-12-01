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
use iroh::{
    Endpoint, PublicKey,
    endpoint::{Connection, VarInt},
    protocol::{AcceptError, ProtocolHandler},
};
use iroh_gossip::TopicId;
use lumora_proto::{
    InputEvent, InputKey, MAX_INPUT_TEXT_CHARS, MouseButton, NetEvent, PeerId,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    sync::mpsc::{self, UnboundedSender},
    task::JoinHandle,
};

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
// Wire format + validation (pure)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum WireInput {
    MouseMove { x: f32, y: f32 },
    /// 0 left, 1 right, 2 middle.
    MouseButton { button: u8, down: bool },
    Wheel { dx: f32, dy: f32 },
    Key { code: u8, down: bool },
    Text { text: String },
    /// Keep-alive of the controller; never injected.
    Heartbeat,
}

/// A key-up / button-up: must never be dropped or rate limited (a lost release = stuck key).
pub fn is_release(ev: &InputEvent) -> bool {
    matches!(ev, InputEvent::Key { down: false, .. } | InputEvent::MouseButton { down: false, .. })
}

/// Converts a local event to its wire form (`None` for the local-only `ReleaseAll`).
pub fn to_wire(ev: &InputEvent) -> Option<WireInput> {
    Some(match ev {
        InputEvent::MouseMove { x, y } => WireInput::MouseMove { x: *x, y: *y },
        InputEvent::MouseButton { button, down } => WireInput::MouseButton {
            button: match button {
                MouseButton::Left => 0,
                MouseButton::Right => 1,
                MouseButton::Middle => 2,
            },
            down: *down,
        },
        InputEvent::Wheel { dx, dy } => WireInput::Wheel { dx: *dx, dy: *dy },
        InputEvent::Key { key, down } => WireInput::Key { code: key.code(), down: *down },
        InputEvent::Text { text } => WireInput::Text { text: text.clone() },
        InputEvent::Heartbeat => WireInput::Heartbeat,
        InputEvent::ReleaseAll => return None,
    })
}

/// Validates a received event: finite coordinates are clamped to 0..1, wheel values are
/// clamped, unknown keys / buttons are rejected, text is stripped of control characters and
/// limited to [`MAX_INPUT_TEXT_CHARS`] chars (longer text is rejected as a whole).
pub fn sanitize(w: WireInput) -> Option<InputEvent> {
    Some(match w {
        WireInput::MouseMove { x, y } => {
            if !x.is_finite() || !y.is_finite() {
                return None;
            }
            InputEvent::MouseMove { x: x.clamp(0.0, 1.0), y: y.clamp(0.0, 1.0) }
        }
        WireInput::MouseButton { button, down } => InputEvent::MouseButton {
            button: match button {
                0 => MouseButton::Left,
                1 => MouseButton::Right,
                2 => MouseButton::Middle,
                _ => return None,
            },
            down,
        },
        WireInput::Wheel { dx, dy } => {
            if !dx.is_finite() || !dy.is_finite() {
                return None;
            }
            InputEvent::Wheel { dx: dx.clamp(-MAX_WHEEL, MAX_WHEEL), dy: dy.clamp(-MAX_WHEEL, MAX_WHEEL) }
        }
        WireInput::Key { code, down } => InputEvent::Key { key: InputKey::from_code(code)?, down },
        WireInput::Text { text } => {
            if text.chars().count() > MAX_INPUT_TEXT_CHARS {
                return None;
            }
            let text: String = text.chars().filter(|c| !c.is_control()).collect();
            if text.is_empty() {
                return None;
            }
            InputEvent::Text { text }
        }
        WireInput::Heartbeat => InputEvent::Heartbeat,
    })
}

/// `u16 LE length | postcard payload`; `None` for events that must not be sent.
pub fn encode_frame(ev: &InputEvent) -> Option<Vec<u8>> {
    let payload = postcard::to_allocvec(&to_wire(ev)?).ok()?;
    if payload.is_empty() || payload.len() > MAX_FRAME {
        return None;
    }
    let mut v = Vec::with_capacity(2 + payload.len());
    v.extend_from_slice(&(payload.len() as u16).to_le_bytes());
    v.extend_from_slice(&payload);
    Some(v)
}

/// Decodes and validates one frame payload.
pub fn decode_payload(payload: &[u8]) -> Option<InputEvent> {
    if payload.len() > MAX_FRAME {
        return None;
    }
    sanitize(postcard::from_bytes::<WireInput>(payload).ok()?)
}

/// Fixed-window rate limiter (`max` events per second).
pub struct RateLimiter {
    start: Instant,
    count: u32,
    max: u32,
}

impl RateLimiter {
    pub fn new(max: u32) -> Self {
        Self { start: Instant::now(), count: 0, max }
    }

    pub fn allow_at(&mut self, now: Instant) -> bool {
        if now.duration_since(self.start) >= Duration::from_secs(1) {
            self.start = now;
            self.count = 0;
        }
        self.count += 1;
        self.count <= self.max
    }
}

/// Request limiter for the gossip `RequestFullControl` (one per 5 s per sender).
#[derive(Default)]
pub struct RequestLimiter {
    last: HashMap<PublicKey, Instant>,
}

impl RequestLimiter {
    pub fn allow(&mut self, from: PublicKey) -> bool {
        let now = Instant::now();
        self.last.retain(|_, t| now.duration_since(*t) < Duration::from_secs(30));
        match self.last.get(&from) {
            Some(t) if now.duration_since(*t) < Duration::from_secs(5) => false,
            _ => {
                self.last.insert(from, now);
                true
            }
        }
    }
}

/// Coalesces mouse moves to at most one per [`MOVE_INTERVAL`] (sender side). Any other event
/// flushes the pending move first so ordering is preserved.
#[derive(Default)]
pub struct MoveCoalescer {
    pending: Option<InputEvent>,
    last_sent_move: Option<Instant>,
}

impl MoveCoalescer {
    /// Returns the events to send now, in order.
    pub fn push(&mut self, ev: InputEvent, now: Instant) -> Vec<InputEvent> {
        if matches!(ev, InputEvent::MouseMove { .. }) {
            let due = self.last_sent_move.is_none_or(|t| now.duration_since(t) >= MOVE_INTERVAL);
            if due && self.pending.is_none() {
                self.last_sent_move = Some(now);
                return vec![ev];
            }
            self.pending = Some(ev);
            return vec![];
        }
        let mut out = Vec::with_capacity(2);
        if let Some(m) = self.pending.take() {
            self.last_sent_move = Some(now);
            out.push(m);
        }
        out.push(ev);
        out
    }

    /// Time until the pending move may be sent (`None` when nothing is pending).
    pub fn wait(&self, now: Instant) -> Option<Duration> {
        self.pending.as_ref()?;
        Some(
            self.last_sent_move
                .map_or(Duration::ZERO, |t| MOVE_INTERVAL.saturating_sub(now.duration_since(t))),
        )
    }

    /// Takes the pending move if it may be sent now.
    pub fn flush(&mut self, now: Instant) -> Option<InputEvent> {
        if self.wait(now)? > Duration::ZERO {
            return None;
        }
        self.last_sent_move = Some(now);
        self.pending.take()
    }
}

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
        let room_changed = st.topic != topic;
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
            .is_some_and(|c| room_changed || topic.is_none() || !st.members.contains(&c.target));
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
mod tests {
    use super::*;

    #[test]
    fn frames_roundtrip() {
        let evs = [
            InputEvent::MouseMove { x: 0.25, y: 0.75 },
            InputEvent::MouseButton { button: MouseButton::Middle, down: true },
            InputEvent::Wheel { dx: 0.0, dy: -3.0 },
            InputEvent::Key { key: InputKey::Letter(2), down: false },
            InputEvent::Key { key: InputKey::F(12), down: true },
            InputEvent::Text { text: "şğüıİöç 日本".into() },
            InputEvent::Heartbeat,
        ];
        for ev in evs {
            let f = encode_frame(&ev).unwrap();
            let n = u16::from_le_bytes([f[0], f[1]]) as usize;
            assert_eq!(n, f.len() - 2);
            assert_eq!(decode_payload(&f[2..]).unwrap(), ev);
        }
        assert!(encode_frame(&InputEvent::ReleaseAll).is_none(), "ReleaseAll is local-only");
    }

    #[test]
    fn releases_are_identified() {
        assert!(is_release(&InputEvent::Key { key: InputKey::Shift, down: false }));
        assert!(is_release(&InputEvent::MouseButton { button: MouseButton::Left, down: false }));
        assert!(!is_release(&InputEvent::Key { key: InputKey::Shift, down: true }));
        assert!(!is_release(&InputEvent::MouseButton { button: MouseButton::Left, down: true }));
        assert!(!is_release(&InputEvent::Heartbeat));
        assert!(!is_release(&InputEvent::MouseMove { x: 0.0, y: 0.0 }));
    }

    #[test]
    fn preauth_slots_are_capped_and_released() {
        let ctr = AtomicUsize::new(0);
        let guards: Vec<_> = (0..MAX_PREAUTH).map(|_| PreauthGuard::try_new(&ctr).unwrap()).collect();
        assert!(PreauthGuard::try_new(&ctr).is_none(), "cap reached");
        assert_eq!(ctr.load(Ordering::SeqCst), MAX_PREAUTH, "a refused attempt does not leak a slot");
        drop(guards);
        assert!(PreauthGuard::try_new(&ctr).is_some());
        assert_eq!(ctr.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn coordinates_are_validated() {
        assert_eq!(
            sanitize(WireInput::MouseMove { x: -3.0, y: 9.0 }),
            Some(InputEvent::MouseMove { x: 0.0, y: 1.0 })
        );
        assert_eq!(sanitize(WireInput::MouseMove { x: f32::NAN, y: 0.5 }), None);
        assert_eq!(sanitize(WireInput::MouseMove { x: 0.5, y: f32::INFINITY }), None);
        assert_eq!(sanitize(WireInput::Wheel { dx: f32::NAN, dy: 0.0 }), None);
        assert_eq!(
            sanitize(WireInput::Wheel { dx: 1e9, dy: -1e9 }),
            Some(InputEvent::Wheel { dx: MAX_WHEEL, dy: -MAX_WHEEL })
        );
    }

    #[test]
    fn keys_and_buttons_are_validated() {
        assert_eq!(sanitize(WireInput::MouseButton { button: 3, down: true }), None);
        assert_eq!(sanitize(WireInput::Key { code: 0, down: true }), None);
        assert_eq!(sanitize(WireInput::Key { code: 200, down: true }), None);
        assert_eq!(
            sanitize(WireInput::Key { code: InputKey::Enter.code(), down: true }),
            Some(InputEvent::Key { key: InputKey::Enter, down: true })
        );
    }

    #[test]
    fn text_is_filtered_and_limited() {
        assert_eq!(
            sanitize(WireInput::Text { text: "a\nb\u{0}c\t\u{7f}".into() }),
            Some(InputEvent::Text { text: "abc".into() })
        );
        assert_eq!(sanitize(WireInput::Text { text: "\n\r\u{1b}".into() }), None);
        assert_eq!(sanitize(WireInput::Text { text: String::new() }), None);
        let ok = "ç".repeat(MAX_INPUT_TEXT_CHARS);
        assert!(sanitize(WireInput::Text { text: ok }).is_some());
        let long = "a".repeat(MAX_INPUT_TEXT_CHARS + 1);
        assert_eq!(sanitize(WireInput::Text { text: long }), None);
    }

    #[test]
    fn garbage_and_oversized_payloads_are_rejected() {
        assert_eq!(decode_payload(&[]), None);
        assert_eq!(decode_payload(&[0xff, 0xff, 0xff]), None);
        assert_eq!(decode_payload(&vec![0u8; MAX_FRAME + 1]), None);
        // A text frame can never exceed the frame cap: 64 chars * 4 bytes + header.
        let ev = InputEvent::Text { text: "😀".repeat(MAX_INPUT_TEXT_CHARS) };
        assert!(encode_frame(&ev).unwrap().len() <= 2 + MAX_FRAME);
    }

    #[test]
    fn rate_limiter_drops_excess_and_recovers() {
        let mut l = RateLimiter::new(600);
        let t0 = Instant::now();
        let allowed = (0..1000).filter(|_| l.allow_at(t0)).count();
        assert_eq!(allowed, 600);
        assert!(l.allow_at(t0 + Duration::from_millis(1001)));
    }

    #[test]
    fn move_coalescer_limits_rate_and_keeps_order() {
        let mut c = MoveCoalescer::default();
        let t0 = Instant::now();
        let mv = |x: f32| InputEvent::MouseMove { x, y: 0.0 };
        assert_eq!(c.push(mv(0.1), t0), vec![mv(0.1)]);
        // Within the interval moves are held back; only the latest survives.
        assert!(c.push(mv(0.2), t0 + Duration::from_millis(2)).is_empty());
        assert!(c.push(mv(0.3), t0 + Duration::from_millis(4)).is_empty());
        assert!(c.wait(t0 + Duration::from_millis(4)).unwrap() > Duration::ZERO);
        assert!(c.flush(t0 + Duration::from_millis(4)).is_none());
        assert_eq!(c.flush(t0 + Duration::from_millis(9)), Some(mv(0.3)));
        assert_eq!(c.wait(t0 + Duration::from_millis(9)), None);
        // A click flushes the pending move first.
        assert!(c.push(mv(0.4), t0 + Duration::from_millis(10)).is_empty());
        let click = InputEvent::MouseButton { button: MouseButton::Left, down: true };
        assert_eq!(c.push(click.clone(), t0 + Duration::from_millis(11)), vec![mv(0.4), click]);
        // 1 s of 1 kHz moves produces <= ~125 events.
        let mut c = MoveCoalescer::default();
        let mut sent = 0;
        for ms in 0..1000u64 {
            let now = t0 + Duration::from_millis(ms);
            sent += c.push(mv(ms as f32 / 1000.0), now).len();
            sent += c.flush(now).into_iter().count();
        }
        assert!(sent <= 126 && sent >= 100, "sent {sent}");
    }

    #[test]
    fn request_limiter_is_per_sender() {
        let a = iroh::SecretKey::generate().public();
        let b = iroh::SecretKey::generate().public();
        let mut l = RequestLimiter::default();
        assert!(l.allow(a));
        assert!(!l.allow(a));
        assert!(l.allow(b));
    }

    // --- transport-level tests with two raw endpoints -------------------------------

    use iroh::{address_lookup::memory::MemoryLookup, endpoint::presets, protocol::Router};

    struct TestNode {
        hub: Arc<InputHub>,
        key: PublicKey,
        events: mpsc::UnboundedReceiver<NetEvent>,
        input: mpsc::Receiver<(PeerId, InputEvent)>,
        _router: Router,
        endpoint: Endpoint,
        lookup: MemoryLookup,
    }

    async fn test_node() -> TestNode {
        let lookup = MemoryLookup::new();
        let endpoint = Endpoint::builder(presets::N0)
            .address_lookup(lookup.clone())
            .bind()
            .await
            .unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(5), endpoint.online()).await;
        let (itx, input) = mpsc::channel(256);
        let (etx, events) = mpsc::unbounded_channel();
        let hub = InputHub::new(endpoint.clone(), itx, etx);
        let _router = Router::builder(endpoint.clone()).accept(ALPN, InputHandler(hub.clone())).spawn();
        TestNode { hub, key: endpoint.id(), events, input, _router, endpoint, lookup }
    }

    async fn expect_state(n: &mut TestNode, want: bool) {
        loop {
            let ev = tokio::time::timeout(Duration::from_secs(20), n.events.recv())
                .await
                .expect("timed out waiting for ControlState")
                .unwrap();
            if let NetEvent::ControlState { connected, .. } = ev
                && connected == want
            {
                return;
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn hub_rejects_ungranted_member_accepts_granted_and_closes_on_revoke() {
        let mut streamer = test_node().await;
        let mut viewer = test_node().await;
        viewer.lookup.add_endpoint_info(streamer.endpoint.addr());
        let topic = TopicId::from_bytes([7; 32]);
        let members: HashSet<_> = [viewer.key].into();

        // Not even a room member: rejected before any handshake byte is read.
        streamer.hub.set_state(Some(topic), HashSet::new(), [viewer.key].into(), true);
        assert!(!streamer.hub.may_connect(&viewer.key), "non-member is turned away up front");
        viewer.hub.set_state(Some(topic), [streamer.key].into(), HashSet::new(), false);
        let t0 = Instant::now();
        viewer.hub.start_controlling(streamer.key, topic);
        expect_state(&mut viewer, false).await;
        assert!(t0.elapsed() < Duration::from_secs(4), "rejection must be immediate, not after a grace period");
        viewer.hub.send_event(&InputEvent::Text { text: "x".into() });
        assert!(
            tokio::time::timeout(Duration::from_millis(300), streamer.input.recv()).await.is_err(),
            "non-member must not deliver events"
        );

        // Member of the room, but NOT granted: rejected, nothing delivered.
        streamer.hub.set_state(Some(topic), members.clone(), HashSet::new(), true);
        viewer.hub.set_state(Some(topic), [streamer.key].into(), HashSet::new(), false);
        viewer.hub.start_controlling(streamer.key, topic);
        expect_state(&mut viewer, false).await;
        viewer.hub.send_event(&InputEvent::Text { text: "x".into() });
        assert!(
            tokio::time::timeout(Duration::from_millis(500), streamer.input.recv()).await.is_err(),
            "ungranted peer must not deliver events"
        );

        // Granted but we are not streaming: rejected too.
        streamer.hub.set_state(Some(topic), members.clone(), [viewer.key].into(), false);
        viewer.hub.start_controlling(streamer.key, topic);
        expect_state(&mut viewer, false).await;

        // Granted + streaming: accepted, events flow.
        streamer.hub.set_state(Some(topic), members.clone(), [viewer.key].into(), true);
        viewer.hub.start_controlling(streamer.key, topic);
        expect_state(&mut viewer, true).await;
        viewer.hub.send_event(&InputEvent::Text { text: "merhaba".into() });
        viewer.hub.send_event(&InputEvent::Heartbeat);
        viewer.hub.send_event(&InputEvent::MouseMove { x: 5.0, y: -1.0 }); // unclamped on purpose
        let (from, ev) = tokio::time::timeout(Duration::from_secs(5), streamer.input.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(from, PeerId(viewer.key.to_string()));
        assert_eq!(ev, InputEvent::Text { text: "merhaba".into() });
        let (_, ev) = tokio::time::timeout(Duration::from_secs(5), streamer.input.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ev, InputEvent::Heartbeat);
        let (_, ev) = tokio::time::timeout(Duration::from_secs(5), streamer.input.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ev, InputEvent::MouseMove { x: 1.0, y: 0.0 }, "clamped on receive");

        // Revoke: connection closes, ReleaseAll is delivered, further events do not arrive.
        streamer.hub.set_state(Some(topic), members, HashSet::new(), true);
        expect_state(&mut viewer, false).await;
        let (_, ev) = tokio::time::timeout(Duration::from_secs(5), streamer.input.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ev, InputEvent::ReleaseAll);
        viewer.hub.send_event(&InputEvent::Text { text: "late".into() });
        assert!(
            tokio::time::timeout(Duration::from_millis(500), streamer.input.recv()).await.is_err(),
            "no events after revoke"
        );
    }
}
