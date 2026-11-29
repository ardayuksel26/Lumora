//! Shared contract between the UI (`lumora` bin) and the network layer (`lumora-net`).
//! Keep this crate dependency-free. Change it only by agreement: both sides depend on it.

/// Stable identifier of a peer (string form of the iroh node/endpoint id).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PeerId(pub String);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerInfo {
    pub id: PeerId,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMessage {
    pub from: PeerInfo,
    pub text: String,
    /// Unix time in milliseconds, set by the sender.
    pub timestamp_ms: u64,
}

/// Commands sent from the UI to the network layer.
#[derive(Debug, Clone)]
pub enum NetCommand {
    /// Create a new room; the local user becomes the host.
    CreateRoom { display_name: String },
    /// Join an existing room using a room code (ticket string) shared by the host.
    JoinRoom { ticket: String, display_name: String },
    /// Send a chat message to everyone in the current room.
    SendChat { text: String },
    /// Leave the current room (connection to the network stays up).
    LeaveRoom,
    /// Tell the room whether the local user is typing. The UI re-sends `true`
    /// every ~1.5s while typing; receivers expire it after ~3s of silence.
    SetTyping { typing: bool },
    /// Announce that the local user started screen sharing. Encoded packets are
    /// then pushed through the network crate's video channel (not via commands).
    StartStream { info: StreamMeta },
    /// Stop sharing; viewers get `StreamEnded`.
    StopStream,
    /// Start receiving `peer`'s stream.
    Watch { peer: PeerId },
    /// Stop receiving `peer`'s stream.
    StopWatching { peer: PeerId },
    /// Broadcast our voice state (shown as icons to others).
    SetVoiceState { muted: bool, deafened: bool },

    // --- camera -------------------------------------------------------------
    /// Announce our camera; encoded packets go through `VideoIo::camera_outgoing`.
    StartCamera { meta: CameraMeta },
    StopCamera,
    /// Receive / stop receiving `peer`'s camera (UI subscribes to visible tiles).
    WatchCamera { peer: PeerId },
    StopWatchingCamera { peer: PeerId },

    // --- profile & friends (stored locally, exchanged peer-to-peer) ---------
    /// Persistent display name used for friends (rooms still take their own name).
    SetProfileName { name: String },
    /// `code` is the other user's friend code (their `PeerId` string).
    SendFriendRequest { code: String },
    AcceptFriend { id: PeerId },
    RejectFriend { id: PeerId },
    RemoveFriend { id: PeerId },
    SendDirectMessage { to: PeerId, text: String },
    /// Ask for the stored conversation with a friend (answered by `Conversation`).
    LoadConversation { with: PeerId },
    /// Send our current room's ticket to a friend.
    InviteToRoom { to: PeerId },

    // --- watch-party extras (room-wide, via gossip) ------------------------
    /// Floating emoji reaction over the stream for everyone.
    SendReaction { emoji: String },
    /// Laser pointer on `stream_of`'s stream; x/y normalized 0..1 in video space.
    SendPointer { stream_of: PeerId, x: f32, y: f32 },
    /// "3-2-1" countdown shown to everyone in the room.
    StartCountdown { seconds: u8 },
    /// Ask the streamer `target` to press a media key (only honored if their
    /// `StreamMeta::remote_control` is true).
    RemoteControl { target: PeerId, action: RemoteAction },
    /// Viewer asks streamer `target` for remote-control access.
    RequestRemoteControl { target: PeerId },
    /// Streamer grants / revokes remote control for one viewer `to`.
    RespondRemoteControl { to: PeerId, granted: bool },
}

