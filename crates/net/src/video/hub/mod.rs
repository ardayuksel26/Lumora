//! The [`Hub`]: serving viewers (streamer / relay side) and watching streams (viewer side).

use super::*;

use anyhow::{Context, Result, bail};
use iroh::{Endpoint, PublicKey, endpoint::{Connection, ConnectionError, RecvStream, SendStream, VarInt}};
use iroh_gossip::TopicId;
use lumora_proto::{AudioKind, AudioPacket, EncodedPacket, NetEvent, PeerId};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, atomic::{AtomicBool, AtomicU64, Ordering}};
use std::time::{Duration, Instant};
use tokio::sync::{Semaphore, TryAcquireError, mpsc, oneshot};

mod serve;
mod viewer;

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

    pub(super) fn build(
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

    pub(super) fn fanout_for(&self, streamer: &PublicKey) -> Option<Arc<Fanout>> {
        if *streamer == self.me {
            return self.streaming.load(Ordering::Relaxed).then(|| self.root.clone());
        }
        if self.kind == Kind::Camera {
            return None;
        }
        lock(&self.watching).get(streamer).map(|h| h.fan.clone())
    }

    pub(super) fn member_ids(&self) -> HashSet<[u8; 32]> {
        lock(&self.allowed).peers.iter().map(|p| *p.as_bytes()).collect()
    }

    /// True if `id` is (soon) an allowed room member; waits briefly for gossip ordering.
    pub(super) async fn is_member_soon(&self, id: &PublicKey) -> bool {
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
}
