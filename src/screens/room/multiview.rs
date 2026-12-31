//! Stream area while one or several streams are watched: the single view, the split view
//! (2 side by side, 3-4 in a 2x2 grid) and the focus view (one enlarged, the rest as thumbnails).

use super::*;

use iced::widget::{Space, column, container, row, stack};
use iced::{Element, Length, alignment};

use crate::components::grid::{self, Tile};
use crate::components::tile::{self, StreamTile, WatchedTile};
use super::watchset::{self, WatchMode, split_dims};

/// Side padding of the watched stage.
pub(super) const STAGE_PAD: f32 = 12.0;
/// Height of the thumbnail strip area under the stream bar.
pub(super) const STRIP_AREA_H: f32 = grid::STRIP_H + 24.0;

impl State {
    /// Tile data of one watched stream.
    fn watched_tile<'a>(&'a self, peer: &'a PeerId, sink: &'a FrameSink, focused: bool) -> WatchedTile<'a, Message> {
        WatchedTile {
            sink,
            name: self.stream_name(peer),
            has_audio: self.streamers.iter().find(|s| &s.peer == peer).is_none_or(|s| s.meta.has_audio),
            focused,
            on_focus: Message::FocusStream(peer.clone()),
            on_close: Message::StopWatchOf(peer.clone()),
        }
    }

    /// Two or more streams and none enlarged: every stream in its own cell.
    fn split_view(&self) -> Element<'_, Message> {
        let (cols, _) = split_dims(self.watched.len());
        let compact = self.watched.len() > 2;
        let cells: Vec<&watchset::Watched> = self.watched.iter().collect();
        let mut rows = column![].spacing(grid::GAP).width(Length::Fill).height(Length::Fill);
        for chunk in cells.chunks(cols) {
            let mut r = row![].spacing(grid::GAP).width(Length::Fill).height(Length::Fill);
            for w in chunk {
                let t = self.watched_tile(&w.peer, &w.sink, false);
                r = r.push(tile::watched(&t, Length::Fill, Length::Fill, compact));
            }
            // An incomplete last row keeps the cell width of the others.
            for _ in chunk.len()..cols {
                r = r.push(Space::new().width(Length::Fill).height(Length::Fill));
            }
            rows = rows.push(r);
        }
        rows.into()
    }

    /// The enlarged stream with its full control bar; a small button returns to the split view.
    fn focus_view(&self) -> Element<'_, Message> {
        let main = self.watch_view();
        let Some(peer) = self.watched.focus().filter(|_| !self.party.control.on) else { return main };
        stack![
            main,
            container(tile::back_to_split(Message::FocusStream(peer.clone())))
                .padding(10)
                .width(Length::Fill)
                .height(Length::Fill)
                .align_x(alignment::Horizontal::Right)
                .align_y(alignment::Vertical::Top),
        ]
        .into()
    }

    /// Small tiles under the stream area: thumbnails of the watched streams that are not
    /// enlarged, streams I can still start watching ("Yayını izle"), then the participants.
    fn strip_tiles(&self) -> Vec<Tile<'_, Message>> {
        let mut tiles = Vec::new();
        if self.watched.mode() == WatchMode::Focus {
            for w in self.watched.iter().filter(|w| self.watched.focus() != Some(&w.peer)) {
                tiles.push(Tile::Watched(self.watched_tile(&w.peer, &w.sink, false)));
            }
        }
        if !self.watched.is_full() {
            for s in self.streamers.iter().filter(|s| !self.watched.contains(&s.peer)) {
                tiles.push(Tile::Stream(StreamTile {
                    name: self.stream_name(&s.peer),
                    has_audio: s.meta.has_audio,
                    on_watch: Some(Message::Watch(s.peer.clone())),
                    viewers: 0,
                    stats: None,
                    host: None,
                }));
            }
        }
        tiles.extend(self.person_tiles().into_iter().map(Tile::Person));
        tiles
    }

    /// Stage while watching: the stream area over the strip of small tiles.
    pub(super) fn watched_stage(&self) -> Element<'_, Message> {
        let top = match self.watched.mode() {
            WatchMode::Single => self.watch_view(),
            WatchMode::Focus => self.focus_view(),
            WatchMode::Split => self.split_view(),
        };
        // The permanent control bar sits right under the stream area, aligned with its width.
        let top = column![container(top).width(Length::Fill).height(Length::Fill), self.watch_bar()]
            .spacing(8)
            .height(Length::Fill);
        column![
            container(top).padding(iced::Padding::new(STAGE_PAD).bottom(0)).height(Length::Fill),
            container(grid::strip(self.strip_tiles())).padding([12.0, STAGE_PAD]).height(STRIP_AREA_H),
        ]
        .height(Length::Fill)
        .into()
    }
}

