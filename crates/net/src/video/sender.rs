//! Streamer / relay side: the per-viewer send loop with in-flight limiting.

use super::*;

use anyhow::Result;
use iroh::endpoint::{Connection, VarInt};
use std::{sync::{Arc, atomic::{AtomicBool, AtomicUsize, Ordering}}, time::{Duration, Instant}};
use tokio::sync::{mpsc, watch};

// ---------------------------------------------------------------------------
// Streamer: per-viewer sender
// ---------------------------------------------------------------------------

pub(super) struct InflightGuard(pub(super) Arc<AtomicUsize>);
impl Drop for InflightGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

pub(super) async fn viewer_send_loop(
    conn: Connection,
    mut rx: mpsc::Receiver<SignedPacket>,
    overflow: Arc<AtomicBool>,
    key_tx: mpsc::Sender<()>,
) {
    let inflight = Arc::new(AtomicUsize::new(0));
    let (epoch_tx, epoch_rx) = watch::channel(0u64);
    let mut need_key = true; // never send deltas before the first keyframe
    let mut last_key_req = Instant::now() - KEY_REQ_MIN_INTERVAL;
    let mut cap = INFLIGHT_BASE + 2;
    let mut cap_at = Instant::now() - Duration::from_secs(1);
    let mut seq = 0u64;
    let mut dropped = 0u64;

    while let Some(pkt) = rx.recv().await {
        if overflow.swap(false, Ordering::Relaxed) {
            need_key = true;
        }
        if cap_at.elapsed() > Duration::from_millis(250) {
            cap_at = Instant::now();
            let rtt_frames = (selected_rtt(&conn).as_millis() as usize * 60) / 1000;
            cap = INFLIGHT_BASE + rtt_frames.min(60);
        }
        if pkt.pkt.keyframe {
            need_key = false;
            // Everything older is obsolete now: reset it so the keyframe is not stuck behind it.
            epoch_tx.send_modify(|e| *e += 1);
        } else if need_key {
            dropped += 1;
        } else if inflight.load(Ordering::Relaxed) >= cap {
            need_key = true;
            dropped += 1;
            tracing::debug!("viewer congested ({} in flight), dropping until keyframe", cap);
        }
        if need_key {
            if last_key_req.elapsed() >= KEY_REQ_MIN_INTERVAL {
                last_key_req = Instant::now();
                let _ = key_tx.try_send(());
            }
            continue;
        }
        let my_seq = seq;
        seq += 1;
        inflight.fetch_add(1, Ordering::Relaxed);
        let guard = InflightGuard(inflight.clone());
        let conn = conn.clone();
        let mut epoch = epoch_rx.clone();
        let my_epoch = *epoch.borrow_and_update();
        tokio::spawn(async move {
            let _guard = guard;
            if let Err(e) = send_frame(&conn, my_seq, &pkt, my_epoch, epoch).await {
                tracing::debug!("send frame {my_seq}: {e:#}");
            }
        });
    }
    if dropped > 0 {
        tracing::debug!("viewer sender ended, {dropped} frames dropped for congestion");
    }
}

pub(super) async fn send_frame(
    conn: &Connection,
    seq: u64,
    pkt: &SignedPacket,
    my_epoch: u64,
    mut epoch: watch::Receiver<u64>,
) -> Result<()> {
    if *epoch.borrow() != my_epoch {
        return Ok(()); // superseded before it even started
    }
    let mut s = conn.open_uni().await?;
    // Older frames first (higher priority); wraps harmlessly after ~1M frames.
    let _ = s.set_priority(1_000_000 - (seq % 1_000_000) as i32);
    let hdr = encode_header(seq, pkt);
    let stopped = s.stopped();
    let work = async {
        s.write_all(&hdr).await?;
        s.write_all(&pkt.pkt.data).await?;
        s.finish()?;
        // Completes once the viewer acknowledged everything: this is what "in flight" means.
        let _ = stopped.await;
        anyhow::Ok(())
    };
    tokio::select! {
        r = work => r,
        _ = async { while epoch.changed().await.is_ok() { if *epoch.borrow() != my_epoch { break; } } } => {
            // `work` is dropped before this arm runs, so the stream can be reset here.
            let _ = s.reset(VarInt::from_u32(1));
            Ok(())
        }
    }
}
