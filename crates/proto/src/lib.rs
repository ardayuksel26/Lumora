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
}

/// Stream description announced by the streamer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamMeta {
    pub title: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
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
