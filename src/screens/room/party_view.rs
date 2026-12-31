//! Watch-party views: overlays, pointers, the stage, header buttons.

use super::*;

use std::time::{Duration, Instant};

use iced::widget::responsive;

use crate::components::party::{PointerView, ReactionView};
use crate::components::{control_bar, stream_bar};
use crate::watchparty;

impl State {
    pub(super) fn party_subscription(&self) -> Subscription<Message> {
        let anim = if self.party.animating() {
            iced::time::every(Duration::from_millis(33)).map(|_| Message::Party(PartyMsg::AnimTick))
        } else {
            Subscription::none()
        };
        let mut sinks: Vec<FrameSink> = self.cams.sinks.values().cloned().collect();
        if !(self.fullscreen && self.is_watching()) || self.cam_panel_active() {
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
        Subscription::batch([anim, cams, arming, control, esc, self.moderation_subscription()])
    }

    // --- views ----------------------------------------------------------------------------

    /// Size of the watched video in pixels (for letterbox-aware pointer mapping).
    pub(super) fn video_dims(&self) -> (f32, f32) {
        if let Some((_, f)) = self.active_sink().and_then(FrameSink::latest) {
            return (f.width as f32, f.height as f32);
        }
        self.watching()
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
            .filter(|m| self.watching() == Some(&m.stream_of))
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
            layers = layers.push(self.reaction_popup());
        }
        layers.into()
    }

    /// The reaction picker, centred on whichever "Tepki gönder" button opened it.
    fn reaction_popup(&self) -> Element<'_, Message> {
        let from_stream = self.react_above_stream && self.is_watching();
        let shape = self.bar_shape();
        responsive(move |size| {
            // Where the button's centre is, and how far the popover sits above the stage floor.
            let (center, bottom) = if from_stream {
                let bar_w = size.width - 2.0 * multiview::STAGE_PAD;
                let right = stream_bar::react_from_right(bar_w, shape);
                let bar_h = stream_bar::height(bar_w, shape);
                (size.width - multiview::STAGE_PAD - right, multiview::STRIP_AREA_H + bar_h + 8.0)
            } else {
                (size.width / 2.0 + control_bar::reactions_offset(), 4.0)
            };
            let max_left = (size.width - party::EMOJI_POPUP_W - 8.0).max(0.0);
            let left = (center - party::EMOJI_POPUP_W / 2.0).clamp(0.0_f32.min(max_left), max_left);
            container(party::emoji_popup(|i| Message::Party(PartyMsg::React(i))))
                .padding(iced::Padding { top: 0.0, right: 0.0, bottom, left })
                .width(Length::Fill)
                .height(Length::Fill)
                .align_y(alignment::Vertical::Bottom)
                .into()
        })
        .into()
    }

    /// Header buttons: the countdown (remote control lives in the streamer HUD / tile).
    pub(super) fn party_header_buttons<'a>(&self, bar: iced::widget::Row<'a, Message>) -> iced::widget::Row<'a, Message> {
        bar.push(header_button(Icon::Timer, false, "Geri sayım (3-2-1)", Message::Party(PartyMsg::StartCountdown)))
    }
}
