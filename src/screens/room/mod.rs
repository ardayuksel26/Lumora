//! Room screen: voice-channel sidebar, participant grid / focused stream, call controls and chat.

use std::collections::HashMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use iced::widget::{container, image, operation, pick_list, stack};
use iced::{Element, Length, Subscription, Task, alignment, keyboard, mouse, window};
use lumora_proto::{
    CaptureSource, CaptureTarget, FriendStatus, NetCommand, NetEvent, PeerId, PeerInfo, RemoteAction, StreamInfo,
};
use tokio::sync::mpsc::UnboundedSender;

use crate::chat::{self, ChatItem};
use crate::components::party;
use crate::components::stream_area;
use crate::components::tile::PersonTile;
use crate::icons::Icon;
use crate::media::{self, AudioDevices, CameraDevice, Media, MediaStats, StreamStats};
use crate::remote_access::{AccessOutcome, AccessState, RemoteMode, RequestAction};
use crate::room_ui::{self, OverlayVisibility};
use crate::settings::{self, Settings};
use crate::video::{self, FpsMeter, FrameSink};
use crate::voice::VoiceState;
use crate::watchparty::{Cameras, Party};
use crate::{components, theme};

mod keys;
mod party_events;
mod party_view;
mod sidebar;
mod update;
mod view;
mod watch_party;
mod widgets;

pub use keys::{KeyAction, key_action};
pub use watch_party::{PartyMsg, RawInput};
#[allow(unused_imports)]
use {party_view::*, watch_party::*, widgets::*};

const CHAT_SCROLL: &str = "chat-scroll";
const CHAT_INPUT: &str = "chat-input";
/// While typing, re-announce at most this often.
const TYPING_RESEND: Duration = Duration::from_millis(1500);
/// Forget a remote "typing" state after this long without a refresh.
const TYPING_EXPIRE: Duration = Duration::from_secs(3);
const PICKER_COLUMNS: usize = 3;
/// Width of the chat splitter handle.
const SPLIT_W: f32 = 6.0;
/// Half of it: keeps the cursor centered on the handle while dragging.
const SPLIT_GRIP: f32 = SPLIT_W / 2.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceTab {
    Apps,
    Screens,
}

impl SourceTab {
    fn matches(self, s: &CaptureSource) -> bool {
        matches!(
            (self, s.target),
            (SourceTab::Apps, CaptureTarget::Window(_)) | (SourceTab::Screens, CaptureTarget::Monitor(_))
        )
    }
}

