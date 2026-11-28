//! Endpoint + router setup and the main command/event loop.

use crate::{
    identity,
    ticket::Ticket,
    video::{self, Hub, HubHandler},
    voice::{self, VoiceHandler, VoiceHub},
    wire,
};
use iroh::{
    Endpoint, SecretKey, address_lookup::memory::MemoryLookup, endpoint::presets,
    protocol::Router,
};
use iroh_gossip::{
    ALPN as GOSSIP_ALPN, Event, Gossip, GossipReceiver, GossipSender, TopicId,
};
use lumora_proto::{
    AudioKind, AudioPacket, ChatMessage, EncodedPacket, NetCommand, NetEvent, PeerId, PeerInfo, StreamInfo, StreamMeta,
};
use n0_future::StreamExt;
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};

const HELLO_INTERVAL: Duration = Duration::from_secs(5);
const PEER_TIMEOUT: Duration = Duration::from_secs(15);
const JOIN_TIMEOUT: Duration = Duration::from_secs(25);

type Events = UnboundedSender<NetEvent>;

struct Peer {
    name: Option<String>,
    last_seen: Instant,
}

struct Room {
    name: String,
    topic: TopicId,
    sender: GossipSender,
    receiver: GossipReceiver,
    peers: HashMap<iroh::PublicKey, Peer>,
}

struct Node {
    secret: SecretKey,
    me: iroh::PublicKey,
    gossip: Gossip,
    lookup: MemoryLookup,
    endpoint: Endpoint,
    events: Events,
    room: Option<Room>,
    hub: Arc<Hub>,
    voice: Arc<VoiceHub>,
    /// (muted, deafened)
    local_voice: (bool, bool),
    remote_voice: HashMap<iroh::PublicKey, (bool, bool)>,
    local_stream: Option<StreamMeta>,
    remote_streams: HashMap<iroh::PublicKey, StreamMeta>,
}

/// Channel ends the node needs for the video data plane.
pub struct VideoBackend {
    pub outgoing: mpsc::Receiver<Arc<EncodedPacket>>,
    pub incoming: mpsc::Sender<(PeerId, EncodedPacket)>,
    pub key_tx: mpsc::Sender<()>,
    pub audio_out: mpsc::Receiver<AudioPacket>,
    pub audio_in: mpsc::Sender<(PeerId, AudioPacket)>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn pid(k: &iroh::PublicKey) -> PeerId {
    PeerId(k.to_string())
}

pub async fn run(mut cmds: UnboundedReceiver<NetCommand>, events: Events, ephemeral: bool, backend: VideoBackend) {
    let secret = if ephemeral {
        SecretKey::generate()
    } else {
        identity::load_or_create()
    };
    let lookup = MemoryLookup::new();
    let endpoint = match Endpoint::builder(presets::N0)
        .secret_key(secret.clone())
        .address_lookup(lookup.clone())
        .bind()
        .await
    {
        Ok(e) => e,
        Err(e) => {
            tracing::error!("endpoint bind failed: {e}");
            let _ = events.send(NetEvent::Error(format!("Ağ başlatılamadı: {e}")));
            return;
        }
    };
    let gossip = Gossip::builder().spawn(endpoint.clone());
    let hub = Hub::new(
        endpoint.clone(),
        events.clone(),
        backend.incoming,
        backend.audio_in.clone(),
        backend.key_tx,
    );
    hub.spawn_fanout(backend.outgoing);
    let voice = VoiceHub::new(endpoint.clone(), backend.audio_in);
    {
        let (hub, voice) = (hub.clone(), voice.clone());
        let mut rx = backend.audio_out;
        tokio::spawn(async move {
            while let Some(pkt) = rx.recv().await {
                match pkt.kind {
                    AudioKind::Voice => voice.send_voice(&pkt),
                    AudioKind::Stream => hub.send_stream_audio(&pkt),
                }
            }
        });
    }
    let router = Router::builder(endpoint.clone())
        .accept(GOSSIP_ALPN, gossip.clone())
        .accept(video::ALPN, HubHandler(hub.clone()))
        .accept(voice::ALPN, VoiceHandler(voice.clone()))
        .spawn();

    let me = endpoint.id();
    tracing::info!("network ready, id {me}");
    let _ = events.send(NetEvent::Ready {
        me: PeerInfo { id: pid(&me), name: String::new() },
    });

    let mut node = Node {
        secret,
        me,
        gossip,
        lookup,
        endpoint,
        events,
        room: None,
        hub,
        voice,
        local_voice: (false, false),
        remote_voice: HashMap::new(),
        local_stream: None,
        remote_streams: HashMap::new(),
    };
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    let mut last_hello = Instant::now();

    loop {
        tokio::select! {
            cmd = cmds.recv() => match cmd {
                Some(c) => { node.handle_command(c).await; node.sync_allowed(); }
                None => break,
            },
            ev = async {
                match node.room.as_mut() {
                    Some(r) => r.receiver.next().await,
                    None => std::future::pending().await,
                }
            } => { node.handle_gossip(ev).await; node.sync_allowed(); }
            _ = tick.tick() => {
                node.expire_peers();
                node.sync_allowed();
                if last_hello.elapsed() >= HELLO_INTERVAL {
                    last_hello = Instant::now();
                    node.send_hello().await;
                }
            }
        }
    }

    node.leave_room(None).await;
    if let Err(e) = router.shutdown().await {
        tracing::warn!("router shutdown: {e}");
    }
    tracing::info!("network thread stopped");
}

impl Node {
    fn emit(&self, ev: NetEvent) {
        let _ = self.events.send(ev);
    }

