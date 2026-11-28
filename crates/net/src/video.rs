//! Video data plane: `lumora/video/1` over direct QUIC connections.
//!
//! # Protocol
//! The viewer dials the streamer and opens one bidirectional **control stream**:
//!
//! * viewer -> streamer: `"LMV1"` + 32 byte room topic; later single bytes `0x01`
//!   (= "I lost data, send a keyframe").
//! * streamer -> viewer: one byte, `0x00` = accepted. Otherwise the connection is
//!   closed with an application code (see `CLOSE_*`).
//!
//! Every encoded packet then travels on **its own unidirectional stream**:
//! a 30 byte little-endian header (`seq u64, pts_us u64, flags u8, codec u8,
//! width u32, height u32, len u32`) followed by `len` bytes of payload. `seq` is a
//! per-viewer counter over the packets actually sent to that viewer, so any hole
//! seen by the viewer is real loss (or a reset stale frame), never a deliberate
//! drop on the sender.
//!
//! # Latency / congestion strategy
//! * One QUIC stream per frame: no head-of-line blocking between frames.
//! * Stream priority decreases with `seq` (oldest frame first). Frames are decoded in
//!   order, so finishing the oldest frame first minimises each frame's completion
//!   time; round-robin between equal-priority streams would delay all of them.
//! * Each viewer owns a small queue and sender task. A slow viewer only ever loses its
//!   own frames; the fan-out never blocks.
//! * "In flight" = frames not yet acknowledged by the viewer. When more than
//!   `cap` (6 + RTT in frames) are outstanding, non-keyframes are dropped for that
//!   viewer and a keyframe is requested. Nothing but a keyframe is sent until it arrives.
//! * A new keyframe resets every older, still-unacknowledged frame of that viewer
//!   (they are obsolete), so recovery never waits behind stale data.

use anyhow::{Context, Result, bail};
use iroh::{
    Endpoint, EndpointId, PublicKey,
    endpoint::{Connection, ConnectionError, VarInt},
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
    sync::{mpsc, oneshot, watch},
    task::JoinHandle,
};

pub const ALPN: &[u8] = b"lumora/video/1";

const MAGIC: &[u8; 4] = b"LMV1";
const HDR_LEN: usize = 30;
const MAX_PACKET: usize = 32 * 1024 * 1024;

const CLOSE_NORMAL: u32 = 0;
const CLOSE_ENDED: u32 = 1;
const CLOSE_REJECTED: u32 = 2;

/// Per-viewer queue between fan-out and sender task.
const VIEWER_QUEUE: usize = 4;
/// Minimum / maximum number of un-acked frames before deltas are dropped.
const INFLIGHT_BASE: usize = 6;
/// Minimum spacing between keyframe requests from one viewer's sender.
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

struct ViewerSlot {
    session: u64,
    tx: mpsc::Sender<Arc<EncodedPacket>>,
    overflow: Arc<AtomicBool>,
    conn: Connection,
}

struct WatchHandle {
    session: u64,
    stop: oneshot::Sender<Option<String>>,
    task: JoinHandle<()>,
}

/// Everything video related that lives for the whole node lifetime.
pub struct Hub {
    endpoint: Endpoint,
    events: mpsc::UnboundedSender<NetEvent>,
    incoming: mpsc::Sender<(PeerId, EncodedPacket)>,
    audio_in: mpsc::Sender<(PeerId, AudioPacket)>,
    key_tx: mpsc::Sender<()>,
    allowed: Mutex<Allowed>,
    streaming: AtomicBool,
    viewers: Mutex<HashMap<EndpointId, ViewerSlot>>,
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

impl Hub {
    pub fn new(
        endpoint: Endpoint,
        events: mpsc::UnboundedSender<NetEvent>,
        incoming: mpsc::Sender<(PeerId, EncodedPacket)>,
        audio_in: mpsc::Sender<(PeerId, AudioPacket)>,
        key_tx: mpsc::Sender<()>,
    ) -> Arc<Self> {
        Arc::new(Self {
            endpoint,
            events,
            incoming,
            audio_in,
            key_tx,
            allowed: Mutex::new(Allowed::default()),
            streaming: AtomicBool::new(false),
            viewers: Mutex::new(HashMap::new()),
            watching: Mutex::new(HashMap::new()),
            session_ctr: AtomicU64::new(1),
        })
    }

