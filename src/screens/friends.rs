//! Home screen, Discord style: sidebar (friends + DMs + user panel), the
//! "Arkadaşlar" tabs, add-friend page, the room card, and the first-run welcome.
//! State is pure data; the app feeds it network events and executes its `Action`s.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use iced::widget::{
    Space, button, column, container, image, mouse_area, opaque, operation, row, scrollable, slider, stack, text,
    text_input,
};
use iced::widget::image::Handle as ImageHandle;
use iced::{Element, Event, Length, Point, Subscription, Task, alignment, clipboard, keyboard, mouse};
use ::image::RgbaImage;
use lumora_proto::{DirectMessage, FriendInfo, FriendStatus, NetCommand, NetEvent, PeerId, PeerInfo};

use crate::components::social::{avatar_status, count_badge, round_button, tip_button};
use crate::icons::{Icon, icon};
use crate::media::avatar::{self, CropView};
use crate::screens::room::ellipsize;
use crate::screens::{dm, home};
use crate::theme::{self, ActionTone};
use crate::components;

pub const DM_SCROLL: &str = "dm-scroll";
pub const DM_INPUT: &str = "dm-input";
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Online,
    All,
    Pending,
    Add,
}

/// Friends shown for `tab`: online first, then by name. `Pending` lists incoming
/// requests before outgoing ones; `Add` lists nothing.
pub fn filter_friends(list: &[FriendInfo], tab: Tab) -> Vec<&FriendInfo> {
    let mut out: Vec<&FriendInfo> = list
        .iter()
        .filter(|f| match tab {
            Tab::Online => f.status == FriendStatus::Friend && f.online,
            Tab::All => f.status == FriendStatus::Friend,
            Tab::Pending => f.status != FriendStatus::Friend,
            Tab::Add => false,
        })
        .collect();
    out.sort_by_key(|f| {
        let group = match f.status {
            FriendStatus::IncomingRequest => 0,
            FriendStatus::OutgoingRequest => 1,
            FriendStatus::Friend => 2,
        };
        (group, !f.online, f.name.to_lowercase())
    });
    out
}

/// Number of requests waiting for our answer.
pub fn incoming_count(list: &[FriendInfo]) -> u32 {
    list.iter().filter(|f| f.status == FriendStatus::IncomingRequest).count() as u32
}

/// Light client-side check of a friend code. Returns the trimmed code.
pub fn validate_code(input: &str, own: Option<&str>) -> Result<String, &'static str> {
    let code = input.trim();
    if code.is_empty() {
        return Err("Lütfen bir arkadaşlık kodu gir.");
    }
    if code.chars().any(char::is_whitespace) {
        return Err("Arkadaşlık kodu boşluk içeremez.");
    }
    if code.chars().count() < 16 {
        return Err("Bu kod çok kısa görünüyor. Kodu eksiksiz kopyaladığından emin ol.");
    }
    if code.chars().count() > 128 {
        return Err("Bu kod çok uzun görünüyor.");
    }
    if own == Some(code) {
        return Err("Bu senin kendi kodun.");
    }
    Ok(code.to_string())
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Decodes raw (JPEG, ...) avatar bytes into an iced image handle. Called only when the
/// bytes actually change (see `State::on_event`), never from `view()`. `None` on a bad/
/// corrupt payload (falls back to the colored-initials avatar).
fn decode_avatar(bytes: &[u8]) -> Option<ImageHandle> {
    let img = ::image::load_from_memory(bytes).ok()?.to_rgba8();
    let (w, h) = (img.width(), img.height());
    Some(ImageHandle::from_rgba(w, h, img.into_raw()))
}