/// Events sent from the network layer to the UI.
#[derive(Debug, Clone)]
pub enum NetEvent {
    /// Network endpoint is up. `me` is the local peer.
    Ready { me: PeerInfo },
    /// Joined or created a room. `ticket` is the shareable room code.
    /// `peers` lists the other peers already known in the room (may be empty).
    RoomJoined { ticket: String, is_host: bool, peers: Vec<PeerInfo> },
    PeerJoined(PeerInfo),
    PeerLeft(PeerId),
    /// A chat message from someone else (own messages are NOT echoed back;
    /// the UI adds them locally when sending).
    Chat(ChatMessage),
    /// A peer started (`true`) or stopped (`false`) typing.
    Typing { peer: PeerId, typing: bool },
    /// Left the room (requested or because the room closed).
    RoomLeft { reason: Option<String> },
    /// Non-fatal error to show to the user, e.g. invalid room code.
    Error(String),
    /// A peer is sharing their screen (also re-sent to late joiners).
    StreamAvailable(StreamInfo),
    /// A peer stopped sharing (or left).
    StreamEnded(PeerId),
    /// (Streamer side) number of peers currently watching our stream.
    ViewerCount(u32),
    /// (Viewer side) `Watch` succeeded / the stream started flowing.
    Watching { peer: PeerId },
    /// (Viewer side) we stopped watching `peer` (requested, ended, or failed).
    StoppedWatching { peer: PeerId, reason: Option<String> },
    /// A peer's microphone / speaker state changed (also sent to late joiners).
    VoiceState { peer: PeerId, muted: bool, deafened: bool },

    // --- camera -------------------------------------------------------------
    CameraAvailable { peer: PeerId, meta: CameraMeta },
    CameraEnded(PeerId),

    // --- profile & friends --------------------------------------------------
    /// Our stored profile (sent once after `Ready`, and after `SetProfileName`).
    Profile { name: String },
    /// Full current friend list (sent after start and on any change, incl. presence).
    FriendsUpdated(Vec<FriendInfo>),
    /// Incoming friend request (also listed in `FriendsUpdated` as `IncomingRequest`).
    FriendRequest { from: PeerInfo },
    /// A direct message (incoming, or our own echoed once it was delivered/stored).
    DirectMessage(DirectMessage),
    /// Answer to `LoadConversation`.
    Conversation { with: PeerId, messages: Vec<DirectMessage> },
    /// A friend invites us to their room.
    RoomInvite { from: PeerInfo, ticket: String },

