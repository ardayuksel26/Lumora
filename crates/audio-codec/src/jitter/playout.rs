//! Audio-thread half of the consumer: producing playout audio, FEC/PLC and drop/insert.

use super::*;

impl JitterConsumer {
    // ---------------------------------------------------------------- output

    pub(super) fn push_silence(&mut self, frames: usize) {
        let n = frames * 2;
        self.ensure_room(n);
        let n = n.min(RING_CAP - self.r_end);
        self.ring[self.r_end..self.r_end + n].fill(0.0);
        self.r_end += n;
    }

    pub(super) fn ensure_room(&mut self, floats: usize) {
        if self.r_end + floats > RING_CAP {
            self.ring.copy_within(self.r_pos..self.r_end, 0);
            self.r_end -= self.r_pos;
            self.r_pos = 0;
        }
    }

    pub(super) fn find_at_or_after(&self, from: u32) -> Option<u32> {
        (0..WINDOW as u32)
            .map(|d| from.wrapping_add(d))
            .find(|&s| {
                let sl = &self.slots[s as usize % SLOTS];
                sl.used && sl.seq == s
            })
    }

    pub(super) fn take_slot(&mut self, seq: u32) -> Option<(u64, u64, Vec<u8>)> {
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
    pub(super) fn produce(&mut self) {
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

    pub(super) fn try_start(&mut self) {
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
    pub(super) fn produce_playing(&mut self) -> bool {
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
    pub(super) fn append_decoded(&mut self, n: usize, skip: usize, level: Option<i64>) {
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

    pub(super) fn level_control(&mut self, level: i64) {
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
    pub(super) fn time_drop(&mut self) {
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
    pub(super) fn time_insert(&mut self) {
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
