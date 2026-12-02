//! Room screen: voice-channel sidebar, participant grid / focused stream, call controls and chat.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use iced::widget::{
    Space, button, checkbox, column, container, image, mouse_area, opaque, operation, pick_list, progress_bar, row,
    scrollable, slider, stack, text, text_input, toggler, tooltip,
};
use iced::{Element, Length, Subscription, Task, alignment, clipboard, keyboard, mouse, window};
use lumora_proto::{CaptureSource, CaptureTarget, NetCommand, NetEvent, PeerId, PeerInfo, RemoteAction, StreamInfo};
use tokio::sync::mpsc::UnboundedSender;

use crate::chat::{self, ChatItem, Group};
use crate::components::grid::{self, Tile};
use crate::components::party;
use crate::components::stream_area;
use crate::components::tile::{InviteTile, PersonTile, StreamTile};
use crate::components::control_bar;
use crate::icons::{Icon, icon};
use crate::media::{self, AudioDevices, CameraDevice, Media, MediaStats, StreamStats};
use crate::remote_access::{AccessOutcome, AccessState, RemoteMode, RequestAction};
use crate::room_ui::{self, OverlayVisibility};
use crate::settings::{self, Settings};
use crate::video::{self, FpsMeter, FrameSink};
use crate::voice::{self, VoiceState};
use crate::watchparty::{Cameras, Party};
use crate::{components, theme};

#[path = "room_party.rs"]
mod party_impl;
pub use party_impl::{PartyMsg, RawInput};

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

/// Keyboard shortcuts the room cares about (see [`key_action`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyAction {
    Escape,
    Fullscreen,
    Stats,
    ToggleMute,
    ToggleDeafen,
    /// Space: play / pause the shared stream (remote control).
    PlayPause,
}

