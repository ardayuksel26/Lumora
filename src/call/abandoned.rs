//! Rooms created for a call that was abandoned before the room arrived.

use std::time::{Duration, Instant};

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
