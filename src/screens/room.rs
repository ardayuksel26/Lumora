//! Room screen: top bar, participants, stream area and chat.

use std::collections::HashMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use iced::widget::{Space, button, column, container, operation, row, scrollable, text, text_input};
use iced::{Element, Length, Subscription, Task, alignment, clipboard};
use lumora_proto::{NetCommand, NetEvent, PeerId, PeerInfo};
use tokio::sync::mpsc::UnboundedSender;

use crate::chat::{self, ChatItem, Group};
use crate::{components, theme};

const CHAT_SCROLL: &str = "chat-scroll";
const CHAT_INPUT: &str = "chat-input";
/// While typing, re-announce at most this often.
const TYPING_RESEND: Duration = Duration::from_millis(1500);
/// Forget a remote "typing" state after this long without a refresh.
const TYPING_EXPIRE: Duration = Duration::from_secs(3);

#[derive(Debug, Clone)]
pub enum Message {
    InputChanged(String),
    Send,
    Copy,
    /// Carries the copy generation so an older timer can't hide a newer "copied" state.
    CopiedReset(u32),
    Leave,
    /// Drives the typing-indicator animation and expiry.
    TypingTick,
}

#[derive(Debug)]
pub struct State {
    pub ticket: String,
    pub is_host: bool,
    pub me: PeerInfo,
    pub peers: Vec<PeerInfo>,
    pub items: Vec<ChatItem>,
    pub input: String,
    copied: bool,
    copy_gen: u32,
    /// Peers currently typing, with when we last heard about it.
    typing: HashMap<PeerId, Instant>,
    /// When we last told the room we are typing (`None` = not typing).
    typing_sent: Option<Instant>,
    /// Animation frame for the "…" dots.
    dots: u8,
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn scroll_to_end() -> Task<Message> {
    operation::snap_to_end(CHAT_SCROLL)
}

impl State {
    pub fn new(ticket: String, is_host: bool, me: PeerInfo, peers: Vec<PeerInfo>) -> Self {
        Self { ticket, is_host, me, peers, items: Vec::new(),
            input: String::new(),
            copied: false,
            copy_gen: 0,
            typing: HashMap::new(),
            typing_sent: None,
            dots: 0,
        }
    }