#[derive(Debug, Clone)]
pub enum Message {
    InputChanged(String),
    Send,
    Copy,
    /// Carries the copy generation so an older timer cannot hide a newer "copied" state.
    CopiedReset(u32),
    Leave,
    /// Show / hide the chat panel (the overlay panel while fullscreen).
    ToggleChat,
    /// Splitter on the chat's left edge: pressed / dragged (window, cursor x) / released.
    ChatSplitPress,
    ChatSplitDrag(window::Id, f32),
    ChatSplitRelease,
    /// Double click on the splitter: back to the default width.
    ChatSplitReset,
    ChatSplitHover(bool),
    /// The pointer rests on / left the video control bar.
    BarOver(bool),
    /// Re-evaluates the control bar auto-hide.
    OverlayTick,
    /// HUD window: start dragging it (handled by the app, which knows the window).
    HudDrag,
    /// HUD button: show / hide the floating camera panel.
    ToggleCamPanel,
    /// Close button of the camera panel.
    CloseCamPanel,
    /// Camera panel window: start dragging it (handled by the app, which knows the window).
    CamsDrag,
    /// Drives the typing-indicator animation and expiry.
    TypingTick,
    // --- screen sharing ---
    ShareClicked,
    SourcesLoaded(Vec<CaptureSource>),
    PickerTab(SourceTab),
    PickerSelect(usize),
    PickerResolution(usize),
    PickerFps(usize),
    PickerStart,
    PickerCancel,
    StopShare,
    Watch(PeerId),
    StopWatch,
    ToggleFullscreen,
    ToggleStats,
    Hover(bool),
    /// About once per second while streaming or watching.
    StatsTick,
    Key(KeyAction),
    // --- voice ---
    ToggleMute,
    ToggleDeafen,
    OpenAudioSettings,
    CloseAudioSettings,
    DevicesLoaded(AudioDevices),
    PickInput(DeviceChoice),
    PickOutput(DeviceChoice),
    NoiseSuppression(bool),
    EchoCancellation(bool),
    /// Voice-activity threshold, 0..1 (live while dragging).
    Vad(f32),
    /// A slider was let go: write the settings file.
    SliderReleased,
    /// ~10x/s while in a room.
    SpeakingTick,
    /// ~20x/s while the audio settings are open.
    LevelTick,
    PeerClicked(PeerId),
    /// Per-peer volume in percent (0..=200).
    PeerVolume(PeerId, f32),
    /// Stream volume in percent (0..=200).
    StreamVolume(f32),
    StreamMuteToggle,
    PickerAudio(bool),
    /// "Arkadaş davet et": handled by the app (friends invite modal).
    InviteFriends,
    /// "Arkadaş ekle" on a participant: handled by the app (sends a friend request).
    AddFriend(PeerId),
    /// "İsteği kabul et" on a participant who already asked us: handled by the app.
    AcceptFriend(PeerId),
    /// Camera + watch-party extras (see `watch_party.rs`).
    Party(PartyMsg),
}

/// An entry of the device pick lists; `None` = system default.
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceChoice(Option<String>);

impl std::fmt::Display for DeviceChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0.as_deref().unwrap_or("Varsayılan"))
    }
}

fn device_choices(names: &[String]) -> Vec<DeviceChoice> {
    std::iter::once(DeviceChoice(None)).chain(names.iter().cloned().map(|n| DeviceChoice(Some(n)))).collect()
}

/// State of the "Ses ayarları" modal.
#[derive(Debug)]
struct AudioModal {
    /// `None` while the camera list is still loading.
    cameras: Option<Vec<CameraDevice>>,
    /// `None` while the device list is still loading.
    devices: Option<AudioDevices>,
    level: f32,
}

/// Icon + label of the voice status line under my name.
fn voice_status(v: &VoiceState) -> &'static str {
    if v.deafened {
        "Kulaklık kapalı"
    } else if v.muted {
        "Mikrofon kapalı"
    } else {
        "Ses bağlı"
    }
}

/// Stream-volume icon for a gain.
fn volume_icon(gain: f32) -> Icon {
    if gain <= 0.0 {
        Icon::VolumeX
    } else if gain < 0.5 {
        Icon::Volume1
    } else {
        Icon::Volume2
    }
}

#[derive(Debug)]
struct Picker {
    /// `None` while `list_sources` is still running.
    sources: Option<Vec<CaptureSource>>,
    thumbs: Vec<Option<image::Handle>>,
    tab: SourceTab,
    selected: Option<usize>,
    resolution: usize,
    fps: usize,
    /// Also share the audio ("Sesi de paylaş").
    audio: bool,
    error: Option<String>,
}

/// What the room knows about one of my contacts (fed by the app from the friends list).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomFriend {
    pub status: FriendStatus,
    /// My local nickname for them (shown instead of their room name).
    pub nickname: Option<String>,
}

