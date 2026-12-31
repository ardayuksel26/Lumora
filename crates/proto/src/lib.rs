//! Shared contract between the UI (`lumora` bin) and the network layer (`lumora-net`).
//! Keep this crate dependency-free. Change it only by agreement: both sides depend on it.

/// Hard cap on a profile avatar's encoded byte size (JPEG). The `lumora-net` social wire
/// message cap is 64 KiB total including postcard framing, so this leaves headroom. The
/// UI (`lumora` bin) is responsible for cropping/resizing/encoding under this limit;
/// `lumora-net` only ever enforces the byte count, never decodes pixels.
pub const MAX_AVATAR_BYTES: usize = 32 * 1024;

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
    /// Persistent profile photo used for friends. `None` removes it. Already processed
    /// (cropped/resized/encoded) by the UI; at most [`MAX_AVATAR_BYTES`].
    SetProfileAvatar { data: Option<Vec<u8>> },
    /// `code` is the other user's friend code (their `PeerId` string).
    SendFriendRequest { code: String },
    AcceptFriend { id: PeerId },
    RejectFriend { id: PeerId },
    RemoveFriend { id: PeerId },
    /// Local-only nickname for a friend (never sent to them). `None` / empty clears it.
    SetFriendNickname { id: PeerId, nickname: Option<String> },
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

    // --- full control ("Tam kontrol": mouse + keyboard, separate from media "Kumanda") ----
    /// Viewer asks streamer `target` for full (mouse + keyboard) control.
    RequestFullControl { target: PeerId },
    /// Streamer grants / revokes full control for viewer `to` (never auto-granted).
    RespondFullControl { to: PeerId, granted: bool },
    /// Streamer: revoke every full-control grant at once (panic hotkey / button).
    RevokeAllFullControl,
    /// Viewer: open the input connection to `target` (needs a full-control grant).
    StartControlling { target: PeerId },
    /// Viewer: close the input connection (also sent implicitly when access is revoked).
    StopControlling,

    // --- direct calls (friends ring each other into a room) ----------------
    /// Ring online friend `to` into our current room (answered by `OutgoingCall`, or
    /// `Error` when the friend is offline / we are not in a room).
    CallFriend { to: PeerId },
    /// Stop ringing `to` (the call `call_id` from `OutgoingCall`).
    CancelCall { to: PeerId, call_id: u64 },
    /// Decline the incoming call `call_id` of `from` (`busy`: automatic "meşgul" answer).
    /// Accepting needs no command: joining the invite's room is the answer.
    DeclineCall { from: PeerId, call_id: u64, busy: bool },

    // --- room moderation (host only) ----------------------------------------
    /// Host: remove `peer` and move everyone else to a new room code the removed
    /// peer never receives (answered by `RoomMoved`).
    KickPeer { peer: PeerId },
    /// Host: move the whole room to a new code without removing anyone (`RoomMoved`).
    RotateRoomCode,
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
    /// Our stored profile (sent once after `Ready`, and after `SetProfileName` /
    /// `SetProfileAvatar`).
    Profile { name: String, avatar: Option<Vec<u8>> },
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

    // --- full control -------------------------------------------------------
    /// (Streamer side) viewer `from` asks for full control.
    FullControlRequested { from: PeerId },
    /// (Viewer side) streamer `from` granted (or revoked / denied) our full control.
    FullControlAccess { from: PeerId, granted: bool },
    /// (Viewer side) the input connection to `peer` is up (`true`) or ended (`false`).
    ControlState { peer: PeerId, connected: bool },
    /// (Produced by the media layer on the streamer) the panic hotkey revoked every grant.
    FullControlPanic,

    // --- direct calls -------------------------------------------------------
    /// Our `CallFriend` was delivered; `call_id` identifies the call from now on.
    OutgoingCall { to: PeerId, call_id: u64 },
    /// A friend is calling us; `ticket` joins their room.
    IncomingCall { from: PeerInfo, call_id: u64, ticket: String },
    /// The caller gave up before we answered.
    CallCancelled { from: PeerId, call_id: u64 },
    /// The friend we called declined (`busy`: they were in another call).
    CallDeclined { by: PeerInfo, call_id: u64, busy: bool },
    /// Our `CallFriend` to `to` was not delivered (offline / not a friend / we are not in a room).
    /// `reason` is Turkish UI text.
    CallFailed { to: PeerId, reason: String },

    // --- room moderation ----------------------------------------------------
    /// The room moved to a new code (host kicked someone or renewed the code). We are still
    /// in the room: the UI keeps chat, watch state and settings, and replaces the ticket.
    /// `kicked` is the removed peer, if any. A kicked peer gets `RoomLeft` instead.
    RoomMoved { ticket: String, kicked: Option<PeerId> },
    /// Authentic room messages are being dropped because the clocks disagree. `ahead_secs` > 0:
    /// our clock is ahead of the sender's; < 0: behind. Rate limited by the network layer.
    ClockSkew { peer: PeerId, ahead_secs: i64 },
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
    /// Profile photo, JPEG-encoded, at most [`MAX_AVATAR_BYTES`]. Re-sent by the friend
    /// whenever a connection to them is (re-)established and whenever they change it;
    /// not persisted locally across restarts (offline friends show no photo until they
    /// reconnect).
    pub avatar: Option<Vec<u8>>,
    /// Our own local nickname for this friend (stored only on our side).
    pub nickname: Option<String>,
}

