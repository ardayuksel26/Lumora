//! Watch-party views: overlays, pointers, the stage, header buttons, camera picker field.

use super::*;

use std::time::{Duration, Instant};

use crate::components::party::{PointerView, ReactionView};
use crate::watchparty;

impl State {
    pub(super) fn party_subscription(&self) -> Subscription<Message> {
        let anim = if self.party.animating() {
            iced::time::every(Duration::from_millis(33)).map(|_| Message::Party(PartyMsg::AnimTick))
        } else {
            Subscription::none()
        };
        let mut sinks: Vec<FrameSink> = self.cams.sinks.values().cloned().collect();
        if !(self.fullscreen && self.watching.is_some()) || self.cam_panel_active() {
            sinks.extend(self.cams.local.clone().filter(|_| self.cams.on));
        }
        sinks.sort_by_key(FrameSink::id);
        // Person-tile backdrops animate themselves (time-based redraw requests in
        // `video::backdrop`), so no timer is needed here.
        let cams = video::camera_wakeups(&sinks).map(|()| Message::Party(PartyMsg::CamFrame));
        // While the full-control prompt ignores clicks (arming) the view must redraw once it
        // is ready; while in control mode: heartbeat + leave when the window loses focus.
        let arming = if self.party.host_full.arming(Instant::now()) {
            iced::time::every(Duration::from_millis(100)).map(|_| Message::Party(PartyMsg::AnimTick))
        } else {
            Subscription::none()
        };
        let esc = if self.party.control.on && self.party.control.esc.holding() {
            iced::time::every(Duration::from_millis(100)).map(|_| Message::Party(PartyMsg::EscTick))
        } else {
            Subscription::none()
        };
        let control = if self.party.control.on {
            Subscription::batch([
                iced::time::every(Duration::from_secs(1)).map(|_| Message::Party(PartyMsg::ControlHeartbeat)),
                iced::event::listen_with(|event, _, _| match event {
                    iced::Event::Window(iced::window::Event::Unfocused) => {
                        Some(Message::Party(PartyMsg::WindowUnfocused))
                    }
                    _ => None,
                }),
            ])
        } else {
            Subscription::none()
        };
        Subscription::batch([anim, cams, arming, control, esc])
    }

    // --- views ----------------------------------------------------------------------------

    /// Size of the watched video in pixels (for letterbox-aware pointer mapping).
    pub(super) fn video_dims(&self) -> (f32, f32) {
        if let Some((_, f)) = self.sink.latest() {
            return (f.width as f32, f.height as f32);
        }
        self.watching
            .as_ref()
            .and_then(|p| self.streamers.iter().find(|s| &s.peer == p))
            .map_or((16.0, 9.0), |s| (s.meta.width.max(1) as f32, s.meta.height.max(1) as f32))
    }

    /// Pointers on the watched stream, resolved to their current pose.
    pub(super) fn pointer_views(&self) -> Vec<PointerView> {
        let now = Instant::now();
        self.party
            .pointers
            .marks
            .iter()
            .filter(|m| self.watching.as_ref() == Some(&m.stream_of))
            .filter_map(|m| {
                let (alpha, pulse) = watchparty::pointer_pose(now.saturating_duration_since(m.born))?;
                Some(PointerView {
                    name: m.name.clone(),
                    color: theme::avatar_color(m.color_idx),
                    x: m.x,
                    y: m.y,
                    alpha,
                    pulse,
                })
            })
            .collect()
    }

    /// Floating reactions, toasts and the countdown, when any is active.
    pub(super) fn party_overlay(&self) -> Option<Element<'_, Message>> {
        if !self.has_stage_overlay() {
            return None;
        }
        let now = Instant::now();
        let reactions: Vec<ReactionView> = self
            .party
            .reactions
            .items
            .iter()
            .filter_map(|r| {
                let pose = watchparty::reaction_pose(now.saturating_duration_since(r.born), r.drift)?;
                Some(ReactionView {
                    emoji: r.emoji.clone(),
                    name: ellipsize(&r.name, 14),
                    x: r.x + pose.dx,
                    rise: pose.rise,
                    alpha: pose.alpha,
                })
            })
            .collect();
        let toasts = self.party.toasts.items.iter().map(|(t, _)| t.clone()).collect();
        let countdown = self.party.countdown.and_then(|c| c.frame(now));
        Some(party::stage_overlay(reactions, toasts, countdown))
    }

    pub(super) fn has_stage_overlay(&self) -> bool {
        !self.party.reactions.is_empty() || !self.party.toasts.is_empty() || self.party.countdown.is_some()
    }

    /// `base` with the party overlay on top (fullscreen watching).
    pub(super) fn with_party_overlay<'a>(&'a self, base: Element<'a, Message>) -> Element<'a, Message> {
        match self.party_overlay() {
            Some(o) => stack![base, o].into(),
            None => base,
        }
    }

    /// The stage with reactions / toasts / countdown and the reaction popover on top.
    pub(super) fn stage(&self) -> Element<'_, Message> {
        let mut layers = stack![self.stage_base()];
        if let Some(o) = self.party_overlay() {
            layers = layers.push(o);
        }
        if self.party.reactions_open {
            let bar = container(party::emoji_row(|i| Message::Party(PartyMsg::React(i)), 22.0))
                .padding(6)
                .style(theme::popover);
            layers = layers.push(
                container(bar)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .align_x(alignment::Horizontal::Center)
                    .align_y(alignment::Vertical::Bottom)
                    .padding(10),
            );
        }
        layers.into()
    }

    /// Header buttons: the countdown (remote control lives in the streamer HUD / tile).
    pub(super) fn party_header_buttons<'a>(&self, bar: iced::widget::Row<'a, Message>) -> iced::widget::Row<'a, Message> {
        bar.push(header_button(Icon::Timer, false, "Geri sayım (3-2-1)", Message::Party(PartyMsg::StartCountdown)))
    }
}

/// "Kamera" field of the settings modal.
pub(super) fn camera_field<'a>(m: &'a AudioModal, selected: Option<&str>) -> Element<'a, Message> {
    let list = m.cameras.as_deref().unwrap_or_default();
    let current = selected.and_then(|id| list.iter().find(|d| d.id == id)).cloned();
    let picker = pick_list(camera_choices(list), Some(CameraChoice(current)), |c| Message::Party(PartyMsg::PickCamera(c)))
        .width(Length::Fill)
        .padding([9, 12])
        .text_size(14)
        .style(theme::pick_list_style)
        .menu_style(theme::menu_style);
    let label = if m.cameras.is_none() { "Kamera (yükleniyor…)" } else { "Kamera" };
    field(label, picker)
}
