//! Room state changes: message handling, network events and subscriptions.

use super::*;

use std::time::{Duration, Instant};

use iced::widget::{image, operation};
use iced::{Subscription, Task, clipboard, mouse};
use lumora_proto::{NetCommand, NetEvent, PeerId, RemoteAction};
use tokio::sync::mpsc::UnboundedSender;

use crate::chat::ChatItem;
use crate::media::{self, Media};
use crate::remote_access::RemoteMode;
use crate::room_ui;
use crate::voice;

mod events;
mod inner;

impl State {
    pub(super) fn open_audio_settings(&mut self) -> Task<Message> {
        if self.audio_modal.is_some() {
            return Task::none();
        }
        self.audio_modal = Some(AudioModal { devices: None, cameras: None, level: 0.0, tab: SettingsTab::default() });
        Task::batch([
            Task::perform(
                async { tokio::task::spawn_blocking(Media::audio_devices).await.unwrap_or_default() },
                Message::DevicesLoaded,
            ),
            Task::perform(
                async { tokio::task::spawn_blocking(Media::cameras).await.unwrap_or_default() },
                |list| Message::Party(PartyMsg::CamerasLoaded(list)),
            ),
        ])
    }

    pub(super) fn apply_audio(&self, media: &mut Media) {
        media.set_audio_settings(self.settings.audio.clone());
    }

    pub(super) fn set_stream_gain(&mut self, gain: f32, media: &mut Media) {
        let gain = gain.clamp(0.0, voice::MAX_GAIN);
        self.settings.stream_volume = gain;
        if gain > 0.0 {
            self.stream_prev = gain;
        }
        media.set_stream_volume(gain);
    }

    pub fn is_watching(&self) -> bool {
        !self.watched.is_empty()
    }

    /// DEV-ONLY (LUMORA_DEBUG_AUTOPLAY): the first announced stream, if any.
    pub fn first_streamer(&self) -> Option<PeerId> {
        self.streamers.first().map(|s| s.peer.clone())
    }

    /// DEV-ONLY (LUMORA_DEBUG_AUTOPLAY): open the source picker.
    pub fn debug_open_picker(&mut self) -> Task<Message> {
        self.open_picker()
    }

    /// DEV-ONLY (LUMORA_DEBUG_AUTOPLAY): show the stats overlay.
    pub fn debug_show_stats(&mut self) {
        self.show_stats = true;
    }

    pub(super) fn open_picker(&mut self) -> Task<Message> {
        if self.picker.is_some() {
            return Task::none();
        }
        self.picker = Some(Picker {
            sources: None,
            thumbs: Vec::new(),
            tab: SourceTab::Apps,
            selected: None,
            resolution: media::DEFAULT_RESOLUTION,
            fps: media::DEFAULT_FPS,
            audio: true,
            error: None,
        });
        Task::perform(
            async { tokio::task::spawn_blocking(Media::list_sources).await.unwrap_or_default() },
            Message::SourcesLoaded,
        )
    }

    /// My stream is over: forget viewers, requests and grants.
    pub(super) fn end_share(&mut self) {
        self.streaming = false;
        self.cam_panel_hidden = false;
        self.viewers = 0;
        self.share_target = None;
        self.party.host.clear();
        self.party.prompt_since = None;
        self.party.host_full.clear();
        self.party.full_prompt_since = None;
        self.party.full_prompt_id = None;
    }

    /// Called by the app when the room is torn down.
    pub fn teardown(&mut self, media: &mut Media) -> Task<Message> {
        self.party_teardown(media);
        media.stop_stream();
        self.end_share();
        self.stop_all_watching(media)
    }
}