/// Maps a key press to a room shortcut. `captured` = a focused widget (the
/// chat input) already consumed the key, so plain letters must not trigger.
pub fn key_action(key: &keyboard::Key, modifiers: keyboard::Modifiers, captured: bool) -> Option<KeyAction> {
    let chord = modifiers.control() && modifiers.shift() && !modifiers.alt();
    use keyboard::key::Named;
    match key.as_ref() {
        keyboard::Key::Named(Named::Escape) => Some(KeyAction::Escape),
        keyboard::Key::Named(Named::Space)
            if !captured && !modifiers.control() && !modifiers.alt() && !modifiers.command() =>
        {
            Some(KeyAction::PlayPause)
        }
        keyboard::Key::Character(c) if !captured => {
            if c.eq_ignore_ascii_case("f") && !modifiers.control() && !modifiers.alt() && !modifiers.command() {
                Some(KeyAction::Fullscreen)
            } else if c.eq_ignore_ascii_case("s") && modifiers.control() && modifiers.shift() {
                Some(KeyAction::Stats)
            } else if c.eq_ignore_ascii_case("m") && chord {
                Some(KeyAction::ToggleMute)
            } else if c.eq_ignore_ascii_case("d") && chord {
                Some(KeyAction::ToggleDeafen)
            } else {
                None
            }
        }
        _ => None,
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
    /// Camera + watch-party extras (see room_party.rs).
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
    /// Friends list ids, when the app told us (shown in the full-control prompt). The app
    /// feeds it through [`State::set_friend_ids`]; `None` = not provided (only the key suffix shows).
    friend_ids: Option<HashSet<PeerId>>,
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
            friend_ids: None,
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

    /// The app passes the ids of my friends so the full-control prompt can say whether the
    /// requester is one ("Arkadaşın" / "Arkadaş listende değil").
    pub fn set_friend_ids(&mut self, ids: HashSet<PeerId>) {
        self.friend_ids = Some(ids);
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

    /// Content of the camera panel window (see `app.rs`).
    pub fn cams_view(&self) -> Element<'_, Message> {
        components::streamer::cams_panel(self.cam_tiles(), Message::CloseCamPanel)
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

    fn open_audio_settings(&mut self) -> Task<Message> {
        if self.audio_modal.is_some() {
            return Task::none();
        }
        self.audio_modal = Some(AudioModal { devices: None, cameras: None, level: 0.0 });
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

    fn apply_audio(&self, media: &mut Media) {
        media.set_audio_settings(self.settings.audio.clone());
    }

    fn set_stream_gain(&mut self, gain: f32, media: &mut Media) {
        let gain = gain.clamp(0.0, voice::MAX_GAIN);
        self.settings.stream_volume = gain;
        if gain > 0.0 {
            self.stream_prev = gain;
        }
        media.set_stream_volume(gain);
    }

    pub fn is_watching(&self) -> bool {
        self.watching.is_some()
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

    fn open_picker(&mut self) -> Task<Message> {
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

    fn watch(&mut self, peer: PeerId, media: &mut Media) {
        self.sink.clear();
        media.watch(peer.clone());
        self.watching = Some(peer);
        self.overlay.reset();
        self.stats = media.stats();
    }

    /// My stream is over: forget viewers, requests and grants.
    fn end_share(&mut self) {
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

    /// Back to the placeholder; leaves fullscreen.
    fn stop_watching(&mut self, media: &mut Media) -> Task<Message> {
        if self.watching.take().is_some() {
            media.stop_watching();
            self.drop_control(media);
        }
        if std::mem::take(&mut self.fullscreen) {
            return set_fullscreen(false);
        }
        Task::none()
    }

    /// Called by the app when the room is torn down.
    pub fn teardown(&mut self, media: &mut Media) -> Task<Message> {
        self.party_teardown(media);
        media.stop_stream();
        self.end_share();
        self.stop_watching(media)
    }

    fn update_inner(
        &mut self,
        message: Message,
        commands: &UnboundedSender<NetCommand>,
        media: &mut Media,
    ) -> Task<Message> {
        match message {
            Message::InputChanged(v) => {
                self.input = v;
                if self.input.trim().is_empty() {
                    self.stop_typing(commands);
                } else if self.typing_sent.is_none_or(|t| t.elapsed() >= TYPING_RESEND) {
                    self.typing_sent = Some(Instant::now());
                    let _ = commands.send(NetCommand::SetTyping { typing: true });
                }
                Task::none()
            }
            Message::TypingTick => {
                self.typing.retain(|_, t| t.elapsed() < TYPING_EXPIRE);
                self.dots = (self.dots + 1) % 3;
                Task::none()
            }
            Message::Send => {
                let text = self.input.trim().to_string();
                if text.is_empty() {
                    return Task::none();
                }
                self.input.clear();
                self.stop_typing(commands);
                let _ = commands.send(NetCommand::SendChat { text: text.clone() });
                self.push_item(ChatItem::Message { from: self.me.clone(), text, timestamp_ms: now_ms() });
                Task::batch([scroll_to_end(), operation::focus(CHAT_INPUT)])
            }
            Message::Copy => {
                self.copied = true;
                self.copy_gen = self.copy_gen.wrapping_add(1);
                let generation = self.copy_gen;
                Task::batch([
                    clipboard::write(self.ticket.clone()),
                    Task::perform(tokio::time::sleep(Duration::from_secs(2)), move |_| {
                        Message::CopiedReset(generation)
                    }),
                ])
            }
            Message::CopiedReset(generation) => {
                if generation == self.copy_gen {
                    self.copied = false;
                }
                Task::none()
            }
            Message::Leave => {
                let _ = commands.send(NetCommand::LeaveRoom);
                self.teardown(media)
            }
            Message::ToggleChat => {
                self.set_chat_open(!self.chat_open());
                Task::none()
            }
            Message::ChatSplitPress => {
                self.split_drag = true;
                Task::none()
            }
            Message::ChatSplitDrag(id, x) => {
                if self.split_drag && self.main_window.is_none_or(|m| m == id) {
                    self.chat_width = room_ui::dragged_chat_width(x, self.win_w, SPLIT_GRIP);
                }
                Task::none()
            }
            Message::ChatSplitRelease => {
                if std::mem::take(&mut self.split_drag) {
                    self.settings.chat_width = self.chat_w();
                    self.persist();
                }
                Task::none()
            }
            Message::ChatSplitReset => {
                self.split_drag = false;
                self.chat_width = room_ui::CHAT_DEFAULT;
                self.settings.chat_width = room_ui::CHAT_DEFAULT;
                self.persist();
                Task::none()
            }
            Message::ChatSplitHover(h) => {
                self.split_hover = h;
                Task::none()
            }
            Message::BarOver(over) => {
                self.overlay.over_bar = over;
                Task::none()
            }
            Message::OverlayTick | Message::HudDrag => Task::none(),
            Message::ToggleCamPanel => {
                self.cam_panel_hidden = !self.cam_panel_hidden;
                Task::none()
            }
            Message::CloseCamPanel => {
                self.cam_panel_hidden = true;
                Task::none()
            }
            Message::ShareClicked => self.open_picker(),
            Message::SourcesLoaded(sources) => {
                if let Some(p) = &mut self.picker {
                    p.thumbs = sources
                        .iter()
                        .map(|s| {
                            s.thumbnail
                                .as_ref()
                                .map(|t| image::Handle::from_rgba(t.width, t.height, t.rgba.clone()))
                        })
                        .collect();
                    p.sources = Some(sources);
                }
                Task::none()
            }
            Message::PickerTab(tab) => {
                if let Some(p) = &mut self.picker {
                    p.tab = tab;
                    let keep = p
                        .selected
                        .and_then(|i| p.sources.as_ref().and_then(|s| s.get(i)))
                        .is_some_and(|s| tab.matches(s));
                    if !keep {
                        p.selected = None;
                    }
                }
                Task::none()
            }
            Message::PickerSelect(i) => {
                if let Some(p) = &mut self.picker {
                    p.selected = Some(i);
                    p.error = None;
                }
                Task::none()
            }
            Message::PickerResolution(i) => {
                if let Some(p) = &mut self.picker {
                    p.resolution = i;
                }
                Task::none()
            }
            Message::PickerFps(i) => {
                if let Some(p) = &mut self.picker {
                    p.fps = i;
                }
                Task::none()
            }
            Message::PickerCancel => {
                self.picker = None;
                Task::none()
            }
            Message::PickerStart => {
                let Some(p) = &mut self.picker else { return Task::none() };
                let Some(source) = p.selected.and_then(|i| p.sources.as_ref()?.get(i)).cloned() else {
                    return Task::none();
                };
                media.set_remote_control(self.party.host.mode == RemoteMode::Everyone);
                media.set_pointer_allowed(!self.party.pointer_off);
                match media.start_stream(&source, media::settings(p.resolution, p.fps, p.audio)) {
                    Ok(()) => {
                        self.share_target = Some(source.target);
                        self.picker = None;
                        self.streaming = true;
                        self.viewers = 0;
                        self.stats = media.stats();
                        self.push_item(ChatItem::System("Ekran paylaşımını başlattın".into()));
                        scroll_to_end()
                    }
                    Err(e) => {
                        p.error = Some(format!("Yayın başlatılamadı: {e}"));
                        Task::none()
                    }
                }
            }
            Message::StopShare => {
                media.stop_stream();
                self.end_share();
                self.push_item(ChatItem::System("Ekran paylaşımını durdurdun".into()));
                scroll_to_end()
            }
            Message::Watch(peer) => {
                self.watch(peer, media);
                Task::none()
            }
            Message::StopWatch => self.stop_watching(media),
            Message::ToggleFullscreen => {
                if self.watching.is_none() {
                    return Task::none();
                }
                self.fullscreen = !self.fullscreen;
                self.fs_chat = false;
                set_fullscreen(self.fullscreen)
            }
            Message::ToggleStats => {
                self.show_stats = !self.show_stats;
                Task::none()
            }
            Message::Hover(h) => {
                if h {
                    self.overlay.enter(Instant::now());
                } else {
                    self.overlay.exit();
                }
                Task::none()
            }
            Message::StatsTick => {
                self.stats = media.stats();
                // The media layer stopped on its own (window closed, encoder error).
                if self.streaming && self.stats.streaming.is_none() {
                    self.end_share();
                    media.set_full_control(&[]);
                }
                self.fps_meter.sample(self.sink.presented_count());
                Task::none()
            }
            Message::ToggleMute => {
                self.voice.toggle_mute();
                self.push_voice(media);
                Task::none()
            }
            Message::ToggleDeafen => {
                self.voice.toggle_deafen();
                self.push_voice(media);
                Task::none()
            }
            Message::OpenAudioSettings => self.open_audio_settings(),
            Message::CloseAudioSettings => {
                self.audio_modal = None;
                self.persist();
                Task::none()
            }
            Message::DevicesLoaded(devices) => {
                if let Some(m) = &mut self.audio_modal {
                    m.devices = Some(devices);
                }
                Task::none()
            }
            Message::PickInput(DeviceChoice(d)) => {
                self.settings.audio.input_device = d;
                self.apply_audio(media);
                self.persist();
                Task::none()
            }
            Message::PickOutput(DeviceChoice(d)) => {
                self.settings.audio.output_device = d;
                self.apply_audio(media);
                self.persist();
                Task::none()
            }
            Message::NoiseSuppression(on) => {
                self.settings.audio.noise_suppression = on;
                self.apply_audio(media);
                self.persist();
                Task::none()
            }
            Message::EchoCancellation(on) => {
                self.settings.audio.echo_cancellation = on;
                self.apply_audio(media);
                self.persist();
                Task::none()
            }
            Message::Vad(v) => {
                self.settings.audio.vad_threshold = v.clamp(0.0, 1.0);
                self.apply_audio(media);
                Task::none()
            }
            Message::SliderReleased => {
                self.persist();
                Task::none()
            }
            Message::SpeakingTick => {
                let (peers, me) = media.speaking();
                let me = me && !self.voice.muted;
                // Unchanged (the common case): leave the state alone.
                if self.me_speaking != me {
                    self.me_speaking = me;
                }
                // Order is not stable (hash map order): compare as sets.
                if self.speaking.len() != peers.len() || !peers.iter().all(|p| self.speaking.contains(p)) {
                    self.speaking = peers;
                }
                Task::none()
            }
            Message::LevelTick => {
                if let Some(m) = &mut self.audio_modal {
                    m.level = media.mic_level().clamp(0.0, 1.0);
                }
                Task::none()
            }
            Message::PeerClicked(peer) => {
                self.popover = if self.popover.as_ref() == Some(&peer) { None } else { Some(peer) };
                Task::none()
            }
            Message::PeerVolume(peer, pct) => {
                let gain = voice::pct_to_gain(pct);
                media.set_peer_volume(&peer, gain);
                self.settings.peer_volumes.insert(peer.0, gain);
                Task::none()
            }
            Message::StreamVolume(pct) => {
                self.set_stream_gain(voice::pct_to_gain(pct), media);
                Task::none()
            }
            Message::StreamMuteToggle => {
                let gain = if self.settings.stream_volume > 0.0 { 0.0 } else { self.stream_prev };
                self.set_stream_gain(gain, media);
                self.persist();
                Task::none()
            }
            Message::InviteFriends => Task::none(),
            Message::Party(p) => self.party_update(p, commands, media),
            Message::PickerAudio(on) => {
                if let Some(p) = &mut self.picker {
                    p.audio = on;
                }
                Task::none()
            }
            Message::Key(action) => match action {
                KeyAction::ToggleMute => self.update(Message::ToggleMute, commands, media),
                KeyAction::ToggleDeafen => self.update(Message::ToggleDeafen, commands, media),
                KeyAction::Escape => {
                    if self.party.reactions_open {
                        self.party.reactions_open = false;
                        Task::none()
                    } else if self.audio_modal.is_some() {
                        self.update(Message::CloseAudioSettings, commands, media)
                    } else if self.popover.is_some() {
                        self.popover = None;
                        Task::none()
                    } else if self.picker.is_some() {
                        self.picker = None;
                        Task::none()
                    } else if self.fullscreen {
                        self.fullscreen = false;
                        set_fullscreen(false)
                    } else {
                        Task::none()
                    }
                }
                KeyAction::Fullscreen if self.picker.is_none() => self.update(Message::ToggleFullscreen, commands, media),
                KeyAction::PlayPause => {
                    self.update(Message::Party(PartyMsg::Remote(RemoteAction::PlayPause)), commands, media)
                }
                KeyAction::Stats => {
                    self.show_stats = !self.show_stats;
                    Task::none()
                }
                KeyAction::Fullscreen => Task::none(),
            },
        }
    }

    /// Applies room-related network events.
    fn on_event_inner(&mut self, event: NetEvent, media: &mut Media) -> Task<Message> {
        match event {
            NetEvent::VoiceState { peer, muted, deafened } => {
                self.peer_voice.insert(peer, (muted, deafened));
                return Task::none();
            }
            NetEvent::PeerJoined(peer) => {
                if let Some(&g) = self.settings.peer_volumes.get(&peer.id.0) {
                    media.set_peer_volume(&peer.id, g);
                }
                self.push_item(ChatItem::System(format!("{} odaya katıldı", peer.name)));
                if !self.peers.iter().any(|p| p.id == peer.id) {
                    self.peers.push(peer);
                }
            }
            NetEvent::Typing { peer, typing } => {
                if typing {
                    self.typing.insert(peer, Instant::now());
                } else {
                    self.typing.remove(&peer);
                }
                return Task::none();
            }
            NetEvent::PeerLeft(id) => {
                self.typing.remove(&id);
                self.peer_voice.remove(&id);
                self.speaking.retain(|p| p != &id);
                if self.popover.as_ref() == Some(&id) {
                    self.popover = None;
                }
                let name = self.name_of(&id);
                self.peers.retain(|p| p.id != id);
                self.push_item(ChatItem::System(format!("{name} odadan ayrıldı")));
                if self.streamers.iter().any(|s| s.peer == id) {
                    // The network layer also sends StreamEnded; this just makes sure.
                    return Task::batch([self.on_stream_ended(&id, &name, media), scroll_to_end()]);
                }
            }
            NetEvent::Chat(msg) => {
                self.typing.remove(&msg.from.id);
                if !self.chat_open() {
                    self.unread = self.unread.saturating_add(1);
                }
                self.push_item(ChatItem::Message {
                    from: msg.from,
                    text: msg.text,
                    timestamp_ms: msg.timestamp_ms,
                });
            }
            NetEvent::Error(e) => self.push_item(ChatItem::System(format!("Hata: {e}"))),
            NetEvent::StreamAvailable(info) => {
                if info.peer == self.me.id {
                    return Task::none();
                }
                match self.streamers.iter_mut().find(|s| s.peer == info.peer) {
                    Some(existing) => *existing = info,
                    None => {
                        let name = self.name_of(&info.peer);
                        self.push_item(ChatItem::System(format!("{name} ekranını paylaşmaya başladı")));
                        self.streamers.push(info);
                    }
                }
            }
            NetEvent::StreamEnded(peer) => {
                let name = self.name_of(&peer);
                let known = self.streamers.iter().any(|s| s.peer == peer);
                let task = self.on_stream_ended(&peer, &name, media);
                return if known { Task::batch([task, scroll_to_end()]) } else { task };
            }
            NetEvent::ViewerCount(n) => {
                self.viewers = n;
                return Task::none();
            }
            NetEvent::Watching { peer } => {
                if self.watching.is_none() {
                    self.watching = Some(peer);
                }
                return Task::none();
            }
            NetEvent::StoppedWatching { peer, reason } => {
                if self.watching.as_ref() == Some(&peer) {
                    self.watching = None;
                    self.party.viewer.forget(&peer);
                    self.party.viewer_full.forget(&peer);
                    self.drop_control(media);
                    self.sink.clear();
                    let leave_fs = std::mem::take(&mut self.fullscreen);
                    if let Some(r) = reason {
                        self.push_item(ChatItem::System(format!("İzleme sonlandı: {r}")));
                    }
                    return Task::batch([if leave_fs { set_fullscreen(false) } else { Task::none() }, scroll_to_end()]);
                }
                return Task::none();
            }
            _ => return Task::none(),
        }
        scroll_to_end()
    }

    /// A streamer is gone: forget the stream and, if we watched it, fall back to the placeholder.
    fn on_stream_ended(&mut self, peer: &PeerId, name: &str, media: &mut Media) -> Task<Message> {
        let known = self.streamers.iter().any(|s| &s.peer == peer);
        self.streamers.retain(|s| &s.peer != peer);
        self.party.viewer.forget(peer);
        self.party.viewer_full.forget(peer);
        if known {
            self.push_item(ChatItem::System(format!("{name} yayını bitirdi")));
        }
        if self.watching.as_ref() == Some(peer) {
            return self.stop_watching(media);
        }
        Task::none()
    }

    fn stop_typing(&mut self, commands: &UnboundedSender<NetCommand>) {
        if self.typing_sent.take().is_some() {
            let _ = commands.send(NetCommand::SetTyping { typing: false });
        }
    }

    /// The speaking poll can only change something when somebody could be speaking
    /// (my mic is live, or others are in the room) or a ring is still lit and must clear.
    fn needs_speaking_tick(&self) -> bool {
        self.me_speaking
            || !self.speaking.is_empty()
            || !self.peers.is_empty()
            || !(self.voice.muted || self.voice.deafened)
    }

    pub fn subscription(&self) -> Subscription<Message> {
        let typing = if self.typing.is_empty() {
            Subscription::none()
        } else {
            iced::time::every(Duration::from_millis(450)).map(|_| Message::TypingTick)
        };
        let stats = if self.streaming || self.watching.is_some() {
            iced::time::every(Duration::from_secs(1)).map(|_| Message::StatsTick)
        } else {
            Subscription::none()
        };
        let speaking = if self.needs_speaking_tick() {
            iced::time::every(Duration::from_millis(100)).map(|_| Message::SpeakingTick)
        } else {
            Subscription::none()
        };
        let split = if self.split_drag {
            iced::event::listen_with(|event, _, id| match event {
                iced::Event::Mouse(mouse::Event::CursorMoved { position }) => Some(Message::ChatSplitDrag(id, position.x)),
                iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => Some(Message::ChatSplitRelease),
                _ => None,
            })
        } else {
            Subscription::none()
        };
        let bar = if self.watching.is_some() && self.overlay.counting_down(Instant::now()) {
            iced::time::every(Duration::from_millis(250)).map(|_| Message::OverlayTick)
        } else {
            Subscription::none()
        };
        let level = if self.audio_modal.is_some() {
            iced::time::every(Duration::from_millis(50)).map(|_| Message::LevelTick)
        } else {
            Subscription::none()
        };
        Subscription::batch([typing, stats, speaking, level, split, bar, self.party_subscription()])
    }

    /// "Deniz yazıyor…" line shown right above the chat input.
    fn typing_indicator(&self) -> Element<'_, Message> {
        let mut names: Vec<String> = self.typing.keys().map(|id| self.name_of(id)).collect();
        names.sort();
        let dots = ["•", "• •", "• • •"][self.dots as usize];
        let label = match names.as_slice() {
            [] => String::new(),
            [a] => format!("{a} yazıyor"),
            [a, b] => format!("{a} ve {b} yazıyor"),
            _ => "Birkaç kişi yazıyor".to_string(),
        };
        let content: Element<'_, Message> = if names.is_empty() {
            Space::new().into()
        } else {
            row![
                text(dots).size(12).style(theme::accent),
                text(label).size(12).font(theme::FONT_BOLD).style(theme::muted),
            ]
            .spacing(6)
            .align_y(alignment::Vertical::Center)
            .into()
        };
        // Fixed height so the chat doesn't jump when the line appears.
        container(content).height(16).width(Length::Fill).into()
    }

    fn name_of(&self, id: &PeerId) -> String {
        if id == &self.me.id {
            return self.me.name.clone();
        }
        self.peers.iter().find(|p| &p.id == id).map(|p| p.name.clone()).unwrap_or_else(|| "Biri".into())
    }

    pub fn view(&self) -> Element<'_, Message> {
        let prompt = self.request_prompt();
        let prompt = self.with_full_overlays(prompt);
        if self.fullscreen && self.watching.is_some() {
            let mut layers = stack![self.with_party_overlay(self.watch_view())];
            if self.fs_chat {
                // Opaque: clicks on the panel must not reach the video below.
                let panel = opaque(row![self.splitter(), self.chat_panel(true)].height(Length::Fill));
                layers = layers.push(container(panel).width(Length::Fill).height(Length::Fill).align_x(alignment::Horizontal::Right));
            }
            if let Some(b) = self.control_banner() {
                layers = layers.push(container(b).width(Length::Fill).height(Length::Fill).align_y(alignment::Vertical::Top));
            }
            if let Some(p) = prompt {
                layers = layers.push(p);
            }
            return container(layers).width(Length::Fill).height(Length::Fill).style(theme::root).into();
        }
        let mut center = column![self.header()].width(Length::Fill).height(Length::Fill);
        if let Some(b) = self.control_banner() {
            center = center.push(b);
        }
        let center = center.push(self.stage()).push(self.control_bar());
        let mut body = row![self.sidebar(), center];
        if self.show_chat {
            body = body.push(self.splitter()).push(self.chat_panel(false));
        }
        let base: Element<'_, Message> =
            container(body).width(Length::Fill).height(Length::Fill).style(theme::root).into();
        let base = match prompt {
            Some(p) => stack![base, p].into(),
            None => base,
        };
        if let Some(m) = &self.audio_modal {
            return stack![base, audio_settings_view(m, &self.settings.audio, self.settings.camera_device.as_deref())].into();
        }
        match &self.picker {
            Some(p) => stack![base, picker_view(p)].into(),
            None => base,
        }
    }

    /// Draggable handle on the chat's left edge (double click = default width).
    fn splitter(&self) -> Element<'_, Message> {
        let active = self.split_drag || self.split_hover;
        let line = container(Space::new())
            .width(if active { 2 } else { 1 })
            .height(Length::Fill)
            .style(theme::splitter_line(active));
        mouse_area(container(line).width(SPLIT_W).height(Length::Fill).center_x(SPLIT_W))
            .on_press(Message::ChatSplitPress)
            .on_release(Message::ChatSplitRelease)
            .on_double_click(Message::ChatSplitReset)
            .on_enter(Message::ChatSplitHover(true))
            .on_exit(Message::ChatSplitHover(false))
            .interaction(mouse::Interaction::ResizingHorizontally)
            .into()
    }

    /// "Someone controls your computer" banner of the streamer (`None` when nobody does).
    fn control_banner(&self) -> Option<Element<'_, Message>> {
        let names: Vec<&str> = self.full_controllers().iter().map(|p| p.name.as_str()).collect();
        (self.streaming && !names.is_empty())
            .then(|| components::streamer::control_banner(&names, Message::Party(PartyMsg::RevokeAllFull)))
    }

    /// Adds the full-control prompt card on top of the Kumanda prompt.
    fn with_full_overlays<'a>(&'a self, prompt: Option<Element<'a, Message>>) -> Option<Element<'a, Message>> {
        let mut layers: Vec<Element<'a, Message>> = prompt.into_iter().collect();
        if let Some(id) = self.party.host_full.current()
            && let Some(peer) = self.peers.iter().find(|p| &p.id == id)
        {
            let slide = self
                .party
                .full_prompt_since
                .map_or(1.0, |t| t.elapsed().as_secs_f32() / crate::watchparty::PROMPT_SLIDE.as_secs_f32());
            layers.push(opaque(components::streamer::full_request_prompt(
                peer,
                self.party.host_full.waiting(),
                slide,
                if self.party.host.current().is_some() { 92.0 } else { 0.0 },
                components::streamer::FullPrompt {
                    short_id: Self::short_id(id),
                    friend: self.friend_ids.as_ref().map(|f| f.contains(id)),
                    whole_screen: self.sharing_whole_screen(),
                    armed: self.party.host_full.armed(Instant::now()),
                    locked: self.party.host_full.is_active(),
                },
                Message::Party(PartyMsg::RespondFull(true)),
                Message::Party(PartyMsg::RespondFull(false)),
            )));
        }
        match layers.len() {
            0 => None,
            1 => layers.pop(),
            _ => Some(stack(layers).into()),
        }
    }

    /// The prompt card asking me (the streamer) for remote-control permission.
    fn request_prompt(&self) -> Option<Element<'_, Message>> {
        let id = self.party.host.current()?;
        let peer = self.peers.iter().find(|p| &p.id == id)?;
        let slide = self.party.prompt_since.map_or(1.0, |t| t.elapsed().as_secs_f32() / crate::watchparty::PROMPT_SLIDE.as_secs_f32());
        Some(opaque(components::streamer::request_prompt(
            peer,
            self.party.host.waiting(),
            slide,
            Message::Party(PartyMsg::RespondCurrent(true)),
            Message::Party(PartyMsg::RespondCurrent(false)),
        )))
    }

    /// Content of the streamer HUD window (see `app.rs`).
    pub fn hud_view(&self) -> Element<'_, Message> {
        let request = self.party.host.current().map(|id| (self.stream_name(id), self.party.host.waiting()));
        let granted = self
            .party
            .host
            .granted()
            .iter()
            .filter_map(|id| self.peers.iter().find(|p| &p.id == id))
            .collect();
        components::streamer::hud(components::streamer::Hud {
            viewers: self.viewers,
            muted: self.voice.muted,
            mode: self.party.host.mode,
            pointer_allowed: !self.party.pointer_off,
            granted,
            request,
            on_drag: Message::HudDrag,
            on_mute: Message::ToggleMute,
            on_mode: |m| Message::Party(PartyMsg::SetRemoteMode(m)),
            on_pointer: Message::Party(PartyMsg::TogglePointerAllowed),
            on_revoke: |id| Message::Party(PartyMsg::Revoke(id)),
            on_respond: |ok| Message::Party(PartyMsg::RespondCurrent(ok)),
            full_request: self
                .party
                .host_full
                .current()
                .map(|id| (self.full_requester_label(id), self.party.host_full.waiting())),
            full_answerable: self.party.host_full.armed(Instant::now()) && !self.party.host_full.is_active(),
            full_active: self.full_controllers().iter().map(|p| p.name.as_str()).collect(),
            on_full_respond: |ok| Message::Party(PartyMsg::RespondFull(ok)),
            on_full_revoke_all: Message::Party(PartyMsg::RevokeAllFull),
            on_stop: Message::StopShare,
            cams_available: self.cams_available(),
            cams_shown: !self.cam_panel_hidden,
            on_cams: Message::ToggleCamPanel,
        })
    }

    /// The live video with its overlay controls (focus mode / fullscreen).
    fn watch_view(&self) -> Element<'_, Message> {
        let peer = self.watching.as_ref().expect("watch_view needs a watched stream");
        stream_area::watching(stream_area::Watching {
            sink: &self.sink,
            name: self.stream_name(peer),
            bar_visible: self.debug_pin || self.overlay.visible(Instant::now()) || self.party.control.on,
            fullscreen: self.fullscreen,
            volume: self.settings.stream_volume,
            has_audio: self.streamers.iter().find(|s| &s.peer == peer).is_none_or(|s| s.meta.has_audio),
            icon: volume_icon(self.settings.stream_volume),
            on_volume: Message::StreamVolume,
            on_volume_release: Message::SliderReleased,
            on_mute_toggle: Message::StreamMuteToggle,
            stats: self.show_stats.then(|| self.with_cam_stats(stats_lines(self.stats.watching.as_ref(), self.fps_meter.fps))),
            on_enter: Message::Hover(true),
            on_exit: Message::Hover(false),
            on_bar_enter: Message::BarOver(true),
            on_bar_exit: Message::BarOver(false),
            chat_open: self.chat_open(),
            unread: self.unread,
            on_toggle_chat: Message::ToggleChat,
            inset_right: if self.fullscreen && self.fs_chat { self.chat_w() + SPLIT_W } else { 0.0 },
            on_toggle_fullscreen: Message::ToggleFullscreen,
            on_toggle_stats: Message::ToggleStats,
            on_stop: Message::StopWatch,
            video: self.video_dims(),
            ambient: self.settings.ambient,
            pointer_mode: self.party.pointer_mode,
            pointer_allowed: self.watched_pointer_allowed(),
            remote: self.remote_ui(),
            marks: self.pointer_views(),
            on_reaction: |i| Message::Party(PartyMsg::React(i)),
            on_toggle_pointer: Message::Party(PartyMsg::TogglePointer),
            on_toggle_ambient: Message::Party(PartyMsg::ToggleAmbient),
            on_remote: |a| Message::Party(PartyMsg::Remote(a)),
            on_cursor: |c| Message::Party(PartyMsg::Cursor(c)),
            on_video_press: Message::Party(PartyMsg::VideoPressed),
            full: self.full_ui(),
            control: (self.party.control.on && self.full_granted()).then_some(self.party.control.connected),
            control_esc: self.party.control.esc.remaining_secs(Instant::now()),
            on_toggle_control: Message::Party(PartyMsg::ToggleControl),
            on_control_button: |b, down| Message::Party(PartyMsg::ControlButton(b, down)),
            on_control_scroll: |d| Message::Party(PartyMsg::ControlScroll(d)),
        })
    }

    /// Tile data of one participant (me = `None`).
    fn person_tile<'a>(&'a self, peer: &'a PeerInfo, is_me: bool) -> PersonTile<'a> {
        let (speaking, muted, deafened) = if is_me {
            (self.me_speaking, self.voice.muted, self.voice.deafened)
        } else {
            let (m, d) = self.peer_voice.get(&peer.id).copied().unwrap_or_default();
            (self.speaking.contains(&peer.id), m, d)
        };
        let live = if is_me { self.streaming } else { self.streamers.iter().any(|s| s.peer == peer.id) };
        let (camera, mirror) = self.camera_of(peer, is_me);
        PersonTile { peer, speaking, muted, deafened, live, camera, mirror }
    }

    fn person_tiles(&self) -> Vec<PersonTile<'_>> {
        std::iter::once(self.person_tile(&self.me, true))
            .chain(self.peers.iter().map(|p| self.person_tile(p, false)))
            .collect()
    }

    /// Center of the room: the participant grid, or the watched stream with a strip of tiles.
    fn stage_base(&self) -> Element<'_, Message> {
        if self.watching.is_some() {
            return column![
                container(self.watch_view()).padding(iced::Padding::new(12.0).left(16).right(16).bottom(0)).height(Length::Fill),
                container(grid::strip(self.person_tiles())).padding([12, 16]).height(grid::STRIP_H + 24.0),
            ]
            .height(Length::Fill)
            .into();
        }
        let mut tiles = vec![Tile::Person(self.person_tile(&self.me, true))];
        if self.streaming {
            tiles.push(Tile::Stream(StreamTile {
                name: &self.me.name,
                has_audio: true,
                on_watch: None,
                viewers: self.viewers,
                stats: self.show_stats.then(|| stats_lines(self.stats.streaming.as_ref(), self.fps_meter.fps)),
                host: Some(components::tile::HostControls {
                    mode: self.party.host.mode,
                    // While somebody controls this computer the selector only explains why not.
                    on_mode: if self.party.host_full.is_active() {
                        |_| Message::Party(PartyMsg::ControlLockedHint)
                    } else {
                        |m| Message::Party(PartyMsg::SetRemoteMode(m))
                    },
                    pointer_allowed: !self.party.pointer_off,
                    on_pointer: Message::Party(PartyMsg::TogglePointerAllowed),
                }),
            }));
        }
        for peer in &self.peers {
            tiles.push(Tile::Person(self.person_tile(peer, false)));
            if let Some(s) = self.streamers.iter().find(|s| s.peer == peer.id) {
                tiles.push(Tile::Stream(StreamTile {
                    name: &peer.name,
                    has_audio: s.meta.has_audio,
                    on_watch: Some(Message::Watch(peer.id.clone())),
                    viewers: 0,
                    stats: None,
                    host: None,
                }));
            }
        }
        if self.peers.is_empty() {
            tiles.push(Tile::Invite(InviteTile { code: &self.ticket, copied: self.copied, on_copy: Message::Copy }));
        }
        container(grid::view(tiles)).height(Length::Fill).into()
    }

    fn control_bar(&self) -> Element<'_, Message> {
        control_bar::view(control_bar::Controls {
            muted: self.voice.muted,
            deafened: self.voice.deafened,
            sharing: self.streaming,
            camera_on: self.cams.on,
            reactions_open: self.party.reactions_open,
            on_mute: Message::ToggleMute,
            on_deafen: Message::ToggleDeafen,
            on_share: Message::ShareClicked,
            on_stop_share: Message::StopShare,
            on_camera: Message::Party(PartyMsg::ToggleCamera),
            on_reactions: Message::Party(PartyMsg::ToggleReactions),
            on_leave: Message::Leave,
        })
    }

    /// Display name of a streamer; borrowed from the peer list.
    fn stream_name(&self, id: &PeerId) -> &str {
        self.peers.iter().find(|p| &p.id == id).map(|p| p.name.as_str()).unwrap_or("Biri")
    }

    /// Slim header over the stage: room title, participant count, toggles.
    fn header(&self) -> Element<'_, Message> {
        let count = self.peers.len() + 1;
        let mut bar = row![
            icon(Icon::Volume2, 20.0, theme::TEXT_MUTED),
            text("Oda").size(16).font(theme::FONT_BOLD),
            container(
                row![icon(Icon::Users, 13.0, theme::TEXT_MUTED), text(count.to_string()).size(12).style(theme::muted)]
                    .spacing(5)
                    .align_y(alignment::Vertical::Center)
            )
            .padding([3, 9])
            .style(theme::pill),
            Space::new().width(Length::Fill),
        ]
        .spacing(10)
        .align_y(alignment::Vertical::Center);
        if self.streaming {
            bar = bar.push(
                container(text(format!("{} izleyici", self.viewers)).size(12)).padding([4, 10]).style(theme::pill),
            );
        }
        if self.streaming || self.watching.is_some() {
            bar = bar.push(header_button(Icon::Info, self.show_stats, "İstatistikler", Message::ToggleStats));
        }
        bar = self.party_header_buttons(bar);
        bar = bar.push(self.chat_toggle());
        column![
            container(bar).padding([10, 16]).width(Length::Fill).height(52).style(theme::header_bar),
            components::divider()
        ]
        .into()
    }

    /// "Sohbet" toggle of the header: icon + label, accent while open, unread badge while hidden.
    fn chat_toggle(&self) -> Element<'_, Message> {
        let open = self.chat_open();
        let mut label = row![
            icon(Icon::MessageSquare, 17.0, if open { theme::ACCENT_HOVER } else { theme::TEXT }),
            text("Sohbet").size(13).font(theme::FONT_BOLD),
        ]
        .spacing(7)
        .align_y(alignment::Vertical::Center);
        if !open && self.unread > 0 {
            label = label.push(components::unread_badge(self.unread));
        }
        let btn = button(label).padding([6, 12]).on_press(Message::ToggleChat).style(theme::chat_toggle(open));
        tooltip(
            btn,
            container(text(if open { "Sohbeti gizle" } else { "Sohbeti göster" }).size(12)).padding([4, 8]).style(theme::pill),
            tooltip::Position::Bottom,
        )
        .gap(6)
        .into()
    }

    /// Left column like a Discord voice channel: room header, participants, voice panel.
    fn sidebar(&self) -> Element<'_, Message> {
        let count = self.peers.len() + 1;
        let copy_ic = if self.copied { icon(Icon::Check, 16.0, theme::SUCCESS) } else { icon(Icon::Copy, 16.0, theme::TEXT) };
        let copy_btn = tooltip(
            button(container(copy_ic).center(Length::Fill))
                .width(32)
                .height(32)
                .padding(0)
                .on_press(Message::Copy)
                .style(theme::icon_button(false)),
            container(text(if self.copied { "Kopyalandı" } else { "Oda kodunu kopyala" }).size(12))
                .padding([4, 8])
                .style(theme::pill),
            tooltip::Position::Bottom,
        )
        .gap(6);

        let mut title = row![text("Oda").size(18).font(theme::FONT_BOLD)]
            .spacing(8)
            .align_y(alignment::Vertical::Center);
        if self.is_host {
            title = title.push(
                container(
                    row![icon(Icon::Crown, 12.0, theme::ACCENT_HOVER), text("Oda sahibi").size(11)]
                        .spacing(4)
                        .align_y(alignment::Vertical::Center),
                )
                .padding([2, 8])
                .style(theme::badge),
            );
        }
        let header = column![
            text("Lumora").size(12).font(theme::FONT_BOLD).style(theme::accent),
            title,
            row![
                container(text(chat::truncate_code(&self.ticket)).size(12).font(iced::Font::MONOSPACE))
                    .padding([6, 10])
                    .width(Length::Fill)
                    .style(theme::pill),
                copy_btn,
            ]
            .spacing(6)
            .align_y(alignment::Vertical::Center),
            button(
                row![icon(Icon::UserPlus, 15.0, theme::TEXT), text("Arkadaş davet et").size(13)]
                    .spacing(8)
                    .align_y(alignment::Vertical::Center),
            )
            .width(Length::Fill)
            .padding([7, 10])
            .on_press(Message::InviteFriends)
            .style(theme::secondary_button),
        ]
        .spacing(8);

        let mut list = column![
            text(format!("SESLİ SOHBET — {count}")).size(11).font(theme::FONT_BOLD).style(theme::section)
        ]
        .spacing(2);
        list = list.push(Space::new().height(4));
        list = list.push(self.participant_row(&self.me, true));
        for peer in &self.peers {
            list = list.push(self.participant_row(peer, false));
            if self.popover.as_ref() == Some(&peer.id) {
                list = list.push(self.volume_popover(peer));
            }
        }

        container(
            column![
                header,
                components::divider(),
                scrollable(list).style(theme::scroll).height(Length::Fill),
                self.voice_panel()
            ]
            .spacing(12),
        )
        .padding(14)
        .width(272)
        .height(Length::Fill)
        .style(theme::panel)
        .into()
    }

    /// One participant: small avatar with speaking ring, name, badges, voice icons.
    fn participant_row<'a>(&'a self, peer: &'a PeerInfo, is_me: bool) -> Element<'a, Message> {
        let t = self.person_tile(peer, is_me);
        let mut name = row![text(ellipsize(&peer.name, 16)).size(14)].spacing(6).align_y(alignment::Vertical::Center);
        if is_me {
            name = name.push(text("(sen)").size(12).style(theme::muted));
        }
        let mut r = row![components::speaking_avatar(peer, 24.0, t.speaking), name, Space::new().width(Length::Fill)]
            .spacing(8)
            .align_y(alignment::Vertical::Center);
        if t.live {
            r = r.push(components::live_badge());
        }
        if t.deafened {
            r = r.push(icon(Icon::HeadphonesOff, 15.0, theme::DANGER_HOVER));
        } else if t.muted {
            r = r.push(icon(Icon::MicOff, 15.0, theme::DANGER_HOVER));
        }
        if is_me {
            return container(r).padding([4, 6]).width(Length::Fill).into();
        }
        button(r)
            .padding([4, 6])
            .width(Length::Fill)
            .on_press(Message::PeerClicked(peer.id.clone()))
            .style(theme::participant_button(self.popover.as_ref() == Some(&peer.id)))
            .into()
    }

    /// "Ses seviyesi" popover shown under a participant.
    fn volume_popover<'a>(&'a self, peer: &'a PeerInfo) -> Element<'a, Message> {
        let gain = self.settings.peer_volumes.get(&peer.id.0).copied().unwrap_or(1.0);
        let pct = voice::gain_to_pct(gain);
        let id = peer.id.clone();
        container(
            column![
                row![
                    text("Ses seviyesi").size(13).font(theme::FONT_BOLD),
                    Space::new().width(Length::Fill),
                    text(format!("%{pct:.0}")).size(13).style(theme::muted),
                ]
                .align_y(alignment::Vertical::Center),
                slider(0.0..=200.0, pct, move |v| Message::PeerVolume(id.clone(), v))
                    .step(1.0_f32)
                    .shift_step(10.0_f32)
                    .on_release(Message::SliderReleased)
                    .style(theme::slider_style),
            ]
            .spacing(8),
        )
        .padding([10, 12])
        .width(Length::Fill)
        .style(theme::popover)
        .into()
    }

    /// Discord-like panel: me + mic / headphones / settings buttons.
    fn voice_panel(&self) -> Element<'_, Message> {
        let v = &self.voice;
        let (mic, mic_tip) = if v.muted { (Icon::MicOff, "Sesi aç") } else { (Icon::Mic, "Sustur") };
        let (phones, phones_tip) =
            if v.deafened { (Icon::HeadphonesOff, "Kulaklığı aç") } else { (Icon::Headphones, "Kulaklığı kapat") };
        let status = text(voice_status(v)).size(11).wrapping(iced::widget::text::Wrapping::None);
        let status = if v.muted { status.style(theme::muted) } else { status.style(theme::success) };
        let info = column![text(ellipsize(&self.me.name, 10)).size(13).font(theme::FONT_BOLD), status]
            .spacing(1)
            .width(Length::Fill);
        container(
            row![
                components::speaking_avatar(&self.me, 32.0, self.me_speaking),
                info,
                voice_button(mic, v.muted, mic_tip, Message::ToggleMute),
                voice_button(phones, v.deafened, phones_tip, Message::ToggleDeafen),
                voice_button(Icon::Settings, false, "Ses ayarları", Message::OpenAudioSettings),
            ]
            .spacing(2)
            .align_y(alignment::Vertical::Center),
        )
        .padding([8, 6])
        .width(Length::Fill)
        .style(theme::voice_panel)
        .into()
    }

    fn chat_panel(&self, overlay: bool) -> Element<'_, Message> {
        let mut messages = column![].spacing(14).padding(iced::Padding::new(0.0).right(10).top(12).bottom(8));
        if self.chat.is_empty() {
            messages = messages.push(
                text("Henüz mesaj yok. İlk mesajı sen yaz!")
                    .size(13)
                    .style(theme::muted)
                    .width(Length::Fill)
                    .align_x(alignment::Horizontal::Center),
            );
        }
        for group in self.chat.groups() {
            messages = messages.push(group_view(group));
        }

        let input = text_input("Mesaj yaz…", &self.input)
            .id(CHAT_INPUT)
            .on_input(Message::InputChanged)
            .on_submit(Message::Send)
            .padding(11)
            .size(14)
            .style(theme::input)
            .width(Length::Fill);

        let send = button(text("Gönder").size(14))
            .padding([10, 16])
            .on_press_maybe((!self.input.trim().is_empty()).then_some(Message::Send))
            .style(theme::primary_button);

        let head = container(
            row![
                icon(Icon::MessageSquare, 18.0, theme::TEXT_MUTED),
                text("Sohbet").size(16).font(theme::FONT_BOLD),
                Space::new().width(Length::Fill),
                header_button(Icon::X, false, "Sohbeti gizle", Message::ToggleChat),
            ]
            .spacing(10)
            .align_y(alignment::Vertical::Center),
        )
        .height(52)
        .center_y(52);
        container(
            column![
                head,
                components::divider(),
                scrollable(messages)
                    .id(CHAT_SCROLL)
                    .style(theme::scroll)
                    .height(Length::Fill)
                    .width(Length::Fill),
                column![
                    self.typing_indicator(),
                    row![input, send].spacing(8).align_y(alignment::Vertical::Center),
                ]
                .spacing(6),
            ]
            .spacing(0),
        )
        .padding(iced::Padding::new(14.0).top(0))
        .width(self.chat_w())
        .height(Length::Fill)
        .style(if overlay { theme::panel_overlay } else { theme::panel })
        .into()
    }
}

