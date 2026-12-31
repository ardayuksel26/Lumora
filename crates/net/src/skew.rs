//! Clock-skew detection. A room message with a valid signature that fails only the time window
//! means the sender's clock and ours disagree, or that somebody replays an old packet. A replay
//! is told apart by requiring a streak of rejections that behaves like a live clock: newer
//! timestamps each time, a steady offset, spread over a few seconds, and nothing newer ever
//! accepted from that sender.

use iroh::PublicKey;
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

/// Rejections needed in a row ...
const MIN_STREAK: u32 = 3;
/// ... spread over at least this long (a burst of captured packets does not count).
const MIN_SPAN: Duration = Duration::from_secs(4);
/// How far the offset may wander inside one streak.
const OFFSET_TOLERANCE_MS: u64 = 30_000;
/// A sender we accepted a message from this recently has a fine clock.
const RECENTLY_GOOD: Duration = Duration::from_secs(30);
const REPORT_EVERY: Duration = Duration::from_secs(60);
const MAX_SENDERS: usize = 64;

#[derive(Default)]
struct Sender {
    /// Newest accepted timestamp and when we accepted it.
    good: Option<(u64, Instant)>,
    streak: u32,
    since: Option<Instant>,
    last_ts: u64,
    offset_ms: i64,
}

/// One per room.
#[derive(Default)]
pub struct SkewDetector {
    senders: HashMap<PublicKey, Sender>,
    reported: Option<Instant>,
}

impl SkewDetector {
    fn entry(&mut self, from: PublicKey) -> Option<&mut Sender> {
        if self.senders.len() >= MAX_SENDERS && !self.senders.contains_key(&from) {
            return None;
        }
        Some(self.senders.entry(from).or_default())
    }

    /// A fresh message of `from` was accepted.
    pub fn accepted(&mut self, from: PublicKey, ts_ms: u64, now: Instant) {
        if let Some(s) = self.entry(from) {
            let newest = s.good.map_or(ts_ms, |(t, _)| t.max(ts_ms));
            s.good = Some((newest, now));
            s.streak = 0;
        }
    }

    /// An authentic message of `from` fell outside the time window. Returns our lead over the
    /// sender in seconds (negative = we are behind) when it should be reported.
    pub fn rejected(&mut self, from: PublicKey, ts_ms: u64, now_ms: u64, now: Instant) -> Option<i64> {
        let reported = self.reported;
        let s = self.entry(from)?;
        if let Some((newest, at)) = s.good
            && (ts_ms <= newest || now.duration_since(at) < RECENTLY_GOOD)
        {
            return None;
        }
        // `ts_ms` is whatever the sender put there: no plain arithmetic on it.
        let signed = |ms: u64| i64::try_from(ms).unwrap_or(i64::MAX);
        let offset = signed(now_ms).saturating_sub(signed(ts_ms));
        if s.streak > 0 && ts_ms <= s.last_ts {
            return None; // the same or an older packet again
        }
        if s.streak == 0 || offset.abs_diff(s.offset_ms) > OFFSET_TOLERANCE_MS {
            s.streak = 0;
            s.since = Some(now);
            s.offset_ms = offset;
        }
        s.streak += 1;
        s.last_ts = ts_ms;
        let spread = s.since.is_some_and(|t| now.duration_since(t) >= MIN_SPAN);
        if s.streak < MIN_STREAK || !spread || reported.is_some_and(|t| now.duration_since(t) < REPORT_EVERY) {
            return None;
        }
        self.reported = Some(now);
        Some(offset / 1000)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WALL: u64 = 1_000_000_000_000;

    fn peer() -> PublicKey {
        iroh::SecretKey::generate().public()
    }

    /// Feeds one Hello every 5 s from a sender whose clock is `behind_ms` behind ours.
    fn run(d: &mut SkewDetector, p: PublicKey, t0: Instant, range: std::ops::Range<u64>, behind_ms: i64) -> Vec<(u64, i64)> {
        range
            .filter_map(|i| {
                let now_ms = WALL + i * 5000;
                let ts = (now_ms as i64 - behind_ms) as u64;
                d.rejected(p, ts, now_ms, t0 + Duration::from_secs(i * 5)).map(|s| (i, s))
            })
            .collect()
    }

    #[test]
    fn reports_after_a_streak_then_once_a_minute() {
        let (mut d, p, t0) = (SkewDetector::default(), peer(), Instant::now());
        let out = run(&mut d, p, t0, 0..27, 600_000);
        assert_eq!(out, vec![(2, 600), (14, 600), (26, 600)]);
    }

    #[test]
    fn absurd_timestamps_do_not_overflow() {
        let (mut d, t0) = (SkewDetector::default(), Instant::now());
        for ts in [0, 1 << 63, (1 << 63) - 1, u64::MAX] {
            let p = peer();
            for i in 0..4u64 {
                let at = t0 + Duration::from_secs(i * 5);
                d.rejected(p, ts.saturating_add(i), WALL, at);
            }
            // ... and a streak that swings between the extremes
            d.rejected(p, u64::MAX, u64::MAX, t0 + Duration::from_secs(30));
            d.rejected(p, 1 << 63, 0, t0 + Duration::from_secs(35));
        }
    }

    #[test]
    fn behind_is_negative() {
        let (mut d, p, t0) = (SkewDetector::default(), peer(), Instant::now());
        assert_eq!(run(&mut d, p, t0, 0..3, -180_000), vec![(2, -180)]);
    }

    #[test]
    fn replays_do_not_report() {
        let (mut d, p, t0) = (SkewDetector::default(), peer(), Instant::now());
        // One packet replayed over and over.
        for i in 0..10u64 {
            let now = t0 + Duration::from_secs(i * 5);
            assert_eq!(d.rejected(p, WALL - 600_000, WALL + i * 5000, now), None);
        }
        // A burst of distinct captured packets.
        let q = peer();
        for i in 0..10u64 {
            assert_eq!(d.rejected(q, WALL - 600_000 + i * 5000, WALL, t0), None);
        }
        // Old packets replayed in a burst-free but irregular way (offset jumps).
        let r = peer();
        for i in 0..10u64 {
            let now = t0 + Duration::from_secs(i * 5);
            assert_eq!(d.rejected(r, WALL - 3_600_000 + i * 100_000, WALL + i * 5000, now), None);
        }
    }

    #[test]
    fn a_known_good_sender_is_not_flagged_for_older_packets() {
        let (mut d, p, t0) = (SkewDetector::default(), peer(), Instant::now());
        d.accepted(p, WALL, t0);
        // Older than what we already accepted: a replay, however long it goes on.
        for i in 0..20u64 {
            let now = t0 + Duration::from_secs(40 + i * 5);
            assert_eq!(d.rejected(p, WALL - 900_000 + i * 5000, WALL + 40_000 + i * 5000, now), None);
        }
    }

    #[test]
    fn a_clock_that_jumps_is_reported_after_a_while() {
        let (mut d, p, t0) = (SkewDetector::default(), peer(), Instant::now());
        d.accepted(p, WALL, t0);
        // Their clock jumped 10 minutes ahead.
        let out = run(&mut d, p, t0, 1..12, -600_000);
        assert_eq!(out.len(), 1);
        assert!(out[0].0 >= 6, "not before the sender stopped being recently good: {out:?}");
    }
}
