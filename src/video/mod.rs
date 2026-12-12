//! Video display: [`FrameSink`] (thread-safe latest-frame mailbox), a wgpu
//! shader widget that renders NV12 frames, and the geometry helpers it uses.

mod backdrop;
mod shader;
mod sink;

use futures::stream;
use iced::Subscription;

pub use backdrop::view as person_backdrop;
pub use shader::view_styled;
pub use sink::{FpsMeter, FrameSink};
pub(crate) use sink::{Pace, Pacer};

/// How a video widget draws its frames.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VideoStyle {
    /// Fill the widget and crop the overflow (camera tiles) instead of letterboxing.
    pub cover: bool,
    /// Flip horizontally (self preview).
    pub mirror: bool,
    /// Corner radius of the video in logical pixels.
    pub radius: f32,
    /// Soft glow around the video made of its own blurred edge colors.
    pub ambient: bool,
    /// Margin (fraction of the widget, per side) kept free around the video;
    /// the glow lives there. Only used when not `cover`.
    pub inset: f32,
    /// Paint everything outside the video opaque black (main stream).
    pub black_outside: bool,
}

impl VideoStyle {
    /// Aspect-fit on black: the main stream.
    pub const fn fit() -> Self {
        Self { cover: false, mirror: false, radius: 0.0, ambient: false, inset: 0.0, black_outside: true }
    }

    /// Aspect-fit with an ambient glow in the margin around the video.
    pub const fn ambient() -> Self {
        Self { cover: false, mirror: false, radius: 10.0, ambient: true, inset: AMBIENT_INSET, black_outside: true }
    }

    /// Camera tile: cover/crop, rounded, transparent outside the corners.
    pub const fn camera(mirror: bool, radius: f32) -> Self {
        Self { cover: true, mirror, radius, ambient: false, inset: 0.0, black_outside: false }
    }
}

/// Margin around the video in ambient mode (fraction per side).
pub const AMBIENT_INSET: f32 = 0.08;

/// Where the video is drawn inside its widget (normalized `[x0, y0, x1, y1]`),
/// for a `vw`x`vh` video in a `bw`x`bh` widget with `inset` margin per side.
pub fn video_rect(vw: f32, vh: f32, bw: f32, bh: f32, inset: f32) -> [f32; 4] {
    let inset = inset.clamp(0.0, 0.45);
    let k = 1.0 - 2.0 * inset;
    let r = aspect_fit(vw, vh, bw * k, bh * k);
    r.map(|c| inset + c * k)
}

/// Visible part of the texture (normalized `[u0, v0, u1, v1]`) when a `vw`x`vh`
/// video covers a `bw`x`bh` box (centered crop).
pub fn cover_crop(vw: f32, vh: f32, bw: f32, bh: f32) -> [f32; 4] {
    if vw <= 0.0 || vh <= 0.0 || bw <= 0.0 || bh <= 0.0 {
        return [0.0, 0.0, 1.0, 1.0];
    }
    let scale = (bw / vw).max(bh / vh);
    let (w, h) = (bw / (vw * scale), bh / (vh * scale));
    [(1.0 - w) / 2.0, (1.0 - h) / 2.0, (1.0 + w) / 2.0, (1.0 + h) / 2.0]
}

/// Widget rect and texture crop for a style (what the shader needs).
pub fn layout_rects(vw: f32, vh: f32, bw: f32, bh: f32, style: &VideoStyle) -> ([f32; 4], [f32; 4]) {
    let (rect, mut crop) = if style.cover {
        ([0.0, 0.0, 1.0, 1.0], cover_crop(vw, vh, bw, bh))
    } else {
        (video_rect(vw, vh, bw, bh, style.inset), [0.0, 0.0, 1.0, 1.0])
    };
    if style.mirror {
        crop.swap(0, 2);
    }
    (rect, crop)
}

