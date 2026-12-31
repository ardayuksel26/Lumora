//! Home screen, Discord style: sidebar (friends + DMs + user panel), the
//! "Arkadaşlar" tabs, add-friend page, the room card, and the first-run welcome.
//! State is pure data; the app feeds it network events and executes its `Action`s.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use iced::widget::image::Handle as ImageHandle;
use iced::{Point, Task, mouse};
use ::image::RgbaImage;
use lumora_proto::{DirectMessage, FriendInfo, FriendStatus, NetCommand, PeerId};

use crate::components::splitter::Side;
use crate::screens::home;

mod add_friend;
mod avatar_editor;
mod invite;
mod layout;
mod list;
mod logic;
mod room_panel;
mod settings_view;
mod sidebar;
mod update;
mod view;

use avatar_editor::AvatarEditor;
use layout::PanelLayout;
use settings_view::ProfileTab;
pub use invite::{InviteCooldown, InviteState, invite_rows};
pub use logic::*;

pub const DM_SCROLL: &str = "dm-scroll";
pub const DM_INPUT: &str = "dm-input";
pub const NICK_INPUT: &str = "nick-input";
pub const SEARCH_INPUT: &str = "friend-search";
/// Notifications disappear on their own after this long.
pub const TOAST_TTL: Duration = Duration::from_secs(15);
const MAX_TOASTS: usize = 4;
const COPIED_FOR: Duration = Duration::from_secs(2);
/// How long after `Ready` we wait for `Profile` before assuming "no profile yet".
const PROFILE_WAIT: Duration = Duration::from_millis(2000);
/// An error arriving this soon after sending a friend request belongs to it.
const REQUEST_ERROR_WINDOW: Duration = Duration::from_secs(6);
const NAME_MAX: usize = 24;

// ---------------------------------------------------------------------------
// Pure logic
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum View {
    Friends,
    Dm(PeerId),
}

#[derive(Debug, Clone)]
pub enum Message {
    Home(home::Message),
    ShowFriends,
    SetTab(Tab),
    /// The "Arkadaş ara" field of the friend list.
    SearchChanged(String),
    OpenDm(PeerId),
    CodeChanged(String),
    SendRequest,
    Accept(PeerId),
    Reject(PeerId),
    AskRemove(PeerId),
    CancelRemove,
    Remove(PeerId),
    /// "Takma ad ver": opens the inline nickname editor on this friend's row.
    EditNickname(PeerId),
    NicknameInput(String),
    /// Saves the edited nickname (empty clears it).
    SaveNickname,
    CancelNickname,
    Hover(PeerId),
    /// Pointer left a row (ignored if another row is hovered already).
    Unhover(PeerId),
    CopyCode,
    ToggleProfile,
    ProfileInput(String),
    SaveProfile,
    /// "Kameradan çek": opens the one-shot camera modal (app-owned: it holds the live session).
    OpenCamera,
    /// "Galeriden seç": opens the native file picker.
    OpenGallery,
    /// "Kaldır": clears the profile photo.
    RemoveAvatar,
    /// A source photo arrived (camera capture or gallery pick): open the crop editor on it.
    /// `None` = cancelled / failed, nothing to do.
    AvatarPicked(Option<Arc<RgbaImage>>),
    /// Esc / backdrop click: leaves the crop editor, or else closes the profile panel.
    CloseProfile,
    /// Settings dialog: select a category.
    ProfileTab(ProfileTab),
    /// Settings dialog: how others see my camera (persisted in the settings file).
    SetCameraMirror(bool),
    /// Crop editor: drag start / drag move (window cursor position, only deltas matter; fed by a
    /// global subscription while dragging) / drag end (button released anywhere).
    CropPress,
    CropMove(Point),
    CropRelease,
    /// Deferred preview render of the throttled drag.
    CropFlush,
    /// The worker thread finished encoding the cropped photo (`None` = failed).
    CropSaved(Option<Vec<u8>>),
    CropZoom(f32),
    CropScroll(mouse::ScrollDelta),
    /// Crop editor "Kaydet": crop, encode and send the photo.
    CropSave,
    /// "Güncellemeleri kontrol et".
    CheckUpdate,
    /// "Güncelle" on a found update.
    InstallUpdate,
    WelcomeInput(String),
    WelcomeSubmit,
    DmInput(String),
    DmSend,
    Tick,
    DismissToast(u64),
    JoinInvite(u64),
    AcceptFromToast(u64),
    OpenInvite,
    CloseInvite,
    InviteTo(PeerId),
    /// "Ara" on an online friend.
    Call(PeerId),
    /// Panel splitter: pressed / cursor moved (window x, fed by a subscription while dragging) /
    /// released anywhere / double click (default width) / pointer entered or left the handle.
    SplitPress(Side),
    SplitMove(f32),
    SplitRelease,
    SplitReset(Side),
    SplitHover(Side, bool),
}