#[derive(Debug)]
pub struct State {
    pub ticket: String,
    pub is_host: bool,
    pub me: PeerInfo,
    pub peers: Vec<PeerInfo>,
    pub chat: chat::ChatLog,
    pub input: String,
    copied: bool,
    copy_gen: u32,
    show_chat: bool,
    /// Fullscreen: the chat overlay is open.
    fs_chat: bool,
    /// Chat panel width in logical pixels (clamped against the window when drawn).
    chat_width: f32,
    /// Logical width of the main window.
    win_w: f32,
    /// The main window (splitter events of the HUD window are ignored).
    main_window: Option<window::Id>,
    split_drag: bool,
    split_hover: bool,
    /// Chat messages that arrived while the chat was hidden.
    unread: u32,
    /// What I am sharing (the HUD opens on its monitor).
    share_target: Option<CaptureTarget>,
    /// My contacts (friends and pending requests), when the app told us: labels on the
    /// full-control prompt, nicknames and the "Arkadaş ekle" button. The app feeds it through
    /// [`State::set_friends`]; `None` = not provided.
    friends: Option<HashMap<PeerId, RoomFriend>>,
    /// The names peers chose for this room (`peers[i].name` may show my nickname instead).
    real_names: HashMap<PeerId, String>,
    /// Peers currently typing, with when we last heard about it.
    typing: HashMap<PeerId, Instant>,
    /// When we last told the room we are typing (`None` = not typing).
    typing_sent: Option<Instant>,
    /// Animation frame for the "…" dots.
    dots: u8,
    // --- screen sharing ---
    sink: FrameSink,
    /// Streams of other peers.
    streamers: Vec<StreamInfo>,
    watching: Option<PeerId>,
    streaming: bool,
    viewers: u32,
    picker: Option<Picker>,
    fullscreen: bool,
    overlay: OverlayVisibility,
    /// DEV-ONLY: keep the control bar visible for screenshots.
    debug_pin: bool,
    show_stats: bool,
    stats: MediaStats,
    fps_meter: FpsMeter,
    // --- voice ---
    voice: VoiceState,
    /// The voice state last pushed to the media layer.
    voice_sent: VoiceState,
    settings: Settings,
    /// (muted, deafened) of the other peers.
    peer_voice: HashMap<PeerId, (bool, bool)>,
    speaking: Vec<PeerId>,
    me_speaking: bool,
    /// Peer whose volume popover is open.
    popover: Option<PeerId>,
    audio_modal: Option<AudioModal>,
    /// Stream volume before it was muted with the speaker button.
    stream_prev: f32,
    // --- camera / watch party ---
    party: Party,
    cams: Cameras,
    /// The streamer hid the floating camera panel for the rest of this share.
    cam_panel_hidden: bool,
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn scroll_to_end() -> Task<Message> {
    operation::snap_to_end(CHAT_SCROLL)
}

fn set_fullscreen(on: bool) -> Task<Message> {
    let mode = if on { window::Mode::Fullscreen } else { window::Mode::Windowed };
    window::oldest().and_then(move |id| window::set_mode(id, mode))
}

/// Shortens `s` to at most `max` characters, adding an ellipsis.
pub fn ellipsize(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let head: String = s.chars().take(max.saturating_sub(1)).collect();
        format!("{}…", head.trim_end())
    }
}

