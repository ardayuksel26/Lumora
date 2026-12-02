//! Application state, messages, update, view and the network subscription.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::stream::{self, Stream};
use iced::widget::image::Handle as ImageHandle;
use iced::widget::{Space, button, column, container, image, mouse_area, opaque, row, stack, text};
use iced::{Element, Event, Length, Point, Size, Subscription, Task, alignment, keyboard, window};
use lumora_proto::{NetCommand, NetEvent, PeerId, PeerInfo};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

use crate::media::{self, Media};
use crate::components::{call as call_ui, social};
use crate::call::{self, CallState};
use crate::icons::{Icon, icon};
use crate::screens::{friends, home, room};
use crate::video::{self, FrameSink};
use crate::{brand, native, net, settings, theme, update};

/// The event receiver can be consumed only once; `boot` parks it here and the
/// subscription stream takes it out on its first (and only) run.
static EVENTS: Mutex<Option<UnboundedReceiver<NetEvent>>> = Mutex::new(None);

/// A daemon, not a plain application: besides the main window the streamer
/// gets a second, always-on-top HUD window while sharing. The main window
/// still ends the app when closed (see `Message::WindowClosed`).
pub fn run() -> iced::Result {
    iced::daemon(App::boot, App::update, App::view)
        .title(App::title)
        .subscription(App::subscription)
        .theme(|_: &App, _: window::Id| theme::app_theme())
        // Transparent clear color: the HUD window is see-through; the main
        // window paints its own opaque background.
        .style(|_: &App, _| iced::theme::Style { background_color: iced::Color::TRANSPARENT, text_color: theme::TEXT })
        .font(theme::FONT_BYTES)
        .default_font(theme::FONT)
        .run()
}

#[derive(Debug, Clone)]
pub enum Message {
    Net(NetEvent),
    Home(home::Message),
    Room(room::Message),
    Friends(friends::Message),
    /// Direct-call modal / banner buttons.
    Call(call::Msg),
    /// 1 s clock while a call is ringing (timeouts, animation).
    CallTick,
    /// A new video frame is waiting in the sink; only forces a redraw.
    Frame,
    /// MOCK-ONLY: polls the mock media backend for fake network events.
    MockTick,
    /// A window changed size (logical pixels).
    Resized(window::Id, Size),
    WindowClosed(window::Id),
    /// Close requested (Alt+F4) on a window that does not exit on its own (the camera panel).
    CloseRequested(window::Id),
    Noop,
    /// Time for the periodic GitHub Releases recheck.
    UpdateTick,
    /// A check finished. `manual`: started from the profile panel (reports its result there);
    /// the periodic background check stays silent unless it found an update.
    UpdateChecked { manual: bool, result: Result<Option<update::Update>, String> },
    UpdateClicked,
    UpdateDismissed,
    /// Installer downloaded and launched (or failed to).
    UpdateInstallResult(Result<(), String>),
    /// Profile-photo camera modal (opened from the friends screen's profile editor).
    AvatarCam(AvatarCamMsg),
    /// The gallery file picker + processing finished (`None`: cancelled or failed).
    GalleryPicked(Option<::image::RgbaImage>),
}

/// Profile-photo camera modal messages.
#[derive(Debug, Clone)]
pub enum AvatarCamMsg {
    /// Refresh the live preview from the latest frame.
    Tick,
    /// "Çek": capture + process the current frame, then close.
    Capture,
    /// Close/"İptal": tear down the session without sending anything.
    Cancel,
}

/// Live state of the one-shot profile-photo camera modal. Dropping it (closing the modal,
/// whichever way) stops the capture session — no lingering webcam light.
struct AvatarCamState {
    cam: media::avatar::AvatarCamera,
    preview: Option<ImageHandle>,
}

impl AvatarCamState {
    fn new(cam: media::avatar::AvatarCamera) -> Self {
        Self { cam, preview: None }
    }

    fn refresh_preview(&mut self) {
        if let Some((w, h, rgba)) = self.cam.latest_rgba() {
            self.preview = Some(ImageHandle::from_rgba(w, h, rgba));
        }
    }
}

/// Self-update banner state (see `update.rs`).
#[derive(Debug, Default)]
enum UpdateState {
    #[default]
    Idle,
    Available(update::Update),
    Installing,
    Failed(String),
}

/// Outcome of the last check started from the profile panel.
#[derive(Debug, Default, Clone, Copy)]
enum ManualCheck {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Failed,
}

struct App {
    commands: UnboundedSender<NetCommand>,
    media: Media,
    sink: FrameSink,
    /// Set once the network layer reports `Ready`.
    me: Option<PeerInfo>,
    home: home::State,
    friends: friends::State,
    /// MOCK-ONLY: fake profile / friends / DM backend (replaces the friend commands to `net`).
    #[cfg(feature = "mock-media")]
    mock_friends: crate::screens::mock_friends::MockFriends,
    /// DEV-ONLY: `LUMORA_DEBUG_FRIENDS=pending|all|add|dm|profile|hover` for screenshots.
    debug_friends: Option<String>,
    debug_friends_ticks: u32,
    room: Option<room::State>,
    /// Direct friend calls (ringing in / out).
    calls: CallState,
    /// A call was abandoned while its room was still being created: drop that room (and only
    /// that one) once it exists.
    room_drop: call::AbandonedRoom,
    /// The user did something in the current room that makes it worth keeping even if the call
    /// that created it ends (screen share, camera, room code copied / shared).
    room_used: bool,
    /// The main window; closing it exits the app.
    main: window::Id,
    main_size: Size,
    /// The streamer HUD window, open while sharing.
    hud: Option<window::Id>,
    /// The user closed the HUD (Alt+F4): do not reopen it for this share.
    hud_dismissed: bool,
    /// The floating camera panel window and the number of cameras it was sized for.
    cams_win: Option<(window::Id, usize)>,
    /// Display name used for the pending / current room.
    display_name: String,
    /// DEV-ONLY: `LUMORA_DEBUG_AUTOPLAY=picker|watch` drives the UI for screenshots.
    autoplay: Option<String>,
    autoplay_ticks: u32,
    update: UpdateState,
    manual_check: ManualCheck,
    /// Open profile-photo camera modal, if any (owns the live camera session).
    avatar_cam: Option<AvatarCamState>,
}

