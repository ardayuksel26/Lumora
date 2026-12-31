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
use watchset::WatchSet;
use crate::voice::VoiceState;
use crate::watchparty::{Cameras, Party};
use crate::{components, theme};

mod debug;
mod helpers;
mod chat_view;
mod keys;
mod moderation;
mod party_events;
mod party_view;
mod settings_view;
mod sidebar;
mod state_impl;
mod multiview;
mod panels;
mod update;
mod view;
mod watch_party;
mod watchset;
mod widgets;

pub use helpers::ellipsize;
pub use keys::{KeyAction, key_action};
pub use moderation::ModMsg;
pub use sidebar::DOCK_H;
pub use watch_party::{PartyMsg, RawInput};
#[allow(unused_imports)]
use {helpers::*, party_view::*, settings_view::*, watch_party::*, widgets::*};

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
    /// Start watching a stream (the ones already watched keep playing).
    Watch(PeerId),
    /// The control bar's "İzlemeyi bırak": stops the active (enlarged) stream only.
    StopWatch,
    /// "Kapat" on one tile of the multi view.
    StopWatchOf(PeerId),
    /// Click on a tile: enlarge it; click on the enlarged one: back to the split view.
    FocusStream(PeerId),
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
    AudioTab(SettingsTab),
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
    /// Host moderation and room notices (see `moderation.rs`).
    Moderation(ModMsg),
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
    tab: SettingsTab,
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
    /// Latest warning that messages of a peer are dropped because the clocks disagree:
    /// (peer, seconds our clock is ahead of theirs; negative = behind).
    pub clock_skew: Option<(PeerId, i64)>,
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
    /// Streams of other peers.
    streamers: Vec<StreamInfo>,
    /// The streams I watch (one `FrameSink` each) and which one is enlarged.
    watched: WatchSet,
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
    /// Host moderation: open confirm dialog and the "moving to a new code" state.
    moderation: moderation::Moderation,
    /// The reaction popover was opened from the stream bar (else from the call bar).
    react_above_stream: bool,
}

#[cfg(test)]
mod tests;
