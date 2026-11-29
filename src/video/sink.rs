//! Latest-frame-wins hand-off between decoder threads and the UI.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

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

    /// Drops the stored frame (e.g. when switching streams).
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