fn segmented<'a>(
    labels: impl IntoIterator<Item = String>,
    selected: usize,
    on_pick: fn(usize) -> Message,
) -> Element<'a, Message> {
    let mut r = row![].spacing(6);
    for (i, label) in labels.into_iter().enumerate() {
        r = r.push(
            button(text(label).size(13))
                .padding([7, 14])
                .on_press(on_pick(i))
                .style(theme::segment_button(i == selected)),
        );
    }
    r.into()
}

/// The "what do you want to share" modal.
fn picker_view(p: &Picker) -> Element<'_, Message> {
    let tab = |label: &'static str, t: SourceTab| {
        button(text(label).size(14))
            .padding([8, 18])
            .on_press(Message::PickerTab(t))
            .style(theme::segment_button(p.tab == t))
    };
    let tabs = row![
        tab("Uygulamalar", SourceTab::Apps),
        tab("Ekranlar", SourceTab::Screens),
        Space::new().width(Length::Fill),
        checkbox(p.audio).label("Sesi de paylaş").on_toggle(Message::PickerAudio).size(18).style(theme::checkbox_style),
    ]
    .spacing(8)
    .align_y(alignment::Vertical::Center);

    let content: Element<'_, Message> = match &p.sources {
        None => container(text("Kaynaklar yükleniyor…").size(14).style(theme::muted))
            .center(Length::Fill)
            .into(),
        Some(sources) => {
            let items: Vec<usize> = (0..sources.len()).filter(|&i| p.tab.matches(&sources[i])).collect();
            if items.is_empty() {
                container(text("Paylaşılabilir kaynak bulunamadı.").size(14).style(theme::muted))
                    .center(Length::Fill)
                    .into()
            } else {
                let mut grid = column![].spacing(12);
                for chunk in items.chunks(PICKER_COLUMNS) {
                    let mut r = row![].spacing(12);
                    for &i in chunk {
                        r = r.push(source_card(&sources[i], p.thumbs.get(i).and_then(Option::as_ref), i, p.selected == Some(i)));
                    }
                    for _ in chunk.len()..PICKER_COLUMNS {
                        r = r.push(Space::new().width(Length::FillPortion(1)));
                    }
                    grid = grid.push(r);
                }
                scrollable(container(grid).padding(iced::Padding::new(0.0).right(12)))
                    .style(theme::scroll)
                    .height(Length::Fill)
                    .into()
            }
        }
    };

    let resolutions = segmented(media::RESOLUTIONS.iter().map(|r| r.label.to_string()), p.resolution, Message::PickerResolution);
    let fps = segmented(media::FPS_OPTIONS.iter().map(|f| f.to_string()), p.fps, Message::PickerFps);
    let settings = row![
        text("Çözünürlük").size(13).style(theme::muted),
        resolutions,
        Space::new().width(16),
        text("FPS").size(13).style(theme::muted),
        fps,
    ]
    .spacing(10)
    .align_y(alignment::Vertical::Center);

    let mut footer = row![settings, Space::new().width(Length::Fill)].spacing(10).align_y(alignment::Vertical::Center);
    footer = footer
        .push(button(text("İptal").size(14)).padding([9, 18]).on_press(Message::PickerCancel).style(theme::secondary_button))
        .push(
            button(text("Yayına başla").size(14))
                .padding([9, 20])
                .on_press_maybe(p.selected.map(|_| Message::PickerStart))
                .style(theme::primary_button),
        );

    let mut card = column![
        text("Ne paylaşmak istiyorsun?").size(18).font(theme::FONT_BOLD),
        tabs,
        container(content).width(Length::Fill).height(Length::Fill),
    ]
    .spacing(14);
    if let Some(e) = &p.error {
        card = card.push(components::error_banner(e));
    }
    card = card.push(components::divider()).push(footer);

    let card = container(card).padding(22).width(820).height(560).style(theme::card);
    let backdrop = container(opaque(card)).center(Length::Fill).style(theme::scrim);
    opaque(mouse_area(backdrop).on_press(Message::PickerCancel))
}