impl State {
    /// The stream everything "tied to the watched stream" acts on (remote control, full
    /// control, laser pointer, quality / stats, fullscreen): the enlarged one, else the one
    /// used last. See [`WatchSet::active`].
    pub(super) fn watching(&self) -> Option<&PeerId> {
        self.watched.active()
    }

    /// Frame sink of the active stream.
    pub(super) fn active_sink(&self) -> Option<&FrameSink> {
        self.watching().and_then(|p| self.watched.sink_of(p))
    }

    /// Wakeups for every watched stream's sink (see `video::frame_wakeups`).
    pub fn frame_subscription(&self) -> Subscription<()> {
        Subscription::batch(self.watched.iter().map(|w| video::frame_wakeups(&w.sink)))
    }

    /// Media stats with `watching` = the active stream (not merely the newest watch).
    pub(super) fn read_stats(media: &Media, active: Option<&PeerId>) -> MediaStats {
        let mut stats = media.stats();
        stats.watching = active.and_then(|p| media.stats_of(p));
        stats
    }

    /// Starts watching `peer` in addition to the streams already watched.
    pub(super) fn watch(&mut self, peer: PeerId, media: &mut Media) -> Task<Message> {
        if self.watched.contains(&peer) {
            return Task::none();
        }
        if self.watched.is_full() {
            self.push_item(ChatItem::System(format!(
                "En fazla {} yayını aynı anda izleyebilirsin",
                watchset::MAX_WATCHED
            )));
            return scroll_to_end();
        }
        let before = self.watching().cloned();
        let sink = FrameSink::new();
        if self.watched.add(peer.clone(), sink.clone()) {
            media.watch(peer, sink);
            self.overlay.reset();
            self.sync_active(before, media);
        }
        Task::none()
    }

    /// The active stream may have changed: what belongs to the previous one (control mode,
    /// cursor, fps meter, stats) is reset.
    pub(super) fn sync_active(&mut self, before: Option<PeerId>, media: &mut Media) {
        if self.watching() != before.as_ref() {
            self.drop_control(media);
            self.party.cursor = None;
            self.fps_meter = FpsMeter::default();
        }
        self.stats = Self::read_stats(media, self.watched.active());
    }

    /// Stops watching `peer` only; the other watched streams keep playing. Leaves fullscreen
    /// once nothing is watched any more.
    pub(super) fn stop_stream_of(&mut self, peer: &PeerId, media: &mut Media) -> Task<Message> {
        let before = self.watching().cloned();
        if self.watched.remove(peer) {
            media.stop_watching(peer);
            self.sync_active(before, media);
        }
        if self.watched.is_empty() && std::mem::take(&mut self.fullscreen) {
            return set_fullscreen(false);
        }
        Task::none()
    }

    /// Stops every watched stream: back to the placeholder; leaves fullscreen.
    pub(super) fn stop_all_watching(&mut self, media: &mut Media) -> Task<Message> {
        let peers: Vec<PeerId> = self.watched.iter().map(|w| w.peer.clone()).collect();
        let mut tasks = Vec::new();
        for peer in &peers {
            tasks.push(self.stop_stream_of(peer, media));
        }
        if std::mem::take(&mut self.fullscreen) {
            tasks.push(set_fullscreen(false));
        }
        Task::batch(tasks)
    }
}
