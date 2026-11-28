//! Room screen: top bar, participants, stream area (video) and chat.

use std::collections::HashMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use iced::widget::{
    Space, button, column, container, image, mouse_area, opaque, operation, row, scrollable, stack, text,
    text_input,
};
use iced::{Element, Length, Subscription, Task, alignment, clipboard, keyboard, window};
use lumora_proto::{CaptureSource, CaptureTarget, NetCommand, NetEvent, PeerId, PeerInfo, StreamInfo};
use tokio::sync::mpsc::UnboundedSender;

use crate::chat::{self, ChatItem, Group};
use crate::components::stream_area::{self, Streamer};
use crate::media::{self, Media, MediaStats, StreamStats};
use crate::video::{FpsMeter, FrameSink};
use crate::{components, theme};

const CHAT_SCROLL: &str = "chat-scroll";
const CHAT_INPUT: &str = "chat-input";
/// While typing, re-announce at most this often.
const TYPING_RESEND: Duration = Duration::from_millis(1500);
/// Forget a remote "typing" state after this long without a refresh.
const TYPING_EXPIRE: Duration = Duration::from_secs(3);
const PICKER_COLUMNS: usize = 3;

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
}

/// Maps a key press to a room shortcut. `captured` = a focused widget (the
/// chat input) already consumed the key, so plain letters must not trigger.
pub fn key_action(key: &keyboard::Key, modifiers: keyboard::Modifiers, captured: bool) -> Option<KeyAction> {
    use keyboard::key::Named;
    match key.as_ref() {
        keyboard::Key::Named(Named::Escape) => Some(KeyAction::Escape),
        keyboard::Key::Character(c) if !captured => {
            if c.eq_ignore_ascii_case("f") && !modifiers.control() && !modifiers.alt() && !modifiers.command() {
                Some(KeyAction::Fullscreen)
            } else if c.eq_ignore_ascii_case("s") && modifiers.control() && modifiers.shift() {
                Some(KeyAction::Stats)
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
    error: Option<String>,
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
    // --- screen sharing ---
    sink: FrameSink,
    /// Streams of other peers.
    streamers: Vec<StreamInfo>,
    watching: Option<PeerId>,
    streaming: bool,
    viewers: u32,
    picker: Option<Picker>,
    fullscreen: bool,
    hovered: bool,
    show_stats: bool,
    stats: MediaStats,
    fps_meter: FpsMeter,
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
fn ellipsize(s: &str, max: usize) -> String {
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
    pub fn new(ticket: String, is_host: bool, me: PeerInfo, peers: Vec<PeerInfo>, sink: FrameSink) -> Self {
        Self {
            ticket,
            is_host,
            me,
            peers,
            items: Vec::new(),
            input: String::new(),
            copied: false,
            copy_gen: 0,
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
            hovered: false,
            show_stats: false,
            stats: MediaStats::default(),
            fps_meter: FpsMeter::default(),
        }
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
        self.hovered = false;
        self.stats = media.stats();
    }

    /// Back to the placeholder; leaves fullscreen.
    fn stop_watching(&mut self, media: &mut Media) -> Task<Message> {
        if self.watching.take().is_some() {
            media.stop_watching();
        }
        if std::mem::take(&mut self.fullscreen) {
            return set_fullscreen(false);
        }
        Task::none()
    }

    /// Called by the app when the room is torn down.
    pub fn teardown(&mut self, media: &mut Media) -> Task<Message> {
        media.stop_stream();
        self.stop_watching(media)
    }

    pub fn update(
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
                self.teardown(media)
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
                match media.start_stream(&source, media::settings(p.resolution, p.fps)) {
                    Ok(()) => {
                        self.picker = None;
                        self.streaming = true;
                        self.viewers = 0;
                        self.stats = media.stats();
                        self.items.push(ChatItem::System("Ekran paylaşımını başlattın".into()));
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
                self.streaming = false;
                self.viewers = 0;
                self.items.push(ChatItem::System("Ekran paylaşımını durdurdun".into()));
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
                set_fullscreen(self.fullscreen)
            }
            Message::ToggleStats => {
                self.show_stats = !self.show_stats;
                Task::none()
            }
            Message::Hover(h) => {
                self.hovered = h;
                Task::none()
            }
            Message::StatsTick => {
                self.stats = media.stats();
                // The media layer stopped on its own (window closed, encoder error).
                if self.streaming && self.stats.streaming.is_none() {
                    self.streaming = false;
                    self.viewers = 0;
                }
                self.fps_meter.sample(self.sink.presented_count());
                Task::none()
            }
            Message::Key(action) => match action {
                KeyAction::Escape => {
                    if self.picker.is_some() {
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
                KeyAction::Stats => {
                    self.show_stats = !self.show_stats;
                    Task::none()
                }
                KeyAction::Fullscreen => Task::none(),
            },
        }
    }

    /// Applies room-related network events.
    pub fn on_event(&mut self, event: NetEvent, media: &mut Media) -> Task<Message> {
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
                if self.streamers.iter().any(|s| s.peer == id) {
                    // The network layer also sends StreamEnded; this just makes sure.
                    return Task::batch([self.on_stream_ended(&id, &name, media), scroll_to_end()]);
                }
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
            NetEvent::StreamAvailable(info) => {
                if info.peer == self.me.id {
                    return Task::none();
                }
                match self.streamers.iter_mut().find(|s| s.peer == info.peer) {
                    Some(existing) => *existing = info,
                    None => {
                        let name = self.name_of(&info.peer);
                        self.items.push(ChatItem::System(format!("{name} ekranını paylaşmaya başladı")));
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
                    self.sink.clear();
                    let leave_fs = std::mem::take(&mut self.fullscreen);
                    if let Some(r) = reason {
                        self.items.push(ChatItem::System(format!("İzleme sonlandı: {r}")));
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
        if known {
            self.items.push(ChatItem::System(format!("{name} yayını bitirdi")));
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
        Subscription::batch([typing, stats])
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
        if self.fullscreen && self.watching.is_some() {
            return container(self.stream_area()).width(Length::Fill).height(Length::Fill).style(theme::root).into();
        }
        let body = row![
            self.sidebar(),
            container(self.stream_area()).padding(16).width(Length::Fill).height(Length::Fill),
            self.chat_panel(),
        ];
        let base: Element<'_, Message> = container(column![self.top_bar(), body]).style(theme::root).into();
        match &self.picker {
            Some(p) => stack![base, picker_view(p)].into(),
            None => base,
        }
    }

    fn stream_area(&self) -> Element<'_, Message> {
        if let Some(peer) = &self.watching {
            let ui_fps = self.fps_meter.fps;
            return stream_area::watching(stream_area::Watching {
                sink: &self.sink,
                name: self.stream_name(peer),
                hovered: self.hovered,
                fullscreen: self.fullscreen,
                stats: self.show_stats.then(|| stats_lines(self.stats.watching.as_ref(), ui_fps)),
                on_enter: Message::Hover(true),
                on_exit: Message::Hover(false),
                on_toggle_fullscreen: Message::ToggleFullscreen,
                on_toggle_stats: Message::ToggleStats,
                on_stop: Message::StopWatch,
            });
        }
        if !self.streamers.is_empty() {
            let cards = self
                .streamers
                .iter()
                .map(|s| Streamer {
                    name: self.stream_name(&s.peer),
                    title: &s.meta.title,
                    on_watch: Message::Watch(s.peer.clone()),
                })
                .collect();
            return stream_area::available(cards);
        }
        if self.streaming {
            return stream_area::sharing(
                Message::StopShare,
                self.show_stats.then(|| stats_lines(self.stats.streaming.as_ref(), self.fps_meter.fps)),
            );
        }
        stream_area::idle(Message::ShareClicked)
    }

    /// Display name of a streamer; borrowed from the peer list.
    fn stream_name(&self, id: &PeerId) -> &str {
        self.peers.iter().find(|p| &p.id == id).map(|p| p.name.as_str()).unwrap_or("Biri")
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

        bar = bar.push(Space::new().width(Length::Fill));
        if self.streaming {
            bar = bar
                .push(
                    container(text(format!("{} izleyici", self.viewers)).size(13))
                        .padding([6, 12])
                        .style(theme::pill),
                )
                .push(
                    button(text("Paylaşımı durdur").size(13))
                        .padding([8, 16])
                        .on_press(Message::StopShare)
                        .style(theme::danger_button),
                );
        } else {
            bar = bar.push(
                button(text("Ekran paylaş").size(13))
                    .padding([8, 16])
                    .on_press(Message::ShareClicked)
                    .style(theme::primary_button),
            );
        }
        let bar = bar.push(
            button(text("Odadan çık").size(13))
                .padding([8, 16])
                .on_press(Message::Leave)
                .style(theme::secondary_button),
        );

        container(bar).padding([10, 16]).width(Length::Fill).style(theme::panel).into()
    }

    fn sidebar(&self) -> Element<'_, Message> {
        let count = self.peers.len() + 1;
        let mut list = column![text(format!("Katılımcılar — {count}")).size(12).style(theme::muted)].spacing(10);

        list = list.push(participant(&self.me, true, self.streaming));
        for peer in &self.peers {
            list = list.push(participant(peer, false, self.streamers.iter().any(|s| s.peer == peer.id)));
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
    let tabs = row![tab("Uygulamalar", SourceTab::Apps), tab("Ekranlar", SourceTab::Screens)].spacing(8);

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

fn participant(peer: &PeerInfo, is_me: bool, live: bool) -> Element<'_, Message> {
    let mut name = row![text(&peer.name).size(14)].spacing(6).align_y(alignment::Vertical::Center);
    if is_me {
        name = name.push(text("(sen)").size(13).style(theme::muted));
    }
    if live {
        name = name.push(components::live_badge());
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
