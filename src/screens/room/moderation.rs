//! Host moderation ("Odadan çıkar", "Yeni kod") and the room notices around it.

use std::time::Instant;

use super::*;
use crate::components::room_notice;

/// How long "Oda taşınıyor…" waits for `RoomMoved` before giving up.
const MOVE_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone)]
pub enum ModMsg {
    /// "Odadan çıkar" on a participant: ask first.
    AskKick(PeerId),
    /// "Yeni kod": ask first.
    AskRotate,
    Confirm,
    Cancel,
    /// Close button of the clock-skew warning.
    DismissSkew,
    /// While a move is pending: notices the new code or the timeout.
    Tick,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Confirm {
    Kick(PeerId),
    Rotate,
}

#[derive(Debug, Default)]
pub(super) struct Moderation {
    confirm: Option<Confirm>,
    /// The code we are moving away from and since when.
    moving: Option<(String, Instant)>,
}

impl State {
    /// The host asked for a new code and it has not arrived yet.
    pub(super) fn is_moving(&self) -> bool {
        self.moderation
            .moving
            .as_ref()
            .is_some_and(|(from, since)| *from == self.ticket && since.elapsed() < MOVE_TIMEOUT)
    }

    pub(super) fn moderation_update(&mut self, msg: ModMsg, commands: &UnboundedSender<NetCommand>) -> Task<Message> {
        match msg {
            ModMsg::AskKick(peer) => {
                if self.is_host && !self.is_moving() {
                    self.popover = None;
                    self.moderation.confirm = Some(Confirm::Kick(peer));
                }
            }
            ModMsg::AskRotate => {
                if self.is_host && !self.is_moving() {
                    self.moderation.confirm = Some(Confirm::Rotate);
                }
            }
            ModMsg::Cancel => self.moderation.confirm = None,
            ModMsg::Confirm => {
                let Some(confirm) = self.moderation.confirm.take() else { return Task::none() };
                let command = match confirm {
                    // They may have left while the dialog was open.
                    Confirm::Kick(peer) if self.peers.iter().any(|p| p.id == peer) => NetCommand::KickPeer { peer },
                    Confirm::Kick(_) => return Task::none(),
                    Confirm::Rotate => NetCommand::RotateRoomCode,
                };
                if self.is_host {
                    self.moderation.moving = Some((self.ticket.clone(), Instant::now()));
                    let _ = commands.send(command);
                }
            }
            ModMsg::DismissSkew => self.clock_skew = None,
            ModMsg::Tick => {
                if let Some((from, since)) = &self.moderation.moving {
                    if *from != self.ticket {
                        self.moderation.moving = None;
                    } else if since.elapsed() >= MOVE_TIMEOUT {
                        self.moderation.moving = None;
                        self.push_item(ChatItem::System(
                            "Oda taşınamadı, eski kod hâlâ geçerli olabilir. Tekrar deneyebilirsin.".into(),
                        ));
                        return scroll_to_end();
                    }
                }
            }
        }
        Task::none()
    }

    /// Escape closes the dialog first; true if one was open.
    pub(super) fn cancel_confirm(&mut self) -> bool {
        self.moderation.confirm.take().is_some()
    }

    pub(super) fn moderation_subscription(&self) -> Subscription<Message> {
        if self.moderation.moving.is_some() {
            iced::time::every(Duration::from_millis(500)).map(|_| Message::Moderation(ModMsg::Tick))
        } else {
            Subscription::none()
        }
    }

    /// The open confirm dialog, if any.
    pub(super) fn confirm_view(&self) -> Option<Element<'_, Message>> {
        let (yes, no) = (Message::Moderation(ModMsg::Confirm), Message::Moderation(ModMsg::Cancel));
        Some(match self.moderation.confirm.as_ref()? {
            Confirm::Kick(id) => {
                let peer = self.peers.iter().find(|p| &p.id == id)?;
                room_notice::confirm_dialog(
                    format!("{} odadan çıkarılsın mı?", ellipsize(&peer.name, 24)),
                    "Oda yeni bir koda taşınır, eski kod geçersiz olur.",
                    "Odadan çıkar",
                    true,
                    yes,
                    no,
                )
            }
            Confirm::Rotate => room_notice::confirm_dialog(
                "Oda kodu yenilensin mi?".into(),
                "Odadakiler otomatik taşınır, eski kod çalışmaz.",
                "Kodu yenile",
                false,
                yes,
                no,
            ),
        })
    }