    pub fn update(&mut self, message: Message, commands: &UnboundedSender<NetCommand>) -> Task<Message> {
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
                self.items.push(ChatItem::Message { from: self.me.clone(), text, timestamp_ms: now_ms() });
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
                Task::none()
            }
        }
    }

    /// Applies room-related network events.
    pub fn on_event(&mut self, event: NetEvent) -> Task<Message> {
        match event {
            NetEvent::PeerJoined(peer) => {
                self.items.push(ChatItem::System(format!("{} odaya katıldı", peer.name)));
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
                let name = self.name_of(&id);
                self.peers.retain(|p| p.id != id);
                self.items.push(ChatItem::System(format!("{name} odadan ayrıldı")));
            }
            NetEvent::Chat(msg) => {
                self.typing.remove(&msg.from.id);
                self.items.push(ChatItem::Message {
                    from: msg.from,
                    text: msg.text,
                    timestamp_ms: msg.timestamp_ms,
                });
            }
            NetEvent::Error(e) => self.items.push(ChatItem::System(format!("Hata: {e}"))),
            _ => return Task::none(),
        }
        scroll_to_end()
    }

    fn stop_typing(&mut self, commands: &UnboundedSender<NetCommand>) {
        if self.typing_sent.take().is_some() {
            let _ = commands.send(NetCommand::SetTyping { typing: false });
        }
    }

    pub fn subscription(&self) -> Subscription<Message> {
        if self.typing.is_empty() {
            Subscription::none()
        } else {
            iced::time::every(Duration::from_millis(450)).map(|_| Message::TypingTick)
        }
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
        self.peers.iter().find(|p| &p.id == id).map(|p| p.name.clone()).unwrap_or_else(|| "Biri".into())
    }

    pub fn view(&self) -> Element<'_, Message> {
        let body = row![
            self.sidebar(),
            container(crate::components::stream_area::view()).padding(16).width(Length::Fill).height(Length::Fill),
            self.chat_panel(),
        ];
        container(column![self.top_bar(), body]).style(theme::root).into()
    }

    fn top_bar(&self) -> Element<'_, Message> {
        let copy_btn = if self.copied {
            button(text("Kopyalandı ✓").size(13).style(theme::success))
        } else {
            button(text("Kopyala").size(13))
        }
        .padding([6, 12])
        .on_press(Message::Copy)
        .style(theme::secondary_button);

        let mut bar = row![
            text("Lumora").size(18).font(theme::FONT_BOLD).style(theme::accent),
            container(text(chat::truncate_code(&self.ticket)).size(13).font(iced::Font::MONOSPACE))
                .padding([6, 12])
                .style(theme::pill),
            copy_btn,
        ]
        .spacing(12)
        .align_y(alignment::Vertical::Center);

        if self.is_host {
            bar = bar.push(container(text("Oda sahibi").size(12)).padding([3, 10]).style(theme::badge));
        }

        let bar = bar
            .push(Space::new().width(Length::Fill))
            .push(
                button(text("Odadan çık").size(13))
                    .padding([8, 16])
                    .on_press(Message::Leave)
                    .style(theme::danger_button),
            );

        container(bar).padding([10, 16]).width(Length::Fill).style(theme::panel).into()
    }

    fn sidebar(&self) -> Element<'_, Message> {
        let count = self.peers.len() + 1;
        let mut list = column![text(format!("Katılımcılar — {count}")).size(12).style(theme::muted)].spacing(10);

        list = list.push(participant(&self.me, true));
        for peer in &self.peers {
            list = list.push(participant(peer, false));
        }

        container(scrollable(list).style(theme::scroll))
            .padding(16)
            .width(240)
            .height(Length::Fill)
            .style(theme::panel)
            .into()
    }

    fn chat_panel(&self) -> Element<'_, Message> {
        let mut messages = column![].spacing(14).padding(iced::Padding::new(0.0).right(10));
        if self.items.is_empty() {
            messages = messages.push(
                text("Henüz mesaj yok. İlk mesajı sen yaz!")
                    .size(13)
                    .style(theme::muted)
                    .width(Length::Fill)
                    .align_x(alignment::Horizontal::Center),
            );
        }
        for group in chat::group_items(&self.items) {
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

        container(
            column![
                text("Sohbet").size(15).font(theme::FONT_BOLD),
                components::divider(),
                scrollable(messages).id(CHAT_SCROLL).style(theme::scroll).height(Length::Fill).width(Length::Fill),
                column![
                    self.typing_indicator(),
                    row![input, send].spacing(8).align_y(alignment::Vertical::Center),
                ]
                .spacing(6),
            ]
            .spacing(12),
        )
        .padding(16)
        .width(340)
        .height(Length::Fill)
        .style(theme::panel)
        .into()
    }
}

fn participant(peer: &PeerInfo, is_me: bool) -> Element<'_, Message> {
    let mut name = row![text(&peer.name).size(14)].spacing(6);
    if is_me {
        name = name.push(text("(sen)").size(13).style(theme::muted));
    }
    row![components::avatar(peer, 32.0), name].spacing(10).align_y(alignment::Vertical::Center).into()
}

fn group_view<'a>(group: Group) -> Element<'a, Message> {
    match group {
        Group::System(s) => text(s)
            .size(12)
            .style(theme::muted)
            .width(Length::Fill)
            .align_x(alignment::Horizontal::Center)
            .into(),
        Group::Messages { from, timestamp_ms, texts } => {
            let mut body = column![row![
                text(from.name.clone()).size(14).font(theme::FONT_BOLD),
                text(chat::format_time(timestamp_ms)).size(11).style(theme::muted),
            ]
            .spacing(8)
            .align_y(alignment::Vertical::Center)]
            .spacing(2)
            .width(Length::Fill);
            for t in texts {
                body = body.push(text(t).size(14));
            }
            row![components::avatar(&from, 32.0), body].spacing(10).into()
        }
    }
}