fn hash_bytes(bytes: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

/// Inserts `m` into a conversation. An echoed outgoing message replaces the local
/// placeholder that was added when sending; duplicates are ignored.
pub fn merge_dm(convo: &mut Vec<DirectMessage>, m: DirectMessage) {
    if m.outgoing
        && let Some(slot) = convo.iter_mut().find(|x| x.outgoing && !x.delivered && x.text == m.text)
    {
        *slot = m;
        return;
    }
    if convo.iter().any(|x| x.outgoing == m.outgoing && x.timestamp_ms == m.timestamp_ms && x.text == m.text) {
        return;
    }
    convo.push(m);
}

#[derive(Debug, Clone)]
pub enum ToastKind {
    Invite { from: PeerInfo, ticket: String },
    Request { from: PeerInfo },
    /// Plain one-line information (call results, ...).
    Notice { text: String },
}

#[derive(Debug, Clone)]
pub struct Toast {
    pub id: u64,
    pub kind: ToastKind,
    pub created: Instant,
}

/// Drops toasts older than [`TOAST_TTL`].
pub fn prune_toasts(toasts: &mut Vec<Toast>, now: Instant) {
    toasts.retain(|t| now.saturating_duration_since(t.created) < TOAST_TTL);
}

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
    OpenDm(PeerId),
    CodeChanged(String),
    SendRequest,
    Accept(PeerId),
    Reject(PeerId),
    AskRemove(PeerId),
    CancelRemove,
    Remove(PeerId),
    Hover(Option<PeerId>),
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

/// Profile-photo crop editor: the decoded source plus pan/zoom, with a CPU-rendered preview.
#[derive(Debug)]
struct AvatarEditor {
    /// Full-resolution source (<= 1024 px), used for the final encode. `view` works in its pixels.
    src: Arc<RgbaImage>,
    /// Downscaled copy the live preview is rendered from.
    work: Arc<RgbaImage>,
    view: CropView,
    preview: ImageHandle,
    dragging: bool,
    last: Option<Point>,
    /// The view changed since the preview was last rendered.
    dirty: bool,
    last_render: Instant,
    /// A `CropFlush` is already scheduled.
    flush_pending: bool,
    /// The save is being encoded on a worker thread.
    saving: bool,
}

/// Minimum time between two preview renders while dragging.
const PREVIEW_INTERVAL: Duration = Duration::from_millis(16);

impl AvatarEditor {
    fn new(src: Arc<RgbaImage>) -> Option<Self> {
        let view = CropView::new(src.width(), src.height());
        let work = avatar::working_copy(&src);
        let preview = Self::render(&src, &work, &view)?;
        Some(Self {
            src,
            work,
            view,
            preview,
            dragging: false,
            last: None,
            dirty: false,
            last_render: Instant::now(),
            flush_pending: false,
            saving: false,
        })
    }

    fn render(src: &RgbaImage, work: &RgbaImage, view: &CropView) -> Option<ImageHandle> {
        let rect = view.rect().map_to((src.width(), src.height()), (work.width(), work.height()));
        let img = avatar::render_preview(work, rect)?;
        Some(ImageHandle::from_rgba(img.width(), img.height(), img.into_raw()))
    }

    fn refresh(&mut self) {
        if let Some(h) = Self::render(&self.src, &self.work, &self.view) {
            self.preview = h;
        }
        self.dirty = false;
        self.last_render = Instant::now();
    }

    /// Renders now if the last render is old enough, else makes sure a flush is scheduled.
    fn refresh_throttled(&mut self) -> Task<Message> {
        self.dirty = true;
        let age = self.last_render.elapsed();
        if age >= PREVIEW_INTERVAL {
            self.refresh();
            Task::none()
        } else if !self.flush_pending {
            self.flush_pending = true;
            Task::perform(tokio::time::sleep(PREVIEW_INTERVAL - age), |_| Message::CropFlush)
        } else {
            Task::none()
        }
    }

    fn zoom_to(&mut self, zoom: f32) {
        self.view.set_zoom(zoom);
        self.refresh();
    }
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
    pub invited: HashSet<PeerId>,
    /// A call is going on: "Ara" buttons are disabled (set by the app).
    pub call_active: bool,
    ready_at: Option<Instant>,
    view: View,
    tab: Tab,
    code_input: String,
    /// (success?, text) shown under the add-friend field.
    feedback: Option<(bool, String)>,
    request_sent_at: Option<Instant>,
    hovered: Option<PeerId>,
    confirm_remove: Option<PeerId>,
    convos: HashMap<PeerId, Vec<DirectMessage>>,
    dm_input: String,
    welcome_input: String,
    welcome_error: Option<&'static str>,
    profile_open: bool,
    profile_input: String,
    avatar_editor: Option<AvatarEditor>,
    copied_at: Option<Instant>,
    next_toast: u64,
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
            invited: HashSet::new(),
            call_active: false,
            ready_at: None,
            view: View::Friends,
            tab: Tab::Online,
            code_input: String::new(),
            feedback: None,
            request_sent_at: None,
            hovered: None,
            confirm_remove: None,
            convos: HashMap::new(),
            dm_input: String::new(),
            welcome_input: String::new(),
            welcome_error: None,
            profile_open: false,
            profile_input: String::new(),
            avatar_editor: None,
            copied_at: None,
            next_toast: 1,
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

    /// DEV-ONLY: jump to a screen state for screenshots (`pending|all|add|dm|profile`).
    pub fn debug_apply(&mut self, mode: &str) -> (Task<Message>, Vec<Action>) {
        match mode {
            "pending" => self.tab = Tab::Pending,
            "all" => self.tab = Tab::All,
            "add" => self.tab = Tab::Add,
            "profile" => {
                self.profile_open = true;
                self.profile_input = self.profile_name().to_string();
            }
            "hover" => self.hovered = self.friends.iter().find(|f| f.status == FriendStatus::Friend).map(|f| f.id.clone()),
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

    // --- events ---------------------------------------------------------------

    /// Applies friend-related network events.
    pub fn on_event(&mut self, event: NetEvent, now: Instant) -> Task<Message> {
        match event {
            NetEvent::Profile { name, avatar } => {
                self.profile = Some(name);
                self.profile_avatar_handle = avatar.as_deref().and_then(decode_avatar);
                self.profile_avatar = avatar;
            }
            NetEvent::FriendsUpdated(list) => {
                self.friends = list;
                self.update_avatar_handles();
                self.request_sent_at = None;
                if let View::Dm(id) = self.view.clone() {
                    match self.friends.iter_mut().find(|f| f.id == id) {
                        Some(f) if f.status == FriendStatus::Friend => f.unread = 0,
                        _ => self.view = View::Friends,
                    }
                }
                if let Some(id) = &self.confirm_remove
                    && self.friend(id).is_none()
                {
                    self.confirm_remove = None;
                }
            }
            NetEvent::FriendRequest { from } => self.push_toast(ToastKind::Request { from }, now),
            NetEvent::RoomInvite { from, ticket } => self.push_toast(ToastKind::Invite { from, ticket }, now),
            NetEvent::DirectMessage(m) => {
                let with = m.with.clone();
                let incoming = !m.outgoing;
                merge_dm(self.convos.entry(with.clone()).or_default(), m);
                if self.open_dm_id() == Some(&with) {
                    return operation::snap_to_end(DM_SCROLL);
                }
                if incoming && let Some(f) = self.friends.iter_mut().find(|f| f.id == with) {
                    f.unread += 1;
                }
            }
            NetEvent::Conversation { with, messages } => {
                let open = self.open_dm_id() == Some(&with);
                self.convos.insert(with, messages);
                if open {
                    return operation::snap_to_end(DM_SCROLL);
                }
            }
            _ => {}
        }
        Task::none()
    }

    // --- updates --------------------------------------------------------------

    pub fn update(&mut self, message: Message, me: Option<&PeerInfo>) -> (Task<Message>, Vec<Action>) {
        let mut actions = Vec::new();
        let task = match message {
            // Handled by the app (room create / join).
            Message::Home(_) => Task::none(),
            Message::ShowFriends => {
                self.view = View::Friends;
                Task::none()
            }
            Message::SetTab(tab) => {
                self.tab = tab;
                self.view = View::Friends;
                self.confirm_remove = None;
                Task::none()
            }
            Message::OpenDm(id) => {
                if let Some(f) = self.friends.iter_mut().find(|f| f.id == id) {
                    f.unread = 0;
                }
                self.view = View::Dm(id.clone());
                self.dm_input.clear();
                self.confirm_remove = None;
                actions.push(Action::Command(NetCommand::LoadConversation { with: id }));
                Task::batch([operation::snap_to_end(DM_SCROLL), operation::focus(DM_INPUT)])
            }
            Message::CodeChanged(v) => {
                self.code_input = v;
                self.feedback = None;
                Task::none()
            }
            Message::SendRequest => {
                match validate_code(&self.code_input, me.map(|m| m.id.0.as_str())) {
                    Ok(code) => {
                        let known = self.friends.iter().any(|f| f.id.0 == code);
                        if known {
                            self.feedback = Some((false, "Bu kişiyle zaten bir arkadaşlık kaydın var.".into()));
                        } else {
                            actions.push(Action::Command(NetCommand::SendFriendRequest { code }));
                            self.feedback = Some((true, "Arkadaşlık isteği gönderildi. Karşı taraf kabul edince burada görünecek.".into()));
                            self.request_sent_at = Some(Instant::now());
                            self.code_input.clear();
                        }
                    }
                    Err(e) => self.feedback = Some((false, e.to_string())),
                }
                Task::none()
            }
            Message::Accept(id) => {
                actions.push(Action::Command(NetCommand::AcceptFriend { id }));
                Task::none()
            }
            Message::Reject(id) => {
                actions.push(Action::Command(NetCommand::RejectFriend { id }));
                Task::none()
            }
            Message::AskRemove(id) => {
                self.confirm_remove = Some(id);
                Task::none()
            }
            Message::CancelRemove => {
                self.confirm_remove = None;
                Task::none()
            }
            Message::Remove(id) => {
                self.confirm_remove = None;
                if self.open_dm_id() == Some(&id) {
                    self.view = View::Friends;
                }
                actions.push(Action::Command(NetCommand::RemoveFriend { id }));
                Task::none()
            }
            Message::Hover(h) => {
                self.hovered = h;
                Task::none()
            }
            Message::CopyCode => match me {
                Some(me) => {
                    self.copied_at = Some(Instant::now());
                    clipboard::write(me.id.0.clone())
                }
                None => Task::none(),
            },
            Message::ToggleProfile => {
                self.profile_open = !self.profile_open;
                self.profile_input = self.profile_name().to_string();
                Task::none()
            }
            Message::ProfileInput(v) => {
                self.profile_input = v;
                Task::none()
            }
            Message::SaveProfile => {
                let name = clean_name(&self.profile_input);
                if !name.is_empty() {
                    self.profile = Some(name.clone());
                    self.profile_open = false;
                    actions.push(Action::Command(NetCommand::SetProfileName { name }));
                }
                Task::none()
            }
            Message::OpenCamera => {
                actions.push(Action::OpenCameraModal);
                Task::none()
            }
            Message::OpenGallery => {
                actions.push(Action::OpenGalleryPicker);
                Task::none()
            }
            Message::RemoveAvatar => {
                self.profile_avatar = None;
                self.profile_avatar_handle = None;
                actions.push(Action::Command(NetCommand::SetProfileAvatar { data: None }));
                Task::none()
            }
            Message::AvatarPicked(src) => {
                if let Some(editor) = src.and_then(AvatarEditor::new) {
                    self.avatar_editor = Some(editor);
                    self.profile_open = true;
                }
                Task::none()
            }
            Message::CloseProfile => {
                if self.avatar_editor.take().is_none() {
                    self.profile_open = false;
                }
                Task::none()
            }
            Message::CropPress => {
                if let Some(ed) = &mut self.avatar_editor {
                    ed.dragging = true;
                    ed.last = None;
                }
                Task::none()
            }
            Message::CropMove(p) => {
                match self.avatar_editor.as_mut().filter(|ed| ed.dragging) {
                    Some(ed) => match ed.last.replace(p) {
                        Some(last) => {
                            ed.view.pan(p.x - last.x, p.y - last.y, avatar::PREVIEW as f32);
                            ed.refresh_throttled()
                        }
                        None => Task::none(),
                    },
                    None => Task::none(),
                }
            }
            Message::CropRelease => {
                if let Some(ed) = &mut self.avatar_editor {
                    ed.dragging = false;
                    if ed.dirty {
                        ed.refresh();
                    }
                }
                Task::none()
            }
            Message::CropFlush => {
                match &mut self.avatar_editor {
                    Some(ed) => {
                        ed.flush_pending = false;
                        if ed.dirty { ed.refresh_throttled() } else { Task::none() }
                    }
                    None => Task::none(),
                }
            }
            Message::CropZoom(z) => {
                if let Some(ed) = &mut self.avatar_editor {
                    ed.zoom_to(z);
                }
                Task::none()
            }
            Message::CropScroll(delta) => {
                if let Some(ed) = &mut self.avatar_editor {
                    let steps = match delta {
                        mouse::ScrollDelta::Lines { y, .. } => y,
                        mouse::ScrollDelta::Pixels { y, .. } => y / 40.0,
                    };
                    ed.zoom_to(ed.view.zoom() + steps * 0.15);
                }
                Task::none()
            }
            Message::CropSave => {
                match self.avatar_editor.as_mut().filter(|ed| !ed.saving) {
                    Some(ed) => {
                        ed.saving = true;
                        let (src, rect) = (ed.src.clone(), ed.view.rect());
                        Task::perform(
                            async move {
                                tokio::task::spawn_blocking(move || avatar::encode_avatar_crop(&src, rect)).await.ok().flatten()
                            },
                            Message::CropSaved,
                        )
                    }
                    None => Task::none(),
                }
            }
            Message::CropSaved(result) => {
                // The editor may have been cancelled while encoding: then the result is dropped.
                if self.avatar_editor.is_some() {
                    match result {
                        Some(bytes) => {
                            self.avatar_editor = None;
                            // Optimistic: decode immediately instead of waiting for the `Profile`
                            // echo, so the preview updates without a round trip / flicker.
                            self.profile_avatar_handle = decode_avatar(&bytes);
                            self.profile_avatar = Some(bytes.clone());
                            actions.push(Action::Command(NetCommand::SetProfileAvatar { data: Some(bytes) }));
                        }
                        None => {
                            if let Some(ed) = &mut self.avatar_editor {
                                ed.saving = false;
                            }
                            self.notice("Fotoğraf işlenemedi", Instant::now());
                        }
                    }
                }
                Task::none()
            }
            Message::CheckUpdate => {
                actions.push(Action::CheckForUpdates);
                Task::none()
            }
            Message::InstallUpdate => {
                actions.push(Action::InstallUpdate);
                Task::none()
            }
            Message::WelcomeInput(v) => {
                self.welcome_input = v;
                self.welcome_error = None;
                Task::none()
            }
            Message::WelcomeSubmit => {
                let name = clean_name(&self.welcome_input);
                if name.is_empty() {
                    self.welcome_error = Some("Lütfen bir görünen ad gir.");
                } else {
                    // Optimistic: the stored profile is echoed back via `Profile`.
                    self.profile = Some(name.clone());
                    actions.push(Action::Command(NetCommand::SetProfileName { name }));
                }
                Task::none()
            }
            Message::DmInput(v) => {
                self.dm_input = v;
                Task::none()
            }
            Message::DmSend => {
                let text = self.dm_input.trim().to_string();
                match self.open_dm_id().cloned() {
                    Some(to) if !text.is_empty() => {
                        self.dm_input.clear();
                        merge_dm(
                            self.convos.entry(to.clone()).or_default(),
                            DirectMessage {
                                with: to.clone(),
                                outgoing: true,
                                text: text.clone(),
                                timestamp_ms: now_ms(),
                                delivered: false,
                            },
                        );
                        actions.push(Action::Command(NetCommand::SendDirectMessage { to, text }));
                        Task::batch([operation::snap_to_end(DM_SCROLL), operation::focus(DM_INPUT)])
                    }
                    _ => Task::none(),
                }
            }
            Message::Tick => {
                let now = Instant::now();
                prune_toasts(&mut self.toasts, now);
                if self.copied_at.is_some_and(|t| now.saturating_duration_since(t) >= COPIED_FOR) {
                    self.copied_at = None;
                }
                Task::none()
            }
            Message::DismissToast(id) => {
                self.toasts.retain(|t| t.id != id);
                Task::none()
            }
            Message::JoinInvite(id) => {
                if let Some(pos) = self.toasts.iter().position(|t| t.id == id)
                    && let ToastKind::Invite { ticket, .. } = self.toasts.remove(pos).kind
                {
                    actions.push(Action::JoinRoom { ticket });
                }
                Task::none()
            }
            Message::AcceptFromToast(id) => {
                if let Some(pos) = self.toasts.iter().position(|t| t.id == id)
                    && let ToastKind::Request { from } = self.toasts.remove(pos).kind
                {
                    actions.push(Action::Command(NetCommand::AcceptFriend { id: from.id }));
                }
                Task::none()
            }
            Message::OpenInvite => {
                self.invite_open = true;
                self.invited.clear();
                Task::none()
            }
            Message::CloseInvite => {
                self.invite_open = false;
                Task::none()
            }
            Message::Call(to) => {
                actions.push(Action::Call { to });
                Task::none()
            }
            Message::InviteTo(to) => {
                self.invited.insert(to.clone());
                actions.push(Action::Command(NetCommand::InviteToRoom { to }));
                Task::none()
            }
        };
        (task, actions)
    }

    /// Ticks only while something time-dependent is on screen.
    pub fn subscription(&self) -> Subscription<Message> {
        let tick = if self.toasts.is_empty() && self.copied_at.is_none() {
            Subscription::none()
        } else {
            iced::time::every(Duration::from_secs(1)).map(|_| Message::Tick)
        };
        let esc = if self.profile_open {
            iced::event::listen_with(|event, _, _| match event {
                Event::Keyboard(keyboard::Event::KeyPressed {
                    key: keyboard::Key::Named(keyboard::key::Named::Escape), ..
                }) => Some(Message::CloseProfile),
                _ => None,
            })
        } else {
            Subscription::none()
        };
        // A crop drag follows the cursor even outside the preview, until the button is released.
        let drag = if self.avatar_editor.as_ref().is_some_and(|ed| ed.dragging) {
            iced::event::listen_with(|event, _, _| match event {
                Event::Mouse(mouse::Event::CursorMoved { position }) => Some(Message::CropMove(position)),
                Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => Some(Message::CropRelease),
                _ => None,
            })
        } else {
            Subscription::none()
        };
        Subscription::batch([tick, esc, drag])
    }

    // --- views ----------------------------------------------------------------

    pub fn view<'a>(&'a self, home: &'a home::State, me: Option<&'a PeerInfo>, update: UpdateStatus) -> Element<'a, Message> {
        let Some(me) = me else {
            return centered_note("Ağa bağlanılıyor…");
        };
        let profile_missing = self.profile.as_deref().is_none_or(str::is_empty);
        if profile_missing {
            let waiting = self.profile.is_none()
                && self.ready_at.is_some_and(|t| Instant::now().saturating_duration_since(t) < PROFILE_WAIT);
            return if waiting { centered_note("Profil yükleniyor…") } else { self.welcome_view() };
        }
        let me = PeerInfo { id: me.id.clone(), name: self.profile_name().to_string() };

        let main: Element<'a, Message> = match &self.view {
            View::Friends => {
                let right = container(home::room_card(home, true).map(Message::Home))
                    .width(320)
                    .height(Length::Fill)
                    .padding(16)
                    .style(theme::panel);
                row![self.friends_main(&me), right].into()
            }
            View::Dm(id) => match self.friend(id) {
                Some(f) => dm::view(
                    f,
                    self.convos.get(id).map(Vec::as_slice).unwrap_or(&[]),
                    &me,
                    &self.dm_input,
                    !self.call_active,
                    self.avatar_handle(&f.id),
                ),
                None => self.friends_main(&me),
            },
        };
        let base = container(row![self.sidebar(&me), main])
            .width(Length::Fill)
            .height(Length::Fill)
            .style(theme::root);
        if self.profile_open {
            stack![base, self.profile_modal(&me, update)].into()
        } else {
            base.into()
        }
    }

    fn welcome_view(&self) -> Element<'_, Message> {
        let input = text_input("Görünen adın", &self.welcome_input)
            .on_input(Message::WelcomeInput)
            .on_submit(Message::WelcomeSubmit)
            .padding(12)
            .size(15)
            .style(theme::input);
        let mut card = column![
            container(crate::brand::logo(112.0)).width(Length::Fill).align_x(alignment::Horizontal::Center),
            text("Lumora").size(40).font(theme::FONT_BOLD).style(theme::accent),
            text("Hoş geldin! Arkadaşlarının seni görebileceği bir ad seç.").size(15).style(theme::muted),
            Space::new().height(8),
            text("Görünen ad").size(13).style(theme::muted),
            input,
            Space::new().height(4),
            button(text("Devam et").size(15).width(Length::Fill).align_x(alignment::Horizontal::Center))
                .width(Length::Fill)
                .padding(12)
                .on_press(Message::WelcomeSubmit)
                .style(theme::primary_button),
            text("Adını daha sonra profil menüsünden değiştirebilirsin.").size(12).style(theme::muted),
        ]
        .spacing(10);
        if let Some(e) = self.welcome_error {
            card = card.push(components::error_banner(e));
        }
        container(container(card).width(420).padding(32).style(theme::card))
            .center(Length::Fill)
            .style(theme::root)
            .into()
    }

    // --- sidebar ----------------------------------------------------------------

    fn sidebar<'a>(&'a self, me: &PeerInfo) -> Element<'a, Message> {
        let on_friends = self.view == View::Friends;
        let pending = incoming_count(&self.friends);
        let mut nav = row![
            icon(Icon::Users, 18.0, if on_friends { theme::TEXT } else { theme::TEXT_MUTED }),
            text("Arkadaşlar").size(15).font(theme::FONT_BOLD).width(Length::Fill),
        ]
        .spacing(12)
        .align_y(alignment::Vertical::Center);
        if pending > 0 {
            nav = nav.push(count_badge(pending));
        }
        let nav = button(nav)
            .width(Length::Fill)
            .padding([9, 12])
            .on_press(Message::ShowFriends)
            .style(theme::nav_item(on_friends));

        let mut dms = column![].spacing(2);
        let mut dm_friends = filter_friends(&self.friends, Tab::All);
        if dm_friends.is_empty() {
            dms = dms.push(
                container(text("Henüz arkadaşın yok. “Arkadaş ekle” ile başla.").size(12).style(theme::muted))
                    .padding([6, 8]),
            );
        }
        dm_friends.sort_by_key(|f| (std::cmp::Reverse(f.unread), !f.online, f.name.to_lowercase()));
        for f in dm_friends {
            let active = self.open_dm_id() == Some(&f.id);
            let peer = PeerInfo { id: f.id.clone(), name: f.name.clone() };
            let ring = if active { theme::BG_2 } else { theme::BG_1 };
            let mut r = row![
                avatar_status(&peer, 32.0, Some(f.online), ring, self.avatar_handle(&f.id)),
                text(ellipsize(&f.name, 16)).size(14).width(Length::Fill),
            ]
            .spacing(10)
            .align_y(alignment::Vertical::Center);
            if f.unread > 0 {
                r = r.push(count_badge(f.unread));
            }
            let style = theme::nav_item(active);
            dms = dms.push(
                button(r)
                    .width(Length::Fill)
                    .padding([6, 8])
                    .on_press(Message::OpenDm(f.id.clone()))
                    .style(move |t, s| {
                        let mut st = style(t, s);
                        if !f.online && !active {
                            st.text_color = theme::TEXT_MUTED;
                        } else if !active {
                            st.text_color = theme::TEXT;
                        }
                        st
                    }),
            );
        }

        let mut col = column![
            row![crate::brand::logo(30.0), text("Lumora").size(20).font(theme::FONT_BOLD).style(theme::accent)]
                .spacing(8)
                .align_y(alignment::Vertical::Center),
            nav,
            components::divider(),
            text("ÖZEL MESAJLAR").size(11).font(theme::FONT_BOLD).style(theme::section),
            scrollable(dms).style(theme::scroll).height(Length::Fill),
        ]
        .spacing(10);
        col = col.push(self.user_panel(me));
        container(col).padding(14).width(272).height(Length::Fill).style(theme::panel).into()
    }

    fn user_panel<'a>(&'a self, me: &PeerInfo) -> Element<'a, Message> {
        let copied = self.copied_at.is_some();
        let copy = tip_button(
            if copied { Icon::Check } else { Icon::Copy },
            if copied { "Kopyalandı" } else { "Arkadaşlık kodunu kopyala" },
            Message::CopyCode,
        );
        container(
            row![
                avatar_status(me, 32.0, Some(true), theme::BG_2, self.profile_avatar_handle.as_ref()),
                column![
                    text(ellipsize(&me.name, 12)).size(13).font(theme::FONT_BOLD),
                    text("Çevrimiçi").size(11).style(theme::success)
                ]
                .spacing(1)
                .width(Length::Fill),
                copy,
                tip_button(Icon::Settings, "Profil", Message::ToggleProfile),
            ]
            .spacing(4)
            .align_y(alignment::Vertical::Center),
        )
        .padding([8, 8])
        .width(Length::Fill)
        .style(theme::user_panel)
        .into()
    }

    /// Centered modal over a dimmed backdrop; shows the crop editor while a photo is being
    /// adjusted, the profile form otherwise.
    fn profile_modal<'a>(&'a self, me: &PeerInfo, update: UpdateStatus) -> Element<'a, Message> {
        let content = match &self.avatar_editor {
            Some(ed) => Self::crop_editor(ed),
            None => self.profile_form(me, update),
        };
        let card = container(content).padding(22).width(360).style(theme::card);
        let backdrop = container(opaque(card)).center(Length::Fill).style(theme::scrim);
        opaque(mouse_area(backdrop).on_press(Message::CloseProfile))
    }

    fn crop_editor(ed: &AvatarEditor) -> Element<'_, Message> {
        let side = avatar::PREVIEW as f32;
        let preview = mouse_area(image(ed.preview.clone()).width(side).height(side))
            .on_press(Message::CropPress)
            .on_scroll(Message::CropScroll)
            .interaction(mouse::Interaction::Grab);
        column![
            text("Fotoğrafı ayarla").size(16).font(theme::FONT_BOLD),
            text("Sürükleyerek konumlandır, kaydırarak yakınlaştır").size(12).style(theme::muted),
            container(container(preview).clip(true).style(theme::video_bg)).width(Length::Fill).center_x(Length::Fill),
            slider(1.0..=avatar::MAX_ZOOM, ed.view.zoom(), Message::CropZoom).step(0.01_f32).style(theme::slider_style),
            row![
                button(text("Kaydet").size(14).width(Length::Fill).align_x(alignment::Horizontal::Center))
                    .width(Length::FillPortion(1))
                    .padding([9, 20])
                    .on_press(Message::CropSave)
                    .style(theme::primary_button),
                button(text("İptal").size(14).width(Length::Fill).align_x(alignment::Horizontal::Center))
                    .width(Length::FillPortion(1))
                    .padding([9, 20])
                    .on_press(Message::CloseProfile)
                    .style(theme::secondary_button),
            ]
            .spacing(8),
        ]
        .spacing(12)
        .into()
    }

    fn profile_form<'a>(&'a self, me: &PeerInfo, update: UpdateStatus) -> Element<'a, Message> {
        let input = text_input("Görünen adın", &self.profile_input)
            .on_input(Message::ProfileInput)
            .on_submit(Message::SaveProfile)
            .padding(9)
            .size(14)
            .style(theme::input);
        let mut photo_buttons = column![
            button(text("Kameradan çek").size(12))
                .padding([6, 10])
                .on_press(Message::OpenCamera)
                .style(theme::secondary_button),
            button(text("Galeriden seç").size(12))
                .padding([6, 10])
                .on_press(Message::OpenGallery)
                .style(theme::secondary_button),
        ]
        .spacing(6);
        if self.profile_avatar.is_some() {
            photo_buttons = photo_buttons.push(
                button(text("Kaldır").size(12))
                    .padding([6, 10])
                    .on_press(Message::RemoveAvatar)
                    .style(theme::danger_button),
            );
        }
        let photo_row = row![
            components::avatar_or_photo(me, 48.0, self.profile_avatar_handle.as_ref()),
            photo_buttons,
        ]
        .spacing(12)
        .align_y(alignment::Vertical::Center);
        column![
            text("Profil").size(16).font(theme::FONT_BOLD),
            text("Profil fotoğrafı").size(12).style(theme::muted),
            photo_row,
            text("Görünen ad").size(12).style(theme::muted),
            input,
            row![
                button(text("Kaydet").size(13))
                    .padding([7, 16])
                    .on_press_maybe((!clean_name(&self.profile_input).is_empty()).then_some(Message::SaveProfile))
                    .style(theme::primary_button),
                button(text("Vazgeç").size(13))
                    .padding([7, 16])
                    .on_press(Message::ToggleProfile)
                    .style(theme::secondary_button),
            ]
            .spacing(8),
            components::divider(),
            text(format!("Sürüm {}", env!("CARGO_PKG_VERSION"))).size(12).style(theme::muted),
            update_row(update),
        ]
        .spacing(8)
        .into()
    }

    // --- main area ----------------------------------------------------------------

    fn friends_main<'a>(&'a self, me: &PeerInfo) -> Element<'a, Message> {
        let pending = incoming_count(&self.friends);
        let tab = |label: &'static str, t: Tab, badge: u32| {
            let mut r = row![text(label).size(14)].spacing(8).align_y(alignment::Vertical::Center);
            if badge > 0 {
                r = r.push(count_badge(badge));
            }
            button(r).padding([6, 12]).on_press(Message::SetTab(t)).style(theme::tab_button(self.tab == t))
        };
        let header = container(
            row![
                icon(Icon::Users, 20.0, theme::TEXT_MUTED),
                text("Arkadaşlar").size(16).font(theme::FONT_BOLD),
                Space::new().width(8),
                tab("Çevrimiçi", Tab::Online, 0),
                tab("Tümü", Tab::All, 0),
                tab("Bekleyen", Tab::Pending, pending),
                button(text("Arkadaş ekle").size(14))
                    .padding([6, 14])
                    .on_press(Message::SetTab(Tab::Add))
                    .style(theme::add_friend_tab(self.tab == Tab::Add)),
            ]
            .spacing(10)
            .align_y(alignment::Vertical::Center),
        )
        .padding([0, 24])
        .height(52)
        .center_y(52)
        .width(Length::Fill)
        .style(theme::header_bar);

        let body = if self.tab == Tab::Add { self.add_friend_view(me) } else { self.list_view() };
        column![header, components::divider(), body].width(Length::Fill).height(Length::Fill).into()
    }

    fn list_view(&self) -> Element<'_, Message> {
        let list = filter_friends(&self.friends, self.tab);
        if list.is_empty() {
            let (ic, title, hint) = match self.tab {
                Tab::Online => (Icon::Users, "Şu an çevrimiçi kimse yok", "Arkadaşların çevrimiçi olunca burada görünür."),
                Tab::All => (Icon::UserPlus, "Henüz arkadaşın yok", "“Arkadaş ekle” sekmesinden bir arkadaşlık kodu girerek başla."),
                _ => (Icon::Check, "Bekleyen istek yok", "Gelen ve giden arkadaşlık istekleri burada listelenir."),
            };
            return empty_state(ic, title, hint);
        }
        let mut col = column![].spacing(2).padding(iced::Padding::new(0.0).right(10));
        let mut last_group: Option<FriendStatus> = None;
        let count_of = |s: FriendStatus| list.iter().filter(|f| f.status == s).count();
        for f in &list {
            if self.tab == Tab::Pending && last_group != Some(f.status) {
                let label = if f.status == FriendStatus::IncomingRequest { "GELEN" } else { "GİDEN" };
                col = col.push(section_label(format!("{label} — {}", count_of(f.status))));
                last_group = Some(f.status);
            } else if self.tab != Tab::Pending && last_group.is_none() {
                let label = if self.tab == Tab::Online { "ÇEVRİMİÇİ" } else { "TÜM ARKADAŞLAR" };
                col = col.push(section_label(format!("{label} — {}", list.len())));
                last_group = Some(FriendStatus::Friend);
            }
            col = col.push(self.friend_row(f));
        }
        scrollable(col).style(theme::scroll).width(Length::Fill).height(Length::Fill).into()
    }

    fn friend_row<'a>(&'a self, f: &'a FriendInfo) -> Element<'a, Message> {
        let is_friend = f.status == FriendStatus::Friend;
        let hovered = self.hovered.as_ref() == Some(&f.id);
        let confirming = self.confirm_remove.as_ref() == Some(&f.id);
        let peer = PeerInfo { id: f.id.clone(), name: f.name.clone() };
        let ring = if hovered { theme::BG_2 } else { theme::BG_0 };

        let status: Element<'a, Message> = match f.status {
            FriendStatus::IncomingRequest => text("Gelen arkadaşlık isteği").size(12).style(theme::muted).into(),
            FriendStatus::OutgoingRequest => text("Giden arkadaşlık isteği").size(12).style(theme::muted).into(),
            FriendStatus::Friend if f.in_room => text("Bir odada").size(12).style(theme::in_room_text).into(),
            FriendStatus::Friend if f.online => text("Çevrimiçi").size(12).style(theme::muted).into(),
            FriendStatus::Friend => text("Çevrimdışı").size(12).style(theme::muted).into(),
        };
        let info = column![text(ellipsize(&f.name, 28)).size(15).font(theme::FONT_BOLD), status].spacing(2);

        let actions: Element<'a, Message> = match f.status {
            FriendStatus::IncomingRequest => row![
                round_button(Icon::Check, "Kabul et", ActionTone::Success, Some(Message::Accept(f.id.clone()))),
                round_button(Icon::X, "Reddet", ActionTone::Danger, Some(Message::Reject(f.id.clone()))),
            ]
            .spacing(8)
            .into(),
            FriendStatus::OutgoingRequest => {
                round_button(Icon::X, "İptal et", ActionTone::Danger, Some(Message::Remove(f.id.clone())))
            }
            FriendStatus::Friend if confirming => row![
                text("Arkadaşlıktan çıkarılsın mı?").size(13).style(theme::muted),
                button(text("Evet, çıkar").size(13))
                    .padding([6, 12])
                    .on_press(Message::Remove(f.id.clone()))
                    .style(theme::danger_button),
                button(text("Vazgeç").size(13))
                    .padding([6, 12])
                    .on_press(Message::CancelRemove)
                    .style(theme::secondary_button),
            ]
            .spacing(8)
            .align_y(alignment::Vertical::Center)
            .into(),
            FriendStatus::Friend if hovered => row![
                round_button(Icon::MessageSquare, "Mesaj", ActionTone::Normal, Some(Message::OpenDm(f.id.clone()))),
                round_button(
                    Icon::Phone,
                    if f.online { "Ara" } else { "Çevrimdışı" },
                    ActionTone::Normal,
                    (f.online && !self.call_active).then(|| Message::Call(f.id.clone())),
                ),
                // On the home screen we are never in a room.
                round_button(Icon::LogIn, "Odaya davet et — önce bir odaya katılmalısın", ActionTone::Normal, None),
                round_button(Icon::UserMinus, "Arkadaşlıktan çıkar", ActionTone::Danger, Some(Message::AskRemove(f.id.clone()))),
            ]
            .spacing(8)
            .into(),
            FriendStatus::Friend => Space::new().into(),
        };

        let content = row![
            avatar_status(&peer, 40.0, is_friend.then_some(f.online), ring, self.avatar_handle(&f.id)),
            info,
            Space::new().width(Length::Fill),
            actions
        ]
        .spacing(14)
        .align_y(alignment::Vertical::Center);
        let row_view = container(content)
            .padding([0, 14])
            .width(Length::Fill)
            .height(60)
            .align_y(alignment::Vertical::Center)
            .style(theme::friend_row(hovered));
        let mut area = mouse_area(row_view)
            .on_enter(Message::Hover(Some(f.id.clone())))
            .on_exit(Message::Hover(None));
        if is_friend && !confirming {
            area = area.on_press(Message::OpenDm(f.id.clone()));
        }
        area.into()
    }

    fn add_friend_view<'a>(&'a self, me: &PeerInfo) -> Element<'a, Message> {
        let input = text_input("Arkadaşlık kodunu yapıştır", &self.code_input)
            .on_input(Message::CodeChanged)
            .on_submit(Message::SendRequest)
            .padding(12)
            .size(14)
            .style(theme::input)
            .width(Length::Fill);
        let mut send_card = column![
            text("Arkadaş ekle").size(18).font(theme::FONT_BOLD),
            text("Arkadaşının Lumora’daki arkadaşlık kodunu girerek ona istek gönder. İstek kabul edilince birbirinizi çevrimiçi görür, mesajlaşır ve odalara davet edebilirsiniz.")
                .size(13)
                .style(theme::muted),
            row![
                input,
                button(text("İstek gönder").size(14))
                    .padding([11, 20])
                    .on_press_maybe((!self.code_input.trim().is_empty()).then_some(Message::SendRequest))
                    .style(theme::primary_button),
            ]
            .spacing(8),
        ]
        .spacing(12);
        if let Some((ok, msg)) = &self.feedback {
            send_card = send_card.push(if *ok {
                row![icon(Icon::Check, 14.0, theme::SUCCESS), text(msg.as_str()).size(13).style(theme::success)]
                    .spacing(8)
                    .align_y(alignment::Vertical::Center)
                    .into()
            } else {
                components::error_banner(msg.as_str())
            });
        }

        let copied = self.copied_at.is_some();
        let own = column![
            text("Senin kodun").size(16).font(theme::FONT_BOLD),
            text("Bu kodu arkadaşınla paylaş; seni bu kodla ekleyebilir.").size(13).style(theme::muted),
            row![
                container(text(me.id.0.clone()).size(12).font(iced::Font::MONOSPACE).wrapping(text::Wrapping::Glyph))
                    .padding([10, 12])
                    .width(Length::Fill)
                    .style(theme::pill),
                button(
                    row![
                        icon(if copied { Icon::Check } else { Icon::Copy }, 15.0, theme::TEXT),
                        text(if copied { "Kopyalandı" } else { "Kopyala" }).size(14)
                    ]
                    .spacing(8)
                    .align_y(alignment::Vertical::Center)
                )
                .padding([10, 16])
                .on_press(Message::CopyCode)
                .style(theme::secondary_button),
            ]
            .spacing(8)
            .align_y(alignment::Vertical::Center),
        ]
        .spacing(10);

        container(
            column![
                container(send_card).padding(20).width(Length::Fill).style(theme::card),
                container(own).padding(20).width(Length::Fill).style(theme::card),
            ]
            .spacing(16)
            .max_width(680),
        )
        .padding(24)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
    }
}

