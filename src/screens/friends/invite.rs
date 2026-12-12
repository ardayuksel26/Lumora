//! Pure logic of the "invite a friend into this room" list: which friends can be invited,
//! who is already in the room, and the per-friend anti-spam cooldown.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use lumora_proto::{FriendInfo, FriendStatus, PeerId};

/// After sending an invite, the friend's button shows "Gönderildi" for this long.
pub const INVITE_COOLDOWN: Duration = Duration::from_secs(12);

/// What the invite list shows for one friend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InviteState {
    /// Already a participant of this room: "Odada", disabled.
    InRoom,
    /// Not reachable right now: disabled.
    Offline,
    /// An invite went out recently: "Gönderildi", disabled until the cooldown ends.
    Sent,
    /// Can be invited.
    Available,
}

/// Remembers when each friend was last invited.
#[derive(Debug, Default)]
pub struct InviteCooldown {
    sent: HashMap<PeerId, Instant>,
}

impl InviteCooldown {
    pub fn mark_sent(&mut self, id: PeerId, now: Instant) {
        self.sent.insert(id, now);
    }

    pub fn is_cooling(&self, id: &PeerId, now: Instant) -> bool {
        self.sent.get(id).is_some_and(|t| now.saturating_duration_since(*t) < INVITE_COOLDOWN)
    }

    /// Drops expired entries.
    pub fn prune(&mut self, now: Instant) {
        self.sent.retain(|_, t| now.saturating_duration_since(*t) < INVITE_COOLDOWN);
    }

    pub fn is_empty(&self) -> bool {
        self.sent.is_empty()
    }

    pub fn clear(&mut self) {
        self.sent.clear();
    }
}

/// State of one friend in the invite list.
pub fn invite_state(f: &FriendInfo, in_room: &HashSet<PeerId>, cooldown: &InviteCooldown, now: Instant) -> InviteState {
    if in_room.contains(&f.id) {
        InviteState::InRoom
    } else if !f.online {
        InviteState::Offline
    } else if cooldown.is_cooling(&f.id, now) {
        InviteState::Sent
    } else {
        InviteState::Available
    }
}

/// All friends (not pending requests) with their invite state. Invitable ones first, then
/// "Gönderildi", then "Odada", then offline; ties by name.
pub fn invite_rows<'a>(
    list: &'a [FriendInfo],
    in_room: &HashSet<PeerId>,
    cooldown: &InviteCooldown,
    now: Instant,
) -> Vec<(&'a FriendInfo, InviteState)> {
    let mut out: Vec<(&FriendInfo, InviteState)> = list
        .iter()
        .filter(|f| f.status == FriendStatus::Friend)
        .map(|f| (f, invite_state(f, in_room, cooldown, now)))
        .collect();
    out.sort_by_key(|(f, s)| {
        let group = match s {
            InviteState::Available => 0,
            InviteState::Sent => 1,
            InviteState::InRoom => 2,
            InviteState::Offline => 3,
        };
        (group, f.display_name().to_lowercase())
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn friend(id: &str, name: &str, status: FriendStatus, online: bool) -> FriendInfo {
        FriendInfo {
            id: PeerId(id.into()),
            name: name.into(),
            status,
            online,
            in_room: false,
            unread: 0,
            avatar: None,
            nickname: None,
        }
    }

    fn pid(s: &str) -> PeerId {
        PeerId(s.into())
    }

    #[test]
    fn cooldown_expires_after_the_window() {
        let t0 = Instant::now();
        let mut c = InviteCooldown::default();
        assert!(!c.is_cooling(&pid("a"), t0));
        c.mark_sent(pid("a"), t0);
        assert!(c.is_cooling(&pid("a"), t0 + Duration::from_secs(5)));
        assert!(!c.is_cooling(&pid("b"), t0 + Duration::from_secs(5)));
        assert!(!c.is_cooling(&pid("a"), t0 + INVITE_COOLDOWN));
        c.prune(t0 + INVITE_COOLDOWN);
        assert!(c.is_empty());
    }

    #[test]
    fn state_priority_is_room_then_offline_then_sent() {
        let t0 = Instant::now();
        let mut c = InviteCooldown::default();
        c.mark_sent(pid("a"), t0);
        let in_room: HashSet<PeerId> = [pid("r")].into_iter().collect();
        let on = friend("a", "A", FriendStatus::Friend, true);
        let off = friend("o", "O", FriendStatus::Friend, false);
        let room = friend("r", "R", FriendStatus::Friend, false);
        let free = friend("f", "F", FriendStatus::Friend, true);
        assert_eq!(invite_state(&on, &in_room, &c, t0), InviteState::Sent);
        assert_eq!(invite_state(&off, &in_room, &c, t0), InviteState::Offline);
        assert_eq!(invite_state(&room, &in_room, &c, t0), InviteState::InRoom);
        assert_eq!(invite_state(&free, &in_room, &c, t0), InviteState::Available);
        let later = t0 + INVITE_COOLDOWN;
        assert_eq!(invite_state(&on, &in_room, &c, later), InviteState::Available);
    }

    #[test]
    fn rows_skip_pending_and_sort_by_availability() {
        let t0 = Instant::now();
        let mut c = InviteCooldown::default();
        c.mark_sent(pid("s"), t0);
        let in_room: HashSet<PeerId> = [pid("r")].into_iter().collect();
        let list = vec![
            friend("o", "Ali", FriendStatus::Friend, false),
            friend("r", "Bora", FriendStatus::Friend, true),
            friend("s", "Can", FriendStatus::Friend, true),
            friend("z", "Zeynep", FriendStatus::Friend, true),
            friend("d", "Deniz", FriendStatus::Friend, true),
            friend("p", "Pending", FriendStatus::IncomingRequest, true),
        ];
        let rows = invite_rows(&list, &in_room, &c, t0);
        let got: Vec<(&str, InviteState)> = rows.iter().map(|(f, s)| (f.name.as_str(), *s)).collect();
        assert_eq!(
            got,
            [
                ("Deniz", InviteState::Available),
                ("Zeynep", InviteState::Available),
                ("Can", InviteState::Sent),
                ("Bora", InviteState::InRoom),
                ("Ali", InviteState::Offline),
            ]
        );
    }
}
