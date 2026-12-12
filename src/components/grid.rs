//! Responsive 16:9 tile grid (Discord voice-channel style) and the compact
//! tile strip shown under a watched stream.

use iced::widget::{column, container, responsive, row, scrollable};
use iced::{Element, Length};

use crate::components::tile::{self, InviteTile, PersonTile, StreamTile, WatchedTile};

pub const ASPECT: f32 = 16.0 / 9.0;
/// Space between tiles.
pub const GAP: f32 = 12.0;
/// Space between the grid and the edge of its area.
const PAD: f32 = 16.0;

/// Result of [`layout`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Layout {
    pub cols: usize,
    pub rows: usize,
    pub tile_w: f32,
    pub tile_h: f32,
}

/// Picks the column count that makes 16:9 tiles as large as possible for `n`
/// tiles in a `w` x `h` area with `gap` between tiles.
pub fn layout(n: usize, w: f32, h: f32, gap: f32) -> Layout {
    if n == 0 || w <= 0.0 || h <= 0.0 {
        return Layout { cols: 0, rows: 0, tile_w: 0.0, tile_h: 0.0 };
    }
    let mut best = Layout { cols: 1, rows: n, tile_w: 0.0, tile_h: 0.0 };
    for cols in 1..=n {
        let rows = n.div_ceil(cols);
        let by_w = (w - gap * (cols - 1) as f32) / cols as f32;
        let by_h = (h - gap * (rows - 1) as f32) / rows as f32 * ASPECT;
        let tile_w = by_w.min(by_h).max(0.0).floor();
        // Strictly larger wins, so on a tie the layout with fewer columns is kept.
        if tile_w > best.tile_w {
            best = Layout { cols, rows, tile_w, tile_h: (tile_w / ASPECT).floor() };
        }
    }
    best
}

#[derive(Debug, Clone)]
pub enum Tile<'a, M> {
    Person(PersonTile<'a>),
    Stream(StreamTile<'a, M>),
    Invite(InviteTile<'a, M>),
    /// A stream I watch (thumbnail look; only used in the strip).
    Watched(WatchedTile<'a, M>),
}

impl<'a, M: Clone + 'a> Tile<'a, M> {
    fn view(&self, w: f32, h: f32) -> Element<'a, M> {
        match self {
            Tile::Person(t) => tile::person(t, w, h),
            Tile::Stream(t) => tile::stream(t, w, h),
            Tile::Invite(t) => tile::invite(t, w, h),
            Tile::Watched(t) => tile::watched(t, Length::Fixed(w), Length::Fixed(h), w < STRIP_COMPACT_W),
        }
    }
}

/// The participant grid filling its area.
pub fn view<'a, M: Clone + 'a>(tiles: Vec<Tile<'a, M>>) -> Element<'a, M> {
    responsive(move |size| {
        let l = layout(tiles.len(), size.width - 2.0 * PAD, size.height - 2.0 * PAD, GAP);
        if l.cols == 0 {
            return container(column![]).into();
        }
        let mut rows = column![].spacing(GAP).align_x(iced::alignment::Horizontal::Center);
        for chunk in tiles.chunks(l.cols) {
            let mut r = row![].spacing(GAP);
            for t in chunk {
                r = r.push(t.view(l.tile_w, l.tile_h));
            }
            rows = rows.push(r);
        }
        container(rows).center(Length::Fill).into()
    })
    .into()
}

/// Height of the strip of small tiles under a watched stream.
pub const STRIP_H: f32 = 104.0;

/// Thumbnails narrower than this use the compact look.
const STRIP_COMPACT_W: f32 = 230.0;

/// Horizontal strip of small tiles (thumbnails of watched streams, streams to watch,
/// participants); scrolls when they do not fit.
pub fn strip<'a, M: Clone + 'a>(tiles: Vec<Tile<'a, M>>) -> Element<'a, M> {
    let (w, h) = ((STRIP_H * ASPECT).floor(), STRIP_H);
    responsive(move |size| {
        let build = || {
            let mut r = row![].spacing(10);
            for t in &tiles {
                r = r.push(t.view(w, h));
            }
            r
        };
        let needed = tiles.len() as f32 * (w + 10.0) - 10.0;
        if needed <= size.width {
            container(build()).center_x(Length::Fill).into()
        } else {
            scrollable(container(build()).padding(iced::Padding::new(0.0).bottom(10)))
                .direction(scrollable::Direction::Horizontal(scrollable::Scrollbar::new().width(5).scroller_width(5)))
                .style(crate::theme::scroll)
                .into()
        }
    })
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fits(l: Layout, n: usize, w: f32, h: f32, gap: f32) -> bool {
        l.cols * l.rows >= n
            && l.cols as f32 * l.tile_w + (l.cols - 1) as f32 * gap <= w + 0.01
            && l.rows as f32 * l.tile_h + (l.rows - 1) as f32 * gap <= h + 0.01
    }

    #[test]
    fn empty_is_zero() {
        assert_eq!(layout(0, 800.0, 600.0, 12.0).cols, 0);
        assert_eq!(layout(3, 0.0, 600.0, 12.0).cols, 0);
    }

    #[test]
    fn single_tile_fills_area() {
        let l = layout(1, 1600.0, 450.0, 12.0);
        assert_eq!((l.cols, l.rows), (1, 1));
        assert!((l.tile_h - 450.0).abs() <= 1.0, "wide area: height-limited, got {l:?}");
        let l = layout(1, 400.0, 900.0, 12.0);
        assert!((l.tile_w - 400.0).abs() <= 1.0, "tall area: width-limited, got {l:?}");
    }

    #[test]
    fn known_layouts() {
        let l = layout(4, 1280.0, 720.0, 0.0);
        assert_eq!((l.cols, l.rows), (2, 2));
        let l = layout(9, 1280.0, 720.0, 0.0);
        assert_eq!((l.cols, l.rows), (3, 3));
        // Tall area stacks tiles in one column.
        let l = layout(3, 400.0, 900.0, 12.0);
        assert_eq!(l.cols, 1);
        // Very wide area puts them in one row.
        let l = layout(3, 2400.0, 300.0, 12.0);
        assert_eq!((l.cols, l.rows), (3, 1));
    }

    #[test]
    fn always_fits_and_is_16_9() {
        let areas = [(1280.0, 720.0), (1000.0, 640.0), (900.0, 400.0), (400.0, 800.0), (2560.0, 1300.0), (340.0, 300.0)];
        for (w, h) in areas {
            for n in 1..=12 {
                let l = layout(n, w, h, 12.0);
                assert!(l.tile_w > 0.0, "n={n} {w}x{h}");
                assert!(fits(l, n, w, h, 12.0), "n={n} {w}x{h} -> {l:?}");
                assert!((l.tile_w / l.tile_h - ASPECT).abs() < 0.05, "aspect n={n} {l:?}");
            }
        }
    }

    #[test]
    fn more_tiles_never_grow() {
        for (w, h) in [(1280.0, 720.0), (800.0, 900.0), (1800.0, 500.0)] {
            let mut prev = f32::MAX;
            for n in 1..=12 {
                let l = layout(n, w, h, 12.0);
                assert!(l.tile_w <= prev + 0.01, "n={n} {w}x{h}");
                prev = l.tile_w;
            }
        }
    }
}
