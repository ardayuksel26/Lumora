//! Construction, voice / persistence plumbing and friend names of the room `State`.

use super::*;

impl State {
    /// Single entry point for adding chat items; keeps the list bounded.
    pub(crate) fn push_item(&mut self, item: ChatItem) {
        self.chat.push(item);
    }

    pub fn new(
        ticket: String,
        is_host: bool,
        me: PeerInfo,
        peers: Vec<PeerInfo>,
        settings: Settings,
    ) -> Self {
        Self {
            ticket,
            is_host,
            clock_skew: None,
            me,
            peers,
            chat: chat::ChatLog::default(),
            input: String::new(),
            copied: false,
            copy_gen: 0,
            show_chat: settings.chat_visible,
            fs_chat: false,
            chat_width: settings.chat_width,
            win_w: 1280.0,
            main_window: None,
            split_drag: false,
            split_hover: false,
            unread: 0,
            share_target: None,
            friends: None,
            real_names: HashMap::new(),
            typing: HashMap::new(),
            typing_sent: None,
            dots: 0,
            streamers: Vec::new(),
            watched: WatchSet::default(),
            streaming: false,
            viewers: 0,
            picker: None,
            fullscreen: false,
            overlay: OverlayVisibility::default(),
            debug_pin: false,
            show_stats: false,
            stats: MediaStats::default(),
            fps_meter: FpsMeter::default(),
            voice: VoiceState::default(),
            voice_sent: VoiceState::default(),
            stream_prev: if settings.stream_volume > 0.0 { settings.stream_volume } else { 1.0 },
            settings,
            peer_voice: HashMap::new(),
            speaking: Vec::new(),
            me_speaking: false,
            popover: None,
            audio_modal: None,
            party: Party::default(),
            cams: Cameras::default(),
            cam_panel_hidden: false,
            moderation: Default::default(),
            react_above_stream: false,
        }
    }

    /// Pushes the saved audio preferences and volumes to the media layer and
    /// resets my mute/deafen state (called right after the room is created).
    pub fn apply_saved(&mut self, media: &mut Media) {
        media.set_audio_settings(self.settings.audio.clone());
        media.set_stream_volume(self.settings.stream_volume);
        for peer in &self.peers {
            if let Some(&g) = self.settings.peer_volumes.get(&peer.id.0) {
                media.set_peer_volume(&peer.id, g);
            }
        }
        media.set_deafened(false);
        media.set_muted(false);
    }

    /// Mirrors `self.voice` into the media layer (which also tells the room).
    /// Deafening implies muting inside `Media`, so `set_muted` is only needed
    /// when the wanted mute state differs from what that implies.
    pub(super) fn push_voice(&mut self, media: &mut Media) {
        let (want, sent) = (self.voice, self.voice_sent);
        let mut implied_muted = sent.muted;
        if want.deafened != sent.deafened {
            media.set_deafened(want.deafened);
            implied_muted = want.deafened || sent.muted;
        }
        if want.muted != implied_muted {
            media.set_muted(want.muted);
        }
        self.voice_sent = want;
    }

    pub(super) fn persist(&self) {
        // Home-screen panel widths are owned by the home screen; keep whatever is on disk.
        let disk = settings::load();
        let mut s = self.settings.clone();
        s.home_left_width = disk.home_left_width;
        s.home_right_width = disk.home_right_width;
        settings::save(&s);
    }

    /// Commands queued while handling network events (the app sends them).
    pub fn take_outbox(&mut self) -> Vec<NetCommand> {
        std::mem::take(&mut self.party.outbox)
    }

    /// The window the room lives in, and its logical width.
    pub fn set_main_window(&mut self, id: window::Id, width: f32) {
        self.main_window = Some(id);
        self.win_w = width;
    }

    pub fn set_window_width(&mut self, width: f32) {
        if width > 0.0 {
            self.win_w = width;
        }
    }

    /// The app passes my contacts so the full-control prompt can say whether the requester is
    /// a friend ("Arkadaşın" / "Arkadaş listende değil"), friends show under my nickname for
    /// them, and participants who are not friends yet get an "Arkadaş ekle" button.
    pub fn set_friends(&mut self, friends: HashMap<PeerId, RoomFriend>) {
        self.friends = Some(friends);
        self.apply_nicknames();
    }

    /// Relationship with `id`, if any.
    pub(super) fn friend_status(&self, id: &PeerId) -> Option<FriendStatus> {
        self.friends.as_ref()?.get(id).map(|f| f.status)
    }

    /// Shows each friend's nickname (if I gave one) instead of the name they chose.
    pub(super) fn apply_nicknames(&mut self) {
        for p in &mut self.peers {
            let real = self.real_names.entry(p.id.clone()).or_insert_with(|| p.name.clone());
            let nick = self
                .friends
                .as_ref()
                .and_then(|f| f.get(&p.id))
                .filter(|f| f.status == FriendStatus::Friend)
                .and_then(|f| f.nickname.clone());
            p.name = nick.unwrap_or_else(|| real.clone());
        }
    }

    /// Nickname of `id` if they are a friend I named, else `name`.
    pub(super) fn shown_name(&self, id: &PeerId, name: String) -> String {
        self.friends
            .as_ref()
            .and_then(|f| f.get(id))
            .filter(|f| f.status == FriendStatus::Friend)
            .and_then(|f| f.nickname.clone())
            .unwrap_or(name)
    }

    /// Short, comparable suffix of a peer's key.
    pub(super) fn short_id(id: &PeerId) -> String {
        let s = &id.0;
        let n = s.chars().count();
        s.chars().skip(n.saturating_sub(6)).collect()
    }

    /// Name + key suffix of a full-control requester ("Deniz …a1b2c3").
    pub(super) fn full_requester_label(&self, id: &PeerId) -> String {
        format!("{} …{}", self.stream_name(id), Self::short_id(id))
    }

    /// A whole monitor is being shared (unknown counts as whole: the stricter warning).
    pub(super) fn sharing_whole_screen(&self) -> bool {
        !matches!(self.share_target, Some(CaptureTarget::Window(_)))
    }

    /// What I share while streaming: the HUD window follows this.
    pub fn hud_target(&self) -> Option<CaptureTarget> {
        self.streaming.then_some(self.share_target).flatten()
    }
}
