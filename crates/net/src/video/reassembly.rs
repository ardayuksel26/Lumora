//! Viewer side: in-order reassembly of frames and coalesced keyframe requests.

use super::*;

use lumora_proto::{EncodedPacket, PeerId};
use std::{collections::BTreeMap, sync::Arc, time::{Duration, Instant}};
use tokio::sync::mpsc;

// ---------------------------------------------------------------------------
// Viewer: reassembly
// ---------------------------------------------------------------------------

pub(super) enum Advance {
    Ok { delivered_key: bool },
    ConsumerGone,
}

pub(super) struct Reassembler {
    pub(super) next: u64,
    pub(super) buf: BTreeMap<u64, SignedPacket>,
    pub(super) waiting_key: bool,
    pub(super) gap_since: Option<Instant>,
}

impl Reassembler {
    pub(super) fn new() -> Self {
        Self { next: 0, buf: BTreeMap::new(), waiting_key: true, gap_since: None }
    }

    pub(super) fn push(&mut self, seq: u64, pkt: SignedPacket) {
        if !self.waiting_key && seq < self.next {
            return; // late duplicate / already skipped
        }
        if self.buf.len() > 256 {
            self.buf.clear();
            self.waiting_key = true;
        }
        self.buf.insert(seq, pkt);
    }

    /// Delivers everything that is in order. A buffered keyframe lets us jump over a hole.
    pub(super) fn advance(
        &mut self,
        out: &mpsc::Sender<(PeerId, EncodedPacket)>,
        pid: &PeerId,
        fwd: &Fanout,
    ) -> Advance {
        let mut delivered_key = false;
        loop {
            if self.waiting_key {
                let Some(k) = self.buf.iter().rev().find(|(_, p)| p.pkt.keyframe).map(|(s, _)| *s)
                else {
                    break;
                };
                self.buf.retain(|s, _| *s >= k);
                self.next = k;
                self.waiting_key = false;
            }
            if let Some(p) = self.buf.remove(&self.next) {
                let key = p.pkt.keyframe;
                if fwd.has_children() {
                    fwd.push(&p); // original signature, shared payload
                }
                // Zero-copy unless a child still holds the payload.
                let pkt = Arc::try_unwrap(p.pkt).unwrap_or_else(|a| (*a).clone());
                match out.try_send((pid.clone(), pkt)) {
                    Ok(()) => {
                        self.next += 1;
                        delivered_key |= key;
                    }
                    Err(mpsc::error::TrySendError::Full(_)) => {
                        // Consumer is too slow: drop everything and resync at a keyframe.
                        tracing::debug!("consumer slow, dropping until next keyframe");
                        self.buf.clear();
                        self.waiting_key = true;
                        self.gap_since = None;
                        break;
                    }
                    Err(mpsc::error::TrySendError::Closed(_)) => return Advance::ConsumerGone,
                }
                continue;
            }
            // `next` is missing. If a newer keyframe is already here, skip to it.
            let latest_key = self
                .buf
                .iter()
                .rev()
                .find(|(s, p)| p.pkt.keyframe && **s > self.next)
                .map(|(s, _)| *s);
            if let Some(k) = latest_key {
                self.buf.retain(|s, _| *s >= k);
                self.next = k;
                continue;
            }
            break;
        }
        if self.waiting_key || self.buf.is_empty() {
            self.gap_since = None;
        } else {
            self.gap_since.get_or_insert_with(Instant::now);
        }
        Advance::Ok { delivered_key }
    }

    /// True if a gap has persisted long enough that we give up on the delta chain.
    pub(super) fn check_gap(&mut self) -> bool {
        if let Some(t) = self.gap_since
            && t.elapsed() >= GAP_TIMEOUT
        {
            tracing::debug!("gap before seq {}, waiting for keyframe", self.next);
            self.buf.clear();
            self.waiting_key = true;
            self.gap_since = None;
            return true;
        }
        false
    }
}

/// Rate limiting with backoff for keyframe requests sent to the streamer.
pub(super) struct KeyRequester {
    pub(super) last: Instant,
    pub(super) backoff: Duration,
}

impl KeyRequester {
    pub(super) fn new() -> Self {
        // The streamer already sends a keyframe on connect; do not ask again for a while.
        Self { last: Instant::now(), backoff: Duration::from_millis(1500) }
    }
    pub(super) fn due(&self) -> bool {
        self.last.elapsed() >= self.backoff
    }
    /// Returns true if a request should be sent now.
    pub(super) fn fire(&mut self) -> bool {
        if !self.due() {
            return false;
        }
        self.last = Instant::now();
        self.backoff = (self.backoff * 2).min(Duration::from_secs(2));
        true
    }
    pub(super) fn on_keyframe(&mut self) {
        self.backoff = Duration::from_millis(250);
    }
}