fn source_card<'a>(
    s: &'a CaptureSource,
    thumb: Option<&image::Handle>,
    index: usize,
    selected: bool,
) -> Element<'a, Message> {
    let preview: Element<'a, Message> = match thumb {
        Some(h) => image(h.clone()).width(Length::Fill).height(112).content_fit(iced::ContentFit::Cover).into(),
        None => container(Space::new()).width(Length::Fill).height(112).style(theme::pill).into(),
    };
    let subtitle = if s.app_name.is_empty() {
        format!("{}x{}", s.width, s.height)
    } else {
        s.app_name.clone()
    };
    button(
        column![
            container(preview).clip(true).style(theme::video_bg),
            text(ellipsize(&s.title, 30)).size(13).font(theme::FONT_BOLD),
            text(subtitle).size(12).style(theme::muted),
        ]
        .spacing(6),
    )
    .padding(8)
    .width(Length::FillPortion(1))
    .on_press(Message::PickerSelect(index))
    .style(theme::source_card(selected))
    .into()
}

/// Square header button; accent-tinted while `on`.
fn header_button<'a>(ic: Icon, on: bool, tip: &'static str, msg: Message) -> Element<'a, Message> {
    let btn = button(container(icon(ic, 18.0, if on { theme::ACCENT_HOVER } else { theme::TEXT_MUTED })).center(Length::Fill))
        .width(32)
        .height(32)
        .padding(0)
        .on_press(msg)
        .style(theme::toggle_icon_button(on));
    tooltip(btn, container(text(tip).size(12)).padding([4, 8]).style(theme::pill), tooltip::Position::Bottom)
        .gap(6)
        .into()
}

