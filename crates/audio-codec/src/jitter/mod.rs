//! Adaptive jitter buffer, split into a network-side producer and an
//! audio-thread consumer.
//!
//! ```text
//!  network thread                         audio thread
//!  JitterProducer::push --ArrayQueue--> JitterConsumer::fill
//!        ^                                   |  reorder slots (seq % 256)
//!        '-- recycled Vec<u8> <--ArrayQueue--'  delay estimator, Opus decode,
//!                                               FEC/PLC, drop/insert adjust
//! ```
//!
//! Everything is lock-free (`crossbeam_queue::ArrayQueue`). The consumer never
//! allocates in steady state: slots, rings and decode scratch are preallocated
//! and finished packet payloads are handed back to the producer side for
//! freeing.
//!
//! Algorithm summary
//! * Packets are reordered in 256 slots keyed by `seq`. The playout position is
//!   tracked on the *sender* clock (`pts`), so DTX / capture gaps (pts jump, seq
//!   contiguous) are distinguished from loss (seq gap).
//! * Delay estimate: for each packet `transit = arrival - pts`; `delay =
//!   transit - min(transit over last ~5 s)`; target = 95th percentile of the
//!   last 256 delays + margin, clamped to the kind's range. Rises instantly,
//!   falls with a 1/16 step per update (every 5 packets once 10 are known).
//! * Buffered level `B = newest received pts_end - pts of frame being played`.
//!   The window minimum of B over the last 25 frames should sit at
//!   `target - p95 + 20 ms`; if it exceeds that by the hysteresis, 5 ms are
//!   dropped from the next quiet frame (any frame if far over); if it is below,
//!   5 ms are repeated (quiet frame, or any frame if far below). Both use a 2.5 ms
//!   cross-fade (a simple overlap-add; no pitch search).
//! * Missing packet while a newer one is queued: in-band FEC (when the next
//!   packet is queued) else Opus PLC. Missing packet and nothing newer
//!   (starvation / DTX): up to 3 PLC frames, then silence and re-buffering
//!   until B >= target (or waited `target`), restarting from the oldest fresh
//!   packet so a talk spurt after DTX is anchored again.
//! * Sender restart: seq jumping by more than +-200, or 5 consecutive
//!   in-order "late" packets, resets everything (new base, initial target).

use crate::{FRAME_SAMPLES, FRAME_US};
use crossbeam_queue::ArrayQueue;
use lumora_proto::{AUDIO_SAMPLE_RATE, AudioKind, AudioPacket};
use opus::{Channels, Decoder};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

mod ingest;
mod playout;

const SLOTS: usize = 256;
const WINDOW: i32 = 200;
const DELAY_RING: usize = 256;
const LEVEL_RING: usize = 25;
const ADJUST_FRAMES: usize = 240; // 5 ms
const XFADE: usize = 120; // 2.5 ms
const RING_CAP: usize = 1 << 17;
const MAX_PLC: u32 = 3;
const MAX_GAP_SILENCE_US: i64 = 500_000;
const MAX_DECODE: usize = 5760; // 120 ms

struct Rx {
    packet: AudioPacket,
    arrival_us: u64,
}

struct Shared {
    queue: ArrayQueue<Rx>,
    recycle: ArrayQueue<Vec<u8>>,
    kind: AudioKind,
}

fn now_us() -> u64 {
    static BASE: OnceLock<Instant> = OnceLock::new();
    BASE.get_or_init(Instant::now).elapsed().as_micros() as u64
}

/// Create the two halves of a jitter buffer for packets of `kind`.
pub fn jitter_buffer(kind: AudioKind) -> (JitterProducer, JitterConsumer) {
    let shared = Arc::new(Shared {
        queue: ArrayQueue::new(512),
        recycle: ArrayQueue::new(1024),
        kind,
    });
    (
        JitterProducer {
            shared: shared.clone(),
        },
        JitterConsumer::new(shared),
    )
}

/// Network-thread handle. `Clone + Send + Sync`; never blocks.
#[derive(Clone)]
pub struct JitterProducer {
    shared: Arc<Shared>,
}

impl JitterProducer {
    /// Queue a received packet, stamping it with the current monotonic time.
    pub fn push(&self, packet: AudioPacket) {
        self.push_at(packet, now_us());
    }

    /// Like [`push`](Self::push) with an explicit arrival time in microseconds
    /// on any monotonic receiver clock (all packets of one buffer must use the
    /// same clock). Used by tests with a simulated clock.
    pub fn push_at(&self, packet: AudioPacket, arrival_us: u64) {
        // Free payloads the consumer finished with (keeps frees off the audio thread).
        while self.shared.recycle.pop().is_some() {}
        if packet.kind != self.shared.kind {
            return;
        }
        // If full, the oldest queued packet is dropped.
        let _ = self.shared.queue.force_push(Rx { packet, arrival_us });
    }
}

/// Snapshot of jitter buffer health.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct JitterStats {
    /// Current adaptive target delay (buffer level goal).
    pub target_delay_ms: f32,
    /// Audio currently buffered ahead of the playhead (sender-time span).
    pub buffered_ms: f32,
    /// Recent fraction (EMA) of packets never received in time, percent.
    pub loss_pct: f32,
    /// Recent fraction of packets that arrived too late to play, percent.
    pub late_pct: f32,
    /// Recent fraction of output frames produced by FEC/PLC, percent.
    pub concealed_pct: f32,
    /// False while (re)buffering or idle (DTX / silence).
    pub playing: bool,
    pub packets_received: u64,
}