/// Lines of the stats overlay.
fn stats_lines(s: Option<&StreamStats>, ui_fps: f32) -> Vec<String> {
    let mut lines = vec!["İstatistikler".to_string()];
    match s {
        Some(s) => {
            lines.push(format!("Çözünürlük : {}x{}", s.width, s.height));
            lines.push(format!("FPS (akış) : {:.0}", s.fps));
            lines.push(format!("FPS (ekran): {ui_fps:.0}"));
            lines.push(format!("Bitrate    : {} kbps", s.bitrate_kbps));
            lines.push(format!("Arka uç    : {}", s.backend));
            lines.push(match s.latency_ms {
                Some(ms) => format!("Gecikme    : {ms} ms"),
                None => "Gecikme    : -".to_string(),
            });
        }
        None => lines.push("Veri bekleniyor…".to_string()),
    }
    lines
}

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
        sink: FrameSink,
        settings: Settings,
    ) -> Self {
        Self {
            ticket,
            is_host,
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
            sink,
            streamers: Vec::new(),
            watching: None,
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
    fn push_voice(&mut self, media: &mut Media) {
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

    fn persist(&self) {
        settings::save(&self.settings);
    }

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
    fn friend_status(&self, id: &PeerId) -> Option<FriendStatus> {
        self.friends.as_ref()?.get(id).map(|f| f.status)
    }

    /// Shows each friend's nickname (if I gave one) instead of the name they chose.
    fn apply_nicknames(&mut self) {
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
    fn shown_name(&self, id: &PeerId, name: String) -> String {
        self.friends
            .as_ref()
            .and_then(|f| f.get(id))
            .filter(|f| f.status == FriendStatus::Friend)
            .and_then(|f| f.nickname.clone())
            .unwrap_or(name)
    }

    /// Short, comparable suffix of a peer's key.
    fn short_id(id: &PeerId) -> String {
        let s = &id.0;
        let n = s.chars().count();
        s.chars().skip(n.saturating_sub(6)).collect()
    }

    /// Name + key suffix of a full-control requester ("Deniz …a1b2c3").
    fn full_requester_label(&self, id: &PeerId) -> String {
        format!("{} …{}", self.stream_name(id), Self::short_id(id))
    }

    /// A whole monitor is being shared (unknown counts as whole: the stricter warning).
    fn sharing_whole_screen(&self) -> bool {
        !matches!(self.share_target, Some(CaptureTarget::Window(_)))
    }

    /// What I share while streaming: the HUD window follows this.
    pub fn hud_target(&self) -> Option<CaptureTarget> {
        self.streaming.then_some(self.share_target).flatten()
    }

    /// The camera panel window was closed by the system (Alt+F4): same as its close button.
    pub fn hide_cam_panel(&mut self) {
        self.cam_panel_hidden = true;
    }

    /// Tiles of the floating camera panel: my camera (when on) and every received camera.
    fn cam_tiles(&self) -> Vec<PersonTile<'_>> {
        std::iter::once(self.person_tile(&self.me, true))
            .chain(self.peers.iter().map(|p| self.person_tile(p, false)))
            .filter(|t| t.camera.is_some())
            .collect()
    }

    /// Camera panel window wanted right now: what I share (monitor to float on) and how many
    /// cameras it shows. `None` = no panel (not sharing, hidden, or no camera on).
    pub fn cams_panel(&self) -> Option<(CaptureTarget, usize)> {
        let target = self.hud_target().filter(|_| !self.cam_panel_hidden)?;
        let n = self.cam_tiles().len();
        (n > 0).then_some((target, n))
    }

    /// Any camera (mine or received) is on while I share: the HUD offers the panel toggle.
    pub fn cams_available(&self) -> bool {
        self.hud_target().is_some() && !self.cam_tiles().is_empty()
    }

    /// Content of the camera panel window (see `app/windows.rs`).
    pub fn cams_view(&self) -> Element<'_, Message> {
        components::streamer::cams_panel(self.cam_tiles(), Message::CloseCamPanel, Message::CamsDrag)
    }

    /// Chat panel currently visible (docked, or the fullscreen overlay).
    fn chat_open(&self) -> bool {
        if self.fullscreen && self.watching.is_some() { self.fs_chat } else { self.show_chat }
    }

    /// Chat width as drawn: never wider than half the window.
    fn chat_w(&self) -> f32 {
        room_ui::clamp_chat_width(self.chat_width, self.win_w)
    }

    fn set_chat_open(&mut self, open: bool) {
        if self.fullscreen && self.watching.is_some() {
            self.fs_chat = open;
        } else {
            self.show_chat = open;
            self.settings.chat_visible = open;
            self.persist();
        }
        if open {
            self.unread = 0;
        }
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
        if self.watching.is_some() && !self.fullscreen {
            self.fullscreen = true;
            self.fs_chat = false;
            return set_fullscreen(true);
        }
        Task::none()
    }

}

#[cfg(test)]
mod tests;
