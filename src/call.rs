//! Direct friend calls ("Ara"): pure state machine, no UI and no network.
//!
//! A call is a room invite with ringing semantics. The caller creates (or reuses) a room, sends
//! `CallFriend`, and shows a banner until the friend joins, declines, or [`RING_OUT`] passes.
//! The callee sees one modal at a time. Every time-dependent method takes `now` explicitly so
//! the timeouts are testable.

use std::time::{Duration, Instant};

use lumora_proto::{PeerId, PeerInfo};

/// The caller gives up after this long without an answer.
pub const RING_OUT: Duration = Duration::from_secs(30);
/// An unanswered incoming call disappears after this long. Must stay <= [`RING_OUT`]: the caller
/// abandons its room when its own timer runs out, so the callee must not be able to accept later.
pub const RING_IN: Duration = Duration::from_secs(28);
/// After declining a caller, further calls from the same friend are declined silently this long.
pub const REDIAL_BLOCK: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Msg {
    Accept,
    Decline,
    Cancel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// The room for this call is being created; the invite is not sent yet.
    AwaitingRoom,
    /// The invite was (or is being) sent; waiting for the friend.
    Ringing,
}

#[derive(Debug, Clone)]
pub struct Outgoing {
    pub to: PeerInfo,
    /// Known once the net layer answered with `OutgoingCall`.
    pub call_id: Option<u64>,
    /// The room exists only because of this call.
    pub created_room: bool,
    pub phase: Phase,
    since: Instant,
}

#[derive(Debug, Clone)]
pub struct Incoming {
    pub from: PeerInfo,
    pub call_id: u64,
    pub ticket: String,
    since: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    Declined { busy: bool },
    TimedOut,
    /// Delivery failed (friend offline, ...); the error text is shown separately.
    Failed,
    /// We cancelled, or left the room while ringing.
    Cancelled,
}

