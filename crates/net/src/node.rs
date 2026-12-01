//! Endpoint + router setup and the main command/event loop.

use crate::{
    identity,
    input::{self, InputHandler, InputHub},
    social::{self, Party, Social, SocialInit},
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
    AudioKind, AudioPacket, ChatMessage, EncodedPacket, NetCommand, NetEvent, PeerId, PeerInfo, RemoteAction, StreamInfo, StreamMeta,
};
use lumora_proto::CameraMeta;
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
    /// Seen `(sender, nonce)` pairs; dropped with the room.
    replay: wire::ReplayCache,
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
    /// Viewers granted remote control on our current stream.
    rc_granted: HashSet<iroh::PublicKey>,
    remote_streams: HashMap<iroh::PublicKey, StreamMeta>,
    /// Our announcement counter (starts at wall-clock µs so restarts never go backwards).
    media_seq: u64,
    /// Highest announcement seq seen per peer; older (reordered) gossip is ignored.
    peer_media_seq: HashMap<iroh::PublicKey, u64>,
    cam_hub: Arc<Hub>,
    local_camera: Option<CameraMeta>,
    remote_cameras: HashMap<iroh::PublicKey, CameraMeta>,
    /// Cameras the UI subscribed to (also before they were announced).
    wanted_cameras: HashSet<iroh::PublicKey>,
    social: Social,
    party: Party,
    input: Arc<InputHub>,
    /// Streamer: viewers granted full control (mouse + keyboard) on our current stream.
    fc_granted: HashSet<iroh::PublicKey>,
    /// Viewer: streamers that granted us full control.
    fc_access: HashSet<iroh::PublicKey>,
    fc_requests: input::RequestLimiter,
}

/// Channel ends the node needs for the video data plane.
pub struct VideoBackend {
    pub outgoing: mpsc::Receiver<Arc<EncodedPacket>>,
    pub incoming: mpsc::Sender<(PeerId, EncodedPacket)>,
    pub key_tx: mpsc::Sender<()>,
    pub audio_out: mpsc::Receiver<AudioPacket>,
    pub audio_in: mpsc::Sender<(PeerId, AudioPacket)>,
    pub camera_outgoing: mpsc::Receiver<Arc<EncodedPacket>>,
    pub camera_incoming: mpsc::Sender<(PeerId, EncodedPacket)>,
    pub camera_key_tx: mpsc::Sender<()>,
    pub input_outgoing: mpsc::Receiver<lumora_proto::InputEvent>,
    pub input_incoming: mpsc::Sender<(PeerId, lumora_proto::InputEvent)>,
}

/// Maximum chat message length (in chars), enforced on send and receive.
const MAX_CHAT_CHARS: usize = 2000;
/// UTF-8 byte cap for chat text. iroh-gossip's DEFAULT_MAX_MESSAGE_SIZE is 4096 bytes for the
/// whole signed envelope (postcard framing + 64-byte signature + sender + nonce + ts ≈ 150 B),
/// and 2000 chars of 3-4 byte UTF-8 would overflow it.
const MAX_CHAT_BYTES: usize = 3000;
/// iroh-gossip `DEFAULT_MAX_MESSAGE_SIZE`; larger broadcasts are rejected by the protocol.
const GOSSIP_MAX_MESSAGE: usize = iroh_gossip::DEFAULT_MAX_MESSAGE_SIZE;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn pid(k: &iroh::PublicKey) -> PeerId {
    PeerId(k.to_string())
}

