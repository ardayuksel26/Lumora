//! Room lifecycle and gossip sending: create / join / leave, hello, chat, access lists.

use super::*;

use crate::{ticket::Ticket, wire};
use iroh_gossip::TopicId;
use lumora_proto::NetEvent;
use std::{collections::{HashMap, HashSet}, time::{Duration, Instant}};

impl Node {
    /// Streamer: grants / revokes full control for `to`. Granting needs a live stream and a
    /// room member; revoking always works. The input connection is closed by `sync_allowed`.
    pub(super) async fn respond_full_control(&mut self, to: iroh::PublicKey, granted: bool) {
        let Some(room) = &self.room else { return };
        if granted {
            if self.local_stream.is_none() || !room.peers.contains_key(&to) {
                return;
            }
            self.fc_granted.insert(to);
        } else {
            self.fc_granted.remove(&to);
        }
        self.sync_allowed();
        self.broadcast(wire::Msg::RespondFullControl { to, granted }).await;
    }

    pub(super) async fn create_room(&mut self, name: String) {
        self.leave_room(None).await;
        let topic = TopicId::from_bytes(rand::random());
        // Wait (bounded) for a relay so the ticket is dialable from outside.
        let _ = tokio::time::timeout(Duration::from_secs(5), self.endpoint.online()).await;
        let ticket = Ticket { topic, host: self.endpoint.addr() }.encode();
        match self.gossip.subscribe(topic, vec![]).await {
            Ok(handle) => {
                let (sender, receiver) = handle.split();
                self.room = Some(Room {
                    name,
                    topic,
                    sender,
                    receiver,
                    peers: HashMap::new(),
                    replay: wire::ReplayCache::default(),
                    host: self.me,
                    guard: Default::default(),
                });
                self.emit(NetEvent::RoomJoined { ticket, is_host: true, peers: vec![] });
            }
            Err(e) => {
                tracing::error!("create room: {e}");
                self.err("Oda oluşturulamadı");
            }
        }
    }

