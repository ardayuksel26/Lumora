//! Endpoint + router setup and the main command/event loop.

use crate::{identity, wire};
use crate::roomctl::{self, CurrentHost, RoomCtlHandler};
use crate::input::{self, InputHandler, InputHub};
use crate::social::{self, Party, Social, SocialInit};
use crate::video::{self, Hub, HubHandler};
use crate::voice::{self, VoiceHandler, VoiceHub};
use iroh::{Endpoint, SecretKey, address_lookup::memory::MemoryLookup, endpoint::presets, protocol::Router};
use iroh_gossip::{ALPN as GOSSIP_ALPN, Gossip, GossipReceiver, GossipSender, TopicId};
use lumora_proto::{
    AudioKind, AudioPacket, EncodedPacket, NetCommand, NetEvent, PeerId, PeerInfo, RemoteAction, StreamMeta,
};
use lumora_proto::CameraMeta;
use n0_future::StreamExt;
use std::{collections::{HashMap, HashSet}, sync::Arc, time::{Duration, Instant, SystemTime, UNIX_EPOCH}};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};

mod gossip;
mod media;
mod moderation;
mod room;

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
    /// The room creator (ourselves when we host); the only one who may move or kick.
    host: iroh::PublicKey,
    /// Ban list, move bookkeeping and clock-skew detection.
    guard: moderation::Guard,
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
    /// Read by the room control handler: who may talk to us on `roomctl::ALPN`.
    ctl_host: CurrentHost,
    /// Host: room moves, kick notices and ban lists in flight.
    deliveries: moderation::Deliveries,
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

const INVITE_BANNED: &str = "Bu kişi bu odadan çıkarıldı, davet edilemez";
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
    let ctl_host = CurrentHost::default();
    let (ctl_tx, mut ctl_rx) = mpsc::channel(8);
    let router = Router::builder(endpoint.clone())
        .accept(roomctl::ALPN, RoomCtlHandler { host: ctl_host.clone(), requests: ctl_tx })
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
        ctl_host,
        deliveries: Default::default(),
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
            Some(req) = ctl_rx.recv() => {
                let ok = node.handle_ctl(req.from, req.msg).await;
                let _ = req.reply.send(ok);
                node.sync_allowed();
            }
            _ = tick.tick() => {
                node.reap_deliveries();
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
    node.deliveries.finish(Duration::from_secs(2)).await;
    node.social.shutdown().await;
    if let Err(e) = router.shutdown().await {
        tracing::warn!("router shutdown: {e}");
    }
    tracing::info!("network thread stopped");
}

impl Node {
    fn emit(&self, ev: NetEvent) {
        match &ev {
            // Invites and calls must hand out the current code.
            NetEvent::RoomJoined { ticket, .. } | NetEvent::RoomMoved { ticket, .. } => {
                self.social.set_room(Some(ticket.clone()))
            }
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
            // Never hand the room code to somebody who was removed from this room.
            NetCommand::InviteToRoom { to } if self.is_banned_id(&to) => self.err(INVITE_BANNED),
            NetCommand::CallFriend { to } if self.is_banned_id(&to) => {
                self.emit(NetEvent::CallFailed { to, reason: INVITE_BANNED.into() });
            }
            c @ (NetCommand::SetProfileName { .. }
            | NetCommand::SetProfileAvatar { .. }
            | NetCommand::SendFriendRequest { .. }
            | NetCommand::AcceptFriend { .. }
            | NetCommand::RejectFriend { .. }
            | NetCommand::RemoveFriend { .. }
            | NetCommand::SetFriendNickname { .. }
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
            NetCommand::KickPeer { peer } => self.kick_peer(peer).await,
            NetCommand::RotateRoomCode => self.rotate_code().await,
            NetCommand::StopControlling => self.input.stop_controlling(),
            NetCommand::SetTyping { typing } => {
                if self.room.is_some() {
                    self.broadcast(wire::Msg::Typing { typing }).await;
                }
            }
        }
    }

}