pub async fn run(mut cmds: UnboundedReceiver<NetCommand>, events: Events, ephemeral: bool, backend: VideoBackend, social_init: SocialInit) {
    let secret = if let Some(bytes) = social_init.secret {
        SecretKey::from_bytes(&bytes)
    } else if ephemeral {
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
    let cam_hub = Hub::new_camera(
        endpoint.clone(),
        events.clone(),
        backend.camera_incoming,
        backend.camera_key_tx,
    );
    cam_hub.spawn_fanout(backend.camera_outgoing);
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
    let input_hub = InputHub::new(endpoint.clone(), backend.input_incoming, events.clone());
    input::spawn_pump(input_hub.clone(), backend.input_outgoing);
    let social = Social::new(endpoint.clone(), lookup.clone(), events.clone(), &social_init);
    let router = Router::builder(endpoint.clone())
        .accept(GOSSIP_ALPN, gossip.clone())
        .accept(video::ALPN, HubHandler(hub.clone()))
        .accept(video::CAMERA_ALPN, HubHandler(cam_hub.clone()))
        .accept(voice::ALPN, VoiceHandler(voice.clone()))
        .accept(social::ALPN, social.handler())
        .accept(input::ALPN, InputHandler(input_hub.clone()))
        .spawn();

    let me = endpoint.id();
    tracing::info!("network ready, id {me}");
    let _ = events.send(NetEvent::Ready {
        me: PeerInfo { id: pid(&me), name: String::new() },
    });
    social.start();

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
        rc_granted: HashSet::new(),
        remote_streams: HashMap::new(),
        media_seq: now_ms() * 1000,
        peer_media_seq: HashMap::new(),
        cam_hub,
        local_camera: None,
        remote_cameras: HashMap::new(),
        wanted_cameras: HashSet::new(),
        social,
        party: Party::new(),
        input: input_hub,
        fc_granted: HashSet::new(),
        fc_access: HashSet::new(),
        fc_requests: input::RequestLimiter::default(),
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
    node.social.shutdown().await;
    if let Err(e) = router.shutdown().await {
        tracing::warn!("router shutdown: {e}");
    }
    tracing::info!("network thread stopped");
}

impl Node {
    fn emit(&self, ev: NetEvent) {
        match &ev {
            NetEvent::RoomJoined { ticket, .. } => self.social.set_room(Some(ticket.clone())),
            NetEvent::RoomLeft { .. } => self.social.set_room(None),
            _ => {}
        }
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
                    self.broadcast(wire::Msg::Voice { muted, deafened })
                        .await;
                }
            }
            // Phase 4 (camera, friends, watch-party extras): not implemented yet.
            NetCommand::StartCamera { meta } => self.start_camera(meta).await,
            NetCommand::StopCamera => self.stop_camera().await,
            NetCommand::WatchCamera { peer } => self.watch_camera(peer),
            NetCommand::StopWatchingCamera { peer } => {
                if let Ok(k) = peer.0.parse::<iroh::PublicKey>() {
                    self.wanted_cameras.remove(&k);
                    self.cam_hub.stop_watching(&k, None);
                }
            }
            c @ (NetCommand::SetProfileName { .. }
            | NetCommand::SetProfileAvatar { .. }
            | NetCommand::SendFriendRequest { .. }
            | NetCommand::AcceptFriend { .. }
            | NetCommand::RejectFriend { .. }
            | NetCommand::RemoveFriend { .. }
            | NetCommand::SendDirectMessage { .. }
            | NetCommand::LoadConversation { .. }
            | NetCommand::InviteToRoom { .. }
            | NetCommand::CallFriend { .. }
            | NetCommand::CancelCall { .. }
            | NetCommand::DeclineCall { .. }) => self.social.command(c),
            NetCommand::SendReaction { emoji } => {
                if !emoji.is_empty() && emoji.len() <= 16 && self.room.is_some() {
                    self.broadcast(wire::Msg::Reaction { emoji }).await;
                }
            }
            NetCommand::SendPointer { stream_of, x, y } => {
                if let Ok(stream_of) = stream_of.0.parse::<iroh::PublicKey>()
                    && self.room.is_some()
                    && x.is_finite()
                    && y.is_finite()
                    && self.pointer_allowed(&stream_of)
                    && self.party.may_send_pointer()
                {
                    let (x, y) = (x.clamp(0.0, 1.0), y.clamp(0.0, 1.0));
                    self.broadcast(wire::Msg::Pointer { stream_of, x, y }).await;
                }
            }
            NetCommand::StartCountdown { seconds } => {
                if self.room.is_some() && (1..=10).contains(&seconds) {
                    self.broadcast(wire::Msg::Countdown { seconds }).await;
                }
            }
            NetCommand::RequestRemoteControl { target } => {
                if let Ok(target) = target.0.parse::<iroh::PublicKey>()
                    && self.room.is_some()
                {
                    self.broadcast(wire::Msg::RequestRemoteControl { target }).await;
                }
            }
            NetCommand::RespondRemoteControl { to, granted } => {
                if let Ok(to) = to.0.parse::<iroh::PublicKey>()
                    && self.room.is_some()
                    && self.local_stream.is_some()
                {
                    if granted {
                        self.rc_granted.insert(to);
                    } else {
                        self.rc_granted.remove(&to);
                    }
                    self.broadcast(wire::Msg::RespondRemoteControl { to, granted }).await;
                }
            }
            NetCommand::RemoteControl { target, action } => {
                if let Ok(target) = target.0.parse::<iroh::PublicKey>()
                    && self.room.is_some()
                {
                    let action = match action {
                        RemoteAction::PlayPause => 0,
                        RemoteAction::SeekBack => 1,
                        RemoteAction::SeekForward => 2,
                    };
                    self.broadcast(wire::Msg::RemoteControl { target, action }).await;
                }
            }
            NetCommand::RequestFullControl { target } => {
                if let Ok(target) = target.0.parse::<iroh::PublicKey>()
                    && self.room.is_some()
                {
                    self.broadcast(wire::Msg::RequestFullControl { target }).await;
                }
            }
            NetCommand::RespondFullControl { to, granted } => {
                if let Ok(to) = to.0.parse::<iroh::PublicKey>() {
                    self.respond_full_control(to, granted).await;
                }
            }
            NetCommand::RevokeAllFullControl => {
                for to in std::mem::take(&mut self.fc_granted) {
                    self.broadcast(wire::Msg::RespondFullControl { to, granted: false }).await;
                }
            }
            NetCommand::StartControlling { target } => {
                let key = target.0.parse::<iroh::PublicKey>().ok();
                match (key, &self.room) {
                    (Some(k), Some(room)) if self.fc_access.contains(&k) && room.peers.contains_key(&k) => {
                        self.input.start_controlling(k, room.topic);
                    }
                    _ => self.err("Tam kontrol izniniz yok"),
                }
            }
            NetCommand::StopControlling => self.input.stop_controlling(),
            NetCommand::SetTyping { typing } => {
                if self.room.is_some() {
                    self.broadcast(wire::Msg::Typing { typing }).await;
                }
            }
        }
    }

    /// Streamer: grants / revokes full control for `to`. Granting needs a live stream and a
    /// room member; revoking always works. The input connection is closed by `sync_allowed`.
    async fn respond_full_control(&mut self, to: iroh::PublicKey, granted: bool) {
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
                    replay: wire::ReplayCache::default(),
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
        self.room = Some(Room { name, topic, sender, receiver, peers, replay: wire::ReplayCache::default() });
        self.emit(NetEvent::RoomJoined { ticket, is_host: false, peers: vec![] });
        self.send_hello().await;
    }

    /// Fire-and-forget broadcast (failures are only logged; used for periodic/background messages
    /// so a flaky link does not spam the UI with errors).
    async fn broadcast(&self, msg: wire::Msg) {
        self.broadcast_checked(msg).await;
    }

    /// Broadcasts and returns whether the message was handed to gossip.
    async fn broadcast_checked(&self, msg: wire::Msg) -> bool {
        let Some(room) = &self.room else { return false };
        match wire::encode(&self.secret, &room.topic, &msg) {
            Ok(bytes) => {
                if bytes.len() > GOSSIP_MAX_MESSAGE {
                    tracing::warn!("message too large for gossip ({} bytes), not sent", bytes.len());
                    return false;
                }
                if let Err(e) = room.sender.broadcast(bytes.into()).await {
                    tracing::warn!("broadcast failed: {e}");
                    return false;
                }
                true
            }
            Err(e) => {
                tracing::error!("encode failed: {e}");
                false
            }
        }
    }

    async fn send_hello(&self) {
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

    async fn send_chat(&self, text: String) {
        if self.room.is_none() {
            self.err("Bir odada değilsiniz");
            return;
        }
        if text.chars().count() > MAX_CHAT_CHARS || text.len() > MAX_CHAT_BYTES {
            self.err("Mesaj çok uzun");
            return;
        }
        // User-initiated: surface a failure to the sender (periodic/background messages only log).
        if !self
            .broadcast_checked(wire::Msg::Chat {
                text,
                timestamp_ms: now_ms(),
            })
            .await
        {
            self.err("Mesaj gönderilemedi");
        }
    }

    async fn leave_room(&mut self, reason: Option<String>) {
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
    fn reset_room_state(&mut self) {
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
    fn sync_allowed(&self) {
        match &self.room {
            Some(r) => {
                self.hub.set_allowed(Some(r.topic), r.peers.keys().copied().collect());
                self.cam_hub.set_allowed(Some(r.topic), r.peers.keys().copied().collect());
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

    async fn start_stream(&mut self, info: StreamMeta) {
        if self.room.is_none() {
            self.err("Bir odada değilsiniz");
            return;
        }
        self.local_stream = Some(info.clone());
        // A new stream never inherits full-control grants of an earlier one.
        self.fc_granted.clear();
        self.sync_allowed();
        self.hub.start_stream();
        self.media_seq += 1;
        self.broadcast(wire::Msg::StreamStart { meta: (&info).into(), seq: self.media_seq })
            .await;
    }

    async fn stop_stream(&mut self) {
        if self.local_stream.take().is_none() {
            return;
        }
        self.hub.stop_stream();
        self.media_seq += 1;
        self.broadcast(wire::Msg::StreamStop { seq: self.media_seq }).await;
        // Best effort: tell granted viewers their access is gone.
        for to in std::mem::take(&mut self.rc_granted) {
            self.broadcast(wire::Msg::RespondRemoteControl { to, granted: false }).await;
        }
        for to in std::mem::take(&mut self.fc_granted) {
            self.broadcast(wire::Msg::RespondFullControl { to, granted: false }).await;
        }
        self.sync_allowed();
    }

    /// False if the stream's currently known meta forbids the laser pointer.
    fn pointer_allowed(&self, stream_of: &iroh::PublicKey) -> bool {
        let meta = if *stream_of == self.me { self.local_stream.as_ref() } else { self.remote_streams.get(stream_of) };
        meta.is_none_or(|m| m.pointer_allowed)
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
    /// True if `seq` is not older than the last stream/camera announcement seen
    /// from `from` (gossip may reorder a periodic Hello behind a StreamStart).
    fn fresh_media(&mut self, from: iroh::PublicKey, seq: u64) -> bool {
        let last = self.peer_media_seq.entry(from).or_insert(0);
        if seq < *last {
            return false;
        }
        *last = seq;
        true
    }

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

    async fn start_camera(&mut self, meta: CameraMeta) {
        if self.room.is_none() {
            self.err("Bir odada değilsiniz");
            return;
        }
        self.local_camera = Some(meta);
        self.cam_hub.start_stream();
        self.media_seq += 1;
        self.broadcast(wire::Msg::CameraStart {
            meta: (meta.width, meta.height, meta.fps),
            seq: self.media_seq,
        })
        .await;
    }

    async fn stop_camera(&mut self) {
        if self.local_camera.take().is_none() {
            return;
        }
        self.cam_hub.stop_stream();
        self.media_seq += 1;
        self.broadcast(wire::Msg::CameraStop { seq: self.media_seq }).await;
    }

    fn watch_camera(&mut self, peer: PeerId) {
        let Ok(key) = peer.0.parse::<iroh::PublicKey>() else { return };
        if key == self.me {
            return;
        }
        self.wanted_cameras.insert(key);
        if self.remote_cameras.contains_key(&key)
            && let Some(room) = &self.room
        {
            self.cam_hub.watch(key, room.topic);
        }
    }

    /// Records a peer's announced camera; emits events only on change.
    fn note_camera(&mut self, from: iroh::PublicKey, meta: Option<CameraMeta>) {
        match (meta, self.remote_cameras.get(&from).copied()) {
            (Some(m), old) if old != Some(m) => {
                self.remote_cameras.insert(from, m);
                self.emit(NetEvent::CameraAvailable { peer: pid(&from), meta: m });
                if self.wanted_cameras.contains(&from)
                    && let Some(room) = &self.room
                {
                    self.cam_hub.watch(from, room.topic);
                }
            }
            (None, Some(_)) => self.camera_gone(from),
            _ => {}
        }
    }

    fn camera_gone(&mut self, from: iroh::PublicKey) {
        if self.remote_cameras.remove(&from).is_some() {
            self.emit(NetEvent::CameraEnded(pid(&from)));
            self.cam_hub.stop_watching(&from, None);
        }
    }

    fn stream_gone(&mut self, from: iroh::PublicKey) {
        if self.remote_streams.remove(&from).is_some() {
            self.emit(NetEvent::StreamEnded(pid(&from)));
            self.hub.stop_watching(&from, Some("Yayın sona erdi".into()));
        }
    }

    fn expire_peers(&mut self) {
        self.party.prune_stale(social::PARTY_STALE_AFTER);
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
        self.rc_granted.remove(key);
        self.fc_granted.remove(key);
        self.fc_access.remove(key);
        self.input.stop_controlling_peer(key);
        self.stream_gone(*key);
        self.camera_gone(*key);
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
                let Some(room) = &mut self.room else { return };
                // Signature is bound to this room's topic; stale/future timestamps are rejected.
                let Some(d) = wire::decode(&room.topic, &m.content) else {
                    tracing::debug!("dropping undecodable/unsigned/stale message");
                    return;
                };
                if d.from == self.me {
                    return;
                }
                // Replay protection: each (sender, nonce) is honoured once (incl. Bye).
                if !room.replay.check_and_insert(&d.from, d.nonce, d.ts_ms, wire::now_ms()) {
                    tracing::debug!("dropping replayed message");
                    return;
                }
                self.handle_msg(d.from, d.msg).await;
            }
            Some(Ok(_)) => {}
        }
    }

    async fn handle_msg(&mut self, from: iroh::PublicKey, msg: wire::Msg) {
        match &msg {
            wire::Msg::Bye => {
                // A rate-limited Bye is simply ignored.
                if self.party.allow_bye(from) {
                    self.peer_gone(&from);
                }
                return;
            }
            wire::Msg::Hello { .. } if !self.party.allow_hello(from) => return,
            _ => {}
        }
        let Some(room) = &mut self.room else { return };
        let entry = room
            .peers
            .entry(from)
            .or_insert(Peer { name: None, last_seen: Instant::now() });
        entry.last_seen = Instant::now();
        match msg {
            wire::Msg::Hello { name, stream, voice, seq, .. } => {
                let first = entry.name.is_none();
                let name = social::clean_name(&name, &from);
                entry.name = Some(name.clone());
                if first {
                    let _ = self
                        .events
                        .send(NetEvent::PeerJoined(PeerInfo { id: pid(&from), name }));
                    // They are new to us, so they probably missed our name too.
                    self.send_hello().await;
                }
                if self.fresh_media(from, seq) {
                    self.note_stream(from, stream.map(Into::into));
                }
                self.note_voice(from, voice);
            }
            wire::Msg::Voice { muted, deafened, .. } => {
                if self.party.allow_voice(from) {
                    self.note_voice(from, (muted, deafened))
                }
            }
            wire::Msg::Chat { text, timestamp_ms, .. } => {
                if text.chars().count() > MAX_CHAT_CHARS || text.len() > MAX_CHAT_BYTES || text.trim().is_empty() || !self.party.allow_chat(from) {
                    return;
                }
                // Only bidi overrides are stripped here: zero-width joiners are needed by emoji sequences.
                let text: String = text.chars().filter(|c| !social::is_bidi_override(*c)).collect();
                let timestamp_ms = timestamp_ms.min(now_ms());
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
                if !self.party.allow_typing(from) {
                    return;
                }
                let _ = self.events.send(NetEvent::Typing { peer: pid(&from), typing });
            }
            wire::Msg::StreamStart { meta, seq, .. } => {
                if self.fresh_media(from, seq) {
                    self.note_stream(from, Some(meta.into()));
                }
            }
            wire::Msg::StreamStop { seq, .. } => {
                if self.fresh_media(from, seq) {
                    self.note_stream(from, None);
                }
            }
            wire::Msg::CameraStart { meta, seq, .. } if self.fresh_media(from, seq) => {
                self.note_camera(from, Some(CameraMeta { width: meta.0, height: meta.1, fps: meta.2 }))
            }
            wire::Msg::CameraStop { seq, .. } if self.fresh_media(from, seq) => self.note_camera(from, None),
            wire::Msg::CameraStart { .. } | wire::Msg::CameraStop { .. } => {}
            wire::Msg::Bye => {}
            wire::Msg::Reaction { emoji, .. } => {
                if !emoji.is_empty() && emoji.len() <= 16 && self.party.allow_reaction(from) {
                    let _ = self.events.send(NetEvent::Reaction { from: pid(&from), emoji });
                }
            }
            wire::Msg::Pointer { stream_of, x, y, .. } => {
                if x.is_finite() && y.is_finite() && self.pointer_allowed(&stream_of) && self.party.allow_pointer(from) {
                    let _ = self.events.send(NetEvent::Pointer {
                        from: pid(&from),
                        stream_of: pid(&stream_of),
                        x: x.clamp(0.0, 1.0),
                        y: y.clamp(0.0, 1.0),
                    });
                }
            }
            wire::Msg::Countdown { seconds, .. } => {
                if (1..=10).contains(&seconds) && self.party.allow_countdown(from) {
                    let _ = self.events.send(NetEvent::Countdown { from: pid(&from), seconds });
                }
            }
            wire::Msg::RemoteControl { target, action, .. } => {
                let allowed = self.local_stream.as_ref().is_some_and(|m| m.remote_control) || (self.local_stream.is_some() && self.rc_granted.contains(&from));
                let action = match action {
                    0 => Some(RemoteAction::PlayPause),
                    1 => Some(RemoteAction::SeekBack),
                    2 => Some(RemoteAction::SeekForward),
                    _ => None,
                };
                if let (true, true, Some(action)) = (target == self.me, allowed, action)
                    && self.party.allow_rc_action(from)
                {
                    let _ = self.events.send(NetEvent::RemoteControlRequested { from: pid(&from), action });
                }
            }
            wire::Msg::RequestRemoteControl { target, .. } => {
                if target == self.me && self.local_stream.is_some() && self.party.allow_rc_request(from) {
                    let _ = self.events.send(NetEvent::RemoteControlAccessRequested { from: pid(&from) });
                }
            }
            wire::Msg::RespondRemoteControl { to, granted, .. } => {
                if to == self.me {
                    let _ = self.events.send(NetEvent::RemoteControlAccess { from: pid(&from), granted });
                }
            }
            wire::Msg::RequestFullControl { target, .. } => {
                // Never auto-granted: the streamer's UI always asks.
                if target == self.me && self.local_stream.is_some() && self.fc_requests.allow(from) {
                    let _ = self.events.send(NetEvent::FullControlRequested { from: pid(&from) });
                }
            }
            wire::Msg::RespondFullControl { to, granted, .. } => {
                if to == self.me {
                    if granted {
                        // Only a streamer can grant control of its screen.
                        if !self.remote_streams.contains_key(&from) {
                            return;
                        }
                        self.fc_access.insert(from);
                    } else {
                        self.fc_access.remove(&from);
                        self.input.stop_controlling_peer(&from);
                    }
                    let _ = self.events.send(NetEvent::FullControlAccess { from: pid(&from), granted });
                }
            }
        }
    }
}
