//! Network-side half of the consumer: draining the queue, reordering and delay estimation.

use super::*;

impl JitterConsumer {
    // ---------------------------------------------------------------- ingest

    pub(super) fn drain(&mut self) {
        while let Some(rx) = self.shared.queue.pop() {
            self.ingest(rx);
        }
    }

    pub(super) fn recycle(&self, v: Vec<u8>) {
        let _ = self.shared.recycle.push(v);
    }

    pub(super) fn reset(&mut self) {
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

    pub(super) fn ingest(&mut self, rx: Rx) {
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

    pub(super) fn mark_late(&mut self, seq: u32) {
        self.late.update(1.0);
        if self.late_run > 0 && seq == self.last_late_seq.wrapping_add(1) {
            self.late_run += 1;
        } else {
            self.late_run = 1;
        }
        self.last_late_seq = seq;
    }

    /// Feed the delay estimator.
    pub(super) fn observe_transit(&mut self, transit: i64) {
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
}
