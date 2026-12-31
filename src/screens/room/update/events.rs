//! Network events, stream endings, typing state and the room subscription.

use super::*;

impl State {
    /// Applies room-related network events.
    pub(in crate::screens::room) fn on_event_inner(&mut self, event: NetEvent, media: &mut Media) -> Task<Message> {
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
                let name = self.name_of(&id);
                let streaming = self.drop_peer(&id);
                self.push_item(ChatItem::System(format!("{name} odadan ayrıldı")));
                if streaming {
                    // The network layer also sends StreamEnded; this just makes sure.
                    return Task::batch([self.on_stream_ended(&id, &name, media), scroll_to_end()]);
                }
            }
            NetEvent::RoomMoved { ticket, kicked } => {
                self.ticket = ticket;
                self.copied = false;
                let Some(id) = kicked else {
                    self.push_item(ChatItem::System("Oda kodu yenilendi".into()));
                    return scroll_to_end();
                };
                let name = self.name_of(&id);
                if self.clock_skew.as_ref().is_some_and(|(p, _)| p == &id) {
                    self.clock_skew = None;
                }
                // The same cleanup as for someone who left (grants, prompts, cameras).
                let _ = self.party_event(&NetEvent::PeerLeft(id.clone()), media);
                let streaming = self.drop_peer(&id);
                self.push_item(ChatItem::System(format!("{name} odadan çıkarıldı, oda yeni koda taşındı")));
                if streaming {
                    return Task::batch([self.on_stream_ended(&id, &name, media), scroll_to_end()]);
                }
            }
            NetEvent::ClockSkew { peer, ahead_secs } => {
                self.clock_skew = Some((peer, ahead_secs));
                return Task::none();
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
            // The watch was registered (with its sink) when the user asked for it.
            NetEvent::Watching { .. } => return Task::none(),
            NetEvent::StoppedWatching { peer, reason } => {
                if self.watched.contains(&peer) {
                    self.party.viewer.forget(&peer);
                    self.party.viewer_full.forget(&peer);
                    // Only this stream: the others keep playing.
                    let leave = self.stop_stream_of(&peer, media);
                    if let Some(r) = reason {
                        self.push_item(ChatItem::System(format!("İzleme sonlandı: {r}")));
                    }
                    return Task::batch([leave, scroll_to_end()]);
                }
                return Task::none();
            }
            _ => return Task::none(),
        }
        scroll_to_end()
    }

    /// Forgets a peer who is no longer in the room; true if they were sharing their screen.
    fn drop_peer(&mut self, id: &PeerId) -> bool {
        self.typing.remove(id);
        self.peer_voice.remove(id);
        self.speaking.retain(|p| p != id);
        if self.popover.as_ref() == Some(id) {
            self.popover = None;
        }
        self.peers.retain(|p| &p.id != id);
        self.real_names.remove(id);
        self.streamers.iter().any(|s| &s.peer == id)
    }

    /// A streamer is gone: forget the stream and, if we watched it, fall back to the placeholder.
    pub(in crate::screens::room) fn on_stream_ended(&mut self, peer: &PeerId, name: &str, media: &mut Media) -> Task<Message> {
        let known = self.streamers.iter().any(|s| &s.peer == peer);
        self.streamers.retain(|s| &s.peer != peer);
        self.party.viewer.forget(peer);
        self.party.viewer_full.forget(peer);
        if known {
            self.push_item(ChatItem::System(format!("{name} yayını bitirdi")));
        }
        if self.watched.contains(peer) {
            return self.stop_stream_of(peer, media);
        }
        Task::none()
    }

    pub(in crate::screens::room) fn stop_typing(&mut self, commands: &UnboundedSender<NetCommand>) {
        if self.typing_sent.take().is_some() {
            let _ = commands.send(NetCommand::SetTyping { typing: false });
        }
    }

    /// The speaking poll can only change something when somebody could be speaking
    /// (my mic is live, or others are in the room) or a ring is still lit and must clear.
    pub(in crate::screens::room) fn needs_speaking_tick(&self) -> bool {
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
        let stats = if self.streaming || self.is_watching() {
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
        let bar = if self.is_watching() && self.fullscreen && self.overlay.counting_down(Instant::now()) {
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
