//! Room state changes: message handling, network events and subscriptions.

use super::*;

use std::time::{Duration, Instant};

use iced::widget::{image, operation};
use iced::{Subscription, Task, clipboard, mouse};
use lumora_proto::{NetCommand, NetEvent, PeerId, RemoteAction};
use tokio::sync::mpsc::UnboundedSender;

use crate::chat::ChatItem;
use crate::media::{self, Media};
use crate::remote_access::RemoteMode;
use crate::room_ui;
use crate::voice;

impl State {
    pub(super) fn open_audio_settings(&mut self) -> Task<Message> {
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

    pub(super) fn apply_audio(&self, media: &mut Media) {
        media.set_audio_settings(self.settings.audio.clone());
    }

    pub(super) fn set_stream_gain(&mut self, gain: f32, media: &mut Media) {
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

    pub(super) fn open_picker(&mut self) -> Task<Message> {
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

    pub(super) fn watch(&mut self, peer: PeerId, media: &mut Media) {
        self.sink.clear();
        media.watch(peer.clone());
        self.watching = Some(peer);
        self.overlay.reset();
        self.stats = media.stats();
    }

    /// My stream is over: forget viewers, requests and grants.
    pub(super) fn end_share(&mut self) {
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
    pub(super) fn stop_watching(&mut self, media: &mut Media) -> Task<Message> {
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
}

impl State {
    pub(super) fn update_inner(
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
            Message::OverlayTick | Message::HudDrag | Message::CamsDrag => Task::none(),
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
            Message::InviteFriends | Message::AddFriend(_) | Message::AcceptFriend(_) => Task::none(),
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
    pub(super) fn on_event_inner(&mut self, event: NetEvent, media: &mut Media) -> Task<Message> {
        match event {
            NetEvent::VoiceState { peer, muted, deafened } => {
                self.peer_voice.insert(peer, (muted, deafened));
                return Task::none();
            }
            NetEvent::PeerJoined(peer) => {
                if let Some(&g) = self.settings.peer_volumes.get(&peer.id.0) {
                    media.set_peer_volume(&peer.id, g);
                }
                self.real_names.insert(peer.id.clone(), peer.name.clone());
                let id = peer.id.clone();
                if !self.peers.iter().any(|p| p.id == peer.id) {
                    self.peers.push(peer);
                }
                self.apply_nicknames();
                let name = self.name_of(&id);
                self.push_item(ChatItem::System(format!("{name} odaya katıldı")));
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
                self.real_names.remove(&id);
                self.push_item(ChatItem::System(format!("{name} odadan ayrıldı")));
                if self.streamers.iter().any(|s| s.peer == id) {
                    // The network layer also sends StreamEnded; this just makes sure.
                    return Task::batch([self.on_stream_ended(&id, &name, media), scroll_to_end()]);
                }
            }
            NetEvent::Chat(mut msg) => {
                self.typing.remove(&msg.from.id);
                msg.from.name = self.shown_name(&msg.from.id, std::mem::take(&mut msg.from.name));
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
    pub(super) fn on_stream_ended(&mut self, peer: &PeerId, name: &str, media: &mut Media) -> Task<Message> {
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

    pub(super) fn stop_typing(&mut self, commands: &UnboundedSender<NetCommand>) {
        if self.typing_sent.take().is_some() {
            let _ = commands.send(NetCommand::SetTyping { typing: false });
        }
    }

    /// The speaking poll can only change something when somebody could be speaking
    /// (my mic is live, or others are in the room) or a ring is still lit and must clear.
    pub(super) fn needs_speaking_tick(&self) -> bool {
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
}
