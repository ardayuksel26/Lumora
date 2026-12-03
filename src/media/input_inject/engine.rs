//! The platform-independent injection engine and the [`Backend`] it drives.

use super::*;

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use lumora_proto::{CaptureTarget, InputEvent, MouseButton, PeerId};

// ---------------------------------------------------------------------------
// Engine
// ---------------------------------------------------------------------------

/// Everything the engine needs from the operating system.
pub trait Backend: Send {
    /// Screen rectangle of the shared monitor / window (`None` if gone or minimized).
    fn target_rect(&mut self, target: CaptureTarget) -> Option<Rect>;
    fn virtual_screen(&mut self) -> Rect;
    fn mouse_abs(&mut self, ax: i32, ay: i32);
    fn mouse_button(&mut self, button: MouseButton, down: bool);
    /// Wheel movement in 1/120 notch units (`dy > 0` = up / away, `dx > 0` = right).
    fn wheel(&mut self, dx: i32, dy: i32);
    fn key(&mut self, vk: u16, down: bool, extended: bool);
    /// One UTF-16 unit typed as text (press + release).
    fn unicode(&mut self, unit: u16);
    /// Brings the shared window to the foreground if it is not (no-op for monitors; never
    /// restores a minimized window).
    fn focus(&mut self, target: CaptureTarget);
    /// Is the keyboard focus inside the shared window (the foreground window is the shared
    /// window or owned by it)? Monitors: always `true`.
    fn foreground_is_target(&mut self, target: CaptureTarget) -> bool;
}

/// No input for this long while a controller holds a key / button = they are gone (frozen,
/// network stall, killed): everything they hold is released. The viewer sends a heartbeat
/// about once a second in control mode, so a healthy controller never trips this.
pub const WATCHDOG: Duration = Duration::from_secs(3);

pub struct Engine<B: Backend> {
    pub(super) backend: B,
    pub(super) granted: HashSet<PeerId>,
    pub(super) streaming: bool,
    pub(super) target: Option<CaptureTarget>,
    /// Block all keyboard input (keys and text) while set.
    pub(super) keyboard_blocked: bool,
    pub(super) held_keys: HashMap<PeerId, HashSet<u16>>,
    pub(super) held_buttons: HashMap<PeerId, HashSet<usize>>,
    /// Last mouse position (normalized) per controller: re-asserted before every button /
    /// wheel so a click can never land outside the shared area, whatever moved the cursor.
    pub(super) last_pos: HashMap<PeerId, (f32, f32)>,
    /// Time of the last event (including heartbeats) per controller, for the watchdog.
    pub(super) last_seen: HashMap<PeerId, Instant>,
}

pub(super) const BUTTONS: [MouseButton; 3] = [MouseButton::Left, MouseButton::Right, MouseButton::Middle];

impl<B: Backend> Engine<B> {
    pub fn new(backend: B) -> Self {
        Self {
            backend,
            granted: HashSet::new(),
            streaming: false,
            target: None,
            keyboard_blocked: false,
            held_keys: HashMap::new(),
            held_buttons: HashMap::new(),
            last_pos: HashMap::new(),
            last_seen: HashMap::new(),
        }
    }

    pub fn has_grants(&self) -> bool {
        !self.granted.is_empty()
    }

    pub fn set_target(&mut self, target: Option<CaptureTarget>) {
        self.target = target;
    }

    pub fn set_streaming(&mut self, streaming: bool) {
        self.streaming = streaming;
        if !streaming {
            self.release_all();
        }
    }

    pub fn set_keyboard_blocked(&mut self, blocked: bool) {
        self.keyboard_blocked = blocked;
    }

    /// Replaces the set of peers that may inject; everything held by removed peers is released.
    pub fn set_granted(&mut self, peers: HashSet<PeerId>) {
        let removed: Vec<PeerId> = self.granted.difference(&peers).cloned().collect();
        self.granted = peers;
        for p in removed {
            self.release_peer(&p);
            self.forget_peer(&p);
        }
    }

    /// Panic: nobody may inject any more and everything still held is released.
    pub fn revoke_all(&mut self) {
        self.granted.clear();
        self.release_all();
        self.last_pos.clear();
        self.last_seen.clear();
    }

    pub fn release_all(&mut self) {
        let peers: Vec<PeerId> =
            self.held_keys.keys().chain(self.held_buttons.keys()).cloned().collect();
        for p in peers {
            self.release_peer(&p);
        }
    }

    fn forget_peer(&mut self, peer: &PeerId) {
        self.last_pos.remove(peer);
        self.last_seen.remove(peer);
    }

    /// Releases every key the peer holds.
    fn release_keys(&mut self, peer: &PeerId) {
        if let Some(keys) = self.held_keys.remove(peer) {
            let mut keys: Vec<u16> = keys.into_iter().collect();
            keys.sort_unstable();
            for vk in keys {
                self.backend.key(vk, false, is_extended_vk(vk));
            }
        }
    }

    pub fn release_peer(&mut self, peer: &PeerId) {
        self.release_keys(peer);
        if let Some(btns) = self.held_buttons.remove(peer) {
            for i in btns {
                self.backend.mouse_button(BUTTONS[i], false);
            }
        }
    }

    fn holds_anything(&self, peer: &PeerId) -> bool {
        self.held_keys.get(peer).is_some_and(|h| !h.is_empty())
            || self.held_buttons.get(peer).is_some_and(|h| !h.is_empty())
    }

