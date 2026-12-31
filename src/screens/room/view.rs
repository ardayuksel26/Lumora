//! Room screen layout: stage, stream view, header, HUD and overlays.

use super::*;

use std::time::Instant;

use iced::widget::{Space, button, column, container, mouse_area, opaque, row, stack, text, tooltip};
use iced::{Element, Length, alignment, mouse};
use lumora_proto::{FriendStatus, PeerId, PeerInfo};

use crate::components::grid::{self, Tile};
use crate::components::{stream_area, stream_bar};
use crate::components::tile::{InviteTile, PersonTile, StreamTile};
use crate::components::control_bar;
use crate::icons::{Icon, icon};
use crate::{components, theme};

impl State {
    pub(super) fn name_of(&self, id: &PeerId) -> String {
        if id == &self.me.id {
            return self.me.name.clone();
        }
        self.peers.iter().find(|p| &p.id == id).map(|p| p.name.clone()).unwrap_or_else(|| "Biri".into())
    }

    pub fn view(&self) -> Element<'_, Message> {
        let prompt = self.request_prompt();
        let prompt = self.with_full_overlays(prompt);
        if self.fullscreen && self.is_watching() {
            let mut layers = stack![self.with_party_overlay(self.watch_view())];
            if self.fs_chat {
                // Opaque: clicks on the panel must not reach the video below.
                let panel = opaque(row![self.splitter(), self.chat_panel(true)].height(Length::Fill));
                layers = layers.push(container(panel).width(Length::Fill).height(Length::Fill).align_x(alignment::Horizontal::Right));
            }
            let banners: Vec<_> = self.control_banner().into_iter().chain(self.skew_banner()).collect();
            if !banners.is_empty() {
                layers = layers.push(
                    container(iced::widget::column(banners))
                        .width(Length::Fill)
                        .height(Length::Fill)
                        .align_y(alignment::Vertical::Top),
                );
            }
            if let Some(p) = prompt {
                layers = layers.push(p);
            }
            if let Some(confirm) = self.confirm_view() {
                layers = layers.push(confirm);
            }
            return container(layers).width(Length::Fill).height(Length::Fill).style(theme::root).into();
        }
        let mut center = column![self.header()].width(Length::Fill).height(Length::Fill);
        if let Some(b) = self.control_banner() {
            center = center.push(b);
        }
        if let Some(b) = self.skew_banner() {
            center = center.push(b);
        }
        let center = center.push(self.stage()).push(self.control_bar());
        let edge = container(Space::new()).width(1).height(Length::Fill).style(theme::divider);
        let mut body = row![self.sidebar(), edge, center];
        if self.show_chat {
            body = body.push(self.splitter()).push(self.chat_panel(false));
        }
        let base: Element<'_, Message> =
            container(body).width(Length::Fill).height(Length::Fill).style(theme::root).into();
        let base = match prompt {
            Some(p) => stack![base, p].into(),
            None => base,
        };
        if let Some(confirm) = self.confirm_view() {
            return stack![base, confirm].into();
        }
        if let Some(m) = &self.audio_modal {
            return stack![base, audio_settings_view(
                    m,
                    &self.settings.audio,
                    self.settings.camera_device.as_deref(),
                    self.settings.camera_mirror_for_others,
                )].into();
        }
        match &self.picker {
            Some(p) => stack![base, picker_view(p)].into(),
            None => base,
        }
    }

    /// Draggable handle on the chat's left edge (double click = default width). The header
    /// hairline runs across it, so the two headers read as one line.
    pub(super) fn splitter(&self) -> Element<'_, Message> {
        let active = self.split_drag || self.split_hover;
        let line = container(Space::new())
            .width(if active { 2 } else { 1 })
            .height(Length::Fill)
            .style(theme::splitter_line(active));
        let gutter = components::splitter::gutter(components::splitter::Side::Right, line.into());
        let hairline = column![
            Space::new().height(theme::HEADER_H),
            container(Space::new()).width(components::splitter::HANDLE_W).height(1).style(theme::divider),
        ];
        mouse_area(stack![gutter, hairline].width(components::splitter::HANDLE_W).height(Length::Fill))
            .on_press(Message::ChatSplitPress)
            .on_release(Message::ChatSplitRelease)
            .on_double_click(Message::ChatSplitReset)
            .on_enter(Message::ChatSplitHover(true))
            .on_exit(Message::ChatSplitHover(false))
            .interaction(mouse::Interaction::ResizingHorizontally)
            .into()
    }

    /// "Someone controls your computer" banner of the streamer (`None` when nobody does).
    pub(super) fn control_banner(&self) -> Option<Element<'_, Message>> {
        let names: Vec<&str> = self.full_controllers().iter().map(|p| p.name.as_str()).collect();
        (self.streaming && !names.is_empty())
            .then(|| components::streamer::control_banner(&names, Message::Party(PartyMsg::RevokeAllFull)))
    }

    /// Adds the full-control prompt card on top of the Kumanda prompt.
    pub(super) fn with_full_overlays<'a>(&'a self, prompt: Option<Element<'a, Message>>) -> Option<Element<'a, Message>> {
        let mut layers: Vec<Element<'a, Message>> = prompt.into_iter().collect();
        if let Some(id) = self.party.host_full.current()
            && let Some(peer) = self.peers.iter().find(|p| &p.id == id)
        {
            let slide = self
                .party
                .full_prompt_since
                .map_or(1.0, |t| t.elapsed().as_secs_f32() / crate::watchparty::PROMPT_SLIDE.as_secs_f32());
            layers.push(opaque(components::streamer::full_request_prompt(
                peer,
                self.party.host_full.waiting(),
                slide,
                if self.party.host.current().is_some() { 92.0 } else { 0.0 },
                components::streamer::FullPrompt {
                    short_id: Self::short_id(id),
                    friend: self.friends.as_ref().map(|f| f.get(id).is_some_and(|x| x.status == FriendStatus::Friend)),
                    whole_screen: self.sharing_whole_screen(),
                    armed: self.party.host_full.armed(Instant::now()),
                    locked: self.party.host_full.is_active(),
                },
                Message::Party(PartyMsg::RespondFull(true)),
                Message::Party(PartyMsg::RespondFull(false)),
            )));
        }
        match layers.len() {
            0 => None,
            1 => layers.pop(),
            _ => Some(stack(layers).into()),
        }
    }

    /// The prompt card asking me (the streamer) for remote-control permission.
    pub(super) fn request_prompt(&self) -> Option<Element<'_, Message>> {
        let id = self.party.host.current()?;
        let peer = self.peers.iter().find(|p| &p.id == id)?;
        let slide = self.party.prompt_since.map_or(1.0, |t| t.elapsed().as_secs_f32() / crate::watchparty::PROMPT_SLIDE.as_secs_f32());
        Some(opaque(components::streamer::request_prompt(
            peer,
            self.party.host.waiting(),
            slide,
            Message::Party(PartyMsg::RespondCurrent(true)),
            Message::Party(PartyMsg::RespondCurrent(false)),
        )))
    }

    /// Content of the streamer HUD window (see `app/windows.rs`).
    pub fn hud_view(&self) -> Element<'_, Message> {
        let request = self.party.host.current().map(|id| (self.stream_name(id), self.party.host.waiting()));
        let granted = self
            .party
            .host
            .granted()
            .iter()
            .filter_map(|id| self.peers.iter().find(|p| &p.id == id))
            .collect();
        components::streamer::hud(components::streamer::Hud {
            viewers: self.viewers,
            muted: self.voice.muted,
            mode: self.party.host.mode,
            pointer_allowed: !self.party.pointer_off,
            granted,
            request,
            on_drag: Message::HudDrag,
            on_mute: Message::ToggleMute,
            on_mode: |m| Message::Party(PartyMsg::SetRemoteMode(m)),
            on_pointer: Message::Party(PartyMsg::TogglePointerAllowed),
            on_revoke: |id| Message::Party(PartyMsg::Revoke(id)),
            on_respond: |ok| Message::Party(PartyMsg::RespondCurrent(ok)),
            full_request: self
                .party
                .host_full
                .current()
                .map(|id| (self.full_requester_label(id), self.party.host_full.waiting())),
            full_answerable: self.party.host_full.armed(Instant::now()) && !self.party.host_full.is_active(),
            full_active: self.full_controllers().iter().map(|p| p.name.as_str()).collect(),
            on_full_respond: |ok| Message::Party(PartyMsg::RespondFull(ok)),
            on_full_revoke_all: Message::Party(PartyMsg::RevokeAllFull),
            on_stop: Message::StopShare,
            cams_available: self.cams_available(),
            cams_shown: !self.cam_panel_hidden,
            on_cams: Message::ToggleCamPanel,
        })
    }

    /// The live video; the hover overlay controls exist only in fullscreen.
    pub(super) fn watch_view(&self) -> Element<'_, Message> {
        stream_area::watching(self.watch_props())
    }

    /// Permanent control bar under the video (normal view); acts on the active stream.
    pub(super) fn watch_bar(&self) -> Element<'_, Message> {
        let name = self.watching().map(|p| self.stream_name(p)).unwrap_or("Biri");
        let title = stream_area::stream_title(name);
        let title = if self.watched.mode() == super::watchset::WatchMode::Split {
            format!("Seçili: {title}")
        } else {
            title
        };
        stream_bar::inline(self.watch_props(), title, self.bar_width(), self.bar_shape())
    }

    /// Outer width of the stream bar: the stage between the sidebar and the docked chat.
    pub(super) fn bar_width(&self) -> f32 {
        let chat = if self.show_chat { self.chat_w() + SPLIT_W } else { 0.0 };
        (self.win_w - sidebar::SIDEBAR_W - 1.0 - chat - 2.0 * multiview::STAGE_PAD).max(0.0)
    }

    pub(super) fn bar_shape(&self) -> stream_bar::BarShape {
        let media_keys = match self.remote_ui() {
            stream_area::RemoteUi::Controls => 3,
            stream_area::RemoteUi::Hidden => 0,
            _ => 1,
        };
        let full = usize::from(!matches!(self.full_ui(), stream_area::FullUi::Hidden));
        stream_bar::BarShape {
            has_audio: self
                .watching()
                .and_then(|p| self.streamers.iter().find(|s| &s.peer == p))
                .is_none_or(|s| s.meta.has_audio),
            pointer_allowed: self.watched_pointer_allowed(),
            remote: media_keys + full,
        }
    }

    /// Everything the stream view / inline bar need for the active stream.
    fn watch_props(&self) -> stream_area::Watching<'_, Message> {
        let peer = self.watching().expect("watch_view needs a watched stream");
        let sink = self.watched.sink_of(peer).expect("a watched stream has a sink");
        stream_area::Watching {
            sink,
            name: self.stream_name(peer),
            bar_visible: self.debug_pin || self.overlay.visible(Instant::now()) || self.party.control.on,
            fullscreen: self.fullscreen,
            volume: self.settings.stream_volume,
            has_audio: self.streamers.iter().find(|s| &s.peer == peer).is_none_or(|s| s.meta.has_audio),
            icon: volume_icon(self.settings.stream_volume),
            on_volume: Message::StreamVolume,
            on_volume_release: Message::SliderReleased,
            on_mute_toggle: Message::StreamMuteToggle,
            stats: self.show_stats.then(|| self.with_cam_stats(stats_lines(self.stats.watching.as_ref(), self.fps_meter.fps))),
            on_enter: Message::Hover(true),
            on_exit: Message::Hover(false),
            on_bar_enter: Message::BarOver(true),
            on_bar_exit: Message::BarOver(false),
            chat_open: self.chat_open(),
            unread: self.unread,
            on_toggle_chat: Message::ToggleChat,
            inset_right: if self.fullscreen && self.fs_chat { self.chat_w() + SPLIT_W } else { 0.0 },
            on_toggle_fullscreen: Message::ToggleFullscreen,
            on_toggle_stats: Message::ToggleStats,
            on_stop: Message::StopWatch,
            video: self.video_dims(),
            ambient: self.settings.ambient,
            pointer_mode: self.party.pointer_mode,
            pointer_allowed: self.watched_pointer_allowed(),
            remote: self.remote_ui(),
            marks: self.pointer_views(),
            on_reaction: |i| Message::Party(PartyMsg::React(i)),
            on_toggle_pointer: Message::Party(PartyMsg::TogglePointer),
            on_toggle_ambient: Message::Party(PartyMsg::ToggleAmbient),
            reactions_open: self.party.reactions_open,
            on_toggle_reactions: Message::Party(PartyMsg::ToggleStreamReactions),
            on_remote: |a| Message::Party(PartyMsg::Remote(a)),
            on_cursor: |c| Message::Party(PartyMsg::Cursor(c)),
            on_video_press: Message::Party(PartyMsg::VideoPressed),
            full: self.full_ui(),
            control: (self.party.control.on && self.full_granted()).then_some(self.party.control.connected),
            control_esc: self.party.control.esc.remaining_secs(Instant::now()),
            on_toggle_control: Message::Party(PartyMsg::ToggleControl),
            on_control_button: |b, down| Message::Party(PartyMsg::ControlButton(b, down)),
            on_control_scroll: |d| Message::Party(PartyMsg::ControlScroll(d)),
        }
    }

    /// Tile data of one participant (me = `None`).
    pub(super) fn person_tile<'a>(&'a self, peer: &'a PeerInfo, is_me: bool) -> PersonTile<'a> {
        let (speaking, muted, deafened) = if is_me {
            (self.me_speaking, self.voice.muted, self.voice.deafened)
        } else {
            let (m, d) = self.peer_voice.get(&peer.id).copied().unwrap_or_default();
            (self.speaking.contains(&peer.id), m, d)
        };
        let live = if is_me { self.streaming } else { self.streamers.iter().any(|s| s.peer == peer.id) };
        let (camera, mirror) = self.camera_of(peer, is_me);
        PersonTile { peer, speaking, muted, deafened, live, camera, mirror }
    }

    pub(super) fn person_tiles(&self) -> Vec<PersonTile<'_>> {
        std::iter::once(self.person_tile(&self.me, true))
            .chain(self.peers.iter().map(|p| self.person_tile(p, false)))
            .collect()
    }

    /// Center of the room: the participant grid, or the watched stream with a strip of tiles.
    pub(super) fn stage_base(&self) -> Element<'_, Message> {
        if self.is_watching() {
            return self.watched_stage();
        }
        let mut tiles = vec![Tile::Person(self.person_tile(&self.me, true))];
        if self.streaming {
            tiles.push(Tile::Stream(StreamTile {
                name: &self.me.name,
                has_audio: true,
                on_watch: None,
                viewers: self.viewers,
                stats: self.show_stats.then(|| stats_lines(self.stats.streaming.as_ref(), self.fps_meter.fps)),
                host: Some(components::tile::HostControls {
                    mode: self.party.host.mode,
                    // While somebody controls this computer the selector only explains why not.
                    on_mode: if self.party.host_full.is_active() {
                        |_| Message::Party(PartyMsg::ControlLockedHint)
                    } else {
                        |m| Message::Party(PartyMsg::SetRemoteMode(m))
                    },
                    pointer_allowed: !self.party.pointer_off,
                    on_pointer: Message::Party(PartyMsg::TogglePointerAllowed),
                }),
            }));
        }
        for peer in &self.peers {
            tiles.push(Tile::Person(self.person_tile(peer, false)));
            if let Some(s) = self.streamers.iter().find(|s| s.peer == peer.id) {
                tiles.push(Tile::Stream(StreamTile {
                    name: &peer.name,
                    has_audio: s.meta.has_audio,
                    on_watch: Some(Message::Watch(peer.id.clone())),
                    viewers: 0,
                    stats: None,
                    host: None,
                }));
            }
        }
        if self.peers.is_empty() {
            tiles.push(Tile::Invite(InviteTile { copied: self.copied, on_copy: Message::Copy }));
        }
        container(grid::view(tiles)).height(Length::Fill).into()
    }

    pub(super) fn control_bar(&self) -> Element<'_, Message> {
        control_bar::view(control_bar::Controls {
            muted: self.voice.muted,
            deafened: self.voice.deafened,
            sharing: self.streaming,
            camera_on: self.cams.on,
            reactions_open: self.party.reactions_open,
            on_mute: Message::ToggleMute,
            on_deafen: Message::ToggleDeafen,
            on_share: Message::ShareClicked,
            on_stop_share: Message::StopShare,
            on_camera: Message::Party(PartyMsg::ToggleCamera),
            on_reactions: Message::Party(PartyMsg::ToggleReactions),
            on_leave: Message::Leave,
        })
    }

    /// Display name of a streamer; borrowed from the peer list.
    pub(super) fn stream_name(&self, id: &PeerId) -> &str {
        self.peers.iter().find(|p| &p.id == id).map(|p| p.name.as_str()).unwrap_or("Biri")
    }

    /// Slim header over the stage: room title, participant count, toggles.
    pub(super) fn header(&self) -> Element<'_, Message> {
        let count = self.peers.len() + 1;
        let mut bar = row![
            icon(Icon::Volume2, 18.0, theme::TEXT_MUTED),
            text("Oda").size(theme::TITLE).font(theme::FONT_SEMIBOLD),
            container(
                row![icon(Icon::Users, 13.0, theme::TEXT_MUTED), text(count.to_string()).size(theme::SMALL).style(theme::muted)]
                    .spacing(5)
                    .align_y(alignment::Vertical::Center)
            )
            .padding([3, 9])
            .style(theme::pill),
            Space::new().width(Length::Fill),
        ]
        .spacing(10)
        .align_y(alignment::Vertical::Center);
        if self.streaming {
            bar = bar.push(components::badge(format!("{} izleyici", self.viewers)));
        }
        // While watching, the stream bar has its own statistics button.
        if self.streaming && !self.is_watching() {
            bar = bar.push(header_button(Icon::Info, self.show_stats, "İstatistikler", Message::ToggleStats));
        }
        bar = self.party_header_buttons(bar);
        bar = bar.push(self.chat_toggle());
        components::header_bar(bar)
    }

    /// "Sohbet" toggle of the header: icon + label, neutral fill while open, unread badge
    /// while hidden.
    pub(super) fn chat_toggle(&self) -> Element<'_, Message> {
        let open = self.chat_open();
        let mut label = row![
            icon(Icon::MessageSquare, 16.0, if open { theme::TEXT } else { theme::TEXT_MUTED }),
            text("Sohbet").size(theme::BODY).font(theme::FONT_MEDIUM),
        ]
        .spacing(6)
        .align_y(alignment::Vertical::Center);
        if !open && self.unread > 0 {
            label = label.push(components::unread_badge(self.unread));
        }
        let btn = button(container(label).center_y(Length::Fill))
            .height(theme::CONTROL_H)
            .padding([0, 10])
            .on_press(Message::ToggleChat)
            .style(theme::tab(open));
        components::with_tooltip(btn, if open { "Sohbeti gizle" } else { "Sohbeti göster" }, tooltip::Position::Bottom)
    }
}
