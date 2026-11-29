//! Pure state machines of the remote-control access flow.
//!
//! Viewer side: [`ViewerAccess`] tracks my request to a streamer
//! (none -> pending -> granted / denied). Streamer side: [`HostAccess`] holds
//! the "Kumanda" mode, the queue of open requests and the granted viewers.

use std::collections::{HashMap, VecDeque};

use lumora_proto::PeerId;

// --- viewer side ------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AccessState {
    #[default]
    None,
    /// Request sent, waiting for the streamer.
    Pending,
    Granted,
}

/// What the viewer should be told after an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessOutcome {
    Granted,
    /// The request was declined.
    Denied,
    /// A previously granted access was taken back.
    Revoked,
}

/// My access state per streamer.
#[derive(Debug, Default)]
pub struct ViewerAccess {
    map: HashMap<PeerId, AccessState>,
}

impl ViewerAccess {
    pub fn state(&self, streamer: &PeerId) -> AccessState {
        self.map.get(streamer).copied().unwrap_or_default()
    }

    /// `true` when a request must be sent (nothing pending / granted yet).
    pub fn request(&mut self, streamer: &PeerId) -> bool {
        if self.state(streamer) != AccessState::None {
            return false;
        }
        self.map.insert(streamer.clone(), AccessState::Pending);
        true
    }

    /// Applies the streamer's answer; `None` when it changes nothing worth telling.
    pub fn on_response(&mut self, streamer: &PeerId, granted: bool) -> Option<AccessOutcome> {
        let before = self.state(streamer);
        if granted {
            self.map.insert(streamer.clone(), AccessState::Granted);
            return (before != AccessState::Granted).then_some(AccessOutcome::Granted);
        }
        self.map.remove(streamer);
        match before {
            AccessState::Granted => Some(AccessOutcome::Revoked),
            AccessState::Pending => Some(AccessOutcome::Denied),
            AccessState::None => None,
        }
    }

    /// Forget everything about `streamer` (stream ended / left).
    pub fn forget(&mut self, streamer: &PeerId) {
        self.map.remove(streamer);
    }

    /// May I send media keys? `everyone` = the streamer's meta allows all viewers.
    pub fn can_control(&self, streamer: &PeerId, everyone: bool) -> bool {
        everyone || self.state(streamer) == AccessState::Granted
    }
}

// --- streamer side ----------------------------------------------------------------

/// The streamer's "Kumanda" setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RemoteMode {
    /// Nobody may control; requests are declined.
    Off,
    /// Viewers may ask; only granted viewers control.
    #[default]
    Selected,
    /// Every viewer may control.
    Everyone,
}

impl RemoteMode {
    pub const ALL: [RemoteMode; 3] = [RemoteMode::Off, RemoteMode::Selected, RemoteMode::Everyone];

    pub fn label(self) -> &'static str {
        match self {
            RemoteMode::Off => "Kapalı",
            RemoteMode::Selected => "Seçilenler",
            RemoteMode::Everyone => "Herkes",
        }
    }
}

/// What to do with an incoming request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestAction {
    /// Queued; the prompt shows it.
    Queued,
    /// Answer "no" right away (mode is off).
    AutoDeny,
    /// Nothing to do (duplicate, already granted, or everybody may control).
    Ignore,
}

#[derive(Debug, Default)]
pub struct HostAccess {
    pub mode: RemoteMode,
    queue: VecDeque<PeerId>,
    granted: Vec<PeerId>,
}

impl HostAccess {
    pub fn on_request(&mut self, from: &PeerId) -> RequestAction {
        match self.mode {
            RemoteMode::Off => RequestAction::AutoDeny,
            RemoteMode::Everyone => RequestAction::Ignore,
            RemoteMode::Selected => {
                if self.granted.contains(from) || self.queue.contains(from) {
                    RequestAction::Ignore
                } else {
                    self.queue.push_back(from.clone());
                    RequestAction::Queued
                }
            }
        }
    }

    /// The request the prompt shows now.
    pub fn current(&self) -> Option<&PeerId> {
        self.queue.front()
    }

    /// Requests waiting behind the current one.
    pub fn waiting(&self) -> usize {
        self.queue.len().saturating_sub(1)
    }

    /// Answers `to`'s request (or revokes with `granted = false`).
    pub fn respond(&mut self, to: &PeerId, granted: bool) {
        self.queue.retain(|p| p != to);
        self.granted.retain(|p| p != to);
        if granted {
            self.granted.push(to.clone());
        }
    }

    pub fn granted(&self) -> &[PeerId] {
        &self.granted
    }

    /// A viewer left: drop their request and grant.
    pub fn forget(&mut self, peer: &PeerId) {
        self.queue.retain(|p| p != peer);
        self.granted.retain(|p| p != peer);
    }

