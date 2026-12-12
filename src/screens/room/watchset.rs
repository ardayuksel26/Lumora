//! The screen shares I watch at the same time and how they are laid out. Pure state (no
//! media, no widgets), so the selection rules are unit tested.

use lumora_proto::PeerId;

use crate::video::FrameSink;

/// Most streams watched at once (one decoder + presenter thread pair each).
pub const MAX_WATCHED: usize = 4;

/// One watched stream: whose it is and the sink its decoder fills.
#[derive(Debug, Clone)]
pub struct Watched {
    pub peer: PeerId,
    pub sink: FrameSink,
}

/// How the watched streams are shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchMode {
    /// Zero or one stream: the classic single view.
    Single,
    /// Two or more, none enlarged: side by side (2) or a 2x2 grid (3-4).
    Split,
    /// One stream enlarged, the others as thumbnails.
    Focus,
}

#[derive(Debug, Default)]
pub struct WatchSet {
    entries: Vec<Watched>,
    /// Enlarged stream (`Some` only while 2+ are watched).
    focus: Option<PeerId>,
    /// The stream the user touched last; used while nothing is enlarged.
    last: Option<PeerId>,
}

impl WatchSet {
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn is_full(&self) -> bool {
        self.entries.len() >= MAX_WATCHED
    }

