//! Platform independent helpers (pure functions, unit tested).

use lumora_proto::Thumbnail;
use std::time::{Duration, Instant};

/// Maximum thumbnail width in pixels.
pub const THUMB_MAX_W: u32 = 320;

/// Box-filter downscale of a BGRA8 image into an RGBA8 thumbnail whose width is
/// at most `max_w` (aspect kept, never upscaled). Alpha is forced to 255.
/// Returns `None` for empty / inconsistent input.
pub fn downscale_bgra_to_rgba(
    src: &[u8],
    width: u32,
    height: u32,
    stride: usize,
    max_w: u32,
) -> Option<Thumbnail> {
    if width == 0 || height == 0 || max_w == 0 {
        return None;
    }
    let (w, h) = (width as usize, height as usize);
    if stride < w * 4 || src.len() < stride * (h - 1) + w * 4 {
        return None;
    }
    let (tw, th) = if width <= max_w {
        (width, height)
    } else {
        let th = ((height as u64 * max_w as u64) / width as u64).max(1) as u32;
        (max_w, th)
    };
    let (tw_u, th_u) = (tw as usize, th as usize);
    let mut out = vec![0u8; tw_u * th_u * 4];
    let x_edges: Vec<usize> = (0..=tw_u).map(|i| i * w / tw_u).collect();
    for ty in 0..th_u {
        let y0 = ty * h / th_u;
        let y1 = ((ty + 1) * h / th_u).max(y0 + 1).min(h);
        for tx in 0..tw_u {
            let x0 = x_edges[tx];
            let x1 = x_edges[tx + 1].max(x0 + 1).min(w);
            let (mut b, mut g, mut r) = (0u32, 0u32, 0u32);
            for y in y0..y1 {
                let row = &src[y * stride + x0 * 4..y * stride + x1 * 4];
                for px in row.as_chunks::<4>().0 {
                    b += px[0] as u32;
                    g += px[1] as u32;
                    r += px[2] as u32;
                }
            }
            let n = ((y1 - y0) * (x1 - x0)) as u32;
            let o = (ty * tw_u + tx) * 4;
            out[o] = (r / n) as u8;
            out[o + 1] = (g / n) as u8;
            out[o + 2] = (b / n) as u8;
            out[o + 3] = 255;
        }
    }
    Some(Thumbnail { width: tw, height: th, rgba: out })
}

/// Facts about a top-level window used to decide whether it is shareable.
#[derive(Debug, Clone, Copy, Default)]
pub struct WindowFacts {
    pub visible: bool,
    pub has_title: bool,
    pub tool_window: bool,
    pub cloaked: bool,
    pub own_process: bool,
    pub width: u32,
    pub height: u32,
}

pub fn is_shareable_window(f: &WindowFacts) -> bool {
    f.visible
        && f.has_title
        && !f.tool_window
        && !f.cloaked
        && !f.own_process
        && f.width > 0
        && f.height > 0
}

/// Frame rate limiter plus "idle refresh" deadline.
pub struct Pacer {
    interval: Duration,
    next_due: Instant,
    last_delivery: Instant,
    idle_refresh: Duration,
}

impl Pacer {
    pub fn new(max_fps: u32, now: Instant) -> Self {
        let fps = max_fps.clamp(1, 240);
        Self {
            interval: Duration::from_secs_f64(1.0 / fps as f64),
            next_due: now,
            last_delivery: now,
            idle_refresh: Duration::from_secs(1),
        }
    }

    /// Should a frame arriving at `now` be delivered? (Does not mutate.)
    pub fn should_deliver(&self, now: Instant) -> bool {
        now + Duration::from_millis(1) >= self.next_due
    }

    /// Record that a frame was delivered at `now`.
    pub fn delivered(&mut self, now: Instant) {
        self.last_delivery = now;
        self.next_due += self.interval;
        // Do not accumulate credit when we were idle/lagging.
        let floor = now.checked_sub(self.interval / 2).unwrap_or(now);
        if self.next_due < floor {
            self.next_due = floor;
        }
    }

    /// Earliest time the next frame is due.
    pub fn next_due(&self) -> Instant {
        self.next_due
    }

    /// Time at which the last frame should be re-delivered if nothing changed.
    pub fn idle_deadline(&self) -> Instant {
        self.last_delivery + self.idle_refresh
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downscale_solid_color_swaps_channels() {
        // BGRA = (10, 20, 30, 0) -> RGBA = (30, 20, 10, 255)
        let (w, h) = (640u32, 360u32);
        let src: Vec<u8> = (0..w * h).flat_map(|_| [10u8, 20, 30, 0]).collect();
        let t = downscale_bgra_to_rgba(&src, w, h, (w * 4) as usize, 320).unwrap();
        assert_eq!((t.width, t.height), (320, 180));
        assert_eq!(t.rgba.len(), 320 * 180 * 4);
        assert!(t.rgba.as_chunks::<4>().0.iter().all(|p| *p == [30, 20, 10, 255]));
    }

    #[test]
    fn downscale_averages_blocks_and_respects_stride() {
        let (w, h, stride) = (4u32, 2u32, 20usize);
        let mut src = vec![0u8; stride * 2];
        for y in 0..2 {
            for x in 2..4 {
                let o = y * stride + x * 4;
                src[o..o + 4].copy_from_slice(&[255, 255, 255, 255]);
            }
        }
        let t = downscale_bgra_to_rgba(&src, w, h, stride, 2).unwrap();
        assert_eq!((t.width, t.height), (2, 1));
        assert_eq!(&t.rgba[0..4], &[0, 0, 0, 255]);
        assert_eq!(&t.rgba[4..8], &[255, 255, 255, 255]);
    }

    #[test]
    fn downscale_never_upscales_and_rejects_bad_input() {
        let src = vec![0u8; 8 * 8 * 4];
        let t = downscale_bgra_to_rgba(&src, 8, 8, 32, 320).unwrap();
        assert_eq!((t.width, t.height), (8, 8));
        assert!(downscale_bgra_to_rgba(&src, 0, 8, 32, 320).is_none());
        assert!(downscale_bgra_to_rgba(&src[..10], 8, 8, 32, 320).is_none());
        assert!(downscale_bgra_to_rgba(&src, 8, 8, 16, 320).is_none());
    }

    #[test]
    fn window_filter() {
        let ok = WindowFacts {
            visible: true,
            has_title: true,
            width: 10,
            height: 10,
            ..Default::default()
        };
        assert!(is_shareable_window(&ok));
        assert!(!is_shareable_window(&WindowFacts { visible: false, ..ok }));
        assert!(!is_shareable_window(&WindowFacts { has_title: false, ..ok }));
        assert!(!is_shareable_window(&WindowFacts { tool_window: true, ..ok }));
        assert!(!is_shareable_window(&WindowFacts { cloaked: true, ..ok }));
        assert!(!is_shareable_window(&WindowFacts { own_process: true, ..ok }));
        assert!(!is_shareable_window(&WindowFacts { width: 0, ..ok }));
    }

    #[test]
    fn pacer_limits_rate() {
        let t0 = Instant::now();
        let mut p = Pacer::new(30, t0);
        let mut delivered = 0;
        for i in 0..60u64 {
            let now = t0 + Duration::from_micros(i * 16_667);
            if p.should_deliver(now) {
                p.delivered(now);
                delivered += 1;
            }
        }
        assert!((29..=31).contains(&delivered), "delivered {delivered}");
        assert!(p.idle_deadline() > t0);
    }
}