/// Things the app has to do on behalf of the friends screen.
#[derive(Debug, Clone)]
pub enum Action {
    Command(NetCommand),
    JoinRoom { ticket: String },
    /// Start a direct call to this friend (the app owns the call state).
    Call { to: PeerId },
    /// Open the one-shot "take a photo" modal (app-owned: holds the live camera session).
    OpenCameraModal,
    /// Open the native "pick an image file" dialog and process the result.
    OpenGalleryPicker,
    /// Run an update check now and report back through the status passed to `view`.
    CheckForUpdates,
    /// Download and install the update the app already found.
    InstallUpdate,
}

/// Self-update state shown in the profile panel (derived by the app from its own state).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateStatus {
    Unchecked,
    Checking,
    UpToDate,
    CheckFailed,
    /// Downloading / launching the installer failed.
    InstallFailed,
    /// A newer version is available.
    Available(String),
    Installing,
}

#[derive(Debug)]
pub struct State {
    /// `None` until the network layer reported the stored profile.
    pub profile: Option<String>,
    /// Our own profile photo, raw JPEG bytes (mirrors `NetEvent::Profile`'s `avatar`).
    pub profile_avatar: Option<Vec<u8>>,
    /// Decoded once (not on every `view()`) from `profile_avatar`.
    profile_avatar_handle: Option<ImageHandle>,
    /// Decoded handles for friends' avatars, keyed by friend id; `u64` is a hash of the raw
    /// bytes so a `FriendsUpdated` that did not actually change the photo skips re-decoding.
    avatar_handles: HashMap<PeerId, (u64, ImageHandle)>,
    pub friends: Vec<FriendInfo>,
    pub toasts: Vec<Toast>,
    pub invite_open: bool,
    /// Per-friend cooldown of the room-invite list ("Gönderildi").
    pub invite_cooldown: InviteCooldown,
    /// A call is going on: "Ara" buttons are disabled (set by the app).
    pub call_active: bool,
    ready_at: Option<Instant>,
    view: View,
    tab: Tab,
    /// Filter of the friend list (display name or nickname).
    search: String,
    code_input: String,
    /// (success?, text) shown under the add-friend field.
    feedback: Option<(bool, String)>,
    request_sent_at: Option<Instant>,
    hovered: Option<PeerId>,
    confirm_remove: Option<PeerId>,
    /// Friend whose nickname is being edited, and the text typed so far.
    nick_edit: Option<(PeerId, String)>,
    convos: HashMap<PeerId, Vec<DirectMessage>>,
    dm_input: String,
    welcome_input: String,
    welcome_error: Option<&'static str>,
    profile_open: bool,
    profile_tab: ProfileTab,
    /// Mirror of `Settings::camera_mirror_for_others`, refreshed whenever the dialog opens.
    camera_mirror: bool,
    profile_input: String,
    avatar_editor: Option<AvatarEditor>,
    copied_at: Option<Instant>,
    next_toast: u64,
    /// Widths of the resizable sidebar / room panel and their splitter drag state.
    layout: PanelLayout,
}

impl Default for State {
    fn default() -> Self {
        Self {
            profile: None,
            profile_avatar: None,
            profile_avatar_handle: None,
            avatar_handles: HashMap::new(),
            friends: Vec::new(),
            toasts: Vec::new(),
            invite_open: false,
            invite_cooldown: InviteCooldown::default(),
            call_active: false,
            ready_at: None,
            view: View::Friends,
            tab: Tab::Online,
            search: String::new(),
            code_input: String::new(),
            feedback: None,
            request_sent_at: None,
            hovered: None,
            confirm_remove: None,
            nick_edit: None,
            convos: HashMap::new(),
            dm_input: String::new(),
            welcome_input: String::new(),
            welcome_error: None,
            profile_open: false,
            profile_tab: ProfileTab::default(),
            camera_mirror: false,
            profile_input: String::new(),
            avatar_editor: None,
            copied_at: None,
            next_toast: 1,
            layout: PanelLayout::default(),
        }
    }
}

impl State {
    pub fn on_ready(&mut self) {
        self.ready_at = Some(Instant::now());
    }

    /// Display name used for rooms (empty until a profile exists).
    pub fn profile_name(&self) -> &str {
        self.profile.as_deref().unwrap_or("")
    }

    /// Routes a `NetEvent::Error` to the add-friend form if it follows a request.
    pub fn take_error(&mut self, error: &str, now: Instant) -> bool {
        match self.request_sent_at {
            Some(t) if now.saturating_duration_since(t) < REQUEST_ERROR_WINDOW => {
                self.request_sent_at = None;
                self.feedback = Some((false, error.to_string()));
                true
            }
            _ => false,
        }
    }

    /// Shows a one-line notification (any screen).
    pub fn notice(&mut self, text: impl Into<String>, now: Instant) {
        self.push_toast(ToastKind::Notice { text: text.into() }, now);
    }

