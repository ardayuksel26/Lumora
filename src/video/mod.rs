//! Video display: [`FrameSink`] (thread-safe latest-frame mailbox), a wgpu
//! shader widget that renders NV12 frames, and the geometry helpers it uses.

mod shader;
mod sink;

use futures::stream;
use iced::Subscription;

pub use shader::view;
pub use sink::{FpsMeter, FrameSink};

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

/// Identity for the subscription; the sink is only a payload.
struct WakeKey(FrameSink);

impl std::hash::Hash for WakeKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        "lumora-frame-wake".hash(state);
    }
}

/// Emits one `()` per burst of new frames (coalesced by the sink's `Notify`).
/// Mapping it to any message makes iced rebuild and redraw; the widget then
/// picks up the newest frame itself.
pub fn frame_wakeups(sink: &FrameSink) -> Subscription<()> {
    Subscription::run_with(WakeKey(sink.clone()), |key| {
        stream::unfold(key.0.clone(), |sink| async move {
            sink.changed().await;
            Some(((), sink))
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