#[derive(Default)]
struct Slot {
    seq: u32,
    pts: u64,
    dur_us: u64,
    data: Vec<u8>,
    used: bool,
}

struct Ema(f32);
impl Ema {
    fn update(&mut self, x: f32) {
        self.0 += (x - self.0) * 0.01;
    }
}

/// Audio-thread handle. `Send`, not `Sync`.
pub struct JitterConsumer {
    shared: Arc<Shared>,
    ch: usize,
    dec: Decoder,
    // reorder
    slots: Vec<Slot>,
    held: usize,
    max_seq: Option<u32>,
    max_end_us: u64,
    next_seq: u32,
    late_run: u32,
    last_late_seq: u32,
    // playout
    playing: bool,
    wait_us: u64,
    end_pts_us: u64,
    starve: u32,
    last_n: usize,
    // output ring (stereo interleaved)
    ring: Vec<f32>,
    r_pos: usize,
    r_end: usize,
    scratch: Vec<f32>,
    tmp: Vec<f32>,
    // delay estimation
    transit: [i64; DELAY_RING],
    delays: [i32; DELAY_RING],
    sorted: [i32; DELAY_RING],
    est_n: usize,
    est_i: usize,
    est_count: u32,
    target_us: f64,
    init_target_us: f64,
    min_target_us: f64,
    max_target_us: f64,
    margin_us: f64,
    hyst_us: f64,
    p95_us: f64,
    // level control
    levels: [i64; LEVEL_RING],
    lv_n: usize,
    lv_i: usize,
    // stats
    loss: Ema,
    late: Ema,
    concealed: Ema,
    received: u64,
}

impl JitterConsumer {
    fn new(shared: Arc<Shared>) -> Self {
        let (ch, init, min, max, margin, hyst) = match shared.kind {
            AudioKind::Voice => (1, 40_000.0, 20_000.0, 200_000.0, 20_000.0, 30_000.0),
            AudioKind::Stream => (2, 80_000.0, 40_000.0, 300_000.0, 40_000.0, 60_000.0),
        };
        let dec = Decoder::new(
            AUDIO_SAMPLE_RATE,
            if ch == 1 {
                Channels::Mono
            } else {
                Channels::Stereo
            },
        )
        .expect("create opus decoder");
        Self {
            shared,
            ch,
            dec,
            slots: (0..SLOTS).map(|_| Slot::default()).collect(),
            held: 0,
            max_seq: None,
            max_end_us: 0,
            next_seq: 0,
            late_run: 0,
            last_late_seq: 0,
            playing: false,
            wait_us: 0,
            end_pts_us: 0,
            starve: 0,
            last_n: FRAME_SAMPLES,
            ring: vec![0.0; RING_CAP],
            r_pos: 0,
            r_end: 0,
            scratch: vec![0.0; MAX_DECODE * 2],
            tmp: Vec::with_capacity(MAX_DECODE * 2 + ADJUST_FRAMES * 2),
            transit: [0; DELAY_RING],
            delays: [0; DELAY_RING],
            sorted: [0; DELAY_RING],
            est_n: 0,
            est_i: 0,
            est_count: 0,
            target_us: init,
            init_target_us: init,
            min_target_us: min,
            max_target_us: max,
            margin_us: margin,
            hyst_us: hyst,
            p95_us: init - margin,
            levels: [0; LEVEL_RING],
            lv_n: 0,
            lv_i: 0,
            loss: Ema(0.0),
            late: Ema(0.0),
            concealed: Ema(0.0),
            received: 0,
        }
    }

    /// Fill `out` (interleaved stereo, 48 kHz) with the next audio. Voice is
    /// upmixed. Silence when starved. Does not block or allocate in steady state.
    pub fn fill(&mut self, out: &mut [f32]) {
        self.drain();
        let mut written = 0;
        while written < out.len() {
            if self.r_pos == self.r_end {
                self.produce();
                if self.r_pos == self.r_end {
                    out[written..].fill(0.0);
                    return;
                }
            }
            let n = (out.len() - written).min(self.r_end - self.r_pos);
            out[written..written + n].copy_from_slice(&self.ring[self.r_pos..self.r_pos + n]);
            self.r_pos += n;
            written += n;
        }
    }

    /// Sender-clock pts of the first sample the next [`fill`](Self::fill) will
    /// output, or `None` while not playing (buffering/idle). Accurate to a few
    /// ms (drop/insert adjustments are not tracked inside the 20 ms ring).
    pub fn playout_pts_us(&self) -> Option<u64> {
        if !self.playing {
            return None;
        }
        let rem = (self.r_end - self.r_pos) / 2;
        Some(self.end_pts_us.saturating_sub(frames_to_us(rem)))
    }

    pub fn stats(&self) -> JitterStats {
        let buffered = match self.playout_pts_us() {
            Some(p) => self.max_end_us.saturating_sub(p),
            None => 0,
        };
        JitterStats {
            target_delay_ms: (self.target_us / 1000.0) as f32,
            buffered_ms: buffered as f32 / 1000.0,
            loss_pct: self.loss.0 * 100.0,
            late_pct: self.late.0 * 100.0,
            concealed_pct: self.concealed.0 * 100.0,
            playing: self.playing,
            packets_received: self.received,
        }
    }
}

fn frames_to_us(frames: usize) -> u64 {
    frames as u64 * 1_000_000 / AUDIO_SAMPLE_RATE as u64
}
