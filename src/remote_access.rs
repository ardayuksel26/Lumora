//! Pure state machines of the remote-control access flow.
//!
//! Viewer side: [`ViewerAccess`] tracks my request to a streamer
//! (none -> pending -> granted / denied). Streamer side: [`HostAccess`] holds
//! the "Kumanda" mode, the queue of open requests and the granted viewers.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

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

// --- full control (mouse + keyboard), streamer side ---------------------------------------

/// How long the full-control prompt ignores clicks after it appears (click-jacking guard).
pub const FULL_PROMPT_ARM: Duration = Duration::from_millis(600);
/// After a request was denied, further requests of the same viewer are refused silently.
pub const FULL_DENY_COOLDOWN: Duration = Duration::from_secs(30);

/// Streamer side of "Tam kontrol": open requests and the viewers that hold full control.
/// Independent of [`HostAccess`] / the "Kumanda" mode: every request is queued for an explicit
/// answer (never auto-granted, whatever the Kumanda mode is).
#[derive(Debug, Default)]
pub struct HostFull {
    queue: VecDeque<PeerId>,
    granted: Vec<PeerId>,
    /// Who the prompt shows and since when (for the arming delay).
    shown: Option<(PeerId, Instant)>,
    /// Peers whose request was denied recently.
    denied: HashMap<PeerId, Instant>,
}

impl HostFull {
    /// A new request: queued, or refused right away when the viewer was denied less than
    /// [`FULL_DENY_COOLDOWN`] ago (`AutoDeny`: answer "no" without bothering the streamer).
    pub fn on_request(&mut self, from: &PeerId) -> RequestAction {
        self.on_request_at(from, Instant::now())
    }

    pub fn on_request_at(&mut self, from: &PeerId, now: Instant) -> RequestAction {
        self.denied.retain(|_, t| now.saturating_duration_since(*t) < FULL_DENY_COOLDOWN);
        if self.granted.contains(from) || self.queue.contains(from) {
            return RequestAction::Ignore;
        }
        if self.denied.contains_key(from) {
            return RequestAction::AutoDeny;
        }
        self.queue.push_back(from.clone());
        self.touch(now);
        RequestAction::Queued
    }

    /// The request the prompt shows now.
    pub fn current(&self) -> Option<&PeerId> {
        self.queue.front()
    }

    pub fn waiting(&self) -> usize {
        self.queue.len().saturating_sub(1)
    }

    /// Restarts the arming clock when the prompt shows somebody new.
    fn touch(&mut self, now: Instant) {
        match self.queue.front() {
            Some(id) if self.shown.as_ref().map(|(p, _)| p) != Some(id) => self.shown = Some((id.clone(), now)),
            Some(_) => {}
            None => self.shown = None,
        }
    }

    /// May the prompt's buttons be used yet? (`false` for [`FULL_PROMPT_ARM`] after it showed.)
    pub fn armed(&self, now: Instant) -> bool {
        self.shown.as_ref().is_none_or(|(_, t)| now.saturating_duration_since(*t) >= FULL_PROMPT_ARM)
    }

    /// The prompt is visible but still ignores clicks (the UI keeps redrawing until it is armed).
    pub fn arming(&self, now: Instant) -> bool {
        self.current().is_some() && !self.armed(now)
    }

    /// Answers `to`'s request (or revokes with `granted = false`). Denying an open request
    /// starts the per-peer cooldown.
    pub fn respond(&mut self, to: &PeerId, granted: bool) {
        self.respond_at(to, granted, Instant::now());
    }

    pub fn respond_at(&mut self, to: &PeerId, granted: bool, now: Instant) {
        let was_queued = self.queue.contains(to);
        self.queue.retain(|p| p != to);
        self.granted.retain(|p| p != to);
        if granted {
            self.granted.push(to.clone());
        } else if was_queued {
            self.denied.insert(to.clone(), now);
        }
        self.touch(now);
    }

    pub fn granted(&self) -> &[PeerId] {
        &self.granted
    }

    pub fn allows(&self, peer: &PeerId) -> bool {
        self.granted.contains(peer)
    }

    /// Somebody controls the computer right now. While true no new full-control grant can be
    /// given (a controller must not be able to approve an accomplice through Lumora's own UI).
    pub fn is_active(&self) -> bool {
        !self.granted.is_empty()
    }

    /// Drops requests of peers that are not in the room (any more): they must never sit at
    /// the head of the queue where nobody can see or answer them.
    pub fn prune(&mut self, known: impl Fn(&PeerId) -> bool) {
        self.queue.retain(|p| known(p));
        self.touch(Instant::now());
    }

    /// Drops every grant (panic / stop); returns who lost control.
    pub fn revoke_all(&mut self) -> Vec<PeerId> {
        std::mem::take(&mut self.granted)
    }

