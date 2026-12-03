//! Rate limiting of friends traffic and of the room-wide watch-party messages.

use iroh::PublicKey;
use std::{collections::HashMap, time::{Duration, Instant}};

// ---------------------------------------------------------------------------
// Rate limiting
// ---------------------------------------------------------------------------

pub(super) struct Window {
    pub(super) start: Instant,
    pub(super) count: u32,
}

impl Window {
    pub(super) fn new() -> Self {
        Self { start: Instant::now(), count: 0 }
    }
}

pub(super) fn allow(w: &mut Window, max: u32, period: Duration) -> bool {
    if w.start.elapsed() >= period {
        *w = Window::new();
    }
    w.count += 1;
    w.count <= max
}

/// Rate limits for the room-wide watch-party messages.
pub struct Party {
    pub(super) reactions: HashMap<PublicKey, Window>,
    pub(super) pointers: HashMap<PublicKey, Window>,
    pub(super) last_pointer: Option<Instant>,
    pub(super) rc_requests: HashMap<PublicKey, Instant>,
    pub(super) chats: HashMap<PublicKey, Window>,
    pub(super) typing: HashMap<PublicKey, Window>,
    pub(super) countdowns: HashMap<PublicKey, Instant>,
    pub(super) rc_actions: HashMap<PublicKey, Window>,
    pub(super) voices: HashMap<PublicKey, Window>,
    pub(super) hellos: HashMap<PublicKey, Window>,
    pub(super) byes: HashMap<PublicKey, Instant>,
}

/// Per-peer limiter entries older than this are dropped by [`Party::prune_stale`].
/// Must be >= the longest limiter period (5 s) so pruning never loosens a limit.
pub const PARTY_STALE_AFTER: Duration = Duration::from_secs(30);

impl Party {
    pub fn new() -> Self {
        Self {
            reactions: HashMap::new(),
            pointers: HashMap::new(),
            last_pointer: None,
            rc_requests: HashMap::new(),
            chats: HashMap::new(),
            typing: HashMap::new(),
            countdowns: HashMap::new(),
            rc_actions: HashMap::new(),
            voices: HashMap::new(),
            hellos: HashMap::new(),
            byes: HashMap::new(),
        }
    }

    /// Drops per-peer limiter state not touched for `max_age`. Pruning is by age (not on
    /// `Bye`/disconnect) so a peer cannot reset its own limits by leaving and re-joining.
    pub fn prune_stale(&mut self, max_age: Duration) {
        fn win(m: &mut HashMap<PublicKey, Window>, max_age: Duration) {
            m.retain(|_, w| w.start.elapsed() < max_age);
        }
        fn inst(m: &mut HashMap<PublicKey, Instant>, max_age: Duration) {
            m.retain(|_, t| t.elapsed() < max_age);
        }
        win(&mut self.reactions, max_age);
        win(&mut self.pointers, max_age);
        win(&mut self.chats, max_age);
        win(&mut self.typing, max_age);
        win(&mut self.rc_actions, max_age);
        win(&mut self.voices, max_age);
        win(&mut self.hellos, max_age);
        inst(&mut self.rc_requests, max_age);
        inst(&mut self.countdowns, max_age);
        inst(&mut self.byes, max_age);
    }

    /// Receive side: at most 10 Hello per second per sender. (A node legitimately answers every
    /// NeighborUp and every first Hello with a Hello, so joins of many peers burst above 3/s;
    /// Hello handling is idempotent and cheap, the cap only bounds abuse.)
    pub fn allow_hello(&mut self, from: PublicKey) -> bool {
        allow(self.hellos.entry(from).or_insert_with(Window::new), 10, Duration::from_secs(1))
    }

    /// Receive side: at most one Bye per 2 s per sender (excess Byes are ignored).
    pub fn allow_bye(&mut self, from: PublicKey) -> bool {
        let now = Instant::now();
        match self.byes.get(&from) {
            Some(t) if now.duration_since(*t) < Duration::from_secs(2) => false,
            _ => {
                self.byes.insert(from, now);
                true
            }
        }
    }

    /// Receive side: at most 10 chat messages per 5 s per sender.
    pub fn allow_chat(&mut self, from: PublicKey) -> bool {
        allow(self.chats.entry(from).or_insert_with(Window::new), 10, Duration::from_secs(5))
    }

    /// Receive side: at most 5 typing updates per second per sender.
    pub fn allow_typing(&mut self, from: PublicKey) -> bool {
        allow(self.typing.entry(from).or_insert_with(Window::new), 5, Duration::from_secs(1))
    }

    /// Receive side: at most one countdown per 3 s per sender.
    pub fn allow_countdown(&mut self, from: PublicKey) -> bool {
        let now = Instant::now();
        match self.countdowns.get(&from) {
            Some(t) if now.duration_since(*t) < Duration::from_secs(3) => false,
            _ => {
                self.countdowns.insert(from, now);
                true
            }
        }
    }

    /// Receive side: at most 3 remote-control actions per second per sender.
    pub fn allow_rc_action(&mut self, from: PublicKey) -> bool {
        allow(self.rc_actions.entry(from).or_insert_with(Window::new), 3, Duration::from_secs(1))
    }

    /// Receive side: at most 10 voice-state updates per second per sender.
    pub fn allow_voice(&mut self, from: PublicKey) -> bool {
        allow(self.voices.entry(from).or_insert_with(Window::new), 10, Duration::from_secs(1))
    }

    /// Receive side: at most ~5 reactions per second per sender.
    pub fn allow_reaction(&mut self, from: PublicKey) -> bool {
        allow(self.reactions.entry(from).or_insert_with(Window::new), 5, Duration::from_secs(1))
    }

    /// Receive side: at most ~30 pointer updates per second per sender.
    pub fn allow_pointer(&mut self, from: PublicKey) -> bool {
        allow(self.pointers.entry(from).or_insert_with(Window::new), 30, Duration::from_secs(1))
    }

    /// Receive side: at most one remote-control access request per 5 s per sender.
    pub fn allow_rc_request(&mut self, from: PublicKey) -> bool {
        let now = Instant::now();
        match self.rc_requests.get(&from) {
            Some(t) if now.duration_since(*t) < Duration::from_secs(5) => false,
            _ => {
                self.rc_requests.insert(from, now);
                true
            }
        }
    }

    /// Send side: at most 20 pointer updates per second.
    pub fn may_send_pointer(&mut self) -> bool {
        let ok = self.last_pointer.is_none_or(|t| t.elapsed() >= Duration::from_millis(50));
        if ok {
            self.last_pointer = Some(Instant::now());
        }
        ok
    }
}
