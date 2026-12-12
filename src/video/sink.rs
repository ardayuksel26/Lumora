//! Latest-frame-wins hand-off between decoder threads and the UI.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use lumora_proto::VideoFrame;
use tokio::sync::Notify;

#[derive(Debug)]
struct Inner {
    /// Process-unique id; keys per-widget GPU state and wakeup subscriptions.
    id: u64,
    /// Newest frame and its id. Ids start at 1 and strictly increase.
    slot: Mutex<Option<(u64, Arc<VideoFrame>)>>,
    next_id: AtomicU64,
    /// One stored permit => any number of pushes between two UI wakeups coalesce into one.
    notify: Notify,
    pushed: AtomicU64,
    /// Frames actually uploaded to the GPU by the video widget.
    presented: AtomicU64,
    /// While a video widget polls this sink on its own redraw timer, the time
    /// (ms since [`epoch`], never 0) until which that is guaranteed. The wakeup
    /// subscriptions stay silent meanwhile, so no `Message` (and no `view()`
    /// rebuild) is produced per frame.
    polled_until_ms: AtomicU64,
}

fn epoch() -> Instant {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    *EPOCH.get_or_init(Instant::now)
}

/// Milliseconds since the process-wide epoch, offset so that it is never 0.
fn now_ms() -> u64 {
    epoch().elapsed().as_millis() as u64 + 1
}

/// Clonable, thread-safe frame mailbox with a single slot. Producers call
/// [`push`](Self::push) from any thread; a newer frame silently replaces an
/// unconsumed older one, so nothing ever queues up (latency stays minimal).
#[derive(Debug, Clone)]
pub struct FrameSink(Arc<Inner>);

impl Default for FrameSink {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameSink {
    pub fn new() -> Self {
        static NEXT_SINK: AtomicU64 = AtomicU64::new(1);
        Self(Arc::new(Inner {
            id: NEXT_SINK.fetch_add(1, Ordering::Relaxed),
            slot: Mutex::new(None),
            next_id: AtomicU64::new(1),
            notify: Notify::new(),
            pushed: AtomicU64::new(0),
            presented: AtomicU64::new(0),
            polled_until_ms: AtomicU64::new(0),
        }))
    }

    pub fn id(&self) -> u64 {
        self.0.id
    }

    /// Stores `frame` as the newest one and wakes the UI. Never blocks for long.
    pub fn push(&self, frame: Arc<VideoFrame>) {
        let id = self.0.next_id.fetch_add(1, Ordering::Relaxed);
        {
            let mut slot = self.0.slot.lock().unwrap_or_else(|e| e.into_inner());
            *slot = Some((id, frame));
        }
        self.0.pushed.fetch_add(1, Ordering::Relaxed);
        self.0.notify.notify_one();
    }

    /// Newest frame with its id (the widget uploads only when the id changed).
    pub fn latest(&self) -> Option<(u64, Arc<VideoFrame>)> {
        self.0.slot.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Id of the newest frame without cloning it.
    pub fn latest_id(&self) -> Option<u64> {
        self.0.slot.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|(id, _)| *id)
    }

    /// Called by the video widget: it promises to look at this sink again within `within`.
    pub(crate) fn mark_polled(&self, within: Duration) {
        epoch();
        self.0.polled_until_ms.store(now_ms() + within.as_millis() as u64, Ordering::SeqCst);
    }

    /// Called by the video widget when it stops polling (stream idle).
    pub(crate) fn stop_polled(&self) {
        self.0.polled_until_ms.store(0, Ordering::SeqCst);
    }

    /// True while a widget is polling this sink itself (wakeups are then redundant).
    /// Expires on its own, so a widget that disappeared cannot mute wakeups for long.
    pub fn is_polled(&self) -> bool {
        let until = self.0.polled_until_ms.load(Ordering::SeqCst);
        until != 0 && now_ms() < until
    }