    /// Spawns the task that fans packets from the encoder out to every viewer queue.
    pub fn spawn_fanout(self: &Arc<Self>, mut rx: mpsc::Receiver<Arc<EncodedPacket>>) {
        let hub = self.clone();
        tokio::spawn(async move {
            while let Some(pkt) = rx.recv().await {
                let mut need_key = false;
                {
                    let viewers = lock(&hub.viewers);
                    for v in viewers.values() {
                        if let Err(mpsc::error::TrySendError::Full(_)) = v.tx.try_send(pkt.clone())
                        {
                            v.overflow.store(true, Ordering::Relaxed);
                            need_key = true;
                        }
                    }
                }
                if need_key {
                    let _ = hub.key_tx.try_send(());
                }
            }
        });
    }

    /// Streamer: sends stream audio to all current viewers as datagrams on their video
    /// connection (not subject to keyframe gating).
    pub fn send_stream_audio(&self, pkt: &AudioPacket) {
        if !self.streaming.load(Ordering::Relaxed) {
            return;
        }
        let bytes = crate::voice::encode_audio(pkt);
        for v in lock(&self.viewers).values() {
            crate::voice::send_bytes(&v.conn, bytes.clone(), false);
        }
    }

    /// Room membership used to reject strangers.
    pub fn set_allowed(&self, topic: Option<TopicId>, peers: HashSet<PublicKey>) {
        let mut a = lock(&self.allowed);
        a.topic = topic;
        a.peers = peers;
    }

    // ---------------- streamer side ----------------

    pub fn start_stream(&self) {
        self.streaming.store(true, Ordering::Relaxed);
    }

    /// Stops streaming and closes every viewer connection.
    pub fn stop_stream(&self) {
        if !self.streaming.swap(false, Ordering::Relaxed) {
            return;
        }
        let slots: Vec<_> = lock(&self.viewers).drain().map(|(_, v)| v).collect();
        if !slots.is_empty() {
            let _ = self.events.send(NetEvent::ViewerCount(0));
        }
        for s in slots {
            s.conn.close(VarInt::from_u32(CLOSE_ENDED), b"stream ended");
        }
    }

    async fn serve(self: &Arc<Self>, conn: Connection) -> Result<()> {
        let remote = conn.remote_id();
        let (mut ctl_tx, mut ctl_rx) = tokio::time::timeout(HANDSHAKE_TIMEOUT, conn.accept_bi())
            .await
            .context("no control stream")??;
        let mut hello = [0u8; 36];
        tokio::time::timeout(HANDSHAKE_TIMEOUT, ctl_rx.read_exact(&mut hello))
            .await
            .context("hello timeout")??;
        if &hello[..4] != MAGIC {
            conn.close(VarInt::from_u32(CLOSE_REJECTED), b"bad hello");
            bail!("bad hello");
        }
        let mut topic = [0u8; 32];
        topic.copy_from_slice(&hello[4..]);
        let topic = TopicId::from_bytes(topic);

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
        if !authorized || !self.streaming.load(Ordering::Relaxed) {
            conn.close(VarInt::from_u32(CLOSE_REJECTED), b"rejected");
            bail!("viewer {} rejected (authorized={authorized})", remote.fmt_short());
        }
        ctl_tx.write_all(&[0]).await?;
        log_path("streamer", &conn);

        let session = self.session_ctr.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel(VIEWER_QUEUE);
        let overflow = Arc::new(AtomicBool::new(false));
        let old = {
            let mut v = lock(&self.viewers);
            let old = v.insert(
                remote,
                ViewerSlot { session, tx, overflow: overflow.clone(), conn: conn.clone() },
            );
            let n = v.len() as u32;
            let _ = self.events.send(NetEvent::ViewerCount(n));
            old
        };
        if let Some(old) = old {
            old.conn.close(VarInt::from_u32(CLOSE_NORMAL), b"replaced");
        }
        let _ = self.key_tx.try_send(());

        let sender = tokio::spawn(viewer_send_loop(conn.clone(), rx, overflow, self.key_tx.clone()));

        // Control loop: keyframe requests until the viewer goes away.
        let mut b = [0u8; 1];
        loop {
            tokio::select! {
                r = ctl_rx.read_exact(&mut b) => match r {
                    Ok(()) => { let _ = self.key_tx.try_send(()); }
                    Err(_) => break,
                },
                _ = conn.closed() => break,
            }
        }
        sender.abort();
        {
            let mut v = lock(&self.viewers);
            if v.get(&remote).is_some_and(|s| s.session == session) {
                v.remove(&remote);
                if self.streaming.load(Ordering::Relaxed) {
                    let _ = self.events.send(NetEvent::ViewerCount(v.len() as u32));
                }
            }
        }
        conn.close(VarInt::from_u32(CLOSE_NORMAL), b"bye");
        Ok(())
    }