fn voice_button<'a>(ic: Icon, alert: bool, tip: &'static str, msg: Message) -> Element<'a, Message> {
    let btn = button(container(icon(ic, 18.0, theme::icon_color(alert))).center(Length::Fill))
        .width(32)
        .height(32)
        .padding(0)
        .on_press(msg)
        .style(theme::icon_button(alert));
    tooltip(btn, container(text(tip).size(12)).padding([4, 8]).style(theme::pill), tooltip::Position::Top)
        .gap(6)
        .into()
}

/// One labelled settings row.
fn field<'a>(label: &'static str, control: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    column![text(label).size(13).style(theme::muted), control.into()].spacing(6).into()
}

/// The "Ses ayarları" modal.
fn audio_settings_view<'a>(
    m: &'a AudioModal,
    a: &'a media::AudioSettings,
    camera: Option<&str>,
) -> Element<'a, Message> {
    let empty = AudioDevices::default();
    let devices = m.devices.as_ref().unwrap_or(&empty);
    let picker = |names: &[String], selected: &Option<String>, on: fn(DeviceChoice) -> Message| {
        pick_list(device_choices(names), Some(DeviceChoice(selected.clone())), on)
            .width(Length::Fill)
            .padding([9, 12])
            .text_size(14)
            .style(theme::pick_list_style)
            .menu_style(theme::menu_style)
    };

    // Live level bar with the threshold handle on top. The bar is inset by half
    // the handle width so both share the same 0..1 mapping.
    let level = m.level;
    let meter = container(progress_bar(0.0..=1.0, level).girth(8).style(theme::meter(level >= a.vad_threshold)))
        .padding([0, 2])
        .center_y(Length::Fill);
    let threshold = stack![
        meter,
        slider(0.0..=1.0, a.vad_threshold, Message::Vad)
            .step(0.01_f32)
            .height(22)
            .on_release(Message::SliderReleased)
            .style(theme::threshold_slider),
    ]
    .height(22);

    let sensitivity = column![
        row![
            text("Mikrofon hassasiyeti").size(13).style(theme::muted),
            Space::new().width(Length::Fill),
            text(format!("%{:.0}", a.vad_threshold * 100.0)).size(13).style(theme::muted),
        ],
        threshold,
        text("Seviye çubuğu işaretçiyi geçtiğinde konuşuyor sayılırsın.").size(12).style(theme::muted),
    ]
    .spacing(6);

    let loading: Element<'a, Message> = if m.devices.is_none() {
        text("Cihazlar yükleniyor…").size(12).style(theme::muted).into()
    } else {
        Space::new().height(0).into()
    };

    let card = column![
        text("Ses ayarları").size(18).font(theme::FONT_BOLD),
        loading,
        field("Giriş cihazı", picker(&devices.inputs, &a.input_device, Message::PickInput)),
        field("Çıkış cihazı", picker(&devices.outputs, &a.output_device, Message::PickOutput)),
        party_impl::camera_field(m, camera),
        sensitivity,
        toggler(a.noise_suppression)
            .label("Gürültü engelleme")
            .on_toggle(Message::NoiseSuppression)
            .size(20)
            .spacing(10)
            .width(Length::Fill)
            .style(theme::toggler_style),
        toggler(a.echo_cancellation)
            .label("Yankı engelleme")
            .on_toggle(Message::EchoCancellation)
            .size(20)
            .spacing(10)
            .width(Length::Fill)
            .style(theme::toggler_style),
        components::divider(),
        row![
            Space::new().width(Length::Fill),
            button(text("Kapat").size(14))
                .padding([9, 22])
                .on_press(Message::CloseAudioSettings)
                .style(theme::primary_button),
        ],
    ]
    .spacing(14);

    let card = container(card).padding(22).width(460).style(theme::card);
    let backdrop = container(opaque(card)).center(Length::Fill).style(theme::scrim);
    opaque(mouse_area(backdrop).on_press(Message::CloseAudioSettings))
}