/// Maps a point inside the widget (logical px) to normalized video coordinates;
/// `None` when it falls on the letterbox bars / outside the video.
pub fn widget_to_video(p: (f32, f32), size: (f32, f32), video: (f32, f32), inset: f32) -> Option<(f32, f32)> {
    let [x0, y0, x1, y1] = video_rect(video.0, video.1, size.0, size.1, inset);
    if x1 <= x0 || y1 <= y0 || size.0 <= 0.0 || size.1 <= 0.0 {
        return None;
    }
    let (nx, ny) = ((p.0 / size.0 - x0) / (x1 - x0), (p.1 / size.1 - y0) / (y1 - y0));
    ((0.0..=1.0).contains(&nx) && (0.0..=1.0).contains(&ny)).then_some((nx, ny))
}

/// Inverse of [`widget_to_video`]: normalized video coordinates to a widget position (logical px).
pub fn video_to_widget(p: (f32, f32), size: (f32, f32), video: (f32, f32), inset: f32) -> (f32, f32) {
    let [x0, y0, x1, y1] = video_rect(video.0, video.1, size.0, size.1, inset);
    ((x0 + p.0 * (x1 - x0)) * size.0, (y0 + p.1 * (y1 - y0)) * size.1)
}

/// Emits at most ~40 `()` per second per sink that gets frames while no video
/// widget polls it itself (see [`FrameSink::is_polled`]); used to (re)start a
/// widget's own redraw polling. Busy streams therefore produce no messages.
pub fn camera_wakeups(sinks: &[FrameSink]) -> Subscription<()> {
    if sinks.is_empty() {
        return Subscription::none();
    }
    Subscription::run_with(CamKey(sinks.to_vec()), |key| {
        stream::select_all(key.0.iter().cloned().map(|sink| {
            Box::pin(stream::unfold(sink, |sink| async move {
                loop {
                    sink.changed().await;
                    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                    if !sink.is_polled() {
                        return Some(((), sink));
                    }
                }
            }))
        }))
    })
}

/// Identity of a camera wakeup subscription: the set of sink ids.
struct CamKey(Vec<FrameSink>);

impl std::hash::Hash for CamKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        "lumora-camera-wake".hash(state);
        self.0.iter().for_each(|s| s.id().hash(state));
    }
}

/// Normalized rectangle (0..1 of the widget) that a `vw`x`vh` video occupies when
/// aspect-fit (letterboxed / pillarboxed, centered) into a `bw`x`bh` box.
/// Returns `[x0, y0, x1, y1]`; a zero-sized input yields an empty rect.
pub fn aspect_fit(vw: f32, vh: f32, bw: f32, bh: f32) -> [f32; 4] {
    if vw <= 0.0 || vh <= 0.0 || bw <= 0.0 || bh <= 0.0 {
        return [0.0; 4];
    }
    let scale = (bw / vw).min(bh / vh);
    let w = vw * scale / bw;
    let h = vh * scale / bh;
    [(1.0 - w) / 2.0, (1.0 - h) / 2.0, (1.0 + w) / 2.0, (1.0 + h) / 2.0]
}

/// Identity for the subscription: one per sink, so several watched streams each get their
/// own wakeups (the sink itself is the payload).
struct WakeKey(FrameSink);

impl std::hash::Hash for WakeKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        "lumora-frame-wake".hash(state);
        self.0.id().hash(state);
    }
}