    // ---------------- viewer side ----------------

    pub fn watch(self: &Arc<Self>, peer: PublicKey, topic: TopicId) {
        let mut w = lock(&self.watching);
        if w.get(&peer).is_some_and(|h| !h.task.is_finished()) {
            return;
        }
        let session = self.session_ctr.fetch_add(1, Ordering::Relaxed);
        let (stop_tx, stop_rx) = oneshot::channel();
        let hub = self.clone();
        let task = tokio::spawn(async move {
            let reason = hub.run_viewer(peer, topic, stop_rx).await;
            let _ = hub
                .events
                .send(NetEvent::StoppedWatching { peer: PeerId(peer.to_string()), reason });
            let mut w = lock(&hub.watching);
            if w.get(&peer).is_some_and(|h| h.session == session) {
                w.remove(&peer);
            }
        });
        w.insert(peer, WatchHandle { session, stop: stop_tx, task });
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

    /// Returns the reason the watch ended (None = we asked for it).
    async fn run_viewer(
        &self,
        peer: PublicKey,
        topic: TopicId,
        mut stop: oneshot::Receiver<Option<String>>,
    ) -> Option<String> {
        macro_rules! or_stop {
            ($fut:expr, $msg:expr) => {
                tokio::select! {
                    r = $fut => match r {
                        Ok(v) => v,
                        Err(e) => { tracing::warn!("watch {}: {e:#}", peer.fmt_short()); return Some($msg.to_string()); }
                    },
                    s = &mut stop => return s.unwrap_or(None),
                }
            };
        }
        let conn = or_stop!(
            async {
                tokio::time::timeout(CONNECT_TIMEOUT, self.endpoint.connect(peer, ALPN))
                    .await
                    .context("connect timeout")?
                    .map_err(anyhow::Error::from)
            },
            "Yayıncıya bağlanılamadı"
        );
        let (mut ctl_tx, mut ctl_rx) = or_stop!(
            async {
                let (mut tx, mut rx) = conn.open_bi().await?;
                let mut hello = Vec::with_capacity(36);
                hello.extend_from_slice(MAGIC);
                hello.extend_from_slice(topic.as_bytes());
                tx.write_all(&hello).await?;
                let mut ack = [0u8; 1];
                tokio::time::timeout(HANDSHAKE_TIMEOUT, rx.read_exact(&mut ack))
                    .await
                    .context("handshake timeout")??;
                anyhow::Ok((tx, rx))
            },
            "Yayın başlatılamadı"
        );
        log_path("viewer", &conn);
        let _ = self.events.send(NetEvent::Watching { peer: PeerId(peer.to_string()) });

        let reason = self.view_loop(&conn, peer, &mut ctl_tx, &mut ctl_rx, &mut stop).await;
        conn.close(VarInt::from_u32(CLOSE_NORMAL), b"bye");
        reason
    }

    async fn view_loop(
        &self,
        conn: &Connection,
        peer: PublicKey,
        ctl_tx: &mut iroh::endpoint::SendStream,
        ctl_rx: &mut iroh::endpoint::RecvStream,
        stop: &mut oneshot::Receiver<Option<String>>,
    ) -> Option<String> {
        let pid = PeerId(peer.to_string());
        let (rd_tx, mut rd_rx) = mpsc::channel::<(u64, EncodedPacket)>(64);
        let mut re = Reassembler::new();
        let mut key_req = KeyRequester::new();
        let mut tick = tokio::time::interval(Duration::from_millis(20));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut ctl_buf = [0u8; 1];
        loop {
            tokio::select! {
                s = &mut *stop => return s.unwrap_or(None),
                err = conn.closed() => return Some(close_reason(&err)),
                // The streamer never writes on the control stream after the ack; a read
                // result here means it finished/reset it, i.e. it is going away.
                _ = ctl_rx.read_exact(&mut ctl_buf) => return Some("Yayın sona erdi".into()),
                st = conn.accept_uni() => {
                    let Ok(mut rs) = st else { continue };
                    let tx = rd_tx.clone();
                    tokio::spawn(async move {
                        if let Ok(item) = read_frame(&mut rs).await {
                            let _ = tx.send(item).await;
                        }
                    });
                }
                Some((seq, pkt)) = rd_rx.recv() => {
                    re.push(seq, pkt);
                }
                d = conn.read_datagram() => {
                    if let Ok(b) = d
                        && let Some(p) = crate::voice::decode_audio(&b)
                        && p.kind == AudioKind::Stream
                    {
                        let _ = self.audio_in.try_send((pid.clone(), p));
                    }
                }
                _ = tick.tick() => {}
            }
            // Deliver whatever is deliverable, handle gaps / full consumer.
            match re.advance(&self.incoming, &pid) {
                Advance::ConsumerGone => return Some("Alıcı kapandı".into()),
                Advance::Ok { delivered_key } => {
                    if delivered_key {
                        key_req.on_keyframe();
                    }
                }
            }
            if (re.check_gap() || (re.waiting_key && key_req.due())) && key_req.fire() {
                let _ = ctl_tx.write_all(&[1]).await;
            }
        }
    }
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

fn encode_header(seq: u64, p: &EncodedPacket) -> [u8; HDR_LEN] {
    let mut h = [0u8; HDR_LEN];
    h[0..8].copy_from_slice(&seq.to_le_bytes());
    h[8..16].copy_from_slice(&p.pts_us.to_le_bytes());
    h[16] = p.keyframe as u8;
    h[17] = codec_to_u8(p.codec);
    h[18..22].copy_from_slice(&p.width.to_le_bytes());
    h[22..26].copy_from_slice(&p.height.to_le_bytes());
    h[26..30].copy_from_slice(&(p.data.len() as u32).to_le_bytes());
    h
}

async fn read_frame(rs: &mut iroh::endpoint::RecvStream) -> Result<(u64, EncodedPacket)> {
    let mut h = [0u8; HDR_LEN];
    rs.read_exact(&mut h).await?;
    let u64_at = |i: usize| u64::from_le_bytes(h[i..i + 8].try_into().unwrap());
    let u32_at = |i: usize| u32::from_le_bytes(h[i..i + 4].try_into().unwrap());
    let len = u32_at(26) as usize;
    if len > MAX_PACKET {
        bail!("packet too large");
    }
    let codec = codec_from_u8(h[17]).context("unknown codec")?;
    let mut data = vec![0u8; len];
    rs.read_exact(&mut data).await?;
    Ok((
        u64_at(0),
        EncodedPacket {
            codec,
            data,
            pts_us: u64_at(8),
            keyframe: h[16] & 1 != 0,
            width: u32_at(18),
            height: u32_at(22),
        },
    ))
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
    mut rx: mpsc::Receiver<Arc<EncodedPacket>>,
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
        if pkt.keyframe {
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
    pkt: &EncodedPacket,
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
        s.write_all(&pkt.data).await?;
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
    buf: BTreeMap<u64, EncodedPacket>,
    waiting_key: bool,
    gap_since: Option<Instant>,
}

impl Reassembler {
    fn new() -> Self {
        Self { next: 0, buf: BTreeMap::new(), waiting_key: true, gap_since: None }
    }

    fn push(&mut self, seq: u64, pkt: EncodedPacket) {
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
    fn advance(&mut self, out: &mpsc::Sender<(PeerId, EncodedPacket)>, pid: &PeerId) -> Advance {
        let mut delivered_key = false;
        loop {
            if self.waiting_key {
                let Some(k) = self.buf.iter().rev().find(|(_, p)| p.keyframe).map(|(s, _)| *s)
                else {
                    break;
                };
                self.buf.retain(|s, _| *s >= k);
                self.next = k;
                self.waiting_key = false;
            }
            if let Some(p) = self.buf.remove(&self.next) {
                let key = p.keyframe;
                match out.try_send((pid.clone(), p)) {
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
                .find(|(s, p)| p.keyframe && **s > self.next)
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
