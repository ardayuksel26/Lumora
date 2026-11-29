//! Gossip wire format: signed envelope around a postcard-encoded `Msg`.
//! Gossip does not authenticate the original sender, so every message is signed.

use iroh::{PublicKey, SecretKey, Signature};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Msg {
    /// `stream` carries the sender's current stream (if any) so late joiners learn about it.
    /// `seq` orders the sender's stream/camera announcements (stale ones are ignored).
    Hello { name: String, stream: Option<WireMeta>, voice: (bool, bool), seq: u64, nonce: [u8; 16] },
    Chat { text: String, timestamp_ms: u64, nonce: [u8; 16] },
    Bye { nonce: [u8; 16] },
    Typing { typing: bool, nonce: [u8; 16] },
    StreamStart { meta: WireMeta, seq: u64, nonce: [u8; 16] },
    StreamStop { seq: u64, nonce: [u8; 16] },
    /// Voice state of the sender.
    Voice { muted: bool, deafened: bool, nonce: [u8; 16] },
    // --- watch-party extras (append-only; keep variant order stable) ---
    Reaction { emoji: String, nonce: [u8; 16] },
    Pointer { stream_of: PublicKey, x: f32, y: f32, nonce: [u8; 16] },
    Countdown { seconds: u8, nonce: [u8; 16] },
    /// Only acted upon by `target`; `action` 0 = PlayPause, 1 = SeekBack, 2 = SeekForward.
    RemoteControl { target: PublicKey, action: u8, nonce: [u8; 16] },
    // --- camera (append-only) ---
    /// Sender's camera is on; `meta` = (width, height, fps). Re-sent with every Hello.
    CameraStart { meta: (u32, u32, u32), seq: u64, nonce: [u8; 16] },
    CameraStop { seq: u64, nonce: [u8; 16] },
    // --- remote-control access (append-only) ---
    /// Viewer asks streamer `target` for remote-control access; only acted upon by `target`.
    RequestRemoteControl { target: PublicKey, nonce: [u8; 16] },
    /// Streamer grants / revokes remote control for viewer `to`; only acted upon by `to`.
    RespondRemoteControl { to: PublicKey, granted: bool, nonce: [u8; 16] },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireMeta {
    pub title: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub has_audio: bool,
    pub remote_control: bool,
    pub pointer_allowed: bool,
}

impl From<&lumora_proto::StreamMeta> for WireMeta {
    fn from(m: &lumora_proto::StreamMeta) -> Self {
        Self { title: m.title.clone(), width: m.width, height: m.height, fps: m.fps, has_audio: m.has_audio, remote_control: m.remote_control, pointer_allowed: m.pointer_allowed }
    }
}

impl From<WireMeta> for lumora_proto::StreamMeta {
    fn from(m: WireMeta) -> Self {
        Self { title: m.title, width: m.width, height: m.height, fps: m.fps, has_audio: m.has_audio, remote_control: m.remote_control, pointer_allowed: m.pointer_allowed }
    }
}

#[derive(Serialize, Deserialize)]
struct Envelope {
    from: PublicKey,
    data: Vec<u8>,
    signature: Vec<u8>,
}

pub fn encode(key: &SecretKey, msg: &Msg) -> anyhow::Result<Vec<u8>> {
    let data = postcard::to_allocvec(msg)?;
    let signature = key.sign(&data).to_bytes().to_vec();
    let env = Envelope { from: key.public(), data, signature };
    Ok(postcard::to_allocvec(&env)?)
}

pub fn decode(bytes: &[u8]) -> Option<(PublicKey, Msg)> {
    let env: Envelope = postcard::from_bytes(bytes).ok()?;
    let sig = Signature::from_bytes(&<[u8; 64]>::try_from(env.signature.as_slice()).ok()?);
    env.from.verify(&env.data, &sig).ok()?;
    let msg = postcard::from_bytes(&env.data).ok()?;
    Some((env.from, msg))
}

pub fn nonce() -> [u8; 16] {
    rand::random()
}
