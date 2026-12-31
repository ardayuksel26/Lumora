//! Gossip wire format: signed envelope around a postcard-encoded `Msg`.
//! Gossip does not authenticate the original sender, so every message is signed.
//!
//! Wire format v2 (NOT compatible with older clients, which simply fail to decode):
//! `Envelope { from, ts_ms, nonce, data, signature }` (postcard), where
//! `signature = sign(DOMAIN || topic(32) || ts_ms(u64 BE) || nonce(16) || data)`.
//! Binding the topic stops cross-room replay; `ts_ms` + `nonce` plus a per-room
//! [`ReplayCache`] stop same-room replay.

use std::collections::{BTreeSet, HashMap};

use iroh::{PublicKey, SecretKey, Signature};
use iroh_gossip::TopicId;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Msg {
    /// `stream` carries the sender's current stream (if any) so late joiners learn about it.
    /// `seq` orders the sender's stream/camera announcements (stale ones are ignored).
    Hello { name: String, stream: Option<WireMeta>, voice: (bool, bool), seq: u64 },
    Chat { text: String, timestamp_ms: u64 },
    Bye,
    Typing { typing: bool },
    StreamStart { meta: WireMeta, seq: u64 },
    StreamStop { seq: u64 },
    /// Voice state of the sender.
    Voice { muted: bool, deafened: bool },
    // --- watch-party extras (append-only; keep variant order stable) ---
    Reaction { emoji: String },
    Pointer { stream_of: PublicKey, x: f32, y: f32 },
    Countdown { seconds: u8 },
    /// Only acted upon by `target`; `action` 0 = PlayPause, 1 = SeekBack, 2 = SeekForward.
    RemoteControl { target: PublicKey, action: u8 },
    // --- camera (append-only) ---
    /// Sender's camera is on; `meta` = (width, height, fps). Re-sent with every Hello.
    CameraStart { meta: (u32, u32, u32), seq: u64 },
    CameraStop { seq: u64 },
    // --- remote-control access (append-only) ---
    /// Viewer asks streamer `target` for remote-control access; only acted upon by `target`.
    RequestRemoteControl { target: PublicKey },
    /// Streamer grants / revokes remote control for viewer `to`; only acted upon by `to`.
    RespondRemoteControl { to: PublicKey, granted: bool },
    // --- full control: mouse + keyboard (append-only) ---
    /// Viewer asks streamer `target` for full control; only acted upon by `target`.
    RequestFullControl { target: PublicKey },
    /// Streamer grants / revokes full control for viewer `to`; only acted upon by `to`.
    RespondFullControl { to: PublicKey, granted: bool },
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

/// Domain-separation tag mixed into every signature.
const DOMAIN: &[u8] = b"lumora-gossip-v2";
/// Envelopes stamped further than this in the future are rejected (clock-skew tolerance).
pub const MAX_FUTURE_MS: u64 = 2 * 60 * 1000;
/// Envelopes older than this are rejected; also the replay-cache retention window.
/// Together with the future bound this tolerates peers whose clocks are a couple of minutes off.
pub const MAX_AGE_MS: u64 = 5 * 60 * 1000;
/// Hard cap on replay-cache entries per room.
pub const REPLAY_CACHE_CAP: usize = 20_000;
/// Max replay-cache entries one sender may hold inside the retention window. A sender at
/// quota has its NEW messages rejected (fail closed) so it cannot evict other members'
/// entries (which would re-open replay of their old messages).
pub const REPLAY_PER_SENDER_QUOTA: usize = 4_000;

#[derive(Serialize, Deserialize)]
struct Envelope {
    from: PublicKey,
    ts_ms: u64,
    nonce: [u8; 16],
    data: Vec<u8>,
    signature: Vec<u8>,
}

/// A verified, fresh (but not yet deduplicated) message.
#[derive(Debug)]
pub struct Decoded {
    pub from: PublicKey,
    pub msg: Msg,
    pub ts_ms: u64,
    pub nonce: [u8; 16],
}

fn signed_bytes(topic: &TopicId, ts_ms: u64, nonce: &[u8; 16], data: &[u8]) -> Vec<u8> {
    let mut b = Vec::with_capacity(DOMAIN.len() + 32 + 8 + 16 + data.len());
    b.extend_from_slice(DOMAIN);
    b.extend_from_slice(topic.as_bytes());
    b.extend_from_slice(&ts_ms.to_be_bytes());
    b.extend_from_slice(nonce);
    b.extend_from_slice(data);
    b
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn encode(key: &SecretKey, topic: &TopicId, msg: &Msg) -> anyhow::Result<Vec<u8>> {
    encode_at(key, topic, msg, now_ms(), rand::random())
}

fn encode_at(key: &SecretKey, topic: &TopicId, msg: &Msg, ts_ms: u64, nonce: [u8; 16]) -> anyhow::Result<Vec<u8>> {
    let data = postcard::to_allocvec(msg)?;
    let signature = key.sign(&signed_bytes(topic, ts_ms, &nonce, &data)).to_bytes().to_vec();
    let env = Envelope { from: key.public(), ts_ms, nonce, data, signature };
    Ok(postcard::to_allocvec(&env)?)
}

/// An authentic message, and whether it is inside the time window.
#[derive(Debug)]
pub enum Checked {
    /// Inside the window. NOT deduplicated: pass it through the room's [`ReplayCache`].
    Fresh(Decoded),
    /// Signature is valid but the timestamp is not: never act on it (clock-skew hint only).
    OutOfWindow { from: PublicKey, ts_ms: u64 },
}

/// Verifies the signature (bound to `topic`) and classifies the timestamp.
pub fn inspect(topic: &TopicId, bytes: &[u8]) -> Option<Checked> {
    inspect_at(topic, bytes, now_ms())
}

fn inspect_at(topic: &TopicId, bytes: &[u8], now: u64) -> Option<Checked> {
    let env: Envelope = postcard::from_bytes(bytes).ok()?;
    let sig = Signature::from_bytes(&<[u8; 64]>::try_from(env.signature.as_slice()).ok()?);
    env.from.verify(&signed_bytes(topic, env.ts_ms, &env.nonce, &env.data), &sig).ok()?;
    let msg = postcard::from_bytes(&env.data).ok()?;
    if env.ts_ms > now.saturating_add(MAX_FUTURE_MS) || env.ts_ms < now.saturating_sub(MAX_AGE_MS) {
        return Some(Checked::OutOfWindow { from: env.from, ts_ms: env.ts_ms });
    }
    Some(Checked::Fresh(Decoded { from: env.from, msg, ts_ms: env.ts_ms, nonce: env.nonce }))
}

/// Only the fresh messages (tests).
#[cfg(test)]
fn decode_at(topic: &TopicId, bytes: &[u8], now: u64) -> Option<Decoded> {
    match inspect_at(topic, bytes, now)? {
        Checked::Fresh(d) => Some(d),
        Checked::OutOfWindow { .. } => None,
    }
}

type CacheKey = ([u8; 32], [u8; 16]);

/// Bounded set of recently seen `(sender, nonce)` pairs, used to reject replays.
/// Entries older than [`MAX_AGE_MS`] are dropped (such envelopes fail the freshness check
/// anyway); if still over `cap`, the entries with the oldest timestamps are evicted.
#[derive(Debug)]
pub struct ReplayCache {
    seen: HashMap<CacheKey, u64>,
    by_ts: BTreeSet<(u64, CacheKey)>,
    per_sender: HashMap<[u8; 32], usize>,
    cap: usize,
    quota: usize,
}

impl Default for ReplayCache {
    fn default() -> Self {
        Self::with_cap(REPLAY_CACHE_CAP)
    }
}

impl ReplayCache {
    pub fn with_cap(cap: usize) -> Self {
        Self::with_limits(cap, REPLAY_PER_SENDER_QUOTA)
    }

    pub fn with_limits(cap: usize, quota: usize) -> Self {
        Self {
            seen: HashMap::new(),
            by_ts: BTreeSet::new(),
            per_sender: HashMap::new(),
            cap: cap.max(1),
            quota: quota.max(1),
        }
    }

    fn remove_entry(&mut self, key: &CacheKey) {
        if self.seen.remove(key).is_some()
            && let Some(c) = self.per_sender.get_mut(&key.0)
        {
            *c -= 1;
            if *c == 0 {
                self.per_sender.remove(&key.0);
            }
        }
    }

    /// True if `(from, nonce)` was already recorded (read-only).
    #[cfg(test)]
    fn contains(&self, from: &PublicKey, nonce: [u8; 16]) -> bool {
        self.seen.contains_key(&(*from.as_bytes(), nonce))
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.seen.len()
    }

    /// Records `(from, nonce)`; returns false if it was already seen (a replay) or if the
    /// sender is at its per-sender quota (the message is rejected, nothing is evicted).
    pub fn check_and_insert(&mut self, from: &PublicKey, nonce: [u8; 16], ts_ms: u64, now: u64) -> bool {
        self.evict_expired(now);
        let key = (*from.as_bytes(), nonce);
        if self.seen.contains_key(&key) {
            return false;
        }
        let held = self.per_sender.entry(key.0).or_insert(0);
        if *held >= self.quota {
            return false;
        }
        *held += 1;
        self.seen.insert(key, ts_ms);
        self.by_ts.insert((ts_ms, key));
        // Last resort only: with the per-sender quota this needs many distinct senders.
        while self.seen.len() > self.cap {
            let Some(oldest) = self.by_ts.pop_first() else { break };
            self.remove_entry(&oldest.1);
        }
        true
    }

    fn evict_expired(&mut self, now: u64) {
        let cutoff = now.saturating_sub(MAX_AGE_MS);
        while let Some(&(ts, key)) = self.by_ts.first() {
            if ts >= cutoff {
                break;
            }
            self.by_ts.pop_first();
            self.remove_entry(&key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_000_000_000_000;

    fn topic(b: u8) -> TopicId {
        TopicId::from_bytes([b; 32])
    }

    fn key() -> SecretKey {
        SecretKey::generate()
    }

    fn bye(k: &SecretKey, t: &TopicId, ts: u64, nonce: [u8; 16]) -> Vec<u8> {
        encode_at(k, t, &Msg::Bye, ts, nonce).unwrap()
    }

    #[test]
    fn roundtrip() {
        let (k, t) = (key(), topic(1));
        let d = decode_at(&t, &bye(&k, &t, NOW, [7; 16]), NOW).unwrap();
        assert_eq!(d.from, k.public());
        assert!(matches!(d.msg, Msg::Bye));
        assert_eq!((d.ts_ms, d.nonce), (NOW, [7; 16]));
        // public API too
        let b = encode(&k, &t, &Msg::Typing { typing: true }).unwrap();
        assert!(matches!(inspect(&t, &b), Some(Checked::Fresh(_))));
    }

    #[test]
    fn wrong_topic_rejected() {
        let k = key();
        let b = bye(&k, &topic(1), NOW, [1; 16]);
        assert!(decode_at(&topic(2), &b, NOW).is_none());
    }

    #[test]
    fn tampered_rejected() {
        let (k, t) = (key(), topic(1));
        let b = encode_at(&k, &t, &Msg::Chat { text: "hello".into(), timestamp_ms: 1 }, NOW, [1; 16]).unwrap();
        // tamper with payload
        let mut env: Envelope = postcard::from_bytes(&b).unwrap();
        let n = env.data.len();
        env.data[n - 1] ^= 1;
        assert!(decode_at(&t, &postcard::to_allocvec(&env).unwrap(), NOW).is_none());
        // tamper with ts and nonce (both signed)
        let mut env: Envelope = postcard::from_bytes(&b).unwrap();
        env.ts_ms += 1;
        assert!(decode_at(&t, &postcard::to_allocvec(&env).unwrap(), NOW).is_none());
        let mut env: Envelope = postcard::from_bytes(&b).unwrap();
        env.nonce[0] ^= 1;
        assert!(decode_at(&t, &postcard::to_allocvec(&env).unwrap(), NOW).is_none());
        // swapped sender
        let mut env: Envelope = postcard::from_bytes(&b).unwrap();
        env.from = key().public();
        assert!(decode_at(&t, &postcard::to_allocvec(&env).unwrap(), NOW).is_none());
        assert!(decode_at(&t, b"garbage", NOW).is_none());
    }

    #[test]
    fn stale_and_future_rejected() {
        let (k, t) = (key(), topic(1));
        let ok = |ts| decode_at(&t, &bye(&k, &t, ts, [2; 16]), NOW).is_some();
        assert!(ok(NOW));
        assert!(ok(NOW - MAX_AGE_MS));
        assert!(!ok(NOW - MAX_AGE_MS - 1));
        assert!(ok(NOW + MAX_FUTURE_MS));
        assert!(!ok(NOW + MAX_FUTURE_MS + 1));
    }

    #[test]
    fn out_of_window_is_reported_only_for_authentic_messages() {
        let (k, t) = (key(), topic(1));
        let old = bye(&k, &t, NOW - MAX_AGE_MS - 1, [2; 16]);
        assert!(matches!(
            inspect_at(&t, &old, NOW),
            Some(Checked::OutOfWindow { from, ts_ms }) if from == k.public() && ts_ms == NOW - MAX_AGE_MS - 1
        ));
        // wrong topic / tampered: nothing at all, not even a skew hint
        assert!(inspect_at(&topic(2), &old, NOW).is_none());
        let mut env: Envelope = postcard::from_bytes(&old).unwrap();
        env.ts_ms -= 1;
        assert!(inspect_at(&t, &postcard::to_allocvec(&env).unwrap(), NOW).is_none());
    }

    #[test]
    fn duplicate_nonce_rejected() {
        let (k, t) = (key(), topic(1));
        let mut c = ReplayCache::default();
        let d = decode_at(&t, &bye(&k, &t, NOW, [3; 16]), NOW).unwrap();
        assert!(c.check_and_insert(&d.from, d.nonce, d.ts_ms, NOW));
        assert!(!c.check_and_insert(&d.from, d.nonce, d.ts_ms, NOW + 10));
        // same nonce from a different sender is independent
        assert!(c.check_and_insert(&key().public(), d.nonce, d.ts_ms, NOW));
        // different nonce from same sender is fine
        assert!(c.check_and_insert(&d.from, [4; 16], NOW, NOW));
    }

    #[test]
    fn cache_expires_old_entries() {
        let from = key().public();
        let mut c = ReplayCache::default();
        assert!(c.check_and_insert(&from, [1; 16], NOW, NOW));
        assert!(c.check_and_insert(&from, [2; 16], NOW + 60_000, NOW + 60_000));
        // first entry leaves the window; second stays
        let later = NOW + MAX_AGE_MS + 1;
        assert!(c.check_and_insert(&from, [3; 16], later, later));
        assert_eq!(c.len(), 2);
        assert!(!c.check_and_insert(&from, [2; 16], NOW + 60_000, later));
        // the expired one is forgotten, but its envelope would now fail the ts check
        assert!(c.check_and_insert(&from, [1; 16], NOW, later));
    }

    #[test]
    fn cache_cap_evicts_oldest() {
        let from = key().public();
        let mut c = ReplayCache::with_cap(3);
        for i in 0..5u8 {
            assert!(c.check_and_insert(&from, [i; 16], NOW + i as u64, NOW + 10));
            assert!(c.len() <= 3);
        }
        assert_eq!(c.len(), 3);
        // oldest two evicted, newest three retained
        assert!(c.check_and_insert(&from, [0; 16], NOW, NOW + 10));
        assert!(!c.check_and_insert(&from, [4; 16], NOW + 4, NOW + 10));
        // default cap is bounded (many senders, so the per-sender quota is not hit)
        let mut big = ReplayCache::default();
        let senders: Vec<PublicKey> = (0..30).map(|_| key().public()).collect();
        for i in 0..(REPLAY_CACHE_CAP as u32 + 100) {
            let mut n = [0u8; 16];
            n[..4].copy_from_slice(&i.to_be_bytes());
            let from = senders[(i / 1000) as usize];
            big.check_and_insert(&from, n, NOW + i as u64, NOW + 1000);
        }
        assert_eq!(big.len(), REPLAY_CACHE_CAP);
    }

    #[test]
    fn flooder_hits_quota_and_cannot_evict_others() {
        let (flooder, victim) = (key().public(), key().public());
        let mut c = ReplayCache::with_limits(100, 10);
        assert!(c.check_and_insert(&victim, [200; 16], NOW, NOW));
        for i in 0..50u8 {
            let ok = c.check_and_insert(&flooder, [i; 16], NOW + 1 + i as u64, NOW + 10);
            assert_eq!(ok, i < 10, "flooder message {i}");
        }
        assert_eq!(c.len(), 11);
        // the victim's entry survived and is still protected from replay
        assert!(!c.check_and_insert(&victim, [200; 16], NOW, NOW + 10));
        assert!(c.contains(&victim, [200; 16]));
        // victim can still send new messages
        assert!(c.check_and_insert(&victim, [201; 16], NOW + 20, NOW + 20));
    }

    #[test]
    fn quota_frees_up_after_expiry() {
        let from = key().public();
        let mut c = ReplayCache::with_limits(100, 2);
        assert!(c.check_and_insert(&from, [1; 16], NOW, NOW));
        assert!(c.check_and_insert(&from, [2; 16], NOW, NOW));
        assert!(!c.check_and_insert(&from, [3; 16], NOW, NOW));
        let later = NOW + MAX_AGE_MS + 1;
        assert!(c.check_and_insert(&from, [3; 16], later, later));
    }
}
