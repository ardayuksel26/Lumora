//! Per-frame stream header encoding / validation and reading one frame.

use super::*;

use anyhow::{Context, Result, bail};
use iroh::PublicKey;
use iroh_gossip::TopicId;
use lumora_proto::{EncodedPacket, VideoCodec};
use std::sync::Arc;

// ---------------------------------------------------------------------------
// Framing
// ---------------------------------------------------------------------------

pub(super) fn codec_to_u8(c: VideoCodec) -> u8 {
    match c {
        VideoCodec::H264 => 0,
        VideoCodec::Hevc => 1,
        VideoCodec::Av1 => 2,
    }
}

pub(super) fn codec_from_u8(b: u8) -> Option<VideoCodec> {
    Some(match b {
        0 => VideoCodec::H264,
        1 => VideoCodec::Hevc,
        2 => VideoCodec::Av1,
        _ => return None,
    })
}

pub(super) fn encode_header(seq: u64, sp: &SignedPacket) -> [u8; HDR_LEN] {
    let p = &*sp.pkt;
    let mut h = [0u8; HDR_LEN];
    h[0..8].copy_from_slice(&seq.to_le_bytes());
    h[8..16].copy_from_slice(&p.pts_us.to_le_bytes());
    h[16] = p.keyframe as u8;
    h[17] = codec_to_u8(p.codec);
    h[18..22].copy_from_slice(&p.width.to_le_bytes());
    h[22..26].copy_from_slice(&p.height.to_le_bytes());
    h[26..30].copy_from_slice(&(p.data.len() as u32).to_le_bytes());
    h[30..].copy_from_slice(&sp.sig);
    h
}

/// Validates the untrusted frame header; returns the declared payload length.
pub(super) fn validate_header(h: &[u8; HDR_LEN]) -> Result<usize> {
    let u32_at = |i: usize| u32::from_le_bytes(h[i..i + 4].try_into().unwrap());
    let len = u32_at(26) as usize;
    if len > MAX_PACKET {
        bail!("packet too large");
    }
    let (w, hgt) = (u32_at(18), u32_at(22));
    if w == 0 || hgt == 0 || w > MAX_DIM || hgt > MAX_DIM {
        bail!("bad frame dimensions");
    }
    codec_from_u8(h[17]).context("unknown codec")?;
    Ok(len)
}

/// Reads one frame and verifies the streamer's signature (runs in a per-frame task, so the
/// verification of concurrent frames happens in parallel and off the connection loop).
pub(super) async fn read_frame(
    kind: Kind,
    rs: &mut iroh::endpoint::RecvStream,
    streamer: &PublicKey,
    topic: &TopicId,
) -> Result<(u64, SignedPacket)> {
    let mut h = [0u8; HDR_LEN];
    tokio::time::timeout(FRAME_HEADER_TIMEOUT, rs.read_exact(&mut h))
        .await
        .map_err(|_| anyhow::anyhow!("frame header timeout"))??;
    let u64_at = |i: usize| u64::from_le_bytes(h[i..i + 8].try_into().unwrap());
    let u32_at = |i: usize| u32::from_le_bytes(h[i..i + 4].try_into().unwrap());
    let len = validate_header(&h)?;
    let codec = codec_from_u8(h[17]).context("unknown codec")?;
    // Grow as data actually arrives; never allocate from the peer-claimed length.
    // The deadline scales with the declared length so slow-but-live links are not cut off.
    let data = tokio::time::timeout(payload_timeout(len), rs.read_to_end(len))
        .await
        .map_err(|_| anyhow::anyhow!("frame payload timeout"))?
        .map_err(|e| anyhow::anyhow!("frame read: {e}"))?;
    if data.len() != len {
        bail!("frame length mismatch");
    }
    let pkt = EncodedPacket {
        codec,
        data,
        pts_us: u64_at(8),
        keyframe: h[16] & 1 != 0,
        width: u32_at(18),
        height: u32_at(22),
    };
    let sig: [u8; SIG_LEN] = h[30..30 + SIG_LEN].try_into().unwrap();
    if !verify_packet(kind, streamer, topic, &pkt, &sig) {
        bail!("bad frame signature");
    }
    Ok((u64_at(0), SignedPacket { pkt: Arc::new(pkt), sig }))
}