    pub(super) async fn join_room(&mut self, ticket_str: String, name: String) {
        let Some(ticket) = Ticket::decode(&ticket_str) else {
            self.err("Geçersiz oda kodu");
            return;
        };
        if ticket.host.id == self.me {
            self.err("Kendi odanıza bu kodla katılamazsınız");
            return;
        }
        self.leave_room(None).await;
        let host_id = ticket.host.id;
        self.lookup.add_endpoint_info(ticket.host.clone());
        let mut handle = match self.gossip.subscribe(ticket.topic, vec![host_id]).await {
            Ok(t) => t,
            Err(e) => {
                tracing::error!("subscribe: {e}");
                self.err("Odaya katılınamadı");
                return;
            }
        };
        match tokio::time::timeout(JOIN_TIMEOUT, handle.joined()).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                tracing::warn!("join failed: {e}");
                self.err("Odaya katılınamadı");
                return;
            }
            Err(_) => {
                self.err("Odaya bağlanılamadı: zaman aşımı (oda kapalı ya da kod yenilenmiş olabilir)");
                return;
            }
        }
        let (sender, receiver) = handle.split();
        let mut peers = HashMap::new();
        peers.insert(host_id, Peer { name: None, last_seen: Instant::now() });
        let topic = ticket.topic;
        let ticket = ticket_str.trim().to_string();
        self.room = Some(Room {
            name,
            topic,
            sender,
            receiver,
            peers,
            replay: wire::ReplayCache::default(),
            host: host_id,
            guard: Default::default(),
        });
        self.emit(NetEvent::RoomJoined { ticket, is_host: false, peers: vec![] });
        self.send_hello().await;
    }

    /// Fire-and-forget broadcast (failures are only logged; used for periodic/background messages
    /// so a flaky link does not spam the UI with errors).
    pub(super) async fn broadcast(&self, msg: wire::Msg) {
        self.broadcast_checked(msg).await;
    }

    /// Broadcasts and returns the sent bytes if the message was handed to gossip.
    pub(super) async fn broadcast_checked(&self, msg: wire::Msg) -> Option<bytes::Bytes> {
        let room = self.room.as_ref()?;
        match wire::encode(&self.secret, &room.topic, &msg) {
            Ok(bytes) => {
                if bytes.len() > GOSSIP_MAX_MESSAGE {
                    tracing::warn!("message too large for gossip ({} bytes), not sent", bytes.len());
                    return None;
                }
                let bytes = bytes::Bytes::from(bytes);
                if let Err(e) = room.sender.broadcast(bytes.clone()).await {
                    tracing::warn!("broadcast failed: {e}");
                    return None;
                }
                Some(bytes)
            }
            Err(e) => {
                tracing::error!("encode failed: {e}");
                None
            }
        }
    }

    pub(super) async fn send_hello(&self) {
        if let Some(room) = &self.room {
            self.broadcast(wire::Msg::Hello {
                name: room.name.clone(),
                stream: self.local_stream.as_ref().map(Into::into),
                voice: self.local_voice,
                seq: self.media_seq,
            })
            .await;
            // Late joiners learn about our camera from the periodic re-announcement.
            if let Some(m) = self.local_camera {
                self.broadcast(wire::Msg::CameraStart {
                    meta: (m.width, m.height, m.fps),
                    seq: self.media_seq,
                })
                .await;
            }
        }
    }

    pub(super) async fn send_chat(&mut self, text: String) {
        if self.room.is_none() {
            self.err("Bir odada değilsiniz");
            return;
        }
        if text.chars().count() > MAX_CHAT_CHARS || text.len() > MAX_CHAT_BYTES {
            self.err("Mesaj çok uzun");
            return;
        }
        // User-initiated: surface a failure to the sender (periodic/background messages only log).
        match self.broadcast_checked(wire::Msg::Chat { text, timestamp_ms: now_ms() }).await {
            Some(bytes) => self.keep_for_latecomers(bytes),
            None => self.err("Mesaj gönderilemedi"),
        }
    }

    pub(super) async fn leave_room(&mut self, reason: Option<String>) {
        if self.room.is_none() {
            return;
        }
        self.broadcast(wire::Msg::Bye).await;
        // Give the Bye a moment to leave before the subscription is dropped.
        tokio::time::sleep(Duration::from_millis(300)).await;
        self.room = None;
        self.reset_room_state();
        self.emit(NetEvent::RoomLeft { reason });
    }

    /// Drops all stream state tied to the room we just left.
    pub(super) fn reset_room_state(&mut self) {
        self.deliveries.detach_room();
        self.local_stream = None;
        self.rc_granted.clear();
        self.fc_granted.clear();
        self.fc_access.clear();
        self.input.stop_controlling();
        self.input.set_state(None, HashSet::new(), HashSet::new(), false);
        self.remote_streams.clear();
        self.remote_voice.clear();
        self.voice.set_room(None, HashMap::new());
        self.hub.stop_stream();
        self.hub.stop_all_watching(None);
        self.hub.set_allowed(None, HashSet::new());
        self.local_camera = None;
        self.remote_cameras.clear();
        self.wanted_cameras.clear();
        self.cam_hub.stop_stream();
        self.cam_hub.stop_all_watching(None);
        self.cam_hub.set_allowed(None, HashSet::new());
    }

    /// Publishes room membership to the video layer (who may connect).
    pub(super) fn sync_allowed(&self) {
        *self.ctl_host.lock().unwrap_or_else(|e| e.into_inner()) = self.room.as_ref().map(|r| r.host);
        match &self.room {
            Some(r) => {
                self.hub.set_allowed(Some(r.topic), r.peers.keys().copied().collect());
                self.cam_hub.set_allowed(Some(r.topic), r.peers.keys().copied().collect());
                self.hub.evict(r.guard.banned());
                self.cam_hub.evict(r.guard.banned());
                let members = r
                    .peers
                    .iter()
                    .map(|(k, p)| {
                        let deaf = self.remote_voice.get(k).is_some_and(|v| v.1);
                        (*k, (p.name.is_some(), deaf))
                    })
                    .collect();
                self.voice.set_room(Some(r.topic), members);
                self.input.set_state(
                    Some(r.topic),
                    r.peers.keys().copied().collect(),
                    self.fc_granted.clone(),
                    self.local_stream.is_some(),
                );
            }
            None => {
                self.hub.set_allowed(None, HashSet::new());
                self.cam_hub.set_allowed(None, HashSet::new());
                self.voice.set_room(None, HashMap::new());
                self.input.set_state(None, HashSet::new(), HashSet::new(), false);
            }
        }
    }
}