/// An outgoing call that ended without the friend joining.
#[derive(Debug, Clone)]
pub struct Finish {
    pub to: PeerInfo,
    pub call_id: Option<u64>,
    pub created_room: bool,
    pub reason: Reason,
    /// The friend may still be ringing: tell them to stop (needs `call_id`).
    pub send_cancel: bool,
    /// `CallFriend` was already sent (its id may still be in flight).
    #[allow(dead_code)]
    pub invite_sent: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IncomingVerdict {
    Ring,
    /// The caller was declined moments ago: answer "reddedildi" silently, show nothing.
    Suppressed,
    /// Another call is already ringing: answer "meşgul" automatically.
    Busy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutgoingAck {
    Tracked,
    /// We cancelled before the id was known: cancel this id right away.
    CancelNow(u64),
    Ignored,
}

#[derive(Debug, Default)]
pub struct TickResult {
    pub finished: Option<Finish>,
    pub incoming_expired: bool,
}

#[derive(Debug, Default)]
pub struct CallState {
    pub outgoing: Option<Outgoing>,
    pub incoming: Option<Incoming>,
    /// Friends whose invite we abandoned (cancel / timeout / room left) before its `OutgoingCall`
    /// arrived. Net answers arrive in command order, so the first answer for a friend in this
    /// list belongs to the abandoned invite and is cancelled right away.
    stale: Vec<PeerId>,
    /// Friends we declined (explicitly) recently: their re-rings are auto-declined.
    declined: Vec<(PeerId, Instant)>,
    last_tick: Option<Instant>,
}

impl CallState {
    pub fn is_active(&self) -> bool {
        self.outgoing.is_some() || self.incoming.is_some()
    }

    // --- caller -------------------------------------------------------------

    /// Starts a call. `created_room`: the room is created for it (invite follows `RoomJoined`).
    /// Returns false if a call is already going on.
    pub fn begin(&mut self, to: PeerInfo, created_room: bool, now: Instant) -> bool {
        if self.outgoing.is_some() {
            return false;
        }
        let phase = if created_room { Phase::AwaitingRoom } else { Phase::Ringing };
        self.outgoing = Some(Outgoing { to, call_id: None, created_room, phase, since: now });
        self.last_tick = Some(now);
        true
    }

    /// The room we waited for exists: returns who to invite now.
    pub fn room_joined(&mut self, now: Instant) -> Option<PeerId> {
        let o = self.outgoing.as_mut()?;
        if o.phase != Phase::AwaitingRoom {
            return None;
        }
        o.phase = Phase::Ringing;
        o.since = now;
        Some(o.to.id.clone())
    }

    /// `OutgoingCall` arrived: the 30 s window starts now.
    pub fn outgoing_call(&mut self, to: &PeerId, call_id: u64, now: Instant) -> OutgoingAck {
        if let Some(i) = self.stale.iter().position(|p| p == to) {
            self.stale.remove(i);
            return OutgoingAck::CancelNow(call_id);
        }
        match &mut self.outgoing {
            Some(o) if &o.to.id == to && o.call_id.is_none() => {
                o.call_id = Some(call_id);
                o.since = now;
                OutgoingAck::Tracked
            }
            _ => OutgoingAck::Ignored,
        }
    }

    /// The room for the outgoing call is still being created (no invite sent yet).
    pub fn awaiting_room(&self) -> bool {
        self.outgoing.as_ref().is_some_and(|o| o.phase == Phase::AwaitingRoom)
    }

    /// Room creation failed while we waited for it: the call fails.
    pub fn room_failed(&mut self) -> Option<Finish> {
        if !self.awaiting_room() {
            return None;
        }
        self.finish(Reason::Failed)
    }

    /// The net layer could not deliver the invite to `to` (`CallFailed`). Answers come in command
    /// order, so a failure that belongs to an abandoned invite (see `stale`) is swallowed.
    pub fn call_failed(&mut self, to: &PeerId) -> Option<Finish> {
        if let Some(i) = self.stale.iter().position(|p| p == to) {
            self.stale.remove(i);
            return None;
        }
        match &self.outgoing {
            Some(o) if &o.to.id == to && o.call_id.is_none() && o.phase == Phase::Ringing => self.finish(Reason::Failed),
            _ => None,
        }
    }

    /// User pressed İptal.
    pub fn cancel(&mut self) -> Option<Finish> {
        self.finish(Reason::Cancelled)
    }

    /// We left / lost the room while ringing.
    pub fn room_left(&mut self) -> Option<Finish> {
        let mut f = self.finish(Reason::Cancelled)?;
        f.created_room = false; // the room is gone already
        Some(f)
    }

    /// The friend declined. Ignores stale answers (other call id).
    pub fn declined(&mut self, by: &PeerId, call_id: u64, busy: bool) -> Option<Finish> {
        match &self.outgoing {
            Some(o) if &o.to.id == by && o.call_id == Some(call_id) => {}
            _ => return None,
        }
        let mut f = self.finish(Reason::Declined { busy })?;
        f.send_cancel = false;
        Some(f)
    }

    /// `peer` appeared in the room: if it is who we called, the call is answered.
    pub fn peer_joined(&mut self, peer: &PeerId) -> bool {
        if self.outgoing.as_ref().is_some_and(|o| &o.to.id == peer) {
            self.outgoing = None;
            return true;
        }
        false
    }

    fn finish(&mut self, reason: Reason) -> Option<Finish> {
        let o = self.outgoing.take()?;
        let invite_sent = o.phase == Phase::Ringing;
        if o.call_id.is_none() && invite_sent && reason != Reason::Failed {
            // The invite may still be in flight: cancel it when its id shows up.
            if self.stale.len() >= 8 {
                self.stale.remove(0);
            }
            self.stale.push(o.to.id.clone());
        }
        Some(Finish {
            send_cancel: o.call_id.is_some(),
            invite_sent,
            to: o.to,
            call_id: o.call_id,
            created_room: o.created_room,
            reason,
        })
    }

    // --- callee -------------------------------------------------------------

    pub fn incoming(&mut self, from: PeerInfo, call_id: u64, ticket: String, now: Instant) -> IncomingVerdict {
        self.declined.retain(|(_, t)| now.saturating_duration_since(*t) < REDIAL_BLOCK);
        if self.declined.iter().any(|(p, _)| *p == from.id) {
            return IncomingVerdict::Suppressed;
        }
        match &self.incoming {
            // Same call re-delivered: keep ringing.
            Some(i) if i.from.id == from.id && i.call_id == call_id => IncomingVerdict::Ring,
            Some(_) => IncomingVerdict::Busy,
            None => {
                self.incoming = Some(Incoming { from, call_id, ticket, since: now });
                self.last_tick = Some(now);
                IncomingVerdict::Ring
            }
        }
    }

    /// The caller cancelled: true if that removed the modal.
    pub fn cancelled(&mut self, from: &PeerId, call_id: u64) -> bool {
        if self.incoming.as_ref().is_some_and(|i| &i.from.id == from && i.call_id == call_id) {
            self.incoming = None;
            return true;
        }
        false
    }

    /// Takes the ringing call (accept).
    pub fn take_incoming(&mut self) -> Option<Incoming> {
        self.incoming.take()
    }

    /// The user declined the ringing call: take it and block re-rings from that friend.
    pub fn decline_incoming(&mut self, now: Instant) -> Option<Incoming> {
        let i = self.incoming.take()?;
        self.declined.retain(|(p, _)| *p != i.from.id);
        self.declined.push((i.from.id.clone(), now));
        Some(i)
    }

    // --- time ---------------------------------------------------------------

    pub fn tick(&mut self, now: Instant) -> TickResult {
        self.last_tick = Some(now);
        let mut r = TickResult::default();
        if self.outgoing.as_ref().is_some_and(|o| now.saturating_duration_since(o.since) >= RING_OUT) {
            r.finished = self.finish(Reason::TimedOut);
        }
        if self.incoming.as_ref().is_some_and(|i| now.saturating_duration_since(i.since) >= RING_IN) {
            self.incoming = None;
            r.incoming_expired = true;
        }
        r
    }

    /// 0..=2: animated dots of "aranıyor…" (advances once per tick).
    pub fn beat(&self) -> usize {
        let since = self
            .incoming
            .as_ref()
            .map(|i| i.since)
            .or_else(|| self.outgoing.as_ref().map(|o| o.since));
        match (since, self.last_tick) {
            (Some(s), Some(t)) => (t.saturating_duration_since(s).as_secs() % 3) as usize,
            _ => 0,
        }
    }
}

/// A room we asked for (`CreateRoom`) for a call that was abandoned before the room arrived.
/// Only the next HOST `RoomJoined` (a `JoinRoom` never yields one) can satisfy it, and only
/// within [`ROOM_CLAIM_TTL`]: a stale claim must never kill a later, legitimate room.
#[derive(Debug, Default)]
pub struct AbandonedRoom {
    pending: Option<(DropAction, Instant)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropAction {
    /// The room is ours and useless: send `LeaveRoom`.
    Leave,
    /// A later `JoinRoom` already supersedes it (the node leaves it itself): just ignore it.
    Skip,
}

pub const ROOM_CLAIM_TTL: Duration = Duration::from_secs(30);

impl AbandonedRoom {
    /// The call was abandoned while its room was still being created.
    pub fn abandon(&mut self, now: Instant) {
        self.pending = Some((DropAction::Leave, now));
    }

    /// We sent a `JoinRoom`: it will tear the abandoned room down by itself, and an extra
    /// `LeaveRoom` would hit the joined room instead.
    pub fn join_sent(&mut self) {
        if let Some((a, _)) = &mut self.pending {
            *a = DropAction::Skip;
        }
    }

    /// Room creation failed (or nothing is coming any more).
    pub fn clear(&mut self) {
        self.pending = None;
    }

    pub fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// A `RoomJoined` arrived: `Some` when it is the abandoned room.
    pub fn on_room_joined(&mut self, is_host: bool, now: Instant) -> Option<DropAction> {
        if !is_host {
            return None;
        }
        let (action, since) = self.pending.take()?;
        (now.saturating_duration_since(since) < ROOM_CLAIM_TTL).then_some(action)
    }
}

/// A room created for a call may be left again only while it is still unused: nobody joined, and
/// the user did not share a screen / start a camera / copy or share the room code in it.
pub fn may_auto_leave(peers_empty: bool, used: bool) -> bool {
    peers_empty && !used
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer(id: &str) -> PeerInfo {
        PeerInfo { id: PeerId(id.into()), name: id.to_uppercase() }
    }

    fn s(secs: u64) -> Duration {
        Duration::from_secs(secs)
    }

    #[test]
    fn caller_flow_creates_room_then_rings() {
        let t0 = Instant::now();
        let mut c = CallState::default();
        assert!(c.begin(peer("a"), true, t0));
        assert!(!c.begin(peer("b"), false, t0), "one call at a time");
        assert_eq!(c.outgoing.as_ref().unwrap().phase, Phase::AwaitingRoom);
        assert_eq!(c.room_joined(t0 + s(2)), Some(PeerId("a".into())));
        assert_eq!(c.room_joined(t0 + s(3)), None);
        assert_eq!(c.outgoing_call(&PeerId("a".into()), 7, t0 + s(3)), OutgoingAck::Tracked);
        assert_eq!(c.outgoing.as_ref().unwrap().call_id, Some(7));
    }

    #[test]
    fn answered_when_friend_joins() {
        let t0 = Instant::now();
        let mut c = CallState::default();
        c.begin(peer("a"), false, t0);
        assert!(!c.peer_joined(&PeerId("x".into())));
        assert!(c.peer_joined(&PeerId("a".into())));
        assert!(c.outgoing.is_none());
        assert!(c.tick(t0 + s(100)).finished.is_none());
    }

    #[test]
    fn decline_finishes_and_ignores_other_ids() {
        let t0 = Instant::now();
        let mut c = CallState::default();
        c.begin(peer("a"), true, t0);
        c.room_joined(t0);
        c.outgoing_call(&PeerId("a".into()), 5, t0);
        assert!(c.declined(&PeerId("a".into()), 6, false).is_none());
        assert!(c.declined(&PeerId("b".into()), 5, false).is_none());
        let f = c.declined(&PeerId("a".into()), 5, true).unwrap();
        assert_eq!(f.reason, Reason::Declined { busy: true });
        assert!(f.created_room && !f.send_cancel);
        assert!(c.outgoing.is_none());
    }

    #[test]
    fn times_out_after_30s_counted_from_the_invite() {
        let t0 = Instant::now();
        let mut c = CallState::default();
        c.begin(peer("a"), true, t0);
        // Room creation took 10 s: the ring window starts at `room_joined`.
        c.room_joined(t0 + s(10));
        c.outgoing_call(&PeerId("a".into()), 9, t0 + s(10));
        assert!(c.tick(t0 + s(39)).finished.is_none());
        let f = c.tick(t0 + s(40)).finished.unwrap();
        assert_eq!(f.reason, Reason::TimedOut);
        assert!(f.send_cancel && f.call_id == Some(9) && f.created_room);
    }

    #[test]
    fn cancel_before_id_cancels_when_it_arrives() {
        let t0 = Instant::now();
        let mut c = CallState::default();
        c.begin(peer("a"), false, t0);
        let f = c.cancel().unwrap();
        assert!(!f.send_cancel && f.call_id.is_none());
        assert_eq!(c.outgoing_call(&PeerId("a".into()), 3, t0), OutgoingAck::CancelNow(3));
        assert_eq!(c.outgoing_call(&PeerId("a".into()), 4, t0), OutgoingAck::Ignored);
    }

    #[test]
    fn cancel_with_id_sends_cancel() {
        let t0 = Instant::now();
        let mut c = CallState::default();
        c.begin(peer("a"), false, t0);
        c.outgoing_call(&PeerId("a".into()), 3, t0);
        let f = c.cancel().unwrap();
        assert!(f.send_cancel && f.call_id == Some(3) && !f.created_room);
    }

    #[test]
    fn call_failed_only_fails_a_matching_pending_invite() {
        let t0 = Instant::now();
        let mut c = CallState::default();
        assert!(c.call_failed(&PeerId("a".into())).is_none());
        c.begin(peer("a"), false, t0);
        assert!(c.call_failed(&PeerId("b".into())).is_none(), "other friend");
        let f = c.call_failed(&PeerId("a".into())).unwrap();
        assert_eq!(f.reason, Reason::Failed);
        // Once the id is known a failure cannot belong to this call.
        c.begin(peer("a"), false, t0);
        c.outgoing_call(&PeerId("a".into()), 1, t0);
        assert!(c.call_failed(&PeerId("a".into())).is_none());
    }

    #[test]
    fn room_creation_failure_fails_only_while_awaiting_room() {
        let t0 = Instant::now();
        let mut c = CallState::default();
        assert!(c.room_failed().is_none());
        c.begin(peer("a"), true, t0);
        assert!(c.awaiting_room());
        let f = c.room_failed().unwrap();
        assert!(f.created_room && !f.invite_sent && f.reason == Reason::Failed);
        // Ringing already: an unrelated room error is not ours.
        c.begin(peer("a"), true, t0);
        c.room_joined(t0);
        assert!(c.room_failed().is_none() && c.outgoing.is_some());
    }

    #[test]
    fn late_outgoing_call_after_timeout_is_cancelled() {
        let t0 = Instant::now();
        let mut c = CallState::default();
        c.begin(peer("a"), false, t0);
        assert_eq!(c.tick(t0 + s(30)).finished.unwrap().reason, Reason::TimedOut);
        assert_eq!(c.outgoing_call(&PeerId("a".into()), 11, t0 + s(31)), OutgoingAck::CancelNow(11));
        assert_eq!(c.outgoing_call(&PeerId("a".into()), 12, t0 + s(31)), OutgoingAck::Ignored);
    }

    #[test]
    fn late_outgoing_call_after_room_left_is_cancelled_and_next_call_unaffected() {
        let t0 = Instant::now();
        let mut c = CallState::default();
        c.begin(peer("a"), false, t0);
        c.room_left().unwrap();
        // A new call to the same friend: the FIRST answer belongs to the abandoned invite.
        c.begin(peer("a"), false, t0);
        assert_eq!(c.outgoing_call(&PeerId("a".into()), 1, t0), OutgoingAck::CancelNow(1));
        assert_eq!(c.outgoing_call(&PeerId("a".into()), 2, t0), OutgoingAck::Tracked);
        assert_eq!(c.outgoing.as_ref().unwrap().call_id, Some(2));
    }

    #[test]
    fn failure_of_an_abandoned_invite_does_not_fail_the_next_call() {
        let t0 = Instant::now();
        let mut c = CallState::default();
        c.begin(peer("a"), false, t0);
        c.cancel().unwrap();
        c.begin(peer("a"), false, t0);
        assert!(c.call_failed(&PeerId("a".into())).is_none(), "belongs to the cancelled invite");
        assert!(c.outgoing.is_some());
        assert!(c.call_failed(&PeerId("a".into())).is_some());
    }

    #[test]
    fn ring_in_never_outlives_ring_out() {
        assert!(RING_IN <= RING_OUT);
    }

    #[test]
    fn declined_caller_is_auto_declined_for_30s() {
        let t0 = Instant::now();
        let mut c = CallState::default();
        assert_eq!(c.incoming(peer("a"), 1, "t".into(), t0), IncomingVerdict::Ring);
        assert!(c.decline_incoming(t0 + s(2)).is_some());
        assert_eq!(c.incoming(peer("a"), 2, "t".into(), t0 + s(5)), IncomingVerdict::Suppressed);
        assert!(c.incoming.is_none(), "no modal");
        assert_eq!(c.incoming(peer("b"), 3, "t".into(), t0 + s(6)), IncomingVerdict::Ring, "others still ring");
        c.take_incoming();
        assert_eq!(c.incoming(peer("a"), 4, "t".into(), t0 + s(31)), IncomingVerdict::Suppressed);
        assert_eq!(c.incoming(peer("a"), 5, "t".into(), t0 + s(32)), IncomingVerdict::Ring, "block over");
    }

    #[test]
    fn leaving_the_room_ends_the_call_without_auto_leave() {
        let t0 = Instant::now();
        let mut c = CallState::default();
        c.begin(peer("a"), true, t0);
        c.room_joined(t0);
        c.outgoing_call(&PeerId("a".into()), 1, t0);
        let f = c.room_left().unwrap();
        assert!(!f.created_room && f.send_cancel);
    }

    #[test]
    fn incoming_busy_cancel_and_expiry() {
        let t0 = Instant::now();
        let mut c = CallState::default();
        assert_eq!(c.incoming(peer("a"), 1, "tk".into(), t0), IncomingVerdict::Ring);
        assert_eq!(c.incoming(peer("a"), 1, "tk".into(), t0), IncomingVerdict::Ring, "duplicate");
        assert_eq!(c.incoming(peer("b"), 2, "tk2".into(), t0), IncomingVerdict::Busy);
        assert_eq!(c.incoming.as_ref().unwrap().from.id, PeerId("a".into()));
        assert!(!c.cancelled(&PeerId("b".into()), 2));
        assert!(!c.cancelled(&PeerId("a".into()), 9));
        assert!(c.cancelled(&PeerId("a".into()), 1));
        assert!(c.incoming.is_none());

        c.incoming(peer("a"), 3, "tk".into(), t0);
        assert!(!c.tick(t0 + s(27)).incoming_expired);
        assert!(c.tick(t0 + s(28)).incoming_expired);
        assert!(c.incoming.is_none());
        assert!(!c.is_active());
    }

    #[test]
    fn accept_takes_the_ticket() {
        let t0 = Instant::now();
        let mut c = CallState::default();
        c.incoming(peer("a"), 1, "tk".into(), t0);
        let i = c.take_incoming().unwrap();
        assert_eq!((i.call_id, i.ticket.as_str()), (1, "tk"));
        assert!(c.take_incoming().is_none());
    }

    #[test]
    fn beat_cycles_per_second() {
        let t0 = Instant::now();
        let mut c = CallState::default();
        c.incoming(peer("a"), 1, "t".into(), t0);
        assert_eq!(c.beat(), 0);
        c.tick(t0 + s(1));
        assert_eq!(c.beat(), 1);
        c.tick(t0 + s(3));
        assert_eq!(c.beat(), 0);
    }

    #[test]
    fn abandoned_room_is_dropped_once_and_only_when_hosted() {
        let t0 = Instant::now();
        let mut r = AbandonedRoom::default();
        assert_eq!(r.on_room_joined(true, t0), None, "nothing abandoned");
        r.abandon(t0);
        assert_eq!(r.on_room_joined(false, t0 + s(1)), None, "a JoinRoom result is never ours");
        assert!(r.is_pending());
        assert_eq!(r.on_room_joined(true, t0 + s(2)), Some(DropAction::Leave));
        assert_eq!(r.on_room_joined(true, t0 + s(3)), None, "consumed: a later room survives");
    }

    #[test]
    fn abandoned_room_claim_expires_and_clears() {
        let t0 = Instant::now();
        let mut r = AbandonedRoom::default();
        r.abandon(t0);
        assert_eq!(r.on_room_joined(true, t0 + s(31)), None, "stale claim must not kill a later room");
        r.abandon(t0);
        r.clear(); // room creation failed
        assert_eq!(r.on_room_joined(true, t0 + s(1)), None);
    }

    #[test]
    fn abandoned_room_is_skipped_when_a_join_supersedes_it() {
        let t0 = Instant::now();
        let mut r = AbandonedRoom::default();
        r.join_sent(); // nothing pending: no-op
        assert!(!r.is_pending());
        r.abandon(t0);
        r.join_sent();
        assert_eq!(r.on_room_joined(true, t0), Some(DropAction::Skip));
    }

    #[test]
    fn auto_leave_only_when_unused_and_empty() {
        assert!(may_auto_leave(true, false));
        assert!(!may_auto_leave(false, false), "somebody joined");
        assert!(!may_auto_leave(true, true), "screen share / camera / code shared");
    }
}