    fn err(&self, msg: impl Into<String>) {
        self.emit(NetEvent::Error(msg.into()));
    }

    async fn handle_command(&mut self, cmd: NetCommand) {
        match cmd {
            NetCommand::CreateRoom { display_name } => self.create_room(display_name).await,
            NetCommand::JoinRoom { ticket, display_name } => {
                self.join_room(ticket, display_name).await
            }
            NetCommand::SendChat { text } => self.send_chat(text).await,
            NetCommand::LeaveRoom => self.leave_room(None).await,
            NetCommand::StartStream { info } => self.start_stream(info).await,
            NetCommand::StopStream => self.stop_stream().await,
            NetCommand::Watch { peer } => self.watch(peer),
            NetCommand::StopWatching { peer } => {
                if let Ok(k) = peer.0.parse::<iroh::PublicKey>() {
                    self.hub.stop_watching(&k, None);
                }
            }
            NetCommand::SetVoiceState { muted, deafened } => {
                self.local_voice = (muted, deafened);
                if self.room.is_some() {
                    self.broadcast(wire::Msg::Voice { muted, deafened, nonce: wire::nonce() })
                        .await;
                }
            }
            // Phase 4 (camera, friends, watch-party extras): not implemented yet.
            NetCommand::StartCamera { .. }
            | NetCommand::StopCamera
            | NetCommand::WatchCamera { .. }
            | NetCommand::StopWatchingCamera { .. }
            | NetCommand::SetProfileName { .. }
            | NetCommand::SendFriendRequest { .. }
            | NetCommand::AcceptFriend { .. }
            | NetCommand::RejectFriend { .. }
            | NetCommand::RemoveFriend { .. }
            | NetCommand::SendDirectMessage { .. }
            | NetCommand::LoadConversation { .. }
            | NetCommand::InviteToRoom { .. }
            | NetCommand::SendReaction { .. }
            | NetCommand::SendPointer { .. }
            | NetCommand::StartCountdown { .. }
            | NetCommand::RemoteControl { .. } => {}
            NetCommand::SetTyping { typing } => {
                if self.room.is_some() {
                    self.broadcast(wire::Msg::Typing { typing, nonce: wire::nonce() }).await;
                }
            }
        }
    }

