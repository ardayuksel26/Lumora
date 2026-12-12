//! DEV-ONLY helpers driven by `LUMORA_DEBUG_AUTOPLAY` and friends.

use super::*;

impl State {
    /// DEV-ONLY (LUMORA_DEBUG_AUTOPLAY): open the audio settings modal.
    pub fn debug_open_settings(&mut self) -> Task<Message> {
        self.open_audio_settings()
    }

    /// DEV-ONLY (LUMORA_DEBUG_AUTOPLAY): open the volume popover of `peer`.
    pub fn debug_open_popover(&mut self, peer: PeerId) {
        self.popover = Some(peer);
    }

    /// DEV-ONLY (LUMORA_DEBUG_AUTOPLAY): pretend the pointer is over the video.
    pub fn debug_hover(&mut self) {
        self.debug_pin = true;
    }

    /// DEV-ONLY (LUMORA_DEBUG_AUTOPLAY): hide / show the docked chat.
    pub fn debug_chat(&mut self, open: bool) {
        self.show_chat = open;
        if open {
            self.unread = 0;
        }
    }

    /// DEV-ONLY: set the chat width as a drag would.
    pub fn debug_chat_width(&mut self, width: f32) {
        self.chat_width = width;
    }

    /// DEV-ONLY: fake incoming chat lines.
    pub fn debug_chat_messages(&mut self, n: usize) {
        let from = self.peers.first().cloned().unwrap_or_else(|| self.me.clone());
        for i in 0..n {
            self.push_item(ChatItem::Message { from: from.clone(), text: format!("Test mesajı {}", i + 1), timestamp_ms: now_ms() });
            if !self.chat_open() {
                self.unread += 1;
            }
        }
    }

    /// DEV-ONLY: start sharing the first screen right away.
    pub fn debug_start_share(&mut self, media: &mut Media) {
        let sources = Media::list_sources();
        if let Some(source) = sources.into_iter().find(|s| matches!(s.target, CaptureTarget::Monitor(_))) {
            self.picker = Some(Picker {
                sources: Some(vec![source]),
                thumbs: vec![None],
                tab: SourceTab::Screens,
                selected: Some(0),
                resolution: media::DEFAULT_RESOLUTION,
                fps: media::DEFAULT_FPS,
                audio: true,
                error: None,
            });
            let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
            let _ = self.update(Message::PickerStart, &tx, media);
        }
    }

    /// DEV-ONLY: the viewer presses "Kontrol iste".
    pub fn debug_request_remote(&mut self, media: &mut Media) {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let _ = self.update(Message::Party(PartyMsg::RequestRemote), &tx, media);
    }

    /// DEV-ONLY: open the fullscreen chat overlay.
    pub fn debug_fs_chat(&mut self) {
        self.fs_chat = true;
    }

    /// DEV-ONLY: enter fullscreen (as the F key does).
    pub fn debug_fullscreen(&mut self) -> Task<Message> {
        if self.is_watching() && !self.fullscreen {
            self.fullscreen = true;
            self.fs_chat = false;
            return set_fullscreen(true);
        }
        Task::none()
    }
}
