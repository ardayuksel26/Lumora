//! Full control, streamer side: injects remote mouse / keyboard events into this machine,
//! and the viewer-side sender handle.
//!
//! * [`Engine`] holds all the logic (who may inject, coordinate mapping, held-key tracking,
//!   key blocking, confinement to the shared area, shell-chord blocking, stuck-key watchdog)
//!   against a small [`Backend`] trait, so it is unit-tested on every platform.
//! * [`win`] is the only Windows-specific code: `SendInput`, monitor / window rectangles,
//!   foreground checks and the physical-keyboard hook (`WH_KEYBOARD_LL`) that detects the
//!   "hold Esc for 5 s" panic. Everything else is platform independent.
//! * [`InputControl`] is what `Media` embeds: the injector thread, the watchdog, the panic
//!   watcher (+ keyboard hook, both only while a grant is active) and the viewer's event sender.

use std::collections::HashSet;
#[cfg(test)]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lumora_net::InputIo;
use lumora_proto::{CaptureTarget, InputEvent, InputKey, MouseButton, NetCommand, NetEvent, PeerId};
use tokio::sync::mpsc::{Sender, UnboundedSender};

mod engine;
#[cfg(not(windows))]
mod stub;
#[cfg(windows)]
mod win;

pub use engine::*;

// ---------------------------------------------------------------------------
// Pure helpers
// ---------------------------------------------------------------------------

/// A rectangle in screen (virtual desktop) pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
}

/// Maps a normalized point (0..1 inside the shared area) to a pixel inside `r`.
pub fn map_to_screen(nx: f32, ny: f32, r: Rect) -> (i32, i32) {
    let (w, h) = (r.width.max(1), r.height.max(1));
    let px = (nx.clamp(0.0, 1.0) * (w - 1) as f32).round() as i32;
    let py = (ny.clamp(0.0, 1.0) * (h - 1) as f32).round() as i32;
    (r.left + px.clamp(0, w - 1), r.top + py.clamp(0, h - 1))
}

/// Converts a screen pixel to `MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK` coordinates
/// (0..=65535 across the virtual desktop `vs`). Uses `ceil(x * 65536 / w)` so the pixel the
/// system maps back to is exactly `x`.
pub fn to_virtual_abs(px: i32, py: i32, vs: Rect) -> (i32, i32) {
    fn one(v: i32, origin: i32, size: i32) -> i32 {
        let size = i64::from(size.max(1));
        let rel = i64::from(v - origin).clamp(0, size - 1);
        ((rel * 65536 + size - 1) / size).clamp(0, 65535) as i32
    }
    (one(px, vs.left, vs.width), one(py, vs.top, vs.height))
}

/// Windows virtual-key code of a key (plain numbers so this is testable everywhere).
pub fn vk_of(key: InputKey) -> u16 {
    match key {
        InputKey::Enter => 0x0D,
        InputKey::Backspace => 0x08,
        InputKey::Tab => 0x09,
        InputKey::Escape => 0x1B,
        InputKey::Delete => 0x2E,
        InputKey::Insert => 0x2D,
        InputKey::Home => 0x24,
        InputKey::End => 0x23,
        InputKey::PageUp => 0x21,
        InputKey::PageDown => 0x22,
        InputKey::Left => 0x25,
        InputKey::Up => 0x26,
        InputKey::Right => 0x27,
        InputKey::Down => 0x28,
        InputKey::Space => 0x20,
        InputKey::Shift => 0x10,
        InputKey::Control => 0x11,
        InputKey::Alt => 0x12,
        InputKey::F(n) => 0x70 + u16::from(n.clamp(1, 12)) - 1,
        InputKey::Digit(n) => 0x30 + u16::from(n.min(9)),
        InputKey::Letter(n) => 0x41 + u16::from(n.min(25)),
    }
}

/// Keys that need `KEYEVENTF_EXTENDEDKEY` (otherwise they act as their numpad twins).
pub fn is_extended_vk(vk: u16) -> bool {
    matches!(vk, 0x21..=0x28 | 0x2D | 0x2E)
}