    async fn create_room(&mut self, name: String) {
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
                });
                self.emit(NetEvent::RoomJoined { ticket, is_host: true, peers: vec![] });
            }
            Err(e) => {
                tracing::error!("create room: {e}");
                self.err("Oda oluşturulamadı");
            }
        }
    }

    async fn join_room(&mut self, ticket_str: String, name: String) {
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
                self.err("Odaya bağlanılamadı: zaman aşımı (oda kapalı olabilir)");
                return;
            }
        }
        let (sender, receiver) = handle.split();
        let mut peers = HashMap::new();
        peers.insert(host_id, Peer { name: None, last_seen: Instant::now() });
        let topic = ticket.topic;
        let ticket = ticket_str.trim().to_string();
        self.room = Some(Room { name, topic, sender, receiver, peers });
        self.emit(NetEvent::RoomJoined { ticket, is_host: false, peers: vec![] });
        self.send_hello().await;
    }

    async fn broadcast(&self, msg: wire::Msg) {
        let Some(room) = &self.room else { return };
        match wire::encode(&self.secret, &msg) {
            Ok(bytes) => {
                if let Err(e) = room.sender.broadcast(bytes.into()).await {
                    tracing::warn!("broadcast failed: {e}");
                }
            }
            Err(e) => tracing::error!("encode failed: {e}"),
        }
    }

    async fn send_hello(&self) {
        if let Some(room) = &self.room {
            self.broadcast(wire::Msg::Hello {
                name: room.name.clone(),
                stream: self.local_stream.as_ref().map(Into::into),
                voice: self.local_voice,
                nonce: wire::nonce(),
            })
            .await;
        }
    }

    async fn send_chat(&self, text: String) {
        if self.room.is_none() {
            self.err("Bir odada değilsiniz");
            return;
        }
        self.broadcast(wire::Msg::Chat {
            text,
            timestamp_ms: now_ms(),
            nonce: wire::nonce(),
        })
        .await;
    }

    async fn leave_room(&mut self, reason: Option<String>) {
        if self.room.is_none() {
            return;
        }
        self.broadcast(wire::Msg::Bye { nonce: wire::nonce() }).await;
        // Give the Bye a moment to leave before the subscription is dropped.
        tokio::time::sleep(Duration::from_millis(300)).await;
        self.room = None;
        self.reset_room_state();
        self.emit(NetEvent::RoomLeft { reason });
    }

    /// Drops all stream state tied to the room we just left.
    fn reset_room_state(&mut self) {
        self.local_stream = None;
        self.remote_streams.clear();
        self.remote_voice.clear();
        self.voice.set_room(None, HashMap::new());
        self.hub.stop_stream();
        self.hub.stop_all_watching(None);
        self.hub.set_allowed(None, HashSet::new());
    }

    /// Publishes room membership to the video layer (who may connect).
    fn sync_allowed(&self) {
        match &self.room {
            Some(r) => {
                self.hub.set_allowed(Some(r.topic), r.peers.keys().copied().collect());
                let members = r
                    .peers
                    .iter()
                    .map(|(k, p)| {
                        let deaf = self.remote_voice.get(k).is_some_and(|v| v.1);
                        (*k, (p.name.is_some(), deaf))
                    })
                    .collect();
                self.voice.set_room(Some(r.topic), members);
            }
            None => {
                self.hub.set_allowed(None, HashSet::new());
                self.voice.set_room(None, HashMap::new());
            }
        }
    }

    async fn start_stream(&mut self, info: StreamMeta) {
        if self.room.is_none() {
            self.err("Bir odada değilsiniz");
            return;
        }
        self.local_stream = Some(info.clone());
        self.hub.start_stream();
        self.broadcast(wire::Msg::StreamStart { meta: (&info).into(), nonce: wire::nonce() }).await;
    }

    async fn stop_stream(&mut self) {
        if self.local_stream.take().is_none() {
            return;
        }
        self.hub.stop_stream();
        self.broadcast(wire::Msg::StreamStop { nonce: wire::nonce() }).await;
    }

    fn watch(&mut self, peer: PeerId) {
        let Some(room) = &self.room else {
            self.err("Bir odada değilsiniz");
            return;
        };
        let key = match peer.0.parse::<iroh::PublicKey>() {
            Ok(k) if k != self.me => k,
            _ => {
                self.err("Geçersiz yayıncı");
                return;
            }
        };
        if !self.remote_streams.contains_key(&key) {
            self.err("Yayın bulunamadı");
            return;
        }
        self.hub.watch(key, room.topic);
    }

    /// Records a peer's voice state; emits an event only on change.
    fn note_voice(&mut self, from: iroh::PublicKey, state: (bool, bool)) {
        let old = self.remote_voice.insert(from, state).unwrap_or((false, false));
        if old != state {
            self.emit(NetEvent::VoiceState { peer: pid(&from), muted: state.0, deafened: state.1 });
        }
    }

    /// Records a peer's announced stream state; emits events only on change.
    fn note_stream(&mut self, from: iroh::PublicKey, meta: Option<StreamMeta>) {
        match (meta, self.remote_streams.get(&from)) {
            (Some(m), old) if old != Some(&m) => {
                self.remote_streams.insert(from, m.clone());
                self.emit(NetEvent::StreamAvailable(StreamInfo { peer: pid(&from), meta: m }));
            }
            (None, Some(_)) => self.stream_gone(from),
            _ => {}
        }
    }

    fn stream_gone(&mut self, from: iroh::PublicKey) {
        if self.remote_streams.remove(&from).is_some() {
            self.emit(NetEvent::StreamEnded(pid(&from)));
            self.hub.stop_watching(&from, Some("Yayın sona erdi".into()));
        }
    }

    fn expire_peers(&mut self) {
        let Some(room) = &mut self.room else { return };
        let dead: Vec<_> = room
            .peers
            .iter()
            .filter(|(_, p)| p.last_seen.elapsed() > PEER_TIMEOUT)
            .map(|(k, _)| *k)
            .collect();
        for k in dead {
            self.peer_gone(&k);
        }
    }

    fn peer_gone(&mut self, key: &iroh::PublicKey) {
        self.stream_gone(*key);
        self.remote_voice.remove(key);
        if let Some(room) = &mut self.room
            && let Some(p) = room.peers.remove(key)
            && p.name.is_some()
        {
            let _ = self.events.send(NetEvent::PeerLeft(pid(key)));
        }
    }

    async fn handle_gossip(&mut self, ev: Option<Result<Event, iroh_gossip::Error>>) {
        match ev {
            None | Some(Err(_)) => {
                tracing::warn!("gossip subscription closed");
                self.room = None;
                self.reset_room_state();
                self.emit(NetEvent::RoomLeft { reason: Some("Oda bağlantısı koptu".into()) });
            }
            Some(Ok(Event::NeighborUp(id))) => {
                if id != self.me {
                    if let Some(room) = &mut self.room {
                        room.peers
                            .entry(id)
                            .or_insert(Peer { name: None, last_seen: Instant::now() });
                    }
                    self.send_hello().await;
                }
            }
            Some(Ok(Event::NeighborDown(id))) => self.peer_gone(&id),
            Some(Ok(Event::Lagged)) => tracing::warn!("gossip receiver lagged"),
            Some(Ok(Event::Received(m))) => {
                let Some((from, msg)) = wire::decode(&m.content) else {
                    tracing::debug!("dropping undecodable/unsigned message");
                    return;
                };
                if from == self.me {
                    return;
                }
                self.handle_msg(from, msg).await;
            }
            Some(Ok(_)) => {}
        }
    }

    async fn handle_msg(&mut self, from: iroh::PublicKey, msg: wire::Msg) {
        if matches!(msg, wire::Msg::Bye { .. }) {
            self.peer_gone(&from);
            return;
        }
        let Some(room) = &mut self.room else { return };
        let entry = room
            .peers
            .entry(from)
            .or_insert(Peer { name: None, last_seen: Instant::now() });
        entry.last_seen = Instant::now();
        match msg {
            wire::Msg::Hello { name, stream, voice, .. } => {
                let first = entry.name.is_none();
                entry.name = Some(name.clone());
                if first {
                    let _ = self
                        .events
                        .send(NetEvent::PeerJoined(PeerInfo { id: pid(&from), name }));
                    // They are new to us, so they probably missed our name too.
                    self.send_hello().await;
                }
                self.note_stream(from, stream.map(Into::into));
                self.note_voice(from, voice);
            }
            wire::Msg::Voice { muted, deafened, .. } => self.note_voice(from, (muted, deafened)),
            wire::Msg::Chat { text, timestamp_ms, .. } => {
                let name = entry
                    .name
                    .clone()
                    .unwrap_or_else(|| from.fmt_short().to_string());
                let _ = self.events.send(NetEvent::Chat(ChatMessage {
                    from: PeerInfo { id: pid(&from), name },
                    text,
                    timestamp_ms,
                }));
            }
            wire::Msg::Typing { typing, .. } => {
                let _ = self.events.send(NetEvent::Typing { peer: pid(&from), typing });
            }
            wire::Msg::StreamStart { meta, .. } => self.note_stream(from, Some(meta.into())),
            wire::Msg::StreamStop { .. } => self.note_stream(from, None),
            wire::Msg::Bye { .. } => {}
        }
    }
}