    pub fn contains(&self, peer: &PeerId) -> bool {
        self.entries.iter().any(|w| &w.peer == peer)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Watched> {
        self.entries.iter()
    }

    pub fn sink_of(&self, peer: &PeerId) -> Option<&FrameSink> {
        self.entries.iter().find(|w| &w.peer == peer).map(|w| &w.sink)
    }

    pub fn focus(&self) -> Option<&PeerId> {
        self.focus.as_ref()
    }

    pub fn mode(&self) -> WatchMode {
        match (self.entries.len(), &self.focus) {
            (0 | 1, _) => WatchMode::Single,
            (_, Some(_)) => WatchMode::Focus,
            (_, None) => WatchMode::Split,
        }
    }

    /// The stream that remote control, laser pointer, reactions, stats and the control bar
    /// act on: the enlarged one, else the one used last, else the oldest.
    pub fn active(&self) -> Option<&PeerId> {
        self.focus
            .as_ref()
            .or(self.last.as_ref())
            .filter(|p| self.contains(p))
            .or_else(|| self.entries.first().map(|w| &w.peer))
    }

    /// Adds a stream (it becomes the active one). `false` if it is already watched or the
    /// limit is reached; nothing changes then.
    pub fn add(&mut self, peer: PeerId, sink: FrameSink) -> bool {
        if self.contains(&peer) || self.is_full() {
            return false;
        }
        self.last = Some(peer.clone());
        self.entries.push(Watched { peer, sink });
        true
    }

    /// Removes a stream; a leftover single stream is never "enlarged".
    pub fn remove(&mut self, peer: &PeerId) -> bool {
        let Some(i) = self.entries.iter().position(|w| &w.peer == peer) else { return false };
        self.entries.remove(i);
        if self.focus.as_ref() == Some(peer) || self.entries.len() < 2 {
            self.focus = None;
        }
        if self.last.as_ref() == Some(peer) {
            self.last = None;
        }
        true
    }

    /// Enlarges `peer`; if it already is the enlarged one, back to the split view. Needs 2+
    /// streams (a lone stream is already full size). Returns whether anything changed.
    pub fn toggle_focus(&mut self, peer: &PeerId) -> bool {
        if self.entries.len() < 2 || !self.contains(peer) {
            return false;
        }
        self.focus = if self.focus.as_ref() == Some(peer) { None } else { Some(peer.clone()) };
        self.last = Some(peer.clone());
        true
    }

    /// Marks `peer` as the one the user is using without changing the layout (for per-tile
    /// controls; the split view enlarges on click instead).
    #[allow(dead_code)]
    pub fn touch(&mut self, peer: &PeerId) {
        if self.contains(peer) {
            self.last = Some(peer.clone());
        }
    }
}

/// Columns x rows of the split view for `n` streams: 2 side by side, 3-4 in a 2x2 grid.
pub fn split_dims(n: usize) -> (usize, usize) {
    let cols = match n {
        0 | 1 => 1,
        2 => 2,
        _ => 2usize.max((n as f32).sqrt().ceil() as usize),
    };
    (cols, n.max(1).div_ceil(cols))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> PeerId {
        PeerId(s.into())
    }

    fn set(names: &[&str]) -> WatchSet {
        let mut w = WatchSet::default();
        for n in names {
            assert!(w.add(p(n), FrameSink::new()));
        }
        w
    }

    #[test]
    fn single_stream_is_the_active_one() {
        let w = set(&["a"]);
        assert_eq!(w.mode(), WatchMode::Single);
        assert_eq!(w.active(), Some(&p("a")));
        assert!(WatchSet::default().active().is_none());
    }

    #[test]
    fn second_stream_splits_and_keeps_the_first() {
        let w = set(&["a", "b"]);
        assert_eq!((w.len(), w.mode()), (2, WatchMode::Split));
        assert!(w.contains(&p("a")) && w.contains(&p("b")));
        // The newest one is the one the user just started.
        assert_eq!(w.active(), Some(&p("b")));
    }

    #[test]
    fn adding_twice_or_beyond_the_limit_is_refused() {
        let mut w = set(&["a", "b", "c", "d"]);
        assert!(w.is_full());
        assert!(!w.add(p("e"), FrameSink::new()));
        assert!(!w.add(p("a"), FrameSink::new()));
        assert_eq!(w.len(), MAX_WATCHED);
    }

    #[test]
    fn focus_toggles_between_focus_and_split() {
        let mut w = set(&["a", "b"]);
        assert!(w.toggle_focus(&p("a")));
        assert_eq!((w.mode(), w.focus(), w.active()), (WatchMode::Focus, Some(&p("a")), Some(&p("a"))));
        // Switching the enlarged stream.
        assert!(w.toggle_focus(&p("b")));
        assert_eq!(w.focus(), Some(&p("b")));
        // Clicking the enlarged one again returns to the split view.
        assert!(w.toggle_focus(&p("b")));
        assert_eq!((w.mode(), w.focus()), (WatchMode::Split, None));
        // The stream used last stays the active one.
        assert_eq!(w.active(), Some(&p("b")));
    }

    #[test]
    fn focus_needs_two_streams_and_a_known_peer() {
        let mut w = set(&["a"]);
        assert!(!w.toggle_focus(&p("a")));
        let mut w2 = set(&["a", "b"]);
        assert!(!w2.toggle_focus(&p("zzz")));
        assert_eq!(w2.mode(), WatchMode::Split);
    }

    #[test]
    fn removing_only_removes_that_stream() {
        let mut w = set(&["a", "b", "c"]);
        assert!(w.remove(&p("b")));
        assert!(w.contains(&p("a")) && w.contains(&p("c")) && !w.contains(&p("b")));
        assert!(!w.remove(&p("b")));
    }

    #[test]
    fn removing_the_enlarged_stream_returns_to_split() {
        let mut w = set(&["a", "b", "c"]);
        w.toggle_focus(&p("c"));
        w.remove(&p("c"));
        assert_eq!((w.mode(), w.focus()), (WatchMode::Split, None));
        assert!(w.active().is_some());
    }

    #[test]
    fn leftover_single_stream_is_not_enlarged() {
        let mut w = set(&["a", "b"]);
        w.toggle_focus(&p("a"));
        w.remove(&p("b"));
        assert_eq!((w.mode(), w.focus()), (WatchMode::Single, None));
        assert_eq!(w.active(), Some(&p("a")));
        w.remove(&p("a"));
        assert!(w.is_empty() && w.active().is_none());
    }

    #[test]
    fn active_falls_back_when_the_last_one_leaves() {
        let mut w = set(&["a", "b"]);
        w.touch(&p("a"));
        assert_eq!(w.active(), Some(&p("a")));
        w.remove(&p("a"));
        assert_eq!(w.active(), Some(&p("b")));
    }

    #[test]
    fn split_dims_follow_the_spec() {
        assert_eq!(split_dims(1), (1, 1));
        assert_eq!(split_dims(2), (2, 1));
        assert_eq!(split_dims(3), (2, 2));
        assert_eq!(split_dims(4), (2, 2));
        assert_eq!(split_dims(5), (3, 2));
    }
}
