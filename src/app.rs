//! Application state, messages, update, view and the network subscription.

use std::sync::Mutex;

use futures::stream::{self, Stream};
use iced::{Element, Size, Subscription, Task, Theme, window};
use lumora_proto::{NetCommand, NetEvent, PeerInfo};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

use crate::screens::{home, room};
use crate::{net, theme};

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
}

struct App {
    commands: UnboundedSender<NetCommand>,
    /// Set once the network layer reports `Ready`.
    me: Option<PeerInfo>,
    home: home::State,
    room: Option<room::State>,
    /// Display name used for the pending / current room.
    display_name: String,
}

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
        let app = Self {
            commands: handle.commands,
            me: None,
            home: home::State::default(),
            room: None,
            display_name: String::new(),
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
            Message::Room(msg) => match &mut self.room {
                Some(room) => room.update(msg, &self.commands).map(Message::Room),
                None => Task::none(),
            },
            Message::Net(event) => self.on_net_event(event),
        }
    }

    fn on_net_event(&mut self, event: NetEvent) -> Task<Message> {
        match event {
            NetEvent::Ready { me } => {
                self.me = Some(me);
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
                self.room = Some(room::State::new(ticket, is_host, me, peers));
                Task::none()
            }
            NetEvent::RoomLeft { reason } => {
                self.room = None;
                self.home.busy = false;
                self.home.error = reason;
                Task::none()
            }
            NetEvent::Error(e) if self.room.is_none() => {
                self.home.busy = false;
                self.home.error = Some(e);
                Task::none()
            }
            other => match &mut self.room {
                Some(room) => room.on_event(other).map(Message::Room),
                None => Task::none(),
            },
        }
    }

    fn view(&self) -> Element<'_, Message> {
        match &self.room {
            Some(room) => room.view().map(Message::Room),
            None => home::view(&self.home, self.me.is_some()).map(Message::Home),
        }
    }

    fn subscription(&self) -> Subscription<Message> {
        let room = match &self.room {
            Some(room) => room.subscription().map(Message::Room),
            None => Subscription::none(),
        };
        Subscription::batch([Subscription::run(net_events), room])
    }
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

#[allow(dead_code)]
fn _assert_theme(_: &Theme) {}
