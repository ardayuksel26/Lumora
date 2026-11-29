//! Application state, messages, update, view and the network subscription.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use futures::stream::{self, Stream};
use iced::widget::stack;
use iced::{Element, Event, Size, Subscription, Task, keyboard, window};
use lumora_proto::{NetCommand, NetEvent, PeerId, PeerInfo};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

use crate::media::Media;
use crate::components::social;
use crate::screens::{friends, home, room};
use crate::video::{self, FrameSink};
use crate::{net, settings, theme};

/// The event receiver can be consumed only once; `boot` parks it here and the
/// subscription stream takes it out on its first (and only) run.
static EVENTS: Mutex<Option<UnboundedReceiver<NetEvent>>> = Mutex::new(None);

pub fn run() -> iced::Result {
    iced::application(App::boot, App::update, App::view)
        .title("Lumora")
        .subscription(App::subscription)
        .theme(|_: &App| theme::app_theme())
        .font(theme::FONT_BYTES)
        .default_font(theme::FONT)
        .window(window::Settings {
            size: Size::new(1280.0, 760.0),
            min_size: Some(Size::new(900.0, 560.0)),
            ..Default::default()
        })
        .centered()
        .run()
}

#[derive(Debug, Clone)]
pub enum Message {
    Net(NetEvent),
    Home(home::Message),
    Room(room::Message),
    Friends(friends::Message),
    /// A new video frame is waiting in the sink; only forces a redraw.
    Frame,
    /// MOCK-ONLY: polls the mock media backend for fake network events.
    MockTick,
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
    /// Display name used for the pending / current room.
    display_name: String,
    /// DEV-ONLY: `LUMORA_DEBUG_AUTOPLAY=picker|watch` drives the UI for screenshots.
    autoplay: Option<String>,
    autoplay_ticks: u32,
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
        media.set_audio_settings(settings::load().audio);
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
            display_name: String::new(),
            autoplay: std::env::var("LUMORA_DEBUG_AUTOPLAY").ok(),
            autoplay_ticks: 0,
        };
        (app, Task::none())
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Home(msg) => {
                match self.home.update(msg) {
                    Some(home::Action::Create { display_name }) => {
                        self.display_name = display_name.clone();
                        let _ = self.commands.send(NetCommand::CreateRoom { display_name });
                    }
                    Some(home::Action::Join { ticket, display_name }) => {
                        self.display_name = display_name.clone();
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
                let _ = self.friends.update(friends::Message::OpenInvite, self.me.as_ref());
                Task::none()
            }
            Message::Room(msg) => match &mut self.room {
                Some(room) => room.update(msg, &self.commands, &mut self.media).map(Message::Room),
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
            Message::Frame => Task::none(),
            Message::MockTick => self.mock_tick(),
        }
    }

    /// MOCK-ONLY: feeds fake network events (and DEV-ONLY autoplay steps) into the UI.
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
                friends::Action::JoinRoom { ticket } => {
                    // Accepting an invite while in a room first leaves that room.
                    if let Some(mut room) = self.room.take() {
                        tasks.push(room.teardown(&mut self.media).map(Message::Room));
                        let _ = self.commands.send(NetCommand::LeaveRoom);
                    }
                    self.display_name = self.friends.profile_name().to_string();
                    self.home.busy = true;
                    let display_name = self.display_name.clone();
                    let _ = self.commands.send(NetCommand::JoinRoom { ticket, display_name });
                }
            }
        }
        Task::batch(tasks)
    }

    fn on_net_event(&mut self, event: NetEvent) -> Task<Message> {
        match event {
            NetEvent::Profile { .. }
            | NetEvent::FriendsUpdated(_)
            | NetEvent::FriendRequest { .. }
            | NetEvent::DirectMessage(_)
            | NetEvent::Conversation { .. }
            | NetEvent::RoomInvite { .. } => {
                let task = self.friends.on_event(event, Instant::now()).map(Message::Friends);
                self.home.name = self.friends.profile_name().to_string();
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
                let mut me = self.me.clone().unwrap_or_else(|| PeerInfo {
                    id: lumora_proto::PeerId("me".into()),
                    name: String::new(),
                });
                me.name = self.display_name.clone();
                self.home.busy = false;
                self.home.error = None;
                let mut room = room::State::new(ticket, is_host, me, peers, self.sink.clone(), settings::load());
                room.apply_saved(&mut self.media);
                self.room = Some(room);
                Task::none()
            }
            NetEvent::RoomLeft { reason } => {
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

    fn view(&self) -> Element<'_, Message> {
        let base: Element<'_, Message> = match &self.room {
            Some(room) => room.view().map(Message::Room),
            None => self.friends.view(&self.home, self.me.as_ref()).map(Message::Friends),
        };
        // Friends overlays: invite modal (room only) and notifications (any screen).
        let modal = (self.room.is_some() && self.friends.invite_open)
            .then(|| social::invite_modal(&self.friends).map(Message::Friends));
        let toasts = social::toast_overlay(&self.friends).map(|t| t.map(Message::Friends));
        if modal.is_none() && toasts.is_none() {
            return base;
        }
        stack(std::iter::once(base).chain(modal).chain(toasts)).into()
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
                Event::Keyboard(keyboard::Event::KeyPressed { key, modifiers, .. }) => {
                    let captured = status == iced::event::Status::Captured;
                    room::key_action(&key, modifiers, captured).map(|a| Message::Room(room::Message::Key(a)))
                }
                Event::Keyboard(keyboard::Event::ModifiersChanged(m)) => {
                    Some(Message::Room(room::Message::Party(room::PartyMsg::Alt(m.alt()))))
                }
                _ => None,
            })
        } else {
            Subscription::none()
        };
        // Media-layer events (real: errors / shared window closed; mock: fake peers).
        let mock = iced::time::every(Duration::from_millis(500)).map(|_| Message::MockTick);
        let friends = self.friends.subscription().map(Message::Friends);
        Subscription::batch([Subscription::run(net_events), room, frames, keys, mock, friends])
    }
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
    )
}

/// Stream of network events. Owns the receiver taken from [`EVENTS`].
fn net_events() -> impl Stream<Item = Message> {
    let rx = EVENTS.lock().ok().and_then(|mut slot| slot.take());
    stream::unfold(rx, |rx| async move {
        let mut rx = rx?;
        let event = rx.recv().await?;
        Some((Message::Net(event), Some(rx)))
    })
}

