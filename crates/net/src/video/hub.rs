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

    pub(super) async fn serve(self: &Arc<Self>, conn: Connection) -> Result<()> {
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

    pub(super) async fn attach(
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
    pub(super) async fn run_viewer(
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
    pub(super) async fn view_loop(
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

pub(super) async fn read_report(rx: &mut RecvStream) -> Result<Vec<TreeNode>> {
    let mut n = [0u8; 2];
    rx.read_exact(&mut n).await?;
    let n = (u16::from_le_bytes(n) as usize).min(MAX_REPORT_NODES);
    let mut buf = vec![0u8; n * NODE_LEN];
    rx.read_exact(&mut buf).await?;
    Ok(parse_nodes(&buf))
}

pub(super) fn closed_outcome(e: &ConnectionError) -> Outcome {
    if let ConnectionError::ApplicationClosed(c) = e
        && u64::from(c.error_code) as u32 == CLOSE_ENDED
    {
        return Outcome::Ended("Yayın sona erdi".into());
    }
    Outcome::Lost(close_reason(e))
}