    /// Stuck-key watchdog: releases everything held by controllers that went silent.
    /// Returns who was released.
    pub fn tick(&mut self, now: Instant) -> Vec<PeerId> {
        let silent: Vec<PeerId> = self
            .last_seen
            .iter()
            .filter(|(p, t)| now.saturating_duration_since(**t) >= WATCHDOG && self.holds_anything(p))
            .map(|(p, _)| p.clone())
            .collect();
        for p in &silent {
            self.release_peer(p);
        }
        silent
    }

    fn may_inject(&self, peer: &PeerId) -> bool {
        self.streaming && self.target.is_some() && self.granted.contains(peer)
    }

    pub fn handle(&mut self, peer: &PeerId, ev: InputEvent) {
        self.handle_at(peer, ev, Instant::now());
    }

    pub fn handle_at(&mut self, peer: &PeerId, ev: InputEvent, now: Instant) {
        if ev == InputEvent::ReleaseAll {
            self.release_peer(peer);
            self.forget_peer(peer);
            return;
        }
        if !self.may_inject(peer) {
            // Not (or no longer) allowed: make sure nothing of theirs stays pressed.
            self.release_peer(peer);
            return;
        }
        // Any event (heartbeats included) proves the controller is alive.
        self.last_seen.insert(peer.clone(), now);
        if ev == InputEvent::Heartbeat {
            return;
        }
        let Some(target) = self.target else { return };
        // Confinement: nothing is injected unless the shared area exists right now (the
        // shared window may be minimized / closed). Whatever the peer holds is released, and
        // a minimized window is never restored or brought to the front on their behalf.
        let Some(rect) = self.backend.target_rect(target) else {
            self.release_peer(peer);
            return;
        };
        match ev {
            InputEvent::MouseMove { x, y } => {
                if !(x.is_finite() && y.is_finite()) {
                    return;
                }
                self.last_pos.insert(peer.clone(), (x, y));
                self.move_to(x, y, rect);
            }
            InputEvent::MouseButton { button, down } => {
                let i = button_index(button);
                let held = self.held_buttons.get(peer).is_some_and(|h| h.contains(&i));
                if !down && !held {
                    // A release of something this peer does not hold must never reach the OS
                    // (it could cancel the streamer's own physical drag / chord).
                    return;
                }
                // A click has a place: the last position this peer moved to, asserted again
                // right now. No known position = no click.
                let Some(&(x, y)) = self.last_pos.get(peer) else { return };
                self.move_to(x, y, rect);
                if down {
                    self.backend.focus(target);
                    self.held_buttons.entry(peer.clone()).or_default().insert(i);
                } else if let Some(h) = self.held_buttons.get_mut(peer) {
                    h.remove(&i);
                }
                self.backend.mouse_button(button, down);
            }
            InputEvent::Wheel { dx, dy } => {
                if !(dx.is_finite() && dy.is_finite()) {
                    return;
                }
                let Some(&(x, y)) = self.last_pos.get(peer) else { return };
                let (dx, dy) = ((dx * 120.0).round() as i32, (dy * 120.0).round() as i32);
                if dx != 0 || dy != 0 {
                    self.move_to(x, y, rect);
                    self.backend.wheel(dx, dy);
                }
            }
            InputEvent::Key { key, down } => {
                let vk = vk_of(key);
                if is_forbidden_vk(vk) {
                    return;
                }
                if !down {
                    // Only releases of keys this peer holds are injected (H1): a controller
                    // must not be able to cancel the streamer's physical Ctrl / Alt.
                    if self.held_keys.get_mut(peer).is_some_and(|h| h.remove(&vk)) {
                        self.backend.key(vk, false, is_extended_vk(vk));
                    }
                    return;
                }
                if self.keyboard_blocked || !self.keyboard_reaches_target(peer, target) {
                    return;
                }
                if matches!(target, CaptureTarget::Window(_))
                    && is_shell_chord(vk, self.held_keys.get(peer).unwrap_or(&HashSet::new()))
                {
                    return;
                }
                self.held_keys.entry(peer.clone()).or_default().insert(vk);
                self.backend.key(vk, true, is_extended_vk(vk));
            }
            InputEvent::Text { text } => {
                if self.keyboard_blocked || !self.keyboard_reaches_target(peer, target) {
                    return;
                }
                for c in text.chars().filter(|c| !c.is_control()).take(lumora_proto::MAX_INPUT_TEXT_CHARS) {
                    let mut buf = [0u16; 2];
                    for unit in c.encode_utf16(&mut buf) {
                        self.backend.unicode(*unit);
                    }
                }
            }
            InputEvent::Heartbeat | InputEvent::ReleaseAll => {}
        }
    }

    fn move_to(&mut self, x: f32, y: f32, rect: Rect) {
        let (px, py) = map_to_screen(x, y, rect);
        let vs = self.backend.virtual_screen();
        let (ax, ay) = to_virtual_abs(px, py, vs);
        self.backend.mouse_abs(ax, ay);
    }

    /// Monitor shares: keys go to whatever has the focus (TeamViewer style). Window shares:
    /// only while the shared window (or a window it owns) has the focus; otherwise the peer's
    /// held keys are released so nothing sticks to another application.
    fn keyboard_reaches_target(&mut self, peer: &PeerId, target: CaptureTarget) -> bool {
        match target {
            CaptureTarget::Monitor(_) => true,
            CaptureTarget::Window(_) => {
                if self.backend.foreground_is_target(target) {
                    true
                } else {
                    self.release_keys(peer);
                    false
                }
            }
        }
    }
}