impl FriendInfo {
    /// Name to show: our nickname for them, else the name they chose.
    pub fn display_name(&self) -> &str {
        self.nickname.as_deref().unwrap_or(&self.name)
    }
}

/// Maximum length (chars) of a friend nickname.
pub const MAX_NICKNAME_CHARS: usize = 32;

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

// ---------------------------------------------------------------------------
// Full control (remote mouse + keyboard)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

/// Non-text keys that can be sent to the streamer. The Windows keys are deliberately absent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InputKey {
    Enter,
    Backspace,
    Tab,
    Escape,
    Delete,
    Insert,
    Home,
    End,
    PageUp,
    PageDown,
    Left,
    Right,
    Up,
    Down,
    Space,
    /// F1..=F12 (`F(1)`..`F(12)`).
    F(u8),
    Shift,
    Control,
    Alt,
    /// `A`..`Z` as 0..=25 (for shortcuts such as Ctrl+C).
    Letter(u8),
    /// `0`..`9` as 0..=9.
    Digit(u8),
}

impl InputKey {
    /// Stable wire code (1 byte). `None`-safe inverse: [`InputKey::from_code`].
    pub fn code(self) -> u8 {
        match self {
            InputKey::Enter => 1,
            InputKey::Backspace => 2,
            InputKey::Tab => 3,
            InputKey::Escape => 4,
            InputKey::Delete => 5,
            InputKey::Insert => 6,
            InputKey::Home => 7,
            InputKey::End => 8,
            InputKey::PageUp => 9,
            InputKey::PageDown => 10,
            InputKey::Left => 11,
            InputKey::Right => 12,
            InputKey::Up => 13,
            InputKey::Down => 14,
            InputKey::Space => 15,
            InputKey::Shift => 16,
            InputKey::Control => 17,
            InputKey::Alt => 18,
            InputKey::F(n) => 20 + n.clamp(1, 12) - 1,   // 20..=31
            InputKey::Digit(n) => 40 + n.min(9),         // 40..=49
            InputKey::Letter(n) => 60 + n.min(25),       // 60..=85
        }
    }

    pub fn from_code(c: u8) -> Option<InputKey> {
        Some(match c {
            1 => InputKey::Enter,
            2 => InputKey::Backspace,
            3 => InputKey::Tab,
            4 => InputKey::Escape,
            5 => InputKey::Delete,
            6 => InputKey::Insert,
            7 => InputKey::Home,
            8 => InputKey::End,
            9 => InputKey::PageUp,
            10 => InputKey::PageDown,
            11 => InputKey::Left,
            12 => InputKey::Right,
            13 => InputKey::Up,
            14 => InputKey::Down,
            15 => InputKey::Space,
            16 => InputKey::Shift,
            17 => InputKey::Control,
            18 => InputKey::Alt,
            20..=31 => InputKey::F(c - 20 + 1),
            40..=49 => InputKey::Digit(c - 40),
            60..=85 => InputKey::Letter(c - 60),
            _ => return None,
        })
    }
}

/// One input event of a controlling viewer. Coordinates are normalized 0..1 inside the shared
/// area (the video frame). The network layer validates events before delivering them.
#[derive(Debug, Clone, PartialEq)]
pub enum InputEvent {
    MouseMove { x: f32, y: f32 },
    MouseButton { button: MouseButton, down: bool },
    /// Wheel notches (positive `dy` = scroll up / away from the user, positive `dx` = right).
    Wheel { dx: f32, dy: f32 },
    Key { key: InputKey, down: bool },
    /// Typed text (at most [`MAX_INPUT_TEXT_CHARS`] chars, no control characters).
    Text { text: String },
    /// Viewer keep-alive (about once a second while in control mode). Never injected: the
    /// streamer only uses it to see that the controller is still there (stuck-key watchdog).
    Heartbeat,
    /// Never sent over the wire: produced locally by the network layer when a controller's
    /// connection ended, so the injector releases every key / button that peer still holds.
    ReleaseAll,
}

pub const MAX_INPUT_TEXT_CHARS: usize = 64;

#[cfg(test)]
mod input_tests {
    use super::*;

    #[test]
    fn key_codes_roundtrip_and_are_unique() {
        let mut keys = vec![
            InputKey::Enter, InputKey::Backspace, InputKey::Tab, InputKey::Escape, InputKey::Delete,
            InputKey::Insert, InputKey::Home, InputKey::End, InputKey::PageUp, InputKey::PageDown,
            InputKey::Left, InputKey::Right, InputKey::Up, InputKey::Down, InputKey::Space,
            InputKey::Shift, InputKey::Control, InputKey::Alt,
        ];
        keys.extend((1..=12).map(InputKey::F));
        keys.extend((0..10).map(InputKey::Digit));
        keys.extend((0..26).map(InputKey::Letter));
        let mut seen = std::collections::HashSet::new();
        for k in keys {
            assert_eq!(InputKey::from_code(k.code()), Some(k));
            assert!(seen.insert(k.code()), "duplicate code for {k:?}");
        }
        assert_eq!(InputKey::from_code(0), None);
        assert_eq!(InputKey::from_code(19), None);
        assert_eq!(InputKey::from_code(255), None);
    }
}