    /// A viewer left: drop their request and grant.
    pub fn forget(&mut self, peer: &PeerId) {
        self.queue.retain(|p| p != peer);
        self.granted.retain(|p| p != peer);
        self.touch(Instant::now());
    }

    /// Stream stopped / room left.
    pub fn clear(&mut self) {
        self.queue.clear();
        self.granted.clear();
        self.shown = None;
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

    #[test]
    fn full_control_is_never_auto_granted_and_independent_of_kumanda_mode() {
        let mut k = HostAccess::default();
        k.set_mode(RemoteMode::Everyone);
        // "Herkes" lets everybody press media keys, but grants nothing for full control.
        assert!(k.allows(&pid("a")));
        let mut f = HostFull::default();
        assert!(!f.allows(&pid("a")));
        assert_eq!(f.on_request(&pid("a")), RequestAction::Queued);
        assert_eq!(f.on_request(&pid("a")), RequestAction::Ignore, "no duplicates");
        assert!(!f.allows(&pid("a")), "a request alone grants nothing");
        assert_eq!(f.current(), Some(&pid("a")));
        // Kumanda mode "Off" does not decline full-control requests either.
        k.set_mode(RemoteMode::Off);
        assert_eq!(f.on_request(&pid("b")), RequestAction::Queued);
        assert_eq!(f.waiting(), 1);
        f.respond(&pid("a"), true);
        assert!(f.allows(&pid("a")) && !f.allows(&pid("b")));
        assert_eq!(f.on_request(&pid("a")), RequestAction::Ignore, "already granted");
        assert_eq!(f.current(), Some(&pid("b")));
    }

    #[test]
    fn full_prompt_ignores_clicks_until_armed() {
        let mut f = HostFull::default();
        let t0 = Instant::now();
        assert!(f.armed(t0), "no prompt, nothing to arm");
        assert_eq!(f.on_request_at(&pid("a"), t0), RequestAction::Queued);
        assert!(!f.armed(t0 + Duration::from_millis(599)));
        assert!(f.arming(t0 + Duration::from_millis(100)));
        assert!(f.armed(t0 + FULL_PROMPT_ARM));
        assert!(!f.arming(t0 + FULL_PROMPT_ARM));
        // The next request in the queue gets its own arming period.
        f.on_request_at(&pid("b"), t0 + Duration::from_secs(5));
        assert!(f.armed(t0 + Duration::from_secs(5)), "a is still the one shown");
        f.respond_at(&pid("a"), false, t0 + Duration::from_secs(6));
        assert_eq!(f.current(), Some(&pid("b")));
        assert!(!f.armed(t0 + Duration::from_secs(6)), "b just appeared");
        assert!(f.armed(t0 + Duration::from_secs(7)));
    }

    #[test]
    fn denied_viewers_are_refused_silently_for_a_while() {
        let mut f = HostFull::default();
        let t0 = Instant::now();
        f.on_request_at(&pid("a"), t0);
        f.respond_at(&pid("a"), false, t0);
        assert_eq!(f.on_request_at(&pid("a"), t0 + Duration::from_secs(29)), RequestAction::AutoDeny);
        assert!(f.current().is_none(), "never shown");
        assert_eq!(f.on_request_at(&pid("a"), t0 + Duration::from_secs(31)), RequestAction::Queued);
        // Others are not affected; revoking a grant is not a deny.
        assert_eq!(f.on_request_at(&pid("b"), t0), RequestAction::Queued);
        f.respond_at(&pid("a"), true, t0);
        f.respond_at(&pid("a"), false, t0);
        assert_eq!(f.on_request_at(&pid("a"), t0), RequestAction::Queued);
    }

    #[test]
    fn full_control_lock_and_unknown_requesters() {
        let mut f = HostFull::default();
        assert!(!f.is_active());
        f.on_request(&pid("ghost"));
        f.on_request(&pid("real"));
        // The unknown peer sits at the head: it is dropped, not left blocking the queue.
        f.prune(|p| p == &pid("real"));
        assert_eq!(f.current(), Some(&pid("real")));
        f.respond(&pid("real"), true);
        assert!(f.is_active());
        f.revoke_all();
        assert!(!f.is_active());
    }

    #[test]
    fn full_control_revoke_leave_and_clear() {
        let mut f = HostFull::default();
        for p in ["a", "b", "c"] {
            f.on_request(&pid(p));
            f.respond(&pid(p), true);
        }
        f.respond(&pid("a"), false);
        assert_eq!(f.granted(), [pid("b"), pid("c")]);
        f.forget(&pid("b"));
        assert_eq!(f.granted(), [pid("c")]);
        assert_eq!(f.revoke_all(), vec![pid("c")]);
        assert!(f.granted().is_empty());
        f.on_request(&pid("d"));
        f.clear();
        assert!(f.current().is_none());
    }
}