/// Peer id of the mock fake streamer (see `media/mock.rs`).
const DEBUG_PEER: &str = "mock-deniz";

impl App {
    fn boot() -> (Self, Task<Message>) {
        // LUMORA_EPHEMERAL=1 uses a throwaway identity, so several instances
        // can run on one machine for testing.
        let handle = if std::env::var_os("LUMORA_EPHEMERAL").is_some() {
            net::start_ephemeral()
        } else {
            net::start()
        };
        *EVENTS.lock().expect("events lock") = Some(handle.events);
        let sink = FrameSink::new();
        let mut media = Media::new(handle.commands.clone(), sink.clone(), handle.video, handle.audio);
        media.attach_input(handle.input);
        media.set_audio_settings(settings::load().audio);
        let (main, open) = window::open(window::Settings {
            size: Size::new(1280.0, 760.0),
            min_size: Some(Size::new(900.0, 560.0)),
            position: window::Position::Centered,
            icon: brand::window_icon(),
            ..Default::default()
        });
        let app = Self {
            media,
            sink,
            commands: handle.commands,
            me: None,
            home: home::State::default(),
            friends: friends::State::default(),
            #[cfg(feature = "mock-media")]
            mock_friends: crate::screens::mock_friends::MockFriends::new(),
            debug_friends: std::env::var("LUMORA_DEBUG_FRIENDS").ok(),
            debug_friends_ticks: 0,
            room: None,
            calls: CallState::default(),
            room_drop: call::AbandonedRoom::default(),
            room_used: false,
            main,
            main_size: Size::new(1280.0, 760.0),
            hud: None,
            hud_dismissed: false,
            cams_win: None,
            display_name: String::new(),
            autoplay: std::env::var("LUMORA_DEBUG_AUTOPLAY").ok(),
            autoplay_ticks: 0,
            update: UpdateState::default(),
            manual_check: ManualCheck::default(),
            avatar_cam: None,
        };
        let opened = open.then(|id| window::size(id).map(move |size| Message::Resized(id, size)));
        let update_check = background_update_check();
        (app, Task::batch([opened, update_check]))
    }

    fn title(&self, id: window::Id) -> String {
        if Some(id) == self.hud {
            native::HUD_TITLE.to_string()
        } else if self.cams_win.is_some_and(|(c, _)| c == id) {
            native::CAMS_TITLE.to_string()
        } else {
            "Lumora".to_string()
        }
    }

    /// Wraps [`App::update_inner`]: afterwards the HUD window follows the share state.
    fn update(&mut self, message: Message) -> Task<Message> {
        let task = self.update_inner(message);
        let hud = self.sync_hud();
        let cams = self.sync_cams();
        self.flush_outbox();
        self.friends.call_active = self.calls.outgoing.is_some();
        Task::batch([task, hud, cams])
    }

    /// Opens the HUD while I share (on the shared monitor) and closes it afterwards.
    fn sync_hud(&mut self) -> Task<Message> {
        let target = self.room.as_ref().and_then(|r| r.hud_target());
        match (target, self.hud) {
            (Some(target), None) if !self.hud_dismissed => {
                let mon = native::monitor_of(target);
                let size = native::hud_size(mon);
                let position = match mon {
                    Some(m) => {
                        let (x, y) = native::hud_position(m, size);
                        window::Position::Specific(Point::new(x as f32 / m.scale, y as f32 / m.scale))
                    }
                    None => window::Position::Centered,
                };
                let (id, open) = window::open(window::Settings {
                    size: Size::new(size.0, size.1),
                    position,
                    decorations: false,
                    transparent: true,
                    resizable: false,
                    minimizable: false,
                    level: window::Level::AlwaysOnTop,
                    exit_on_close_request: false,
                    ..Default::default()
                });
                self.hud = Some(id);
                // Once the window exists: hide it from screen capture and pin it exactly.
                open.then(move |id| window::run(id, move |w| native::setup_hud(w, mon, size))).map(|_| Message::Noop)
            }
            (None, Some(id)) => {
                self.hud = None;
                self.hud_dismissed = false;
                window::close(id)
            }
            (None, None) => {
                self.hud_dismissed = false;
                Task::none()
            }
            _ => Task::none(),
        }
    }

    /// Opens the camera panel (right edge of the shared monitor) while I share and at least one
    /// camera is on, keeps its height in step with the camera count, closes it otherwise.
    fn sync_cams(&mut self) -> Task<Message> {
        let want = self.room.as_ref().and_then(|r| r.cams_panel());
        match (want, self.cams_win) {
            (Some((target, n)), None) => {
                let mon = native::monitor_of(target);
                let size = native::cams_size(n, mon);
                let position = match mon {
                    Some(m) => {
                        let (x, y) = native::cams_position(m, size);
                        window::Position::Specific(Point::new(x as f32 / m.scale, y as f32 / m.scale))
                    }
                    None => window::Position::Centered,
                };
                let (id, open) = window::open(window::Settings {
                    size: Size::new(size.0, size.1),
                    position,
                    decorations: false,
                    transparent: true,
                    resizable: false,
                    minimizable: false,
                    level: window::Level::AlwaysOnTop,
                    exit_on_close_request: false,
                    ..Default::default()
                });
                self.cams_win = Some((id, n));
                open.then(move |id| window::run(id, move |w| native::setup_cams(w, mon, size))).map(|_| Message::Noop)
            }
            (Some((target, n)), Some((id, old))) if n != old => {
                self.cams_win = Some((id, n));
                let mon = native::monitor_of(target);
                let size = native::cams_size(n, mon);
                let resize = window::resize(id, Size::new(size.0, size.1));
                match mon {
                    Some(m) => {
                        let (x, y) = native::cams_position(m, size);
                        Task::batch([resize, window::move_to(id, Point::new(x as f32 / m.scale, y as f32 / m.scale))])
                    }
                    None => resize,
                }
            }
            (None, Some((id, _))) => {
                self.cams_win = None;
                window::close(id)
            }
            _ => Task::none(),
        }
    }