    fn push_toast(&mut self, kind: ToastKind, now: Instant) {
        // A newer invite / request of the same person replaces the older one.
        let same = |a: &ToastKind, b: &ToastKind| match (a, b) {
            (ToastKind::Invite { from: x, .. }, ToastKind::Invite { from: y, .. }) => x.id == y.id,
            (ToastKind::Request { from: x }, ToastKind::Request { from: y }) => x.id == y.id,
            _ => false,
        };
        self.toasts.retain(|t| !same(&t.kind, &kind));
        self.toasts.push(Toast { id: self.next_toast, kind, created: now });
        self.next_toast += 1;
        while self.toasts.len() > MAX_TOASTS {
            self.toasts.remove(0);
        }
    }

    fn friend(&self, id: &PeerId) -> Option<&FriendInfo> {
        self.friends.iter().find(|f| &f.id == id)
    }

    /// Decoded avatar handle for a friend, if they have one set (see `avatar_handles`).
    pub fn avatar_handle(&self, id: &PeerId) -> Option<&ImageHandle> {
        self.avatar_handles.get(id).map(|(_, h)| h)
    }

    /// Re-decodes only the friends whose avatar bytes actually changed since last time.
    fn update_avatar_handles(&mut self) {
        let mut fresh = HashMap::with_capacity(self.avatar_handles.len());
        for f in &self.friends {
            let Some(bytes) = &f.avatar else { continue };
            let hash = hash_bytes(bytes);
            let handle = match self.avatar_handles.get(&f.id) {
                Some((old_hash, handle)) if *old_hash == hash => handle.clone(),
                _ => match decode_avatar(bytes) {
                    Some(h) => h,
                    None => continue,
                },
            };
            fresh.insert(f.id.clone(), (hash, handle));
        }
        self.avatar_handles = fresh;
    }

    fn open_dm_id(&self) -> Option<&PeerId> {
        match &self.view {
            View::Dm(id) => Some(id),
            View::Friends => None,
        }
    }

    // --- DEV-ONLY (LUMORA_DEBUG_FRIENDS) -------------------------------------

    /// DEV-ONLY: jump to a screen state for screenshots
    /// (`pending|all|add|dm|profile|camera|app|hover|hoveroff|search|nohit|dmoff|dmsend|nofriends|remove|nick|long`).
    pub fn debug_apply(&mut self, mode: &str) -> (Task<Message>, Vec<Action>) {
        match mode {
            "pending" => self.tab = Tab::Pending,
            "all" => self.tab = Tab::All,
            "add" => self.tab = Tab::Add,
            "profile" => {
                self.profile_open = true;
                self.profile_input = self.profile_name().to_string();
            }
            "camera" | "app" => {
                self.profile_open = true;
                self.profile_tab = if mode == "app" { ProfileTab::App } else { ProfileTab::Camera };
            }
            "hover" => self.hovered = self.friends.iter().find(|f| f.status == FriendStatus::Friend).map(|f| f.id.clone()),
            "hoveroff" => {
                self.tab = Tab::All;
                self.hovered = self.friends.iter().find(|f| f.status == FriendStatus::Friend && !f.online).map(|f| f.id.clone());
            }
            "search" => {
                self.tab = Tab::All;
                self.search = "AY".into();
            }
            "nohit" => self.search = "qwerty".into(),
            "nofriends" => self.friends.clear(),
            "remove" => self.confirm_remove = self.friends.iter().find(|f| f.status == FriendStatus::Friend).map(|f| f.id.clone()),
            "nick" => {
                if let Some(id) = self.friends.iter().find(|f| f.status == FriendStatus::Friend).map(|f| f.id.clone()) {
                    return self.update(Message::EditNickname(id), None);
                }
            }
            "long" => {
                for (i, f) in self.friends.iter_mut().filter(|f| f.status == FriendStatus::Friend).enumerate() {
                    f.name = "Muhammed Abdülkadir Karamanoğlu Yıldırımoğlu".into();
                    if i == 0 {
                        f.nickname = Some("Çok uzun bir takma ad örneği burada".into());
                    }
                }
            }
            "dmoff" => {
                if let Some(id) = self.friends.iter().find(|f| f.status == FriendStatus::Friend && !f.online).map(|f| f.id.clone()) {
                    return self.update(Message::OpenDm(id), None);
                }
            }
            "dm" => {
                if let Some(id) = self.friends.iter().find(|f| f.status == FriendStatus::Friend).map(|f| f.id.clone()) {
                    return self.update(Message::OpenDm(id), None);
                }
            }
            "dmsend" => {
                if let Some(id) = self.friends.iter().find(|f| f.status == FriendStatus::Friend).map(|f| f.id.clone()) {
                    let (t1, mut acts) = self.update(Message::OpenDm(id), None);
                    self.dm_input = "Harika, birazdan odayı açıyorum.".into();
                    let (t2, more) = self.update(Message::DmSend, None);
                    acts.extend(more);
                    return (Task::batch([t1, t2]), acts);
                }
            }
            _ => {}
        }
        (Task::none(), Vec::new())
    }

}

#[cfg(test)]
mod tests;