fn clean_name(s: &str) -> String {
    s.trim().chars().take(NAME_MAX).collect::<String>().trim().to_string()
}

fn section_label<'a>(label: String) -> Element<'a, Message> {
    container(text(label).size(11).font(theme::FONT_BOLD).style(theme::section)).padding([14, 14]).into()
}

fn centered_note<'a>(msg: &'a str) -> Element<'a, Message> {
    container(text(msg).size(14).style(theme::muted)).center(Length::Fill).style(theme::root).into()
}

fn empty_state<'a>(ic: Icon, title: &'a str, hint: &'a str) -> Element<'a, Message> {
    container(
        column![
            icon(ic, 40.0, theme::OFFLINE),
            text(title).size(16).font(theme::FONT_BOLD),
            text(hint).size(13).style(theme::muted),
        ]
        .spacing(10)
        .align_x(alignment::Horizontal::Center),
    )
    .center(Length::Fill)
    .into()
}

/// The profile panel's update line: check button + result, or the install button.
fn update_row<'a>(status: UpdateStatus) -> Element<'a, Message> {
    let check = |enabled: bool| {
        button(text("Güncellemeleri kontrol et").size(12))
            .padding([6, 10])
            .on_press_maybe(enabled.then_some(Message::CheckUpdate))
            .style(theme::secondary_button)
    };
    let note = |t: &'static str| text(t).size(12).style(theme::muted);
    let line = match status {
        UpdateStatus::Available(v) => row![
            text(format!("Yeni sürüm v{v}")).size(12).style(theme::success),
            button(text("Güncelle").size(12))
                .padding([6, 10])
                .on_press(Message::InstallUpdate)
                .style(theme::primary_button),
        ],
        UpdateStatus::Installing => row![note("Güncelleniyor…")],
        UpdateStatus::Checking => row![check(false), note("Kontrol ediliyor…")],
        UpdateStatus::UpToDate => row![check(true), note("Güncelsin")],
        UpdateStatus::CheckFailed => row![check(true), note("Kontrol edilemedi")],
        UpdateStatus::InstallFailed => row![check(true), note("Güncelleme başarısız")],
        UpdateStatus::Unchecked => row![check(true)],
    };
    line.spacing(10).align_y(alignment::Vertical::Center).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn friend(id: &str, name: &str, status: FriendStatus, online: bool) -> FriendInfo {
        FriendInfo { id: PeerId(id.into()), name: name.into(), status, online, in_room: false, unread: 0, avatar: None }
    }

    fn sample() -> Vec<FriendInfo> {
        vec![
            friend("a", "Zeynep", FriendStatus::Friend, true),
            friend("b", "Ali", FriendStatus::Friend, false),
            friend("c", "Can", FriendStatus::IncomingRequest, false),
            friend("d", "Deniz", FriendStatus::Friend, true),
            friend("e", "Ela", FriendStatus::OutgoingRequest, false),
        ]
    }

    fn names(list: Vec<&FriendInfo>) -> Vec<&str> {
        list.into_iter().map(|f| f.name.as_str()).collect()
    }

    #[test]
    fn online_tab_lists_online_friends_by_name() {
        let s = sample();
        assert_eq!(names(filter_friends(&s, Tab::Online)), ["Deniz", "Zeynep"]);
    }

    #[test]
    fn all_tab_puts_online_first() {
        let s = sample();
        assert_eq!(names(filter_friends(&s, Tab::All)), ["Deniz", "Zeynep", "Ali"]);
    }

    #[test]
    fn pending_tab_lists_incoming_before_outgoing() {
        let s = sample();
        assert_eq!(names(filter_friends(&s, Tab::Pending)), ["Can", "Ela"]);
        assert_eq!(incoming_count(&s), 1);
        assert!(filter_friends(&s, Tab::Add).is_empty());
    }

    #[test]
    fn code_validation() {
        let ok = "0123456789abcdef0123456789abcdef";
        assert_eq!(validate_code(&format!("  {ok} "), None), Ok(ok.to_string()));
        assert!(validate_code("   ", None).is_err());
        assert!(validate_code("kısa", None).is_err());
        assert!(validate_code("0123456789abcdef 0123456789", None).is_err());
        assert!(validate_code(&"x".repeat(200), None).is_err());
        assert_eq!(validate_code(ok, Some(ok)), Err("Bu senin kendi kodun."));
    }

    #[test]
    fn toasts_expire_after_ttl() {
        let t0 = Instant::now();
        let mk = |id, age: u64| Toast {
            id,
            kind: ToastKind::Request { from: PeerInfo { id: PeerId("x".into()), name: "X".into() } },
            created: t0 - Duration::from_secs(age),
        };
        let mut toasts = vec![mk(1, 20), mk(2, 14), mk(3, 0)];
        prune_toasts(&mut toasts, t0);
        assert_eq!(toasts.iter().map(|t| t.id).collect::<Vec<_>>(), [2, 3]);
    }

    #[test]
    fn toast_stack_is_bounded_and_deduplicated() {
        let mut s = State::default();
        let now = Instant::now();
        let p = |i: usize| PeerInfo { id: PeerId(format!("p{i}")), name: format!("P{i}") };
        for i in 0..6 {
            s.push_toast(ToastKind::Request { from: p(i) }, now);
        }
        assert_eq!(s.toasts.len(), MAX_TOASTS);
        s.push_toast(ToastKind::Request { from: p(5) }, now);
        assert_eq!(s.toasts.len(), MAX_TOASTS);
    }

    #[test]
    fn echoed_message_replaces_placeholder() {
        let with = PeerId("a".into());
        let dm = |text: &str, delivered, ts| DirectMessage {
            with: with.clone(),
            outgoing: true,
            text: text.into(),
            timestamp_ms: ts,
            delivered,
        };
        let mut convo = vec![dm("selam", false, 1)];
        merge_dm(&mut convo, dm("selam", true, 5));
        assert_eq!(convo.len(), 1);
        assert!(convo[0].delivered && convo[0].timestamp_ms == 5);
        merge_dm(&mut convo, dm("selam", true, 5)); // duplicate echo
        assert_eq!(convo.len(), 1);
    }

    #[test]
    fn request_error_is_routed_to_the_form() {
        let mut s = State::default();
        let now = Instant::now();
        assert!(!s.take_error("x", now));
        s.request_sent_at = Some(now);
        assert!(s.take_error("Geçersiz kod", now));
        assert_eq!(s.feedback, Some((false, "Geçersiz kod".into())));
        assert!(!s.take_error("again", now));
    }

    #[test]
    fn name_is_trimmed_and_capped() {
        assert_eq!(clean_name("  Ada  "), "Ada");
        assert_eq!(clean_name(&"a".repeat(40)).chars().count(), NAME_MAX);
        assert_eq!(clean_name("   "), "");
    }
}