    /// Sends commands the room queued while handling network events.
    fn flush_outbox(&mut self) {
        let Some(room) = self.room.as_mut() else { return };
        for cmd in room.take_outbox() {
            #[cfg(feature = "mock-media")]
            self.media.mock_access_command(&cmd);
            #[cfg(not(feature = "mock-media"))]
            let _ = self.commands.send(cmd);
        }
    }

    fn update_inner(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Noop => Task::none(),
            Message::Resized(id, size) => {
                if id == self.main {
                    self.main_size = size;
                    if let Some(room) = &mut self.room {
                        room.set_window_width(size.width);
                    }
                }
                Task::none()
            }
            Message::WindowClosed(id) => {
                if id == self.main {
                    return iced::exit();
                }
                if Some(id) == self.hud {
                    self.hud = None;
                    self.hud_dismissed = true;
                }
                if self.cams_win.is_some_and(|(c, _)| c == id) {
                    self.cams_win = None;
                    if let Some(room) = &mut self.room {
                        room.hide_cam_panel();
                    }
                }
                Task::none()
            }
            Message::CloseRequested(id) => {
                if self.cams_win.is_some_and(|(c, _)| c == id) {
                    self.cams_win = None;
                    if let Some(room) = &mut self.room {
                        room.hide_cam_panel();
                    }
                    return window::close(id);
                }
                Task::none()
            }
            Message::Room(room::Message::HudDrag) => match self.hud {
                Some(id) => window::drag(id),
                None => Task::none(),
            },
            Message::Home(msg) => {
                match self.home.update(msg) {
                    Some(home::Action::Create { display_name }) => {
                        self.display_name = display_name.clone();
                        let _ = self.commands.send(NetCommand::CreateRoom { display_name });
                    }
                    Some(home::Action::Join { ticket, display_name }) => {
                        self.display_name = display_name.clone();
                        self.room_drop.join_sent();
                        let _ = self.commands.send(NetCommand::JoinRoom { ticket, display_name });
                    }
                    None => {}
                }
                Task::none()
            }
            Message::Friends(friends::Message::Home(msg)) => self.update(Message::Home(msg)),
            Message::Friends(msg) => {
                let (task, actions) = self.friends.update(msg, self.me.as_ref());
                let extra = self.run_friend_actions(actions);
                self.home.name = self.friends.profile_name().to_string();
                Task::batch([task.map(Message::Friends), extra])
            }
            Message::Room(room::Message::InviteFriends) => {
                self.room_used = true; // the room code goes to friends
                let _ = self.friends.update(friends::Message::OpenInvite, self.me.as_ref());
                Task::none()
            }
            Message::Room(msg) => match &mut self.room {
                Some(room) => {
                    if matches!(
                        msg,
                        room::Message::Copy
                            | room::Message::ShareClicked
                            | room::Message::PickerStart
                            | room::Message::Party(room::PartyMsg::ToggleCamera)
                    ) {
                        self.room_used = true;
                    }
                    room.update(msg, &self.commands, &mut self.media).map(Message::Room)
                }
                None => Task::none(),
            },
            Message::Net(event) => {
                // MOCK-ONLY: the fake friends backend owns these; ignore what the real net says.
                #[cfg(feature = "mock-media")]
                if is_friend_event(&event) {
                    return Task::none();
                }
                self.on_net_event(event)
            }
            Message::Call(msg) => self.on_call_msg(msg),
            Message::CallTick => self.on_call_tick(),
            Message::Frame => Task::none(),
            Message::MockTick => self.mock_tick(),
            Message::UpdateTick => match self.update {
                UpdateState::Idle => background_update_check(),
                _ => Task::none(),
            },
            Message::UpdateChecked { manual, result } => {
                if manual {
                    self.manual_check = match &result {
                        Ok(None) => ManualCheck::UpToDate,
                        Ok(Some(_)) => ManualCheck::Idle,
                        Err(_) => ManualCheck::Failed,
                    };
                }
                if let Err(e) = &result {
                    tracing::warn!(manual, "update check failed: {e}");
                }
                // A check running late (e.g. the periodic recheck) must not interrupt an
                // install already under way.
                if let Ok(Some(u)) = result
                    && !matches!(self.update, UpdateState::Installing)
                {
                    self.update = UpdateState::Available(u);
                }
                Task::none()
            }
            Message::UpdateClicked => {
                let UpdateState::Available(u) = std::mem::take(&mut self.update) else { return Task::none() };
                self.update = UpdateState::Installing;
                Task::perform(update::install(u), Message::UpdateInstallResult)
            }
            Message::UpdateDismissed => {
                self.update = UpdateState::Idle;
                Task::none()
            }
            Message::UpdateInstallResult(Ok(())) => iced::exit(),
            Message::UpdateInstallResult(Err(e)) => {
                tracing::warn!("update install failed: {e}");
                self.manual_check = ManualCheck::Idle;
                self.update = UpdateState::Failed(e);
                Task::none()
            }
            Message::AvatarCam(AvatarCamMsg::Tick) => {
                if let Some(cam) = &mut self.avatar_cam {
                    cam.refresh_preview();
                }
                Task::none()
            }
            Message::AvatarCam(AvatarCamMsg::Cancel) => {
                // Dropping `AvatarCamState` drops the `CameraSession`: capture thread
                // joined, device released, no lingering webcam light.
                self.avatar_cam = None;
                Task::none()
            }
            Message::AvatarCam(AvatarCamMsg::Capture) => {
                let data = self.avatar_cam.as_ref().and_then(|c| c.cam.capture());
                self.avatar_cam = None;
                self.apply_avatar_result(data)
            }
            Message::GalleryPicked(data) => self.apply_avatar_result(data),
        }
    }

    /// Hands a source photo (from the camera modal or the gallery picker) to the friends
    /// screen, which opens its crop editor on it.
    fn apply_avatar_result(&mut self, src: Option<::image::RgbaImage>) -> Task<Message> {
        let (task, actions) = self.friends.update(friends::Message::AvatarPicked(src.map(Arc::new)), self.me.as_ref());
        let extra = self.run_friend_actions(actions);
        Task::batch([task.map(Message::Friends), extra])
    }

    /// MOCK-ONLY: feeds fake network events (and DEV-ONLY autoplay steps) into the UI.
    /// Tells the room which peers are friends (labels on full-control requests).
    fn sync_room_friends(&mut self) {
        if let Some(room) = self.room.as_mut() {
            let ids = self
                .friends
                .friends
                .iter()
                .filter(|f| f.status == lumora_proto::FriendStatus::Friend)
                .map(|f| f.id.clone())
                .collect();
            room.set_friend_ids(ids);
        }
    }

    fn mock_tick(&mut self) -> Task<Message> {
        let mut tasks = Vec::new();
        #[cfg(feature = "mock-media")]
        for event in self.mock_friends.poll(Instant::now()) {
            tasks.push(self.on_net_event(event));
        }
        if let Some(mode) = self.debug_friends.clone() {
            self.debug_friends_ticks += 1;
            if self.debug_friends_ticks == 6 {
                let (task, actions) = self.friends.debug_apply(&mode);
                tasks.push(task.map(Message::Friends));
                tasks.push(self.run_friend_actions(actions));
            }
        }
        for event in self.media.poll_events(self.room.is_some()) {
            tasks.push(self.on_net_event(event));
        }
        if let (Some(mode), Some(room)) = (self.autoplay.as_deref(), self.room.as_mut()) {
            self.autoplay_ticks += 1;
            // Chat layout screenshots: `hidechat`, `narrow`, `wide` (alone or with `watch`).
            if self.autoplay_ticks == 4 {
                if mode.contains("hidechat") {
                    room.debug_chat(false);
                    room.debug_chat_messages(3);
                }
                if mode.contains("narrow") {
                    room.debug_chat_width(270.0);
                }
                if mode.contains("wide") {
                    room.debug_chat_width(560.0);
                }
                if mode.contains("chatmsgs") {
                    room.debug_chat_messages(4);
                }
            }
            if mode.starts_with("stream") && self.autoplay_ticks == 4 {
                room.debug_start_share(&mut self.media);
            }
            // Streamer screenshots: `stream+grant` allows the first request, `grant2` both.
            if mode.contains("grant") && (self.autoplay_ticks == 16 || (self.autoplay_ticks == 18 && mode.contains("grant2"))) {
                tasks.push(Task::done(Message::Room(room::Message::Party(room::PartyMsg::RespondCurrent(true)))));
            }
            match mode {
                "picker" if self.autoplay_ticks == 4 => tasks.push(room.debug_open_picker().map(Message::Room)),
                "voice" if self.autoplay_ticks == 8 => tasks.push(room.debug_open_settings().map(Message::Room)),
                "popover" if self.autoplay_ticks == 8 => room.debug_open_popover(PeerId(DEBUG_PEER.into())),
                "invite" if self.autoplay_ticks == 8 => {
                    let _ = self.friends.update(friends::Message::OpenInvite, self.me.as_ref());
                }
                "muted" if self.autoplay_ticks == 4 => {
                    tasks.push(Task::done(Message::Room(room::Message::ToggleMute)));
                }
                "countdown" if self.autoplay_ticks == 14 => {
                    tasks.push(Task::done(Message::Room(room::Message::Party(room::PartyMsg::StartCountdown))));
                }
                "cams" if self.autoplay_ticks == 3 => {
                    tasks.push(Task::done(Message::Room(room::Message::Party(room::PartyMsg::ToggleCamera))));
                }
                m if m.starts_with("watch") => {
                    if room.is_watching() {
                        room.debug_hover(); // Watch resets hover; keep the controls visible
                    }
                    if let Some(peer) = room.first_streamer()
                        && !room.is_watching()
                        && self.autoplay_ticks < 400
                    {
                        self.autoplay_ticks = 400;
                        room.debug_show_stats();
                        tasks.push(Task::done(Message::Room(room::Message::Watch(peer))));
                    }
                    // Watch-party screenshots: `watch+ambient+countdown+camera+popup` etc.
                    let party = |msg| Task::done(Message::Room(room::Message::Party(msg)));
                    if self.autoplay_ticks == 403 && m.contains("ambient") {
                        tasks.push(party(room::PartyMsg::ToggleAmbient));
                    }
                    if self.autoplay_ticks == 405 && m.contains("countdown") {
                        tasks.push(party(room::PartyMsg::StartCountdown));
                    }
                    if self.autoplay_ticks == 403 && m.contains("camera") {
                        tasks.push(party(room::PartyMsg::ToggleCamera));
                    }
                    if self.autoplay_ticks == 403 && m.contains("popup") {
                        tasks.push(party(room::PartyMsg::ToggleReactions));
                    }
                    if self.autoplay_ticks == 403 && m.contains("req") {
                        room.debug_request_remote(&mut self.media);
                    }
                    if self.autoplay_ticks == 404 && m.contains("fs") {
                        tasks.push(room.debug_fullscreen().map(Message::Room));
                    }
                    if self.autoplay_ticks == 407 && m.contains("fschat") {
                        room.debug_chat_messages(3);
                        room.debug_fs_chat();
                    }
                }
                _ => {}
            }
        }
        Task::batch(tasks)
    }

    /// Sends a friends-related command (MOCK-ONLY: to the fake backend instead of `net`).
    fn send_friend_command(&mut self, cmd: NetCommand) {
        #[cfg(feature = "mock-media")]
        self.mock_friends.handle(cmd);
        #[cfg(not(feature = "mock-media"))]
        let _ = self.commands.send(cmd);
    }

    fn run_friend_actions(&mut self, actions: Vec<friends::Action>) -> Task<Message> {
        let mut tasks = Vec::new();
        for action in actions {
            match action {
                friends::Action::Command(cmd) => self.send_friend_command(cmd),
                friends::Action::JoinRoom { ticket } => tasks.push(self.join_ticket(ticket)),
                friends::Action::Call { to } => tasks.push(self.start_call(to)),
                friends::Action::OpenCameraModal => match media::avatar::AvatarCamera::start() {
                    Ok(cam) => self.avatar_cam = Some(AvatarCamState::new(cam)),
                    Err(e) => self.friends.notice(format!("Kamera açılamadı: {e}"), Instant::now()),
                },
                friends::Action::OpenGalleryPicker => {
                    tasks.push(Task::perform(media::avatar::pick_from_gallery(), Message::GalleryPicked));
                }
                friends::Action::CheckForUpdates => {
                    self.manual_check = ManualCheck::Checking;
                    tasks.push(Task::perform(update::check(), |result| Message::UpdateChecked { manual: true, result }));
                }
                friends::Action::InstallUpdate => tasks.push(Task::done(Message::UpdateClicked)),
            }
        }
        Task::batch(tasks)
    }

    /// Joins `ticket`; accepting while in a room first leaves that room.
    fn join_ticket(&mut self, ticket: String) -> Task<Message> {
        let mut task = Task::none();
        if let Some(mut room) = self.room.take() {
            task = room.teardown(&mut self.media).map(Message::Room);
            let _ = self.commands.send(NetCommand::LeaveRoom);
        }
        self.display_name = self.friends.profile_name().to_string();
        self.home.busy = true;
        self.room_drop.join_sent();
        let display_name = self.display_name.clone();
        let _ = self.commands.send(NetCommand::JoinRoom { ticket, display_name });
        task
    }

    // --- direct calls ("Ara") --------------------------------------------------
    // Sequencing lives here, not in the net layer: the app creates the room, remembers the
    // pending call (`calls`), and sends `CallFriend` once `RoomJoined` arrives.

    fn start_call(&mut self, to: PeerId) -> Task<Message> {
        let Some(f) = self.friends.friends.iter().find(|f| f.id == to && f.status == lumora_proto::FriendStatus::Friend) else {
            return Task::none();
        };
        if !f.online {
            self.friends.notice("Arkadaşın çevrimdışı", Instant::now());
            return Task::none();
        }
        let info = PeerInfo { id: f.id.clone(), name: f.name.clone() };
        let in_room = self.room.is_some();
        if !self.calls.begin(info, !in_room, Instant::now()) {
            return Task::none();
        }
        if in_room {
            self.send_friend_command(NetCommand::CallFriend { to });
        } else {
            self.display_name = self.friends.profile_name().to_string();
            self.home.busy = true;
            let display_name = self.display_name.clone();
            let _ = self.commands.send(NetCommand::CreateRoom { display_name });
        }
        Task::none()
    }

    fn on_call_msg(&mut self, msg: call::Msg) -> Task<Message> {
        match msg {
            call::Msg::Cancel => match self.calls.cancel() {
                Some(f) => self.finish_call(f),
                None => Task::none(),
            },
            call::Msg::Decline => {
                if let Some(i) = self.calls.decline_incoming(Instant::now()) {
                    self.send_friend_command(NetCommand::DeclineCall { from: i.from.id, call_id: i.call_id, busy: false });
                }
                Task::none()
            }
            call::Msg::Accept => {
                let Some(i) = self.calls.take_incoming() else { return Task::none() };
                // Whatever we were ringing is over once we move to the caller's room (CancelCall is
                // sent when the id is known; a late `OutgoingCall` is cancelled on arrival).
                let mut tasks = Vec::new();
                if self.calls.awaiting_room() {
                    // Our CreateRoom is still in flight: its room is superseded by the join below.
                    self.room_drop.abandon(Instant::now());
                }
                if let Some(mut f) = self.calls.cancel() {
                    f.created_room = false;
                    tasks.push(self.finish_call(f));
                }
                tasks.push(self.join_ticket(i.ticket));
                Task::batch(tasks)
            }
        }
    }

    fn on_call_tick(&mut self) -> Task<Message> {
        let r = self.calls.tick(Instant::now());
        match r.finished {
            Some(f) => self.finish_call(f),
            None => Task::none(),
        }
    }

    /// An outgoing call ended without the friend joining: tell them, inform us, tidy the room.
    fn finish_call(&mut self, f: call::Finish) -> Task<Message> {
        if f.send_cancel
            && let Some(call_id) = f.call_id
        {
            self.send_friend_command(NetCommand::CancelCall { to: f.to.id.clone(), call_id });
        }
        let now = Instant::now();
        match f.reason {
            call::Reason::Declined { busy: false } => self.friends.notice(format!("{} aramayı reddetti", f.to.name), now),
            call::Reason::Declined { busy: true } => self.friends.notice(format!("{} meşgul", f.to.name), now),
            call::Reason::TimedOut => self.friends.notice(format!("{} cevap vermedi", f.to.name), now),
            call::Reason::Failed | call::Reason::Cancelled => {}
        }
        // The room only existed for this call, nobody joined and the user did not start using it
        // (share / camera / room code): go back.
        if f.created_room {
            match self.room.as_ref() {
                Some(room) if call::may_auto_leave(room.peers.is_empty(), self.room_used) => {
                    if let Some(mut room) = self.room.take() {
                        let _ = self.commands.send(NetCommand::LeaveRoom);
                        return room.teardown(&mut self.media).map(Message::Room);
                    }
                }
                None if f.reason != call::Reason::Failed => {
                    // Still being created: drop exactly that room when it arrives. (A failed
                    // creation has nothing coming, so no claim is made.)
                    self.room_drop.abandon(now);
                    self.home.busy = false;
                }
                _ => {}
            }
        }
        Task::none()
    }

    fn on_call_event(&mut self, event: NetEvent) -> Task<Message> {
        let now = Instant::now();
        match event {
            NetEvent::OutgoingCall { to, call_id } => {
                if let call::OutgoingAck::CancelNow(id) = self.calls.outgoing_call(&to, call_id, now) {
                    self.send_friend_command(NetCommand::CancelCall { to, call_id: id });
                }
                Task::none()
            }
            NetEvent::IncomingCall { from, call_id, ticket } => {
                match self.calls.incoming(from.clone(), call_id, ticket, now) {
                    call::IncomingVerdict::Ring => {}
                    call::IncomingVerdict::Busy => {
                        self.send_friend_command(NetCommand::DeclineCall { from: from.id, call_id, busy: true });
                    }
                    // Declined moments ago: decline again without bothering the user.
                    call::IncomingVerdict::Suppressed => {
                        self.send_friend_command(NetCommand::DeclineCall { from: from.id, call_id, busy: false });
                    }
                }
                Task::none()
            }
            NetEvent::CallCancelled { from, call_id } => {
                self.calls.cancelled(&from, call_id);
                Task::none()
            }
            NetEvent::CallFailed { to, reason } => match self.calls.call_failed(&to) {
                Some(f) => {
                    self.friends.notice(reason, now);
                    self.finish_call(f)
                }
                None => Task::none(),
            },
            NetEvent::CallDeclined { by, call_id, busy } => match self.calls.declined(&by.id, call_id, busy) {
                Some(f) => self.finish_call(f),
                None => Task::none(),
            },
            _ => Task::none(),
        }
    }

    fn on_net_event(&mut self, event: NetEvent) -> Task<Message> {
        if let NetEvent::PeerJoined(p) = &event {
            // The friend we rang came in: the call is answered (banner disappears).
            self.calls.peer_joined(&p.id);
        }
        match event {
            NetEvent::OutgoingCall { .. }
            | NetEvent::IncomingCall { .. }
            | NetEvent::CallCancelled { .. }
            | NetEvent::CallFailed { .. }
            | NetEvent::CallDeclined { .. } => self.on_call_event(event),
            // Our own CreateRoom failed. The node reports it as this exact generic error (it has
            // no call-specific event), and the only room command we have in flight while the call
            // is `AwaitingRoom` is that CreateRoom; any other error is not a call failure.
            NetEvent::Error(e) if e == ERR_CREATE_ROOM && (self.calls.awaiting_room() || self.room_drop.is_pending()) => {
                self.home.busy = false;
                self.room_drop.clear();
                match self.calls.room_failed() {
                    Some(f) => {
                        self.friends.notice(e, Instant::now());
                        self.finish_call(f)
                    }
                    // The call was abandoned already: nothing to tell anybody.
                    None => Task::none(),
                }
            }
            NetEvent::Profile { .. }
            | NetEvent::FriendsUpdated(_)
            | NetEvent::FriendRequest { .. }
            | NetEvent::DirectMessage(_)
            | NetEvent::Conversation { .. }
            | NetEvent::RoomInvite { .. } => {
                let task = self.friends.on_event(event, Instant::now()).map(Message::Friends);
                self.home.name = self.friends.profile_name().to_string();
                self.sync_room_friends();
                task
            }
            NetEvent::Ready { me } => {
                self.me = Some(me);
                self.friends.on_ready();
                if self.autoplay.is_some() && self.room.is_none() {
                    // DEV-ONLY: skip the home screen.
                    self.display_name = "Test".into();
                    let _ = self.commands.send(NetCommand::CreateRoom { display_name: "Test".into() });
                }
                Task::none()
            }
            NetEvent::RoomJoined { ticket, is_host, peers } => {
                // The room of a call that was abandoned meanwhile (only a host room qualifies).
                match self.room_drop.on_room_joined(is_host, Instant::now()) {
                    Some(call::DropAction::Leave) => {
                        self.home.busy = false;
                        let _ = self.commands.send(NetCommand::LeaveRoom);
                        return Task::none();
                    }
                    Some(call::DropAction::Skip) => return Task::none(),
                    None => {}
                }
                self.room_used = false;
                let mut me = self.me.clone().unwrap_or_else(|| PeerInfo {
                    id: lumora_proto::PeerId("me".into()),
                    name: String::new(),
                });
                me.name = self.display_name.clone();
                self.home.busy = false;
                self.home.error = None;
                let mut room = room::State::new(ticket, is_host, me, peers, self.sink.clone(), settings::load());
                room.set_main_window(self.main, self.main_size.width);
                room.apply_saved(&mut self.media);
                self.room = Some(room);
                self.sync_room_friends();
                // Room created for a call: now ring the friend.
                if let Some(to) = self.calls.room_joined(Instant::now()) {
                    self.send_friend_command(NetCommand::CallFriend { to });
                }
                Task::none()
            }
            NetEvent::RoomLeft { reason } => {
                if let Some(f) = self.calls.room_left() {
                    let _ = self.finish_call(f);
                }
                self.friends.invite_open = false;
                self.home.busy = false;
                self.home.error = reason;
                match self.room.take() {
                    Some(mut room) => room.teardown(&mut self.media).map(Message::Room),
                    None => Task::none(),
                }
            }
            NetEvent::Error(e) if self.room.is_none() => {
                if !self.friends.take_error(&e, Instant::now()) {
                    self.home.busy = false;
                    self.home.error = Some(e);
                }
                Task::none()
            }
            other => match &mut self.room {
                Some(room) => room.on_event(other, &mut self.media).map(Message::Room),
                None => Task::none(),
            },
        }
    }

    fn view(&self, id: window::Id) -> Element<'_, Message> {
        if Some(id) == self.hud {
            return match &self.room {
                Some(room) => room.hud_view().map(Message::Room),
                None => Space::new().into(),
            };
        }
        if self.cams_win.is_some_and(|(c, _)| c == id) {
            return match &self.room {
                Some(room) => room.cams_view().map(Message::Room),
                None => Space::new().into(),
            };
        }
        let main = self.main_view();
        container(main).width(iced::Length::Fill).height(iced::Length::Fill).style(theme::root).into()
    }

    fn main_view(&self) -> Element<'_, Message> {
        let base: Element<'_, Message> = match &self.room {
            Some(room) => room.view().map(Message::Room),
            None => self.friends.view(&self.home, self.me.as_ref(), self.update_status()).map(Message::Friends),
        };
        // Friends overlays: invite modal (room only) and notifications (any screen).
        let modal = (self.room.is_some() && self.friends.invite_open)
            .then(|| social::invite_modal(&self.friends).map(Message::Friends));
        let toasts = social::toast_overlay(&self.friends).map(|t| t.map(Message::Friends));
        // Direct calls: banner while we ring, modal while someone rings us.
        let banner = call_ui::outgoing_banner(&self.calls).map(|b| b.map(Message::Call));
        let incoming = call_ui::incoming_modal(&self.calls, self.room.is_some()).map(|m| m.map(Message::Call));
        let update = self.update_banner();
        let avatar_cam = self.avatar_cam.as_ref().map(avatar_camera_modal);
        if modal.is_none() && toasts.is_none() && banner.is_none() && incoming.is_none() && update.is_none() && avatar_cam.is_none() {
            return base;
        }
        stack(std::iter::once(base).chain(modal).chain(banner).chain(toasts).chain(incoming).chain(update).chain(avatar_cam)).into()
    }

    /// What the profile panel shows about updates (banner state, else the last manual check).
    fn update_status(&self) -> friends::UpdateStatus {
        match (&self.update, self.manual_check) {
            (UpdateState::Installing, _) => friends::UpdateStatus::Installing,
            (UpdateState::Available(u), _) => friends::UpdateStatus::Available(u.version.clone()),
            (_, ManualCheck::Checking) => friends::UpdateStatus::Checking,
            (_, ManualCheck::UpToDate) => friends::UpdateStatus::UpToDate,
            (_, ManualCheck::Failed) => friends::UpdateStatus::CheckFailed,
            (UpdateState::Failed(_), ManualCheck::Idle) => friends::UpdateStatus::InstallFailed,
            (_, ManualCheck::Idle) => friends::UpdateStatus::Unchecked,
        }
    }

    /// "Yeni sürüm mevcut" pill at the top, mirroring `call_ui::outgoing_banner`'s look.
    fn update_banner(&self) -> Option<Element<'_, Message>> {
        let content: Element<'_, Message> = match &self.update {
            UpdateState::Idle => return None,
            UpdateState::Available(u) => row![
                icon(Icon::Download, 16.0, theme::TEXT),
                text(format!("Yeni sürüm mevcut: v{}", u.version)).size(14).font(theme::FONT_BOLD),
                button(text("Güncelle").size(13)).padding([6, 14]).on_press(Message::UpdateClicked).style(theme::primary_button),
                button(text("Daha sonra").size(13)).padding([6, 14]).on_press(Message::UpdateDismissed).style(theme::secondary_button),
            ]
            .spacing(12)
            .align_y(alignment::Vertical::Center)
            .into(),
            UpdateState::Installing => {
                text("Güncelleniyor, uygulama birazdan yeniden başlayacak…").size(14).font(theme::FONT_BOLD).into()
            }
            UpdateState::Failed(e) => row![
                text(format!("Güncelleme başarısız: {e}")).size(14).font(theme::FONT_BOLD),
                button(text("Kapat").size(13)).padding([6, 14]).on_press(Message::UpdateDismissed).style(theme::secondary_button),
            ]
            .spacing(12)
            .align_y(alignment::Vertical::Center)
            .into(),
        };
        let pill = container(content).padding([8, 14]).style(theme::toast_card);
        Some(
            container(pill)
                .width(iced::Length::Fill)
                .align_x(alignment::Horizontal::Center)
                .padding(iced::Padding::new(0.0).top(14))
                .into(),
        )
    }

    /// Period of the media/mock poll (see `mock_tick`).
    fn media_tick_period(&self) -> Duration {
        let steady = self.room.is_some()
            || cfg!(feature = "mock-media")
            || self.debug_friends.is_some()
            || self.autoplay.is_some();
        Duration::from_millis(if steady { 500 } else { 2000 })
    }

    fn subscription(&self) -> Subscription<Message> {
        let room = match &self.room {
            Some(room) => room.subscription().map(Message::Room),
            None => Subscription::none(),
        };
        let frames = match &self.room {
            Some(room) if room.is_watching() => video::frame_wakeups(&self.sink).map(|_| Message::Frame),
            _ => Subscription::none(),
        };
        let keys = if self.room.is_some() {
            iced::event::listen_with(|event, status, _| match event {
                // Every key goes through the room: in control mode to the streamer, otherwise
                // it becomes a room shortcut (see `room::RawInput`).
                Event::Keyboard(keyboard::Event::KeyPressed { key, physical_key, modifiers, text, .. }) => {
                    Some(Message::Room(room::Message::Party(room::PartyMsg::Raw(room::RawInput::Pressed {
                        key,
                        physical: physical_key,
                        modifiers,
                        text: text.map(|t| t.to_string()),
                        captured: status == iced::event::Status::Captured,
                    }))))
                }
                Event::Keyboard(keyboard::Event::KeyReleased { key, physical_key, .. }) => Some(Message::Room(
                    room::Message::Party(room::PartyMsg::Raw(room::RawInput::Released { key, physical: physical_key })),
                )),
                Event::Keyboard(keyboard::Event::ModifiersChanged(m)) => Some(Message::Room(room::Message::Party(
                    room::PartyMsg::Raw(room::RawInput::Modifiers(m)),
                ))),
                _ => None,
            })
        } else {
            Subscription::none()
        };
        // Media-layer events (real: errors / shared window closed; mock: fake peers).
        // Real build: media events (errors, shared window closed) only matter in a room, so
        // outside one this polls rarely. The mock backend, debug env vars and autoplay need
        // the steady 500 ms clock everywhere.
        let mock = iced::time::every(self.media_tick_period()).map(|_| Message::MockTick);
        let friends = self.friends.subscription().map(Message::Friends);
        let calls = if self.calls.is_active() {
            iced::time::every(Duration::from_secs(1)).map(|_| Message::CallTick)
        } else {
            Subscription::none()
        };
        let windows = Subscription::batch([
            window::resize_events().map(|(id, size)| Message::Resized(id, size)),
            window::close_events().map(Message::WindowClosed),
            window::close_requests().map(Message::CloseRequested),
        ]);
        // Re-checked periodically; once an update is found (or one is installing) there is
        // nothing more to look for until the app restarts.
        let update_recheck = iced::time::every(Duration::from_secs(3600)).map(|_| Message::UpdateTick);
        // Refreshes the camera modal's live preview (~15 fps is plenty for a still photo).
        let avatar_cam = if self.avatar_cam.is_some() {
            iced::time::every(Duration::from_millis(66)).map(|_| Message::AvatarCam(AvatarCamMsg::Tick))
        } else {
            Subscription::none()
        };
        Subscription::batch([
            Subscription::run(net_events),
            room,
            frames,
            keys,
            mock,
            friends,
            calls,
            windows,
            update_recheck,
            avatar_cam,
        ])
    }
}