    /// The clock-skew warning, if the network layer reported one.
    pub(super) fn skew_banner(&self) -> Option<Element<'_, Message>> {
        let (peer, ahead) = self.clock_skew.as_ref()?;
        let name = self.name_of(peer);
        Some(room_notice::clock_banner(&ellipsize(&name, 24), *ahead, Message::Moderation(ModMsg::DismissSkew)))
    }

    /// DEV-ONLY (LUMORA_DEBUG_AUTOPLAY): the kick / new-code dialog, the pending move and the
    /// clock warning.
    pub fn debug_moderation(&mut self, mode: &str, peer: PeerId) {
        if mode.starts_with("kick") {
            self.moderation.confirm = Some(Confirm::Kick(peer.clone()));
        }
        if mode.starts_with("rotate") {
            self.moderation.confirm = Some(Confirm::Rotate);
        }
        if mode.starts_with("moving") {
            self.moderation.moving = Some((self.ticket.clone(), Instant::now()));
        }
        if mode.contains("skew") {
            self.clock_skew = Some((peer, 300));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn room(is_host: bool) -> State {
        let p = |id: &str, name: &str| PeerInfo { id: PeerId(id.into()), name: name.into() };
        State::new("old".into(), is_host, p("me", "Ben"), vec![p("a", "Ali")], Settings::default())
    }

    fn send(st: &mut State, tx: &UnboundedSender<NetCommand>, m: ModMsg) {
        let _ = st.moderation_update(m, tx);
    }

    #[test]
    fn kick_is_sent_only_after_confirming() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut st = room(true);
        send(&mut st, &tx, ModMsg::AskKick(PeerId("a".into())));
        assert!(st.confirm_view().is_some());
        assert!(rx.try_recv().is_err());
        send(&mut st, &tx, ModMsg::Cancel);
        send(&mut st, &tx, ModMsg::Confirm);
        assert!(rx.try_recv().is_err(), "a cancelled dialog sends nothing");

        send(&mut st, &tx, ModMsg::AskKick(PeerId("a".into())));
        send(&mut st, &tx, ModMsg::Confirm);
        assert!(matches!(rx.try_recv(), Ok(NetCommand::KickPeer { peer }) if peer.0 == "a"));
        assert!(st.is_moving());
        // Nothing else can be started while the room moves.
        send(&mut st, &tx, ModMsg::AskRotate);
        assert!(st.confirm_view().is_none());
        // The new code arrives.
        st.ticket = "new".into();
        assert!(!st.is_moving());
        send(&mut st, &tx, ModMsg::Tick);
        assert!(st.moderation.moving.is_none());
    }

    #[test]
    fn a_move_without_answer_times_out() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut st = room(true);
        send(&mut st, &tx, ModMsg::AskRotate);
        send(&mut st, &tx, ModMsg::Confirm);
        assert!(matches!(rx.try_recv(), Ok(NetCommand::RotateRoomCode)));
        let long_ago = Instant::now().checked_sub(MOVE_TIMEOUT).expect("uptime");
        st.moderation.moving = Some(("old".into(), long_ago));
        assert!(!st.is_moving());
        send(&mut st, &tx, ModMsg::Tick);
        assert!(st.moderation.moving.is_none() && !st.chat.is_empty());
    }

    #[test]
    fn guests_and_departed_peers_send_nothing() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut guest = room(false);
        send(&mut guest, &tx, ModMsg::AskRotate);
        send(&mut guest, &tx, ModMsg::AskKick(PeerId("a".into())));
        assert!(guest.confirm_view().is_none());
        let mut host = room(true);
        send(&mut host, &tx, ModMsg::AskKick(PeerId("a".into())));
        host.peers.clear();
        assert!(host.confirm_view().is_none());
        send(&mut host, &tx, ModMsg::Confirm);
        assert!(rx.try_recv().is_err() && !host.is_moving());
    }
}
