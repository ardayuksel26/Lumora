//! End-to-end signing / verification of video packets and stream-audio datagrams.

use super::*;

use bytes::Bytes;
use iroh::{PublicKey, SecretKey, Signature};
use iroh_gossip::TopicId;
use lumora_proto::{AudioPacket, EncodedPacket};
use std::sync::Arc;

/// A packet together with the streamer's signature over it (see the module docs).
/// Cloning is cheap (the payload is shared).
#[derive(Clone, Debug)]
pub(crate) struct SignedPacket {
    pub(super) pkt: Arc<EncodedPacket>,
    pub(super) sig: [u8; SIG_LEN],
}

/// The exact bytes the streamer signs for a video packet.
pub(super) fn frame_message(kind: Kind, topic: &[u8; 32], p: &EncodedPacket) -> Vec<u8> {
    let tag = kind.frame_tag();
    let mut m = Vec::with_capacity(tag.len() + 32 + 8 + 2 + 8 + p.data.len());
    m.extend_from_slice(tag);
    m.extend_from_slice(topic);
    m.extend_from_slice(&p.pts_us.to_le_bytes());
    m.push(p.keyframe as u8);
    m.push(codec_to_u8(p.codec));
    m.extend_from_slice(&p.width.to_le_bytes());
    m.extend_from_slice(&p.height.to_le_bytes());
    m.extend_from_slice(&p.data);
    m
}

pub(super) fn sign_packet(kind: Kind, sk: &SecretKey, topic: &TopicId, pkt: Arc<EncodedPacket>) -> SignedPacket {
    let sig = sk.sign(&frame_message(kind, topic.as_bytes(), &pkt)).to_bytes();
    SignedPacket { pkt, sig }
}

pub(super) fn verify_packet(kind: Kind, streamer: &PublicKey, topic: &TopicId, pkt: &EncodedPacket, sig: &[u8; SIG_LEN]) -> bool {
    streamer
        .verify(&frame_message(kind, topic.as_bytes(), pkt), &Signature::from_bytes(sig))
        .is_ok()
}

/// Signs a stream-audio packet; returns the datagram (`encode_audio` bytes + signature).
pub(super) fn sign_audio(kind: Kind, sk: &SecretKey, topic: &TopicId, pkt: &AudioPacket) -> Bytes {
    let body = crate::voice::encode_audio(pkt);
    let tag = kind.audio_tag();
    let mut msg = Vec::with_capacity(tag.len() + 32 + body.len());
    msg.extend_from_slice(tag);
    msg.extend_from_slice(topic.as_bytes());
    msg.extend_from_slice(&body);
    let sig = sk.sign(&msg).to_bytes();
    let mut out = Vec::with_capacity(body.len() + SIG_LEN);
    out.extend_from_slice(&body);
    out.extend_from_slice(&sig);
    Bytes::from(out)
}

/// Verifies a signed stream-audio datagram and decodes it.
pub(super) fn verify_audio(kind: Kind, streamer: &PublicKey, topic: &TopicId, dgram: &[u8]) -> Option<AudioPacket> {
    let split = dgram.len().checked_sub(SIG_LEN)?;
    let (body, sig) = dgram.split_at(split);
    let sig: [u8; SIG_LEN] = sig.try_into().ok()?;
    let tag = kind.audio_tag();
    let mut msg = Vec::with_capacity(tag.len() + 32 + body.len());
    msg.extend_from_slice(tag);
    msg.extend_from_slice(topic.as_bytes());
    msg.extend_from_slice(body);
    streamer.verify(&msg, &Signature::from_bytes(&sig)).ok()?;
    crate::voice::decode_audio(body)
}