    // --- watch-party extras -------------------------------------------------
    Reaction { from: PeerId, emoji: String },
    Pointer { from: PeerId, stream_of: PeerId, x: f32, y: f32 },
    Countdown { from: PeerId, seconds: u8 },
    /// (Streamer side) a viewer asks us to press a media key. The media layer
    /// executes it if we allowed remote control.
    RemoteControlRequested { from: PeerId, action: RemoteAction },
    /// (Streamer side) viewer `from` asks for remote-control access.
    RemoteControlAccessRequested { from: PeerId },
    /// (Viewer side) streamer `from` granted (or revoked / denied) our access.
    RemoteControlAccess { from: PeerId, granted: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RemoteAction {
    PlayPause,
    /// Seek back/forward ~10 s (sent as Left/Right arrow to the shared window
    /// where supported; best effort).
    SeekBack,
    SeekForward,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CameraMeta {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FriendStatus {
    /// Mutual friends.
    Friend,
    /// We sent a request, waiting for them.
    OutgoingRequest,
    /// They sent us a request.
    IncomingRequest,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FriendInfo {
    pub id: PeerId,
    pub name: String,
    pub status: FriendStatus,
    pub online: bool,
    /// Set when the friend is in a room (they share it with friends only).
    pub in_room: bool,
    /// Unread direct messages from this friend.
    pub unread: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectMessage {
    /// The friend this conversation is with.
    pub with: PeerId,
    /// true = we sent it.
    pub outgoing: bool,
    pub text: String,
    pub timestamp_ms: u64,
    /// For outgoing messages: false while queued (friend offline).
    pub delivered: bool,
}

// ---------------------------------------------------------------------------
// Screen sharing
// ---------------------------------------------------------------------------

/// What to capture. Ids are platform handles (Windows: HMONITOR / HWND as u64).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CaptureTarget {
    Monitor(u64),
    Window(u64),
}

/// An entry in the "what do you want to share?" picker.
#[derive(Debug, Clone)]
pub struct CaptureSource {
    pub target: CaptureTarget,
    /// Window title, or a monitor label like "Ekran 1".
    pub title: String,
    /// Executable name for windows (e.g. "chrome.exe"), empty for monitors.
    pub app_name: String,
    pub width: u32,
    pub height: u32,
    pub is_primary: bool,
    pub thumbnail: Option<Thumbnail>,
}

/// Small RGBA8 preview image (tightly packed rows).
#[derive(Debug, Clone)]
pub struct Thumbnail {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// User-chosen sharing quality. Output is downscaled (aspect kept) so its
/// height is at most `max_height`; `fps` is the target frame rate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamSettings {
    pub max_height: u32,
    pub fps: u32,
    /// Also share the audio of the shared window (or of the whole system,
    /// minus Lumora itself, when sharing a monitor).
    pub audio: bool,
}

/// Stream description announced by the streamer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamMeta {
    pub title: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub has_audio: bool,
    /// EVERY viewer may send `RemoteControl` actions (individual viewers can
    /// also be granted access via `RespondRemoteControl`). Re-sending
    /// `StartStream` while streaming only updates the meta (viewers stay connected).
    pub remote_control: bool,
    /// Viewers may use the laser pointer on this stream; when false, clients
    /// hide the tool and ignore pointer events for this stream.
    pub pointer_allowed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamInfo {
    pub peer: PeerId,
    pub meta: StreamMeta,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VideoCodec {
    H264,
    Hevc,
    Av1,
}

/// A captured frame in BGRA8 (B, G, R, A byte order), CPU memory.
#[derive(Debug, Clone)]
pub struct CapturedFrame {
    pub width: u32,
    pub height: u32,
    /// Bytes per row (>= width * 4).
    pub stride: u32,
    pub data: Vec<u8>,
    /// Monotonic capture time in microseconds.
    pub timestamp_us: u64,
}

/// One encoded access unit (one frame). H.264/HEVC use Annex-B byte stream;
/// keyframes carry their parameter sets (SPS/PPS/VPS) in-band.
#[derive(Debug, Clone)]
pub struct EncodedPacket {
    pub codec: VideoCodec,
    pub data: Vec<u8>,
    pub pts_us: u64,
    pub keyframe: bool,
    pub width: u32,
    pub height: u32,
}

/// A decoded frame ready for display, NV12: full-res Y plane, then a
/// half-res interleaved UV plane. Limited-range BT.709.
#[derive(Debug, Clone)]
pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    pub y: Vec<u8>,
    pub y_stride: u32,
    pub uv: Vec<u8>,
    pub uv_stride: u32,
    pub pts_us: u64,
}

// ---------------------------------------------------------------------------
// Audio
// ---------------------------------------------------------------------------

/// Sample format used everywhere in the app: 48 kHz, f32, interleaved.
pub const AUDIO_SAMPLE_RATE: u32 = 48_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AudioKind {
    /// Microphone (mono Opus). Sent to every peer in the room.
    Voice,
    /// Audio of a screen share (stereo Opus). Sent only to that stream's viewers.
    Stream,
}

/// One Opus packet (normally 20 ms).
#[derive(Debug, Clone)]
pub struct AudioPacket {
    pub kind: AudioKind,
    /// Per sender and kind, +1 per packet (gaps = loss).
    pub seq: u32,
    /// Capture time of the first sample, on the sender's [`media_clock_us`].
    /// For `Stream` audio this is the same clock as the stream's video `pts_us`,
    /// which is what viewers use for A/V sync.
    pub pts_us: u64,
    pub data: Vec<u8>,
}

/// Process-wide monotonic media clock in microseconds (starts near 0 at
/// first use). Video and audio timestamps of one sender both use it.
pub fn media_clock_us() -> u64 {
    use std::sync::OnceLock;
    use std::time::Instant;
    static BASE: OnceLock<Instant> = OnceLock::new();
    BASE.get_or_init(Instant::now).elapsed().as_micros() as u64
}