/// The Windows keys can never be injected.
pub fn is_forbidden_vk(vk: u16) -> bool {
    matches!(vk, 0x5B | 0x5C)
}

pub fn button_index(b: MouseButton) -> usize {
    match b {
        MouseButton::Left => 0,
        MouseButton::Right => 1,
        MouseButton::Middle => 2,
    }
}

/// Edge detector for the panic condition: fires once per rising edge, re-arms when it drops.
#[derive(Default)]
pub struct ChordEdge {
    was_down: bool,
}

impl ChordEdge {
    pub fn update(&mut self, down: bool) -> bool {
        let fire = down && !self.was_down;
        self.was_down = down;
        fire
    }
}

/// Windows virtual-key codes used by the pure chord logic.
const VK_CONTROL: u16 = 0x11;
const VK_MENU: u16 = 0x12;

/// Shell-escape chords that must not work on a WINDOW share (they would leave the shared
/// window: task switcher, Start menu, task manager, closing it, its system menu). `held` are
/// the virtual keys the same controller already holds. A monitor share allows all of them.
pub fn is_shell_chord(vk: u16, held: &HashSet<u16>) -> bool {
    let ctrl = held.contains(&VK_CONTROL);
    let alt = held.contains(&VK_MENU);
    match vk {
        0x1B => ctrl || alt,      // Ctrl+Esc (Start), Ctrl+Shift+Esc (Task Manager), Alt+Esc
        0x09 | 0x73 | 0x20 => alt, // Alt+Tab, Alt+F4, Alt+Space
        _ => false,
    }
}

/// How long the PHYSICAL Esc key must be held to trigger the streamer's panic.
pub const PANIC_HOLD: Duration = Duration::from_secs(5);

