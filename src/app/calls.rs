//! Direct friend calls ("Ara"): starting, answering, ringing out and tidying up.

use super::*;

use std::time::Instant;

use iced::Task;
use lumora_proto::{NetCommand, NetEvent, PeerId, PeerInfo};

use crate::call;

impl App {
    // --- direct calls ("Ara") --------------------------------------------------
    // Sequencing lives here, not in the net layer: the app creates the room, remembers the
    // pending call (`calls`), and sends `CallFriend` once `RoomJoined` arrives.

    pub(super) fn start_call(&mut self, to: PeerId) -> Task<Message> {
        let Some(f) = self.friends.friends.iter().find(|f| f.id == to && f.status == lumora_proto::FriendStatus::Friend) else {
            return Task::none();
        };
        if !f.online {
            self.friends.notice("Arkadaşın çevrimdışı", Instant::now());
            return Task::none();
        }
        let info = PeerInfo { id: f.id.clone(), name: f.display_name().to_string() };
        let in_room = self.room.is_some();
        if !self.calls.begin(info, !in_room, Instant::now()) {
            return Task::none();
        }
        if in_room {
            self.send_friend_command(NetCommand::CallFriend { to });
        } else {
            self.display_name = self.friends.profile_name().to_string();
            self.home.busy = true;
            let display_name = self.display_name.clone();
            let _ = self.commands.send(NetCommand::CreateRoom { display_name });
        }
        Task::none()
    }

    pub(super) fn on_call_msg(&mut self, msg: call::Msg) -> Task<Message> {
        match msg {
            call::Msg::Cancel => match self.calls.cancel() {
                Some(f) => self.finish_call(f),
                None => Task::none(),
            },
            call::Msg::Decline => {
                if let Some(i) = self.calls.decline_incoming(Instant::now()) {
                    self.send_friend_command(NetCommand::DeclineCall { from: i.from.id, call_id: i.call_id, busy: false });
                }
                Task::none()
            }
            call::Msg::Accept => {
                let Some(i) = self.calls.take_incoming() else { return Task::none() };
                // Whatever we were ringing is over once we move to the caller's room (CancelCall is
                // sent when the id is known; a late `OutgoingCall` is cancelled on arrival).
                let mut tasks = Vec::new();
                if self.calls.awaiting_room() {
                    // Our CreateRoom is still in flight: its room is superseded by the join below.
                    self.room_drop.abandon(Instant::now());
                }
                if let Some(mut f) = self.calls.cancel() {
                    f.created_room = false;
                    tasks.push(self.finish_call(f));
                }
                tasks.push(self.join_ticket(i.ticket));
                Task::batch(tasks)
            }
        }
    }

    pub(super) fn on_call_tick(&mut self) -> Task<Message> {
        let r = self.calls.tick(Instant::now());
        match r.finished {
            Some(f) => self.finish_call(f),
            None => Task::none(),
        }
    }

    /// An outgoing call ended without the friend joining: tell them, inform us, tidy the room.
    pub(super) fn finish_call(&mut self, f: call::Finish) -> Task<Message> {
        if f.send_cancel
            && let Some(call_id) = f.call_id
        {
            self.send_friend_command(NetCommand::CancelCall { to: f.to.id.clone(), call_id });
        }
        let now = Instant::now();
        match f.reason {
            call::Reason::Declined { busy: false } => self.friends.notice(format!("{} aramayı reddetti", f.to.name), now),
            call::Reason::Declined { busy: true } => self.friends.notice(format!("{} meşgul", f.to.name), now),
            call::Reason::TimedOut => self.friends.notice(format!("{} cevap vermedi", f.to.name), now),
            call::Reason::Failed | call::Reason::Cancelled => {}
        }
        let peers_empty = self.room.as_ref().map(|r| r.peers.is_empty());
        match after_call(&f, peers_empty, self.room_used) {
            AfterCall::Keep => {}
            AfterCall::Leave => {
                if let Some(mut room) = self.room.take() {
                    let _ = self.commands.send(NetCommand::LeaveRoom);
                    return room.teardown(&mut self.media).map(Message::Room);
                }
            }
            AfterCall::DropPending => {
                self.room_drop.abandon(now);
                self.home.busy = false;
            }
        }
        Task::none()
    }