    /// Switches the mode; returns the viewers whose grant must be revoked.
    /// Everyone: grants and open requests are moot, the request prompt closes.
    pub fn set_mode(&mut self, mode: RemoteMode) -> Vec<PeerId> {
        self.mode = mode;
        match mode {
            RemoteMode::Selected => Vec::new(),
            RemoteMode::Off => {
                self.queue.clear();
                std::mem::take(&mut self.granted)
            }
            RemoteMode::Everyone => {
                self.queue.clear();
                Vec::new()
            }
        }
    }

    /// May `from` press media keys on my screen?
    pub fn allows(&self, from: &PeerId) -> bool {
        match self.mode {
            RemoteMode::Off => false,
            RemoteMode::Everyone => true,
            RemoteMode::Selected => self.granted.contains(from),
        }
    }

    /// Stream stopped: forget everything (the mode is kept).
    pub fn clear(&mut self) {
        self.queue.clear();
        self.granted.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pid(s: &str) -> PeerId {
        PeerId(s.into())
    }

    #[test]
    fn viewer_request_flow() {
        let mut v = ViewerAccess::default();
        let s = pid("deniz");
        assert_eq!(v.state(&s), AccessState::None);
        assert!(!v.can_control(&s, false));
        assert!(v.request(&s));
        assert_eq!(v.state(&s), AccessState::Pending);
        assert!(!v.request(&s), "no second request while pending");
        assert_eq!(v.on_response(&s, true), Some(AccessOutcome::Granted));
        assert!(v.can_control(&s, false));
        assert_eq!(v.on_response(&s, true), None);
        assert!(!v.request(&s), "already granted");
        assert_eq!(v.on_response(&s, false), Some(AccessOutcome::Revoked));
        assert!(!v.can_control(&s, false));
        assert!(v.request(&s), "may ask again after losing access");
        assert_eq!(v.on_response(&s, false), Some(AccessOutcome::Denied));
        assert_eq!(v.state(&s), AccessState::None);
        assert_eq!(v.on_response(&s, false), None);
    }

    #[test]
    fn everyone_flag_enables_controls_without_grant() {
        let v = ViewerAccess::default();
        assert!(v.can_control(&pid("x"), true));
    }

    #[test]
    fn viewer_forgets_ended_streams() {
        let mut v = ViewerAccess::default();
        v.request(&pid("a"));
        v.forget(&pid("a"));
        assert_eq!(v.state(&pid("a")), AccessState::None);
    }

    #[test]
    fn host_queues_requests_in_order_without_duplicates() {
        let mut h = HostAccess::default();
        assert_eq!(h.on_request(&pid("a")), RequestAction::Queued);
        assert_eq!(h.on_request(&pid("b")), RequestAction::Queued);
        assert_eq!(h.on_request(&pid("a")), RequestAction::Ignore);
        assert_eq!(h.current(), Some(&pid("a")));
        assert_eq!(h.waiting(), 1);
        h.respond(&pid("a"), true);
        assert_eq!(h.current(), Some(&pid("b")));
        assert_eq!(h.waiting(), 0);
        assert!(h.allows(&pid("a")));
        assert!(!h.allows(&pid("b")));
        assert_eq!(h.on_request(&pid("a")), RequestAction::Ignore, "already granted");
        h.respond(&pid("b"), false);
        assert_eq!(h.current(), None);
        assert!(!h.allows(&pid("b")));
    }

    #[test]
    fn host_revoke_and_leave() {
        let mut h = HostAccess::default();
        h.on_request(&pid("a"));
        h.respond(&pid("a"), true);
        h.respond(&pid("a"), false);
        assert!(h.granted().is_empty());
        h.on_request(&pid("b"));
        h.respond(&pid("b"), true);
        h.on_request(&pid("c"));
        h.forget(&pid("b"));
        h.forget(&pid("c"));
        assert!(h.granted().is_empty() && h.current().is_none());
    }

    #[test]
    fn host_modes() {
        let mut h = HostAccess::default();
        assert_eq!(h.mode, RemoteMode::Selected);
        h.on_request(&pid("a"));
        h.respond(&pid("a"), true);
        // Off declines new requests, blocks everyone and revokes grants.
        assert_eq!(h.set_mode(RemoteMode::Off), vec![pid("a")]);
        assert_eq!(h.on_request(&pid("b")), RequestAction::AutoDeny);
        assert!(!h.allows(&pid("a")));
        // Everyone: all may control, requests are not queued.
        h.set_mode(RemoteMode::Everyone);
        assert!(h.allows(&pid("zzz")));
        assert_eq!(h.on_request(&pid("b")), RequestAction::Ignore);
        // Back to selected: nobody is granted any more.
        h.set_mode(RemoteMode::Selected);
        assert!(!h.allows(&pid("a")));
    }

    #[test]
    fn mode_labels() {
        let l: Vec<_> = RemoteMode::ALL.iter().map(|m| m.label()).collect();
        assert_eq!(l, ["Kapalı", "Seçilenler", "Herkes"]);
    }
}
