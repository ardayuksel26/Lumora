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

mod abandoned;

pub use abandoned::*;

#[cfg(test)]
mod tests;
