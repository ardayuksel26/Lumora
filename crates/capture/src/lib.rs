//! lumora-capture: screen / window capture.
//!
//! Windows implementation uses Windows.Graphics.Capture (WGC) with a D3D11
//! staging-texture readback. Other platforms return an error for now.

mod util;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use self::windows as platform;

#[cfg(not(windows))]
mod unsupported;
#[cfg(not(windows))]
use self::unsupported as platform;

pub use lumora_proto::{CaptureSource, CaptureTarget, CapturedFrame, Thumbnail};
pub use util::{Pacer, THUMB_MAX_W, WindowFacts, downscale_bgra_to_rgba, is_shareable_window};

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Lists shareable monitors ("Ekran 1", ... primary first) followed by
/// top-level windows in z-order. With `thumbnails`, each entry gets a preview
/// of at most [`THUMB_MAX_W`] pixels width. Blocking; call from a worker thread.
pub fn list_sources(thumbnails: bool) -> anyhow::Result<Vec<CaptureSource>> {
    platform::list_sources(thumbnails)
}

/// Running capture-time statistics (cheap, lock-free).
#[derive(Debug, Default)]
pub struct CaptureStatsInner {
    pub frames: AtomicU64,
    pub readback_us_total: AtomicU64,
    pub readback_us_max: AtomicU64,
}

/// Snapshot of [`CaptureSession::stats`].
#[derive(Debug, Clone, Copy, Default)]
pub struct CaptureStats {
    /// Frames handed to `on_frame` (including idle re-deliveries).
    pub frames: u64,
    /// Average GPU->CPU readback (copy + map + memcpy into the Vec), microseconds.
    pub avg_readback_us: u64,
    pub max_readback_us: u64,
}

/// A running capture. Dropping it stops capturing and joins the capture thread.
pub struct CaptureSession {
    _inner: platform::Session,
    stats: Arc<CaptureStatsInner>,
}

impl CaptureSession {
    /// Stop capturing (same as dropping).
    pub fn stop(self) {
        drop(self);
    }

    pub fn stats(&self) -> CaptureStats {
        let frames = self.stats.frames.load(Ordering::Relaxed);
        let total = self.stats.readback_us_total.load(Ordering::Relaxed);
        CaptureStats {
            frames,
            avg_readback_us: total.checked_div(frames).unwrap_or(0),
            max_readback_us: self.stats.readback_us_max.load(Ordering::Relaxed),
        }
    }
}

/// Starts capturing `target`.
///
/// `on_frame` is called on the capture thread (never concurrently) with BGRA8
/// frames, at most `max_fps` per second. If nothing changes, the last frame is
/// re-delivered once per second. `on_closed` is called once (on the capture
/// thread) if the target goes away; capture then stops by itself. It is not
/// called on an explicit stop/drop.
pub fn start(
    target: CaptureTarget,
    max_fps: u32,
    on_frame: impl FnMut(CapturedFrame) + Send + 'static,
    on_closed: impl FnOnce() + Send + 'static,
) -> anyhow::Result<CaptureSession> {
    let stats = Arc::new(CaptureStatsInner::default());
    let inner = platform::start(target, max_fps, Box::new(on_frame), Box::new(on_closed), stats.clone())?;
    Ok(CaptureSession { _inner: inner, stats })
}