/// Periodic / startup check: silent unless it finds an update.
fn background_update_check() -> Task<Message> {
    Task::perform(update::check(), |result| Message::UpdateChecked { manual: false, result })
}

/// Modal with a live preview, "Çek" and "İptal", for taking a profile photo.
fn avatar_camera_modal(state: &AvatarCamState) -> Element<'_, Message> {
    let preview: Element<'_, Message> = match &state.preview {
        Some(h) => image(h.clone()).width(320).height(240).content_fit(iced::ContentFit::Cover).into(),
        None => container(text("Kamera açılıyor…").size(14).style(theme::muted))
            .center(Length::Fill)
            .width(320)
            .height(240)
            .into(),
    };
    let head = row![
        text("Profil fotoğrafı çek").size(16).font(theme::FONT_BOLD).width(Length::Fill),
        button(container(icon(Icon::X, 16.0, theme::TEXT_MUTED)).center(Length::Fill))
            .width(28)
            .height(28)
            .padding(0)
            .on_press(Message::AvatarCam(AvatarCamMsg::Cancel))
            .style(theme::icon_button(false)),
    ]
    .align_y(alignment::Vertical::Center);
    let actions = row![
        button(text("Çek").size(14).width(Length::Fill).align_x(alignment::Horizontal::Center))
            .width(Length::FillPortion(1))
            .padding([10, 20])
            .on_press_maybe(state.preview.is_some().then_some(Message::AvatarCam(AvatarCamMsg::Capture)))
            .style(theme::primary_button),
        button(text("İptal").size(14).width(Length::Fill).align_x(alignment::Horizontal::Center))
            .width(Length::FillPortion(1))
            .padding([10, 20])
            .on_press(Message::AvatarCam(AvatarCamMsg::Cancel))
            .style(theme::secondary_button),
    ]
    .spacing(8);
    let card = container(
        column![head, container(preview).clip(true).style(theme::video_bg), actions]
            .spacing(14),
    )
    .padding(22)
    .width(360)
    .style(theme::card);
    let backdrop = container(opaque(card)).center(Length::Fill).style(theme::scrim);
    opaque(mouse_area(backdrop).on_press(Message::AvatarCam(AvatarCamMsg::Cancel)))
}

/// MOCK-ONLY: profile / friends / DM / invite events.
#[cfg(feature = "mock-media")]
fn is_friend_event(event: &NetEvent) -> bool {
    matches!(
        event,
        NetEvent::Profile { .. }
            | NetEvent::FriendsUpdated(_)
            | NetEvent::FriendRequest { .. }
            | NetEvent::DirectMessage(_)
            | NetEvent::Conversation { .. }
            | NetEvent::RoomInvite { .. }
            | NetEvent::OutgoingCall { .. }
            | NetEvent::IncomingCall { .. }
            | NetEvent::CallCancelled { .. }
            | NetEvent::CallFailed { .. }
            | NetEvent::CallDeclined { .. }
    )
}

/// The node's (generic) error for a failed `CreateRoom` (see `node.rs`).
const ERR_CREATE_ROOM: &str = "Oda oluşturulamadı";

/// Stream of network events. Owns the receiver taken from [`EVENTS`].
fn net_events() -> impl Stream<Item = Message> {
    let rx = EVENTS.lock().ok().and_then(|mut slot| slot.take());
    stream::unfold(rx, |rx| async move {
        let mut rx = rx?;
        let event = rx.recv().await?;
        Some((Message::Net(event), Some(rx)))
    })
}