/// Emits one `()` per burst of new frames (coalesced by the sink's `Notify`), but
/// only while no video widget polls the sink by itself. The widget (see
/// `shader.rs`) keeps redrawing on its own while frames flow, so this fires only
/// to start (or restart after an idle gap) that polling. Mapping it to a message
/// makes iced rebuild and redraw; the widget then picks up the newest frame.
pub fn frame_wakeups(sink: &FrameSink) -> Subscription<()> {
    Subscription::run_with(WakeKey(sink.clone()), |key| {
        stream::unfold(key.0.clone(), |sink| async move {
            loop {
                sink.changed().await;
                if !sink.is_polled() {
                    return Some(((), sink));
                }
            }
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: [f32; 4], b: [f32; 4]) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-5)
    }

    #[test]
    fn same_aspect_fills() {
        assert!(close(aspect_fit(1920.0, 1080.0, 960.0, 540.0), [0.0, 0.0, 1.0, 1.0]));
    }

    #[test]
    fn wide_box_pillarboxes() {
        // 16:9 video in a 32:9 box -> half the width, centered.
        assert!(close(aspect_fit(1600.0, 900.0, 3200.0, 900.0), [0.25, 0.0, 0.75, 1.0]));
    }

    #[test]
    fn tall_box_letterboxes() {
        assert!(close(aspect_fit(1600.0, 900.0, 1600.0, 1800.0), [0.0, 0.5 - 0.25, 1.0, 0.5 + 0.25]));
    }

    #[test]
    fn degenerate_is_empty() {
        assert_eq!(aspect_fit(0.0, 10.0, 10.0, 10.0), [0.0; 4]);
        assert_eq!(aspect_fit(10.0, 10.0, 0.0, 10.0), [0.0; 4]);
    }
}

#[cfg(test)]
mod geometry_tests {
    use super::*;

    fn near(a: (f32, f32), b: (f32, f32)) -> bool {
        (a.0 - b.0).abs() < 1e-4 && (a.1 - b.1).abs() < 1e-4
    }

    #[test]
    fn pointer_maps_through_pillarbox_and_back() {
        // 16:9 video in a 32:9 widget: pillarboxed, video spans x 0.25..0.75.
        let (size, video) = ((3200.0, 900.0), (1600.0, 900.0));
        assert_eq!(widget_to_video((100.0, 450.0), size, video, 0.0), None); // on the bar
        let v = widget_to_video((1600.0, 450.0), size, video, 0.0).unwrap();
        assert!(near(v, (0.5, 0.5)));
        let v = widget_to_video((800.0, 0.0), size, video, 0.0).unwrap();
        assert!(near(v, (0.0, 0.0)));
        let back = video_to_widget((0.25, 0.75), size, video, 0.0);
        assert!(near(back, (800.0 + 0.25 * 1600.0, 675.0)));
        let again = widget_to_video(back, size, video, 0.0).unwrap();
        assert!(near(again, (0.25, 0.75)));
    }

    #[test]
    fn pointer_maps_through_letterbox_and_inset() {
        // 16:9 video in a 16:18 widget: letterboxed vertically.
        let (size, video) = ((1600.0, 1800.0), (1600.0, 900.0));
        assert_eq!(widget_to_video((800.0, 100.0), size, video, 0.0), None);
        let v = widget_to_video((800.0, 900.0), size, video, 0.0).unwrap();
        assert!(near(v, (0.5, 0.5)));
        // With an ambient inset the video shrinks around the center.
        let v = widget_to_video((800.0, 900.0), size, video, AMBIENT_INSET).unwrap();
        assert!(near(v, (0.5, 0.5)));
        assert!(widget_to_video((20.0, 900.0), size, video, AMBIENT_INSET).is_none());
        for (x, y) in [(0.1, 0.9), (0.6, 0.3), (1.0, 1.0)] {
            let w = video_to_widget((x, y), size, video, AMBIENT_INSET);
            assert!(near(widget_to_video(w, size, video, AMBIENT_INSET).unwrap(), (x, y)));
        }
    }

    #[test]
    fn cover_crops_the_long_side() {
        // 16:9 camera into a square tile: crop to the middle 9/16 of the width.
        let c = cover_crop(1600.0, 900.0, 100.0, 100.0);
        assert!((c[0] - (1.0 - 0.5625) / 2.0).abs() < 1e-4 && (c[2] - (1.0 + 0.5625) / 2.0).abs() < 1e-4);
        assert_eq!((c[1], c[3]), (0.0, 1.0));
        assert_eq!(cover_crop(1600.0, 900.0, 160.0, 90.0), [0.0, 0.0, 1.0, 1.0]);
        // Mirroring swaps the horizontal crop edges.
        let (_, m) = layout_rects(640.0, 360.0, 160.0, 90.0, &VideoStyle::camera(true, 8.0));
        assert_eq!(m, [1.0, 0.0, 0.0, 1.0]);
    }
}