fn group_view(group: &Group) -> Element<'_, Message> {
    match group {
        Group::System(s) => text(s.as_str())
            .size(12)
            .style(theme::muted)
            .width(Length::Fill)
            .align_x(alignment::Horizontal::Center)
            .into(),
        Group::Messages { from, timestamp_ms, texts } => {
            let mut body = column![row![
                text(from.name.as_str()).size(14).font(theme::FONT_BOLD),
                text(chat::format_time(*timestamp_ms)).size(11).style(theme::muted),
            ]
            .spacing(8)
            .align_y(alignment::Vertical::Center)]
            .spacing(2)
            .width(Length::Fill);
            for t in texts {
                body = body.push(text(t.as_str()).size(14));
            }
            row![components::avatar(from, 32.0), body].spacing(10).into()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keyboard::{Key, Modifiers};

    fn ch(s: &str) -> Key {
        Key::Character(s.into())
    }

    #[test]
    fn f_toggles_fullscreen_unless_typing() {
        assert_eq!(key_action(&ch("f"), Modifiers::empty(), false), Some(KeyAction::Fullscreen));
        assert_eq!(key_action(&ch("F"), Modifiers::SHIFT, false), Some(KeyAction::Fullscreen));
        assert_eq!(key_action(&ch("f"), Modifiers::empty(), true), None);
        assert_eq!(key_action(&ch("f"), Modifiers::CTRL, false), None);
    }

    #[test]
    fn stats_shortcut_and_escape() {
        assert_eq!(key_action(&ch("S"), Modifiers::CTRL | Modifiers::SHIFT, false), Some(KeyAction::Stats));
        assert_eq!(key_action(&ch("s"), Modifiers::CTRL, false), None);
        assert_eq!(
            key_action(&Key::Named(keyboard::key::Named::Escape), Modifiers::empty(), true),
            Some(KeyAction::Escape)
        );
    }

    #[test]
    fn voice_shortcuts() {
        let chord = Modifiers::CTRL | Modifiers::SHIFT;
        assert_eq!(key_action(&ch("M"), chord, false), Some(KeyAction::ToggleMute));
        assert_eq!(key_action(&ch("d"), chord, false), Some(KeyAction::ToggleDeafen));
        assert_eq!(key_action(&ch("m"), chord, true), None); // typing in chat
        assert_eq!(key_action(&ch("m"), Modifiers::CTRL, false), None);
        assert_eq!(key_action(&ch("m"), Modifiers::empty(), false), None);
    }

    #[test]
    fn device_choice_labels() {
        assert_eq!(DeviceChoice(None).to_string(), "Varsayılan");
        let c = device_choices(&["A".into(), "B".into()]);
        assert_eq!(c.len(), 3);
        assert_eq!(c[2].to_string(), "B");
    }

    #[test]
    fn status_and_icons() {
        let mut v = VoiceState::default();
        assert_eq!(voice_status(&v), "Ses bağlı");
        v.toggle_mute();
        assert_eq!(voice_status(&v), "Mikrofon kapalı");
        v.toggle_deafen();
        assert_eq!(voice_status(&v), "Kulaklık kapalı");
        assert_eq!(volume_icon(0.0), Icon::VolumeX);
        assert_eq!(volume_icon(0.3), Icon::Volume1);
        assert_eq!(volume_icon(1.0), Icon::Volume2);
    }

    #[test]
    fn ellipsize_limits_length() {
        assert_eq!(ellipsize("kısa", 10), "kısa");
        let e = ellipsize("movie_night_2160p.mkv - VLC media player", 12);
        assert!(e.chars().count() <= 12 && e.ends_with('…'));
    }

    #[test]
    fn stats_lines_cover_all_fields() {
        let s = StreamStats {
            backend: "NVDEC".into(),
            width: 1920,
            height: 1080,
            fps: 60.0,
            bitrate_kbps: 8000,
            latency_ms: Some(42),
        };
        let l = stats_lines(Some(&s), 59.6).join("\n");
        for needle in ["1920x1080", "60", "60", "8000 kbps", "NVDEC", "42 ms"] {
            assert!(l.contains(needle), "{needle} missing in {l}");
        }
        assert!(stats_lines(None, 0.0).join("").contains("bekleniyor"));
    }

    #[test]
    fn tabs_split_sources() {
        let mk = |t| CaptureSource {
            target: t,
            title: String::new(),
            app_name: String::new(),
            width: 1,
            height: 1,
            is_primary: false,
            thumbnail: None,
        };
        assert!(SourceTab::Apps.matches(&mk(CaptureTarget::Window(1))));
        assert!(!SourceTab::Apps.matches(&mk(CaptureTarget::Monitor(1))));
        assert!(SourceTab::Screens.matches(&mk(CaptureTarget::Monitor(1))));
    }
}