    /// Drops the stored frame (e.g. when switching streams).
    #[allow(dead_code)] // each watch now gets its own sink, dropped on stop; kept for tests
    pub fn clear(&self) {
        *self.0.slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Resolves when at least one frame was pushed since the last call.
    pub async fn changed(&self) {
        self.0.notify.notified().await;
    }

    pub(crate) fn mark_presented(&self) {
        self.0.presented.fetch_add(1, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub fn pushed_count(&self) -> u64 {
        self.0.pushed.load(Ordering::Relaxed)
    }

    pub fn presented_count(&self) -> u64 {
        self.0.presented.load(Ordering::Relaxed)
    }
}

/// What a video widget should do after a redraw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pace {
    /// Look again at this instant (and keep the wakeup subscription quiet).
    PollAt(Instant),
    /// The stream is idle: stop polling and let the wakeup subscription restart it.
    Stop,
}

/// Decides when a video widget redraws on its own, so frames show up without a
/// `Message`.
///
/// Pacing policy (per received frame, steady state):
/// 1. A new frame was seen: sleep until shortly before the next one is
///    expected (`smoothed interval - LEAD`, clamped to `MIN_WAIT..=MAX_WAIT`,
///    so slow streams sleep up to 200 ms instead of redrawing at vsync rate).
/// 2. Wake there and poll with a short period (`RETRY`). At most `MAX_MISSES`
///    redraws without a new frame are spent per gap (the wake plus two polls,
///    roughly 6 ms): a frame that is merely a bit late is still caught.
/// 3. Still nothing: return [`Pace::Stop`]. The caller clears the sink's
///    `polled` flag, so the wakeup subscription fires once on the next push
///    (one `Message`, one redraw per gap). That redraw sees a new frame and
///    re-enters step 1, i.e. polling resumes by itself once frames are steady.
///
/// A steady stream therefore costs about two redraws per frame (the timed wake
/// and the one that picks the frame up), a bursty/slow one at most four, and an
/// idle one none. Redraws caused by other UI activity before the wake is due do
/// not consume the miss budget and re-arm the same wake time. After `IDLE`
/// without frames the history is dropped.
#[derive(Debug, Default)]
pub(crate) struct Pacer {
    last_new: Option<Instant>,
    /// Smoothed time between new frames.
    interval: Option<Duration>,
    /// Redraws without a new frame since the last new frame.
    misses: u8,
}

impl Pacer {
    /// No new frame for this long: the stream is considered idle.
    const IDLE: Duration = Duration::from_millis(250);
    /// Re-check period right around an expected frame.
    const RETRY: Duration = Duration::from_millis(3);
    /// Wake this much before the expected next frame.
    const LEAD: Duration = Duration::from_millis(3);
    /// Bounds of the first wait after a frame.
    const MIN_WAIT: Duration = Duration::from_millis(2);
    const MAX_WAIT: Duration = Duration::from_millis(200);
    /// Fruitless redraws allowed per gap before parking (wake + 2 polls).
    const MAX_MISSES: u8 = 3;
    /// Assumed frame interval before one has been measured.
    const DEFAULT_INTERVAL: Duration = Duration::from_millis(16);

    fn first_wait(&self) -> Duration {
        self.interval.unwrap_or(Self::DEFAULT_INTERVAL).saturating_sub(Self::LEAD).clamp(Self::MIN_WAIT, Self::MAX_WAIT)
    }

    /// Call on every redraw; `new_frame` tells whether a frame newer than the last seen exists.
    pub(crate) fn on_redraw(&mut self, now: Instant, new_frame: bool) -> Pace {
        if new_frame {
            if let Some(last) = self.last_new {
                let dt = now.saturating_duration_since(last);
                if dt < Self::IDLE {
                    let dt = dt.max(Duration::from_millis(4));
                    self.interval = Some(self.interval.map_or(dt, |i| (i * 3 + dt) / 4));
                } else {
                    // The stream restarted after a pause: forget the old rhythm.
                    self.interval = None;
                }
            }
            self.last_new = Some(now);
            self.misses = 0;
            return Pace::PollAt(now + self.first_wait());
        }
        let Some(last) = self.last_new else { return Pace::Stop };
        if now.saturating_duration_since(last) > Self::IDLE {
            self.last_new = None;
            self.interval = None;
            self.misses = 0;
            return Pace::Stop;
        }
        // Unrelated redraw before the planned wake: keep waiting, spend nothing.
        let due = last + self.first_wait();
        if self.misses == 0 && now + Duration::from_millis(1) < due {
            return Pace::PollAt(due);
        }
        self.misses = self.misses.saturating_add(1);
        if self.misses >= Self::MAX_MISSES {
            Pace::Stop
        } else {
            Pace::PollAt(now + Self::RETRY)
        }
    }

    /// How long the sink must stay marked as polled after scheduling `at`.
    pub(crate) fn guarantee(now: Instant, at: Instant) -> Duration {
        at.saturating_duration_since(now) + Duration::from_millis(60)
    }
}

/// Turns the presented counter into frames per second, once per poll.
#[derive(Debug)]
pub struct FpsMeter {
    last_count: u64,
    last_at: Instant,
    pub fps: f32,
}

impl Default for FpsMeter {
    fn default() -> Self {
        Self { last_count: 0, last_at: Instant::now(), fps: 0.0 }
    }
}

impl FpsMeter {
    pub fn sample(&mut self, count: u64) -> f32 {
        let dt = self.last_at.elapsed().as_secs_f32();
        if dt > 0.05 {
            self.fps = count.saturating_sub(self.last_count) as f32 / dt;
            self.last_count = count;
            self.last_at = Instant::now();
        }
        self.fps
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Simulates a stream with frames every `gap_ms`; returns (redraws, frames, parked gaps).
    fn simulate(gap_ms: u64, frames: u32) -> (u32, u32, u32) {
        let t0 = Instant::now();
        let mut p = Pacer::default();
        let gap = Duration::from_millis(gap_ms);
        let (mut redraws, mut parked) = (0u32, 0u32);
        let mut now = t0;
        let mut pace = p.on_redraw(now, true);
        redraws += 1;
        for n in 1..=frames {
            let frame_at = t0 + gap * n;
            // Redraws while polling happen at the scheduled instants before the frame lands.
            loop {
                match pace {
                    Pace::PollAt(at) if at < frame_at => {
                        now = at;
                        redraws += 1;
                        pace = p.on_redraw(now, false);
                    }
                    Pace::PollAt(_) => break,
                    Pace::Stop => {
                        parked += 1;
                        break;
                    }
                }
            }
            // The frame is noticed either by a poll or by the subscription wake.
            now = match pace {
                Pace::PollAt(at) => at.max(frame_at),
                Pace::Stop => frame_at,
            };
            redraws += 1;
            pace = p.on_redraw(now, true);
        }
        (redraws, frames, parked)
    }

    #[test]
    fn pacer_polls_while_frames_flow_then_stops() {
        let t0 = Instant::now();
        let mut p = Pacer::default();
        assert_eq!(p.on_redraw(t0, false), Pace::Stop); // nothing ever arrived
        let (redraws, frames, _) = simulate(16, 60);
        assert!(redraws <= frames * 2 + 2, "{redraws} redraws for {frames} frames");
        // No frame for longer than IDLE: stop, and restart cleanly on the next one.
        let mut now = t0;
        assert!(matches!(p.on_redraw(now, true), Pace::PollAt(_)));
        now += Pacer::IDLE + Duration::from_millis(10);
        assert_eq!(p.on_redraw(now, false), Pace::Stop);
        assert!(matches!(p.on_redraw(now + Duration::from_millis(1), true), Pace::PollAt(_)));
    }

    #[test]
    fn pacer_low_fps_stream_is_cheap() {
        // 10 fps (static screen share): at most ~2 redraws per frame in steady state.
        let (redraws, frames, _) = simulate(100, 50);
        assert!(redraws <= frames * 2 + 3, "{redraws} redraws for {frames} frames");
        // 5 fps with jittery arrival still stays well under vsync-rate polling.
        let (redraws, frames, _) = simulate(200, 20);
        assert!(redraws <= frames * 4, "{redraws} redraws for {frames} frames");
    }

    #[test]
    fn pacer_parks_after_grace_window() {
        let t0 = Instant::now();
        let mut p = Pacer::default();
        p.on_redraw(t0, true);
        let mut now = t0;
        let mut polls = 0;
        // Frame never arrives: wake + at most 2 polls, then Stop; later redraws stay Stop.
        while let Pace::PollAt(at) = p.on_redraw(now, false) {
            now = at;
            polls += 1;
            assert!(polls <= 3, "must stop within the grace window");
        }
        assert!(polls <= 3);
        assert!(now - t0 <= Duration::from_millis(16 + 8));
        assert_eq!(p.on_redraw(now + Duration::from_millis(5), false), Pace::Stop);
        assert_eq!(p.on_redraw(now + Duration::from_millis(100), false), Pace::Stop);
        // A late frame re-enters polling.
        assert!(matches!(p.on_redraw(now + Duration::from_millis(120), true), Pace::PollAt(_)));
    }

    #[test]
    fn pacer_unrelated_redraw_does_not_burn_budget() {
        let t0 = Instant::now();
        let mut p = Pacer::default();
        p.on_redraw(t0, true);
        p.on_redraw(t0 + Duration::from_millis(16), true);
        let due = match p.on_redraw(t0 + Duration::from_millis(17), false) {
            Pace::PollAt(at) => at,
            Pace::Stop => panic!("should keep waiting"),
        };
        assert_eq!(p.on_redraw(t0 + Duration::from_millis(20), false), Pace::PollAt(due));
    }

    #[test]
    fn pacer_sleep_is_bounded() {
        let t0 = Instant::now();
        let mut p = Pacer::default();
        // A very slow stream: the first wait follows the gap but never exceeds 200 ms.
        p.on_redraw(t0, true);
        let now = t0 + Duration::from_millis(240);
        match p.on_redraw(now, true) {
            Pace::PollAt(at) => assert!(at - now <= Pacer::MAX_WAIT),
            Pace::Stop => panic!("should poll"),
        }
        // Fast stream: wakes slightly before the expected frame.
        let mut p = Pacer::default();
        p.on_redraw(t0, true);
        let now = t0 + Duration::from_millis(100);
        match p.on_redraw(now, true) {
            Pace::PollAt(at) => assert!(at - now >= Duration::from_millis(90) && at - now <= Duration::from_millis(100)),
            Pace::Stop => panic!("should poll"),
        }
    }

    #[test]
    fn polled_flag_expires_and_clears() {
        let s = FrameSink::new();
        assert!(!s.is_polled());
        s.mark_polled(Duration::from_millis(500));
        assert!(s.is_polled());
        s.stop_polled();
        assert!(!s.is_polled());
        s.mark_polled(Duration::ZERO);
        std::thread::sleep(Duration::from_millis(5));
        assert!(!s.is_polled());
    }

    #[test]
    fn latest_id_tracks_pushes() {
        let s = FrameSink::new();
        assert_eq!(s.latest_id(), None);
        let f = Arc::new(VideoFrame { width: 2, height: 2, y: vec![0; 4], y_stride: 2, uv: vec![0; 2], uv_stride: 2, pts_us: 0 });
        s.push(f.clone());
        s.push(f);
        assert_eq!(s.latest_id(), Some(2));
    }

    fn frame(pts: u64) -> Arc<VideoFrame> {
        Arc::new(VideoFrame { width: 2, height: 2, y: vec![0; 4], y_stride: 2, uv: vec![128; 2], uv_stride: 2, pts_us: pts })
    }

    #[test]
    fn latest_wins() {
        let s = FrameSink::new();
        assert!(s.latest().is_none());
        s.push(frame(1));
        s.push(frame(2));
        s.push(frame(3));
        let (id, f) = s.latest().unwrap();
        assert_eq!(f.pts_us, 3);
        assert_eq!(id, 3);
        assert_eq!(s.pushed_count(), 3);
        s.clear();
        assert!(s.latest().is_none());
    }

    #[test]
    fn ids_increase_across_clones() {
        let a = FrameSink::new();
        let b = a.clone();
        a.push(frame(1));
        let id1 = b.latest().unwrap().0;
        b.push(frame(2));
        assert!(a.latest().unwrap().0 > id1);
    }

    #[tokio::test]
    async fn pushes_coalesce_into_one_wakeup() {
        let s = FrameSink::new();
        s.push(frame(1));
        s.push(frame(2));
        s.changed().await; // permit stored by the pushes
        let second = tokio::time::timeout(std::time::Duration::from_millis(50), s.changed()).await;
        assert!(second.is_err(), "second wakeup must not fire without a new push");
    }

    #[test]
    fn push_from_threads() {
        let s = FrameSink::new();
        let hs: Vec<_> = (0..4)
            .map(|t| {
                let s = s.clone();
                std::thread::spawn(move || (0..100).for_each(|i| s.push(frame(t * 100 + i))))
            })
            .collect();
        hs.into_iter().for_each(|h| h.join().unwrap());
        assert_eq!(s.pushed_count(), 400);
        assert_eq!(s.latest().unwrap().0, 400);
    }
}