    pub(super) fn on_call_event(&mut self, event: NetEvent) -> Task<Message> {
        let now = Instant::now();
        match event {
            NetEvent::OutgoingCall { to, call_id } => {
                if let call::OutgoingAck::CancelNow(id) = self.calls.outgoing_call(&to, call_id, now) {
                    self.send_friend_command(NetCommand::CancelCall { to, call_id: id });
                }
                Task::none()
            }
            NetEvent::IncomingCall { from, call_id, ticket } => {
                match self.calls.incoming(from.clone(), call_id, ticket, now) {
                    call::IncomingVerdict::Ring => {}
                    call::IncomingVerdict::Busy => {
                        self.send_friend_command(NetCommand::DeclineCall { from: from.id, call_id, busy: true });
                    }
                    // Declined moments ago: decline again without bothering the user.
                    call::IncomingVerdict::Suppressed => {
                        self.send_friend_command(NetCommand::DeclineCall { from: from.id, call_id, busy: false });
                    }
                }
                Task::none()
            }
            NetEvent::CallCancelled { from, call_id } => {
                self.calls.cancelled(&from, call_id);
                Task::none()
            }
            NetEvent::CallFailed { to, reason } => match self.calls.call_failed(&to) {
                Some(f) => {
                    self.friends.notice(reason, now);
                    self.finish_call(f)
                }
                None => Task::none(),
            },
            NetEvent::CallDeclined { by, call_id, busy } => match self.calls.declined(&by.id, call_id, busy) {
                Some(f) => self.finish_call(f),
                None => Task::none(),
            },
            _ => Task::none(),
        }
    }
}

/// What happens to the room once an outgoing call ended without an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AfterCall {
    /// Stay where we are: we called from an existing room, or it is worth keeping.
    Keep,
    /// The room only existed for this call, nobody joined and the user did not start using it
    /// (share / camera / room code): go back.
    Leave,
    /// Still being created: drop exactly that room when it arrives.
    DropPending,
}

/// `peers_empty`: `None` while we are not in a room.
fn after_call(f: &call::Finish, peers_empty: Option<bool>, used: bool) -> AfterCall {
    if !f.created_room {
        return AfterCall::Keep;
    }
    match peers_empty {
        Some(empty) if call::may_auto_leave(empty, used) => AfterCall::Leave,
        // A failed creation has nothing coming, so no claim is made.
        None if f.reason != call::Reason::Failed => AfterCall::DropPending,
        _ => AfterCall::Keep,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::call::{Finish, RING_OUT};

    fn friend() -> PeerInfo {
        PeerInfo { id: PeerId("a".into()), name: "A".into() }
    }

    /// Rings from a room we are already in (`created_room = false`) and ends the call with `end`.
    fn in_room_call(end: impl FnOnce(&mut CallState, Instant) -> Option<Finish>) -> Finish {
        let t0 = Instant::now();
        let mut c = CallState::default();
        assert!(c.begin(friend(), false, t0));
        assert!(c.outgoing.is_some(), "banner shows");
        c.outgoing_call(&friend().id, 1, t0);
        let f = end(&mut c, t0).expect("call ended");
        assert!(c.outgoing.is_none(), "banner gone");
        f
    }

    #[test]
    fn declined_or_unanswered_call_from_a_room_keeps_the_room() {
        let declined = in_room_call(|c, _| c.declined(&friend().id, 1, false));
        let busy = in_room_call(|c, _| c.declined(&friend().id, 1, true));
        let timed_out = in_room_call(|c, t0| c.tick(t0 + RING_OUT).finished);
        let cancelled = in_room_call(|c, _| c.cancel());
        for f in [declined, busy, timed_out, cancelled] {
            // Alone in the unused room is exactly the case a call-created room would be left.
            assert_eq!(after_call(&f, Some(true), false), AfterCall::Keep, "{:?}", f.reason);
            assert_eq!(after_call(&f, Some(false), true), AfterCall::Keep);
        }
    }

    #[test]
    fn a_room_made_for_the_call_is_left_only_while_unused() {
        let t0 = Instant::now();
        let mut c = CallState::default();
        c.begin(friend(), true, t0);
        let f = c.cancel().unwrap();
        assert_eq!(after_call(&f, Some(true), false), AfterCall::Leave);
        assert_eq!(after_call(&f, Some(true), true), AfterCall::Keep);
        assert_eq!(after_call(&f, Some(false), false), AfterCall::Keep);
        assert_eq!(after_call(&f, None, false), AfterCall::DropPending);
    }
}
