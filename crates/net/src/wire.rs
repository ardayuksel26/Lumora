//! Gossip wire format: signed envelope around a postcard-encoded `Msg`.
//! Gossip does not authenticate the original sender, so every message is signed.

use iroh::{PublicKey, SecretKey, Signature};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Msg {
    /// `stream` carries the sender's current stream (if any) so late joiners learn about it.
    Hello { name: String, stream: Option<WireMeta>, voice: (bool, bool), nonce: [u8; 16] },
    Chat { text: String, timestamp_ms: u64, nonce: [u8; 16] },
    Bye { nonce: [u8; 16] },
    Typing { typing: bool, nonce: [u8; 16] },
    StreamStart { meta: WireMeta, nonce: [u8; 16] },
    StreamStop { nonce: [u8; 16] },
    /// Voice state of the sender.
    Voice { muted: bool, deafened: bool, nonce: [u8; 16] },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireMeta {
    pub title: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub has_audio: bool,
    pub remote_control: bool,
}

impl From<&lumora_proto::StreamMeta> for WireMeta {
    fn from(m: &lumora_proto::StreamMeta) -> Self {
        Self { title: m.title.clone(), width: m.width, height: m.height, fps: m.fps, has_audio: m.has_audio, remote_control: m.remote_control }
    }
}

impl From<WireMeta> for lumora_proto::StreamMeta {
    fn from(m: WireMeta) -> Self {
        Self { title: m.title, width: m.width, height: m.height, fps: m.fps, has_audio: m.has_audio, remote_control: m.remote_control }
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
