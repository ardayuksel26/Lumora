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
    /// every few seconds while typing; receivers expire it after ~6s of silence.
    SetTyping { typing: bool },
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
}
