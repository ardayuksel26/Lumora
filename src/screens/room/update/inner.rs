//! `State::update_inner`: handling of every room `Message`.

use super::*;

impl State {
    pub(in crate::screens::room) fn update_inner(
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
                        self.stats = Self::read_stats(media, self.watched.active());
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
            Message::Watch(peer) => self.watch(peer, media),
            Message::StopWatch => match self.watching().cloned() {
                Some(peer) => self.stop_stream_of(&peer, media),
                None => Task::none(),
            },
            Message::StopWatchOf(peer) => self.stop_stream_of(&peer, media),
            Message::FocusStream(peer) => {
                let before = self.watching().cloned();
                if self.watched.toggle_focus(&peer) {
                    self.overlay.reset();
                    self.sync_active(before, media);
                }
                Task::none()
            }
            Message::ToggleFullscreen => {
                if !self.is_watching() {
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
                self.stats = Self::read_stats(media, self.watched.active());
                // The media layer stopped on its own (window closed, encoder error).
                if self.streaming && self.stats.streaming.is_none() {
                    self.end_share();
                    media.set_full_control(&[]);
                }
                let presented = self.active_sink().map_or(0, FrameSink::presented_count);
                self.fps_meter.sample(presented);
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
            Message::AudioTab(tab) => {
                if let Some(m) = &mut self.audio_modal {
                    m.tab = tab;
                }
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
            Message::Moderation(m) => self.moderation_update(m, commands),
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
                    if self.cancel_confirm() {
                        Task::none()
                    } else if self.party.reactions_open {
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
}
