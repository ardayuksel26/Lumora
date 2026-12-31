//! MOCK-ONLY / DEV-ONLY drivers: fake network events and screenshot autoplay steps.

use super::*;
#[cfg(feature = "mock-media")]
use std::time::Instant;

use iced::Task;
use lumora_proto::PeerId;

use crate::screens::{friends, room};

impl App {
    pub(super) fn mock_tick(&mut self) -> Task<Message> {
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
            // Moderation screenshots: `kick`, `rotate`, `moving`, `skew`.
            if ["kick", "rotate", "moving", "skew"].iter().any(|m| mode.contains(m)) && self.autoplay_ticks == 10 {
                room.debug_moderation(mode, PeerId(DEBUG_PEER.into()));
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
                    if self.autoplay_ticks == 403 && m.contains("streampopup") {
                        tasks.push(party(room::PartyMsg::ToggleStreamReactions));
                    } else if self.autoplay_ticks == 403 && m.contains("popup") {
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
}
