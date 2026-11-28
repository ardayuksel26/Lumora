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

    // ---------------------------------------------------------------- ingest

    fn drain(&mut self) {
        while let Some(rx) = self.shared.queue.pop() {
            self.ingest(rx);
        }
    }

    fn recycle(&self, v: Vec<u8>) {
        let _ = self.shared.recycle.push(v);
    }

    fn reset(&mut self) {
        for i in 0..SLOTS {
            if self.slots[i].used {
                let v = std::mem::take(&mut self.slots[i].data);
                self.slots[i].used = false;
                self.recycle(v);
            }
        }
        self.held = 0;
        self.max_seq = None;
        self.max_end_us = 0;
        self.playing = false;
        self.wait_us = 0;
        self.end_pts_us = 0;
        self.starve = 0;
        self.r_pos = 0;
        self.r_end = 0;
        self.est_n = 0;
        self.est_i = 0;
        self.est_count = 0;
        self.target_us = self.init_target_us;
        self.p95_us = self.init_target_us - self.margin_us;
        self.lv_n = 0;
        self.late_run = 0;
        let _ = self.dec.reset_state();
    }

    fn ingest(&mut self, rx: Rx) {
        let Rx { packet, arrival_us } = rx;
        let seq = packet.seq;
        if packet.data.is_empty() {
            return;
        }
        let dur_us = opus::packet::get_nb_samples(&packet.data, AUDIO_SAMPLE_RATE)
            .map(frames_to_us)
            .unwrap_or(FRAME_US);
        self.received += 1;
        // Restart detection.
        if let Some(m) = self.max_seq {
            let d = seq.wrapping_sub(m) as i32;
            if !(-WINDOW..=WINDOW).contains(&d) {
                self.reset();
            }
        }
        let transit = arrival_us as i64 - packet.pts_us as i64;
        self.observe_transit(transit);

        match self.max_seq {
            None => {
                self.max_seq = Some(seq);
                self.next_seq = seq;
            }
            Some(m) => {
                let d = seq.wrapping_sub(m) as i32;
                if d > 0 {
                    self.max_seq = Some(seq);
                } else if self.playing && (seq.wrapping_sub(self.next_seq) as i32) < 0 {
                    // Too late to play.
                    self.mark_late(seq);
                    if self.late_run >= 5 {
                        self.reset();
                        self.max_seq = Some(seq);
                        self.next_seq = seq;
                    } else {
                        self.recycle(packet.data);
                        return;
                    }
                }
            }
        }
        self.late.update(0.0);
        let idx = seq as usize % SLOTS;
        if self.slots[idx].used {
            if self.slots[idx].seq == seq {
                self.recycle(packet.data); // duplicate
                return;
            }
            let old = std::mem::take(&mut self.slots[idx].data);
            self.held -= 1;
            self.recycle(old);
        }
        let slot = &mut self.slots[idx];
        slot.seq = seq;
        slot.pts = packet.pts_us;
        slot.dur_us = dur_us;
        slot.data = packet.data;
        slot.used = true;
        self.held += 1;
        self.max_end_us = self.max_end_us.max(packet.pts_us + dur_us);
    }

    fn mark_late(&mut self, seq: u32) {
        self.late.update(1.0);
        if self.late_run > 0 && seq == self.last_late_seq.wrapping_add(1) {
            self.late_run += 1;
        } else {
            self.late_run = 1;
        }
        self.last_late_seq = seq;
    }

    /// Feed the delay estimator.
    fn observe_transit(&mut self, transit: i64) {
        self.transit[self.est_i] = transit;
        let n = (self.est_n + 1).min(DELAY_RING);
        let min = self.transit[..n].iter().copied().min().unwrap_or(transit);
        let delay = (transit - min).clamp(0, i32::MAX as i64);
        self.delays[self.est_i] = delay as i32;
        self.est_i = (self.est_i + 1) % DELAY_RING;
        self.est_n = n;
        self.est_count += 1;
        if self.est_count.is_multiple_of(5) && n >= 10 {
            self.sorted[..n].copy_from_slice(&self.delays[..n]);
            self.sorted[..n].sort_unstable();
            let p95 = self.sorted[(n * 95 / 100).min(n - 1)] as f64;
            self.p95_us = p95;
            let raw = (p95 + self.margin_us).clamp(self.min_target_us, self.max_target_us);
            if raw > self.target_us {
                self.target_us = raw;
            } else {
                self.target_us += (raw - self.target_us) / 16.0;
            }
        }
    }

    // ---------------------------------------------------------------- output

    fn push_silence(&mut self, frames: usize) {
        let n = frames * 2;
        self.ensure_room(n);
        let n = n.min(RING_CAP - self.r_end);
        self.ring[self.r_end..self.r_end + n].fill(0.0);
        self.r_end += n;
    }

    fn ensure_room(&mut self, floats: usize) {
        if self.r_end + floats > RING_CAP {
            self.ring.copy_within(self.r_pos..self.r_end, 0);
            self.r_end -= self.r_pos;
            self.r_pos = 0;
        }
    }

    fn find_at_or_after(&self, from: u32) -> Option<u32> {
        (0..WINDOW as u32)
            .map(|d| from.wrapping_add(d))
            .find(|&s| {
                let sl = &self.slots[s as usize % SLOTS];
                sl.used && sl.seq == s
            })
    }

    fn take_slot(&mut self, seq: u32) -> Option<(u64, u64, Vec<u8>)> {
        let sl = &mut self.slots[seq as usize % SLOTS];
        if sl.used && sl.seq == seq {
            sl.used = false;
            self.held -= 1;
            Some((sl.pts, sl.dur_us, std::mem::take(&mut sl.data)))
        } else {
            None
        }
    }

    /// Append at least some audio (possibly silence) to the ring.
    fn produce(&mut self) {
        if !self.playing {
            self.try_start();
            if !self.playing {
                self.push_silence(480);
                if self.held > 0 {
                    self.wait_us += 10_000;
                } else {
                    self.wait_us = 0;
                }
                return;
            }
        }
        // Playing: loop in case we only skipped stale packets.
        for _ in 0..8 {
            if self.produce_playing() {
                return;
            }
            if !self.playing {
                break;
            }
        }
        self.push_silence(480);
    }

    fn try_start(&mut self) {
        let Some(max) = self.max_seq else { return };
        // Oldest fresh packet.
        let mut best: Option<(i32, u32)> = None;
        for i in 0..SLOTS {
            if !self.slots[i].used {
                continue;
            }
            let seq = self.slots[i].seq;
            if self.slots[i].pts + self.slots[i].dur_us <= self.end_pts_us {
                // Entirely in the already played past.
                if let Some((_, _, d)) = self.take_slot(seq) {
                    self.recycle(d);
                }
                self.late.update(1.0);
                continue;
            }
            let rel = seq.wrapping_sub(max) as i32;
            if best.is_none_or(|(r, _)| rel < r) {
                best = Some((rel, seq));
            }
        }
        let Some((_, seq)) = best else { return };
        let sl = &self.slots[seq as usize % SLOTS];
        let level = self.max_end_us.saturating_sub(sl.pts) as f64;
        if level >= self.target_us || self.wait_us as f64 >= self.target_us {
            self.next_seq = seq;
            self.end_pts_us = sl.pts;
            self.playing = true;
            self.starve = 0;
            self.lv_n = 0;
            self.late_run = 0;
        }
    }

    /// One decode step while playing. Returns false when it only skipped.
    fn produce_playing(&mut self) -> bool {
        let ch = self.ch;
        if let Some((pts, dur_us, data)) = self.take_slot(self.next_seq) {
            // Already covered by concealment?
            let overlap = self.end_pts_us.saturating_sub(pts);
            if overlap >= dur_us {
                self.recycle(data);
                self.late.update(1.0);
                self.next_seq = self.next_seq.wrapping_add(1);
                return false;
            }
            let gap = pts as i64 - self.end_pts_us as i64;
            if gap > 25_000 {
                let g = gap.min(MAX_GAP_SILENCE_US) as u64;
                self.push_silence((g * 48 / 1000) as usize);
            }
            let level = self.max_end_us.saturating_sub(pts) as i64;
            let res = self
                .dec
                .decode_float(&data, &mut self.scratch[..MAX_DECODE * ch], false);
            self.recycle(data);
            self.next_seq = self.next_seq.wrapping_add(1);
            let Ok(n) = res else { return false };
            self.last_n = n;
            self.starve = 0;
            self.loss.update(0.0);
            self.concealed.update(0.0);
            let skip = if overlap > 5_000 {
                (overlap * 48 / 1000) as usize
            } else {
                0
            };
            self.append_decoded(n, skip.min(n.saturating_sub(1)), Some(level));
            self.end_pts_us = pts + frames_to_us(n);
            return true;
        }
        // Missing.
        if let Some(nxt) = self.find_at_or_after(self.next_seq.wrapping_add(1)) {
            let k = nxt.wrapping_sub(self.next_seq);
            if k > 8 {
                // Big hole: skip it; silence comes from the pts gap.
                for _ in 0..k {
                    self.loss.update(1.0);
                }
                self.next_seq = nxt;
                return false;
            }
            let n = self.last_n.min(FRAME_SAMPLES * 6);
            self.loss.update(1.0);
            self.concealed.update(1.0);
            let res = if k == 1 {
                let sl = &self.slots[nxt as usize % SLOTS];
                self.dec
                    .decode_float(&sl.data, &mut self.scratch[..n * ch], true)
            } else {
                self.dec
                    .decode_float(&[], &mut self.scratch[..n * ch], false)
            };
            let n = res.unwrap_or(0);
            self.append_decoded(n, 0, None);
            self.end_pts_us += frames_to_us(n);
            self.next_seq = self.next_seq.wrapping_add(1);
            return true;
        }
        // Starved / DTX.
        if self.starve < MAX_PLC {
            self.starve += 1;
            let n = self.last_n.min(FRAME_SAMPLES * 6);
            self.concealed.update(1.0);
            let n = self
                .dec
                .decode_float(&[], &mut self.scratch[..n * ch], false)
                .unwrap_or(0);
            self.append_decoded(n, 0, None);
            self.end_pts_us += frames_to_us(n);
            true
        } else {
            self.playing = false;
            self.wait_us = 0;
            false
        }
    }

    /// Convert `scratch[..n*ch]` to stereo, optionally time-adjust, append.
    fn append_decoded(&mut self, n: usize, skip: usize, level: Option<i64>) {
        let ch = self.ch;
        self.tmp.clear();
        for i in skip..n {
            if ch == 1 {
                let s = self.scratch[i];
                self.tmp.push(s);
                self.tmp.push(s);
            } else {
                self.tmp.push(self.scratch[i * 2]);
                self.tmp.push(self.scratch[i * 2 + 1]);
            }
        }
        if let Some(level) = level {
            self.level_control(level);
        }
        let len = self.tmp.len();
        self.ensure_room(len);
        let len = len.min(RING_CAP - self.r_end);
        self.ring[self.r_end..self.r_end + len].copy_from_slice(&self.tmp[..len]);
        self.r_end += len;
    }

    fn level_control(&mut self, level: i64) {
        self.levels[self.lv_i] = level;
        self.lv_i = (self.lv_i + 1) % LEVEL_RING;
        self.lv_n = (self.lv_n + 1).min(LEVEL_RING);
        if self.lv_n < LEVEL_RING || self.tmp.len() < 4 * ADJUST_FRAMES * 2 {
            return;
        }
        let min = *self.levels.iter().min().unwrap() as f64;
        // Desired worst-case (window minimum) level: the target is the playout
        // offset p95 + margin; B_min = offset - p95 + one frame.
        let want = (self.target_us - self.p95_us + FRAME_US as f64).max(FRAME_US as f64);
        let d_us = frames_to_us(ADJUST_FRAMES) as i64;
        let quiet = self.tmp.iter().all(|s| s.abs() < 0.015);
        if min > want + self.hyst_us {
            let urgent = min > want + 3.0 * self.hyst_us;
            if quiet || urgent {
                self.time_drop();
                for l in self.levels.iter_mut() {
                    *l -= d_us;
                }
            }
        } else if min < want {
            // Standing deficit: repeat 5 ms (any frame if far below).
            let urgent = min < want - self.hyst_us / 2.0;
            if quiet || urgent {
                self.time_insert();
                for l in self.levels.iter_mut() {
                    *l += d_us;
                }
            }
        }
    }

    /// Remove 5 ms by cross-fading over a 2.5 ms region.
    fn time_drop(&mut self) {
        let m = self.tmp.len() / 2;
        let a = m / 2;
        let d = ADJUST_FRAMES;
        for i in 0..XFADE {
            let w = (i as f32 + 0.5) / XFADE as f32;
            for c in 0..2 {
                let x = self.tmp[(a + i) * 2 + c];
                let y = self.tmp[(a + d + i) * 2 + c];
                self.tmp[(a + i) * 2 + c] = x * (1.0 - w) + y * w;
            }
        }
        self.tmp
            .copy_within((a + d + XFADE) * 2..m * 2, (a + XFADE) * 2);
        self.tmp.truncate((m - d) * 2);
    }

    /// Repeat 5 ms with a 2.5 ms cross-fade.
    fn time_insert(&mut self) {
        let m = self.tmp.len() / 2;
        let a = m / 2;
        let d = ADJUST_FRAMES;
        self.tmp.resize((m + d) * 2, 0.0);
        self.tmp.copy_within(a * 2..m * 2, (a + d) * 2);
        for i in 0..d {
            for c in 0..2 {
                let rep = self.tmp[(a - d + i) * 2 + c];
                self.tmp[(a + i) * 2 + c] = if i < XFADE {
                    let w = (i as f32 + 0.5) / XFADE as f32;
                    let orig = self.tmp[(a + d + i) * 2 + c];
                    orig * (1.0 - w) + rep * w
                } else {
                    rep
                };
            }
        }
    }
}

fn frames_to_us(frames: usize) -> u64 {
    frames as u64 * 1_000_000 / AUDIO_SAMPLE_RATE as u64
}