/// Tracks the PHYSICAL Esc key (events of the low-level hook without the "injected" flag) and
/// reports whether it has been held down for [`PANIC_HOLD`]. Injected events (ours, or
/// anybody else's `SendInput`) never count, so a controller cannot fake or mask the hold.
/// Only the press time is recorded (auto-repeat key-downs keep it), so the caller polls
/// [`PhysChord::held_long`]; no key event is needed to notice that the time has passed.
#[derive(Debug, Default)]
#[cfg_attr(not(windows), allow(dead_code))]
pub struct PhysChord {
    esc_since: Option<Instant>,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl PhysChord {
    pub const fn new() -> Self {
        Self { esc_since: None }
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Feeds one keyboard event (`vk` = virtual key) seen at `now`.
    pub fn feed(&mut self, vk: u32, down: bool, injected: bool, now: Instant) {
        if injected || vk != 0x1B {
            return;
        }
        if !down {
            self.esc_since = None;
        } else if self.esc_since.is_none() {
            self.esc_since = Some(now);
        }
    }

    /// Esc has been continuously down for at least [`PANIC_HOLD`] at `now`.
    pub fn held_long(&self, now: Instant) -> bool {
        self.esc_since.is_some_and(|t| now.saturating_duration_since(t) >= PANIC_HOLD)
    }
}

/// A key-up / button-up (same rule as the network layer: never dropped, never rate limited).
pub fn is_release(ev: &InputEvent) -> bool {
    matches!(ev, InputEvent::Key { down: false, .. } | InputEvent::MouseButton { down: false, .. })
}

/// Releases that could not be queued yet (the outgoing channel was full). Bounded by what the
/// user can hold at once (a handful of keys + 3 buttons); flushed before any later event.
#[derive(Default)]
pub struct ReleaseBacklog {
    pending: Vec<InputEvent>,
}

impl ReleaseBacklog {
    const CAP: usize = 64;

    /// Sends `ev` through `try_send`, after the backlog. Releases that do not fit are kept;
    /// other events that do not fit are dropped.
    pub fn send(&mut self, ev: InputEvent, mut try_send: impl FnMut(InputEvent) -> bool) {
        while let Some(first) = self.pending.first().cloned() {
            if !try_send(first) {
                break;
            }
            self.pending.remove(0);
        }
        if !self.pending.is_empty() {
            self.keep(ev);
            return;
        }
        if !try_send(ev.clone()) {
            self.keep(ev);
        }
    }

    fn keep(&mut self, ev: InputEvent) {
        if is_release(&ev) && !self.pending.contains(&ev) && self.pending.len() < Self::CAP {
            self.pending.push(ev);
        }
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.pending.len()
    }
}

// ---------------------------------------------------------------------------
// Platform backend
// ---------------------------------------------------------------------------

#[cfg(windows)]
pub use win::{PlatformBackend, async_esc_held, hook_esc_held, start_hook};

#[cfg(not(windows))]
pub use stub::{PlatformBackend, async_esc_held, hook_esc_held, start_hook};

// ---------------------------------------------------------------------------
// Media-layer glue
// ---------------------------------------------------------------------------

const PANIC_POLL: Duration = Duration::from_millis(50);
const WATCHDOG_POLL: Duration = Duration::from_millis(500);

struct Shared {
    engine: Mutex<Engine<PlatformBackend>>,
    watcher_running: Mutex<bool>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

type Probe = Arc<dyn Fn() -> bool + Send + Sync>;

/// Owned by `Media`: injector thread + watchdog + panic watcher (streamer) and event sender
/// (viewer).
pub struct InputControl {
    shared: Arc<Shared>,
    commands: UnboundedSender<NetCommand>,
    pending: Arc<Mutex<Vec<NetEvent>>>,
    outgoing: Option<Sender<InputEvent>>,
    /// Releases the viewer could not queue (channel full); flushed before the next event.
    backlog: Mutex<ReleaseBacklog>,
    /// Test hook: replaces the physical-keyboard hook (no hook is installed then).
    probe: Option<Probe>,
}

impl InputControl {
    pub fn new(commands: UnboundedSender<NetCommand>, pending: Arc<Mutex<Vec<NetEvent>>>) -> Self {
        Self::build(commands, pending, None)
    }

    #[cfg(test)]
    fn with_probe(
        commands: UnboundedSender<NetCommand>,
        pending: Arc<Mutex<Vec<NetEvent>>>,
        probe: Probe,
    ) -> Self {
        Self::build(commands, pending, Some(probe))
    }

    fn build(
        commands: UnboundedSender<NetCommand>,
        pending: Arc<Mutex<Vec<NetEvent>>>,
        probe: Option<Probe>,
    ) -> Self {
        Self {
            shared: Arc::new(Shared {
                engine: Mutex::new(Engine::new(PlatformBackend)),
                watcher_running: Mutex::new(false),
            }),
            commands,
            pending,
            outgoing: None,
            backlog: Mutex::new(ReleaseBacklog::default()),
            probe,
        }
    }

    /// Starts the injector thread (and the stuck-key watchdog) on the net layer's channels.
    pub fn attach(&mut self, io: InputIo) {
        let InputIo { outgoing, mut incoming } = io;
        self.outgoing = Some(outgoing);
        let shared = self.shared.clone();
        let spawned = std::thread::Builder::new().name("lumora-input".into()).spawn(move || {
            while let Some((peer, ev)) = incoming.blocking_recv() {
                lock(&shared.engine).handle(&peer, ev);
            }
        });
        if let Err(e) = spawned {
            tracing::error!("input thread: {e}");
        }
        let weak = Arc::downgrade(&self.shared);
        let dog = std::thread::Builder::new().name("lumora-input-watchdog".into()).spawn(move || {
            // Ends with the media layer (the Weak no longer upgrades).
            while let Some(shared) = weak.upgrade() {
                let released = lock(&shared.engine).tick(Instant::now());
                if !released.is_empty() {
                    tracing::info!("input watchdog released keys of {} silent controller(s)", released.len());
                }
                drop(shared);
                std::thread::sleep(WATCHDOG_POLL);
            }
        });
        if let Err(e) = dog {
            tracing::error!("input watchdog thread: {e}");
        }
    }

    /// Streamer: what is being shared (None / false = nothing, injection stops and keys release).
    pub fn set_stream(&self, target: Option<CaptureTarget>, streaming: bool) {
        apply_stream(&self.shared, target, streaming);
    }

    /// A handle that ends the stream's injection from any thread (the capture thread calls it
    /// when the shared window closes, before the UI notices): releases keys, drops every grant.
    #[allow(dead_code)]
    pub fn stream_stopper(&self) -> impl Fn() + Send + Sync + 'static {
        let shared = self.shared.clone();
        move || apply_stream(&shared, None, false)
    }

    /// Streamer: who currently holds a full-control grant. The panic watcher (and keyboard
    /// hook) runs only while this is non-empty.
    pub fn set_granted(&self, peers: &[PeerId]) {
        let any = {
            let mut e = lock(&self.shared.engine);
            e.set_granted(peers.iter().cloned().collect());
            e.has_grants()
        };
        if any {
            self.ensure_watcher();
        }
    }

    pub fn set_keyboard_blocked(&self, blocked: bool) {
        lock(&self.shared.engine).set_keyboard_blocked(blocked);
    }

    /// Viewer: sends one event to the streamer we control. Never blocks; when the queue is
    /// full ordinary events are dropped but key-up / button-up are kept and sent first next time.
    pub fn send(&self, ev: InputEvent) {
        if let Some(tx) = &self.outgoing {
            lock(&self.backlog).send(ev, |e| tx.try_send(e).is_ok());
        }
    }

    /// Streamer: revokes everything now (panic hotkey, or the "durdur" button).
    #[allow(dead_code)]
    pub fn panic(&self) {
        panic_revoke(&self.shared, &self.commands, &self.pending);
    }

    fn ensure_watcher(&self) {
        let mut running = lock(&self.shared.watcher_running);
        if *running {
            return;
        }
        *running = true;
        let (shared, commands, pending, test_probe) =
            (self.shared.clone(), self.commands.clone(), self.pending.clone(), self.probe.clone());
        let spawned = std::thread::Builder::new().name("lumora-panic".into()).spawn(move || {
            // Physical keyboard only: the hook ignores injected events. Installed for as long
            // as this watcher lives, i.e. while at least one grant is active.
            let (_hook, probe): (Option<_>, Probe) = match test_probe {
                Some(p) => (None, p),
                None => match start_hook() {
                    Some(h) => (Some(h), Arc::new(hook_esc_held)),
                    None => {
                        tracing::warn!("keyboard hook unavailable, panic (Esc hold) falls back to key state polling");
                        (None, Arc::new(async_esc_held))
                    }
                },
            };
            let mut edge = ChordEdge::default();
            loop {
                std::thread::sleep(PANIC_POLL);
                {
                    // Exit (under the lock, so `ensure_watcher` cannot race) once no grant is left.
                    let mut running = lock(&shared.watcher_running);
                    if !lock(&shared.engine).has_grants() {
                        *running = false;
                        return;
                    }
                }
                if edge.update(probe()) {
                    panic_revoke(&shared, &commands, &pending);
                }
            }
        });
        if let Err(e) = spawned {
            tracing::error!("panic watcher thread: {e}");
            *running = false;
        }
    }
}

fn apply_stream(shared: &Shared, target: Option<CaptureTarget>, streaming: bool) {
    let mut e = lock(&shared.engine);
    e.set_target(target);
    e.set_streaming(streaming && target.is_some());
    if !(streaming && target.is_some()) {
        // A stopped stream ends every grant (the net layer does the same).
        e.revoke_all();
    }
}

fn panic_revoke(
    shared: &Shared,
    commands: &UnboundedSender<NetCommand>,
    pending: &Mutex<Vec<NetEvent>>,
) {
    let had = {
        let mut e = lock(&shared.engine);
        let had = e.has_grants();
        e.revoke_all();
        had
    };
    if had {
        let _ = commands.send(NetCommand::RevokeAllFullControl);
        lock(pending).push(NetEvent::FullControlPanic);
        tracing::info!("full control revoked by panic (Esc held) / button");
    }
}

#[cfg(test)]
mod tests;
