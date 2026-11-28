//! Gossip wire format: signed envelope around a postcard-encoded `Msg`.
//! Gossip does not authenticate the original sender, so every message is signed.

use iroh::{PublicKey, SecretKey, Signature};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Msg {
    Hello { name: String, nonce: [u8; 16] },
    Chat { text: String, timestamp_ms: u64, nonce: [u8; 16] },
    Bye { nonce: [u8; 16] },
    Typing { typing: bool, nonce: [u8; 16] },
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
