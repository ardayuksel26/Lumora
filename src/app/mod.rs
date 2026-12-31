//! Application state, messages, update, view and the network subscription.

use std::sync::Mutex;
use std::time::Duration;

use futures::stream::{self, Stream};
use iced::widget::image::Handle as ImageHandle;
use iced::{Event, Point, Size, Subscription, Task, keyboard, window};
use lumora_proto::{NetCommand, NetEvent, PeerInfo};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

use crate::media::{self, Media};
use crate::call::{self, CallState};
use crate::screens::{friends, home, room};
use crate::{brand, native, net, settings, theme, update};

mod calls;
mod debug;
mod events;
mod friends_glue;
mod view;
mod windows;

#[allow(unused_imports)]
use view::*;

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
    /// A window moved (logical top-left; only listened to while the camera panel is open).
    WindowMoved(window::Id, Point),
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
    /// Monitor the open camera panel floats on.
    cams_mon: Option<native::MonitorRect>,
    /// The open camera panel sits where the user put it (dragged now or remembered): camera
    /// count changes only resize it instead of snapping it back to the right edge.
    cams_custom: bool,
    /// Where the user last dragged the camera panel (monitor + logical top-left), reused for
    /// later shares on the same monitor while the app runs.
    cams_saved: Option<(native::MonitorRect, Point)>,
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
        let mut media = Media::new(handle.commands.clone(), handle.video, handle.audio);
        media.attach_input(handle.input);
        media.set_audio_settings(settings::load().audio);
        // MOCK-ONLY: kicking a fake peer is answered by the mock backend.
        #[cfg(feature = "mock-media")]
        let commands = media.intercept_moderation();
        #[cfg(not(feature = "mock-media"))]
        let commands = handle.commands;
        let (main, open) = window::open(window::Settings {
            size: Size::new(1280.0, 760.0),
            min_size: Some(Size::new(900.0, 560.0)),
            position: window::Position::Centered,
            icon: brand::window_icon(),
            ..Default::default()
        });
        let mut friends = friends::State::default();
        friends.apply_settings(&settings::load());
        friends.set_window_width(1280.0);
        let app = Self {
            media,
            commands,
            me: None,
            home: home::State::default(),
            friends,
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
            cams_mon: None,
            cams_custom: false,
            cams_saved: None,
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
                    self.friends.set_window_width(size.width);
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
            Message::Room(room::Message::CamsDrag) => match self.cams_win {
                Some((id, _)) => {
                    self.cams_custom = true;
                    window::drag(id)
                }
                None => Task::none(),
            },
            Message::WindowMoved(id, p) => {
                if self.cams_custom
                    && self.cams_win.is_some_and(|(c, _)| c == id)
                    && let Some(m) = self.cams_mon
                {
                    self.cams_saved = Some((m, p));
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
            Message::Room(room::Message::AddFriend(id)) => {
                let known = self.friends.friends.iter().any(|f| f.id == id);
                if !known && self.me.as_ref().is_none_or(|me| me.id != id) {
                    self.send_friend_command(NetCommand::SendFriendRequest { code: id.0 });
                }
                Task::none()
            }
            Message::Room(room::Message::AcceptFriend(id)) => {
                self.send_friend_command(NetCommand::AcceptFriend { id });
                Task::none()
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
            Some(room) if room.is_watching() => room.frame_subscription().map(|_| Message::Frame),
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
            if self.cams_win.is_some() {
                iced::event::listen_with(|event, _, id| match event {
                    iced::Event::Window(window::Event::Moved(p)) => Some(Message::WindowMoved(id, p)),
                    _ => None,
                })
            } else {
                Subscription::none()
            },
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

/// The node's (generic) error for a failed `CreateRoom` (see `node/room.rs`).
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
