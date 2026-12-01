//! Full control, streamer side: injects remote mouse / keyboard events into this machine,
//! and the viewer-side sender handle.
//!
//! * [`Engine`] holds all the logic (who may inject, coordinate mapping, held-key tracking,
//!   key blocking, confinement to the shared area, shell-chord blocking, stuck-key watchdog)
//!   against a small [`Backend`] trait, so it is unit-tested on every platform.
//! * [`win`] is the only Windows-specific code: `SendInput`, monitor / window rectangles,
//!   foreground checks and the physical-keyboard hook (`WH_KEYBOARD_LL`) that detects the
//!   `Ctrl+Alt+Shift+Q` panic chord. Everything else is platform independent.
//! * [`InputControl`] is what `Media` embeds: the injector thread, the watchdog, the panic
//!   watcher (+ keyboard hook, both only while a grant is active) and the viewer's event sender.

use std::collections::{HashMap, HashSet};
#[cfg(any(windows, test))]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lumora_net::InputIo;
use lumora_proto::{CaptureTarget, InputEvent, InputKey, MouseButton, NetCommand, NetEvent, PeerId};
use tokio::sync::mpsc::{Sender, UnboundedSender};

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

/// Edge detector for the panic chord: fires once per press, not while held.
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

/// Tracks the PHYSICAL keyboard (events of the low-level hook without the "injected" flag)
/// and reports when `Ctrl+Alt+Shift+Q` becomes complete. Injected events (ours, or anybody
/// else's `SendInput`) never count, so a controller cannot fake or mask the chord.
#[derive(Debug, Default)]
#[cfg_attr(not(windows), allow(dead_code))]
pub struct PhysChord {
    ctrl: [bool; 2],
    alt: [bool; 2],
    shift: [bool; 2],
    q: bool,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl PhysChord {
    pub const fn new() -> Self {
        Self { ctrl: [false; 2], alt: [false; 2], shift: [false; 2], q: false }
    }

    pub fn complete(&self) -> bool {
        self.ctrl.iter().any(|b| *b) && self.alt.iter().any(|b| *b) && self.shift.iter().any(|b| *b) && self.q
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Feeds one keyboard event (`vk` = virtual key; left / right variants are distinct, the
    /// generic codes are accepted too). Returns `true` exactly when the chord just completed.
    pub fn feed(&mut self, vk: u32, down: bool, injected: bool) -> bool {
        if injected {
            return false;
        }
        let was = self.complete();
        match vk {
            0x11 | 0xA2 => self.ctrl[0] = down,
            0xA3 => self.ctrl[1] = down,
            0x12 | 0xA4 => self.alt[0] = down,
            0xA5 => self.alt[1] = down,
            0x10 | 0xA0 => self.shift[0] = down,
            0xA1 => self.shift[1] = down,
            0x51 => self.q = down,
            _ => return false,
        }
        !was && self.complete()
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
    backend: B,
    granted: HashSet<PeerId>,
    streaming: bool,
    target: Option<CaptureTarget>,
    /// Block all keyboard input (keys and text) while set.
    keyboard_blocked: bool,
    held_keys: HashMap<PeerId, HashSet<u16>>,
    held_buttons: HashMap<PeerId, HashSet<usize>>,
    /// Last mouse position (normalized) per controller: re-asserted before every button /
    /// wheel so a click can never land outside the shared area, whatever moved the cursor.
    last_pos: HashMap<PeerId, (f32, f32)>,
    /// Time of the last event (including heartbeats) per controller, for the watchdog.
    last_seen: HashMap<PeerId, Instant>,
}

const BUTTONS: [MouseButton; 3] = [MouseButton::Left, MouseButton::Right, MouseButton::Middle];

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

// ---------------------------------------------------------------------------
// Platform backend
// ---------------------------------------------------------------------------

#[cfg(windows)]
pub use win::{PlatformBackend, async_chord_down, hook_chord_fired, start_hook};

#[cfg(not(windows))]
pub use stub::{PlatformBackend, async_chord_down, hook_chord_fired, start_hook};

#[cfg(not(windows))]
mod stub {
    use super::*;

    /// Non-Windows: injection is not supported; everything is a no-op.
    pub struct PlatformBackend;

    impl Backend for PlatformBackend {
        fn target_rect(&mut self, _: CaptureTarget) -> Option<Rect> {
            None
        }
        fn virtual_screen(&mut self) -> Rect {
            Rect { left: 0, top: 0, width: 1, height: 1 }
        }
        fn mouse_abs(&mut self, _: i32, _: i32) {}
        fn mouse_button(&mut self, _: MouseButton, _: bool) {}
        fn wheel(&mut self, _: i32, _: i32) {}
        fn key(&mut self, _: u16, _: bool, _: bool) {}
        fn unicode(&mut self, _: u16) {}
        fn focus(&mut self, _: CaptureTarget) {}
        fn foreground_is_target(&mut self, _: CaptureTarget) -> bool {
            false
        }
    }

    /// Keeps the keyboard hook alive (none off Windows).
    pub struct HookGuard;

    pub fn start_hook() -> Option<HookGuard> {
        None
    }

    pub fn hook_chord_fired() -> bool {
        false
    }

    pub fn async_chord_down() -> bool {
        false
    }
}

#[cfg(windows)]
mod win {
    //! The only Windows-specific code. Written against `windows` 0.62.
    use super::*;
    use std::ffi::c_void;
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, HMONITOR, MONITORINFO};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT,
        KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MOUSE_EVENT_FLAGS, MOUSEEVENTF_ABSOLUTE,
        MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN,
        MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
        MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT, SendInput, VIRTUAL_KEY, VK_CONTROL, VK_MENU,
        VK_Q, VK_SHIFT,
    };
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, DispatchMessageW, GA_ROOTOWNER, GetAncestor, GetForegroundWindow, GetMessageW,
        GetSystemMetrics, GetWindowRect, HC_ACTION, IsIconic, IsWindow, KBDLLHOOKSTRUCT, LLKHF_INJECTED,
        LLKHF_LOWER_IL_INJECTED, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, SM_CXVIRTUALSCREEN,
        SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SetForegroundWindow, SetWindowsHookExW,
        TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN,
        WM_SYSKEYUP, WM_USER,
    };

    pub struct PlatformBackend;

    fn hwnd(id: u64) -> HWND {
        HWND(id as usize as *mut c_void)
    }

    fn send(inputs: &[INPUT]) {
        // SAFETY: `inputs` is a valid slice of fully initialised INPUT structs.
        let sent = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
        if sent as usize != inputs.len() {
            tracing::debug!("SendInput injected {sent}/{} events (blocked by UIPI?)", inputs.len());
        }
    }

    fn mouse(dx: i32, dy: i32, data: i32, flags: MOUSE_EVENT_FLAGS) -> INPUT {
        INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT { dx, dy, mouseData: data as u32, dwFlags: flags, time: 0, dwExtraInfo: 0 },
            },
        }
    }

    fn keyboard(vk: u16, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 },
            },
        }
    }

    fn rect_of(r: RECT) -> Option<Rect> {
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        (w > 0 && h > 0).then_some(Rect { left: r.left, top: r.top, width: w, height: h })
    }

    impl Backend for PlatformBackend {
        fn target_rect(&mut self, target: CaptureTarget) -> Option<Rect> {
            match target {
                CaptureTarget::Monitor(id) => {
                    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
                    // SAFETY: `mi` is a valid MONITORINFO with cbSize set.
                    let ok = unsafe { GetMonitorInfoW(HMONITOR(id as usize as *mut c_void), &mut mi) };
                    if ok.as_bool() { rect_of(mi.rcMonitor) } else { None }
                }
                CaptureTarget::Window(id) => {
                    let h = hwnd(id);
                    // SAFETY: plain Win32 queries on a window handle (invalid handles just fail).
                    unsafe {
                        if !IsWindow(Some(h)).as_bool() || IsIconic(h).as_bool() {
                            return None;
                        }
                        // The captured frame is the visible window frame (DWM extended bounds,
                        // title bar included), not just the client area.
                        let mut r = RECT::default();
                        if DwmGetWindowAttribute(
                            h,
                            DWMWA_EXTENDED_FRAME_BOUNDS,
                            &mut r as *mut RECT as *mut c_void,
                            std::mem::size_of::<RECT>() as u32,
                        )
                        .is_err()
                            && GetWindowRect(h, &mut r).is_err()
                        {
                            return None;
                        }
                        rect_of(r)
                    }
                }
            }
        }

        fn virtual_screen(&mut self) -> Rect {
            // SAFETY: GetSystemMetrics has no preconditions.
            let (l, t, w, h) = unsafe {
                (
                    GetSystemMetrics(SM_XVIRTUALSCREEN),
                    GetSystemMetrics(SM_YVIRTUALSCREEN),
                    GetSystemMetrics(SM_CXVIRTUALSCREEN),
                    GetSystemMetrics(SM_CYVIRTUALSCREEN),
                )
            };
            Rect { left: l, top: t, width: w.max(1), height: h.max(1) }
        }

        fn mouse_abs(&mut self, ax: i32, ay: i32) {
            send(&[mouse(ax, ay, 0, MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK | MOUSEEVENTF_MOVE)]);
        }

        fn mouse_button(&mut self, button: MouseButton, down: bool) {
            let flags = match (button, down) {
                (MouseButton::Left, true) => MOUSEEVENTF_LEFTDOWN,
                (MouseButton::Left, false) => MOUSEEVENTF_LEFTUP,
                (MouseButton::Right, true) => MOUSEEVENTF_RIGHTDOWN,
                (MouseButton::Right, false) => MOUSEEVENTF_RIGHTUP,
                (MouseButton::Middle, true) => MOUSEEVENTF_MIDDLEDOWN,
                (MouseButton::Middle, false) => MOUSEEVENTF_MIDDLEUP,
            };
            send(&[mouse(0, 0, 0, flags)]);
        }

        fn wheel(&mut self, dx: i32, dy: i32) {
            if dy != 0 {
                send(&[mouse(0, 0, dy, MOUSEEVENTF_WHEEL)]);
            }
            if dx != 0 {
                send(&[mouse(0, 0, dx, MOUSEEVENTF_HWHEEL)]);
            }
        }

        fn key(&mut self, vk: u16, down: bool, extended: bool) {
            let mut flags = KEYBD_EVENT_FLAGS(0);
            if extended {
                flags |= KEYEVENTF_EXTENDEDKEY;
            }
            if !down {
                flags |= KEYEVENTF_KEYUP;
            }
            send(&[keyboard(vk, 0, flags)]);
        }

        fn unicode(&mut self, unit: u16) {
            send(&[
                keyboard(0, unit, KEYEVENTF_UNICODE),
                keyboard(0, unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP),
            ]);
        }

        fn focus(&mut self, target: CaptureTarget) {
            let CaptureTarget::Window(id) = target else { return };
            let h = hwnd(id);
            // SAFETY: plain Win32 calls with a window handle we captured from.
            unsafe {
                // A window the streamer minimized stays minimized: never restore it.
                if GetForegroundWindow() == h || IsIconic(h).as_bool() {
                    return;
                }
                let _ = SetForegroundWindow(h);
            }
        }

        fn foreground_is_target(&mut self, target: CaptureTarget) -> bool {
            let CaptureTarget::Window(id) = target else { return true };
            let h = hwnd(id);
            // SAFETY: plain Win32 queries (invalid handles just yield null / false).
            unsafe {
                let fg = GetForegroundWindow();
                if fg.0.is_null() {
                    return false;
                }
                if fg == h {
                    return true;
                }
                // A dialog / popup owned by the shared window counts as the shared window.
                let (root_h, root_fg) = (GetAncestor(h, GA_ROOTOWNER), GetAncestor(fg, GA_ROOTOWNER));
                !root_h.0.is_null() && root_h == root_fg
            }
        }
    }

    // --- physical-keyboard hook (panic chord) -----------------------------------------

    /// Set by the hook when Ctrl+Alt+Shift+Q was completed on the PHYSICAL keyboard;
    /// consumed by [`hook_chord_fired`].
    static CHORD_LATCH: AtomicBool = AtomicBool::new(false);
    static CHORD: Mutex<PhysChord> = Mutex::new(PhysChord::new());

    /// `WH_KEYBOARD_LL` callback. Runs on the hook thread inside `GetMessageW`, must be quick
    /// and must never panic. Events carrying `LLKHF_INJECTED` / `LLKHF_LOWER_IL_INJECTED`
    /// (everything made by `SendInput`, ours included) are ignored by [`PhysChord::feed`].
    unsafe extern "system" fn ll_keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if code == HC_ACTION as i32 && lparam.0 != 0 {
            // SAFETY: for HC_ACTION `lparam` points to a valid KBDLLHOOKSTRUCT for this call.
            let info = unsafe { *(lparam.0 as *const KBDLLHOOKSTRUCT) };
            let injected = info.flags.0 & (LLKHF_INJECTED.0 | LLKHF_LOWER_IL_INJECTED.0) != 0;
            let msg = wparam.0 as u32;
            let down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
            let up = msg == WM_KEYUP || msg == WM_SYSKEYUP;
            if (down || up) && lock(&CHORD).feed(info.vkCode, down, injected) {
                CHORD_LATCH.store(true, Ordering::SeqCst);
            }
        }
        // SAFETY: forwards the unchanged hook arguments.
        unsafe { CallNextHookEx(None, code, wparam, lparam) }
    }

    /// Owns the hook thread; dropping it removes the hook (`WM_QUIT` ends the thread's
    /// message loop, which then calls `UnhookWindowsHookEx`).
    pub struct HookGuard {
        thread_id: u32,
    }

    impl Drop for HookGuard {
        fn drop(&mut self) {
            // SAFETY: posts WM_QUIT to the hook thread (a failure just means it already ended).
            unsafe {
                let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
    }

    /// Installs the low-level keyboard hook on a dedicated message-loop thread.
    pub fn start_hook() -> Option<HookGuard> {
        lock(&CHORD).reset();
        CHORD_LATCH.store(false, Ordering::SeqCst);
        let (tx, rx) = std::sync::mpsc::channel::<Option<u32>>();
        let spawned = std::thread::Builder::new().name("lumora-kbd-hook".into()).spawn(move || {
            // SAFETY: the hook proc is a valid `extern "system"` fn; the module handle may be
            // null for a low-level hook; the thread owns its message loop and unhooks on exit.
            unsafe {
                let hook = match SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_keyboard_proc), None, 0) {
                    Ok(h) => h,
                    Err(e) => {
                        tracing::warn!("keyboard hook: {e}");
                        let _ = tx.send(None);
                        return;
                    }
                };
                // Make sure the thread has a message queue before anybody posts WM_QUIT to it.
                let mut msg = MSG::default();
                let _ = PeekMessageW(&mut msg, None, WM_USER, WM_USER, PM_NOREMOVE);
                let _ = tx.send(Some(GetCurrentThreadId()));
                while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                let _ = UnhookWindowsHookEx(hook);
            }
        });
        if spawned.is_err() {
            return None;
        }
        rx.recv_timeout(Duration::from_secs(2)).ok().flatten().map(|thread_id| HookGuard { thread_id })
    }

    /// True once (edge, consumed) after the PHYSICAL chord was completed since the last call.
    pub fn hook_chord_fired() -> bool {
        CHORD_LATCH.swap(false, Ordering::SeqCst)
    }

    /// Fallback when the hook cannot be installed: Ctrl + Alt + Shift + Q currently down
    /// according to the system (cannot tell physical from injected keys, so weaker).
    pub fn async_chord_down() -> bool {
        fn down(vk: i32) -> bool {
            // SAFETY: GetAsyncKeyState has no preconditions; the high bit = currently down.
            unsafe { GetAsyncKeyState(vk) < 0 }
        }
        down(VK_CONTROL.0 as i32) && down(VK_MENU.0 as i32) && down(VK_SHIFT.0 as i32) && down(VK_Q.0 as i32)
    }
}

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
                    Some(h) => (Some(h), Arc::new(hook_chord_fired)),
                    None => {
                        tracing::warn!("keyboard hook unavailable, panic chord falls back to key state polling");
                        (None, Arc::new(async_chord_down))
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
        tracing::info!("full control revoked by panic chord / button");
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Clone, PartialEq)]
    enum Call {
        Abs(i32, i32),
        Button(MouseButton, bool),
        Wheel(i32, i32),
        Key(u16, bool, bool),
        Unicode(u16),
        Focus(CaptureTarget),
    }

    struct Fake {
        calls: Arc<Mutex<Vec<Call>>>,
        rect: Option<Rect>,
        vs: Rect,
        fg: bool,
    }

    impl Backend for Fake {
        fn target_rect(&mut self, _: CaptureTarget) -> Option<Rect> {
            self.rect
        }
        fn virtual_screen(&mut self) -> Rect {
            self.vs
        }
        fn mouse_abs(&mut self, x: i32, y: i32) {
            self.calls.lock().unwrap().push(Call::Abs(x, y));
        }
        fn mouse_button(&mut self, b: MouseButton, d: bool) {
            self.calls.lock().unwrap().push(Call::Button(b, d));
        }
        fn wheel(&mut self, dx: i32, dy: i32) {
            self.calls.lock().unwrap().push(Call::Wheel(dx, dy));
        }
        fn key(&mut self, vk: u16, d: bool, e: bool) {
            self.calls.lock().unwrap().push(Call::Key(vk, d, e));
        }
        fn unicode(&mut self, u: u16) {
            self.calls.lock().unwrap().push(Call::Unicode(u));
        }
        fn focus(&mut self, t: CaptureTarget) {
            self.calls.lock().unwrap().push(Call::Focus(t));
        }
        fn foreground_is_target(&mut self, _: CaptureTarget) -> bool {
            self.fg
        }
    }

    const MON: Rect = Rect { left: 1920, top: 0, width: 1920, height: 1080 };
    const VS: Rect = Rect { left: 0, top: 0, width: 3840, height: 1080 };

    fn engine(rect: Option<Rect>) -> (Engine<Fake>, Arc<Mutex<Vec<Call>>>) {
        let calls: Arc<Mutex<Vec<Call>>> = Arc::default();
        let mut e = Engine::new(Fake { calls: calls.clone(), rect, vs: VS, fg: true });
        e.set_target(Some(CaptureTarget::Monitor(1)));
        e.set_streaming(true);
        (e, calls)
    }

    const WIN: CaptureTarget = CaptureTarget::Window(77);

    fn win_engine(rect: Option<Rect>) -> (Engine<Fake>, Arc<Mutex<Vec<Call>>>) {
        let (mut e, calls) = engine(rect);
        e.set_target(Some(WIN));
        (e, calls)
    }

    fn key(k: InputKey, down: bool) -> InputEvent {
        InputEvent::Key { key: k, down }
    }

    fn peer(s: &str) -> PeerId {
        PeerId(s.into())
    }

    fn take(c: &Arc<Mutex<Vec<Call>>>) -> Vec<Call> {
        std::mem::take(&mut *c.lock().unwrap())
    }

    #[test]
    fn screen_mapping_covers_the_whole_rect() {
        assert_eq!(map_to_screen(0.0, 0.0, MON), (1920, 0));
        assert_eq!(map_to_screen(1.0, 1.0, MON), (3839, 1079));
        assert_eq!(map_to_screen(0.5, 0.5, MON), (1920 + 960, 540));
        // Out of range input is clamped inside the rect.
        assert_eq!(map_to_screen(-4.0, 9.0, MON), (1920, 1079));
        // Negative origin (monitor left of the primary).
        let left = Rect { left: -1280, top: -200, width: 1280, height: 720 };
        assert_eq!(map_to_screen(0.0, 0.0, left), (-1280, -200));
        assert_eq!(map_to_screen(1.0, 1.0, left), (-1, 519));
    }

    #[test]
    fn virtual_abs_roundtrips_to_the_same_pixel() {
        for vs in [VS, Rect { left: -1920, top: -100, width: 5760, height: 1280 }, Rect { left: 0, top: 0, width: 1920, height: 1080 }] {
            for px in [vs.left, vs.left + 1, vs.left + vs.width / 3, vs.left + vs.width - 1] {
                for py in [vs.top, vs.top + vs.height / 2, vs.top + vs.height - 1] {
                    let (ax, ay) = to_virtual_abs(px, py, vs);
                    assert!((0..=65535).contains(&ax) && (0..=65535).contains(&ay));
                    // What Windows does: pixel = floor(abs * size / 65536).
                    let back_x = vs.left + (i64::from(ax) * i64::from(vs.width) / 65536) as i32;
                    let back_y = vs.top + (i64::from(ay) * i64::from(vs.height) / 65536) as i32;
                    assert_eq!((back_x, back_y), (px, py), "vs {vs:?}");
                }
            }
        }
    }

    #[test]
    fn key_mapping() {
        assert_eq!(vk_of(InputKey::Enter), 0x0D);
        assert_eq!(vk_of(InputKey::F(1)), 0x70);
        assert_eq!(vk_of(InputKey::F(12)), 0x7B);
        assert_eq!(vk_of(InputKey::Letter(0)), b'A' as u16);
        assert_eq!(vk_of(InputKey::Letter(25)), b'Z' as u16);
        assert_eq!(vk_of(InputKey::Digit(0)), b'0' as u16);
        assert_eq!(vk_of(InputKey::Digit(9)), b'9' as u16);
        assert_eq!(vk_of(InputKey::Control), 0x11);
        assert_eq!(vk_of(InputKey::Alt), 0x12);
        assert!(is_extended_vk(vk_of(InputKey::Left)) && is_extended_vk(vk_of(InputKey::Delete)));
        assert!(!is_extended_vk(vk_of(InputKey::Enter)) && !is_extended_vk(vk_of(InputKey::Letter(3))));
        // No key the viewer can name maps to a Windows key.
        for code in 0..=255u8 {
            if let Some(k) = InputKey::from_code(code) {
                assert!(!is_forbidden_vk(vk_of(k)), "{k:?}");
            }
        }
        assert!(is_forbidden_vk(0x5B) && is_forbidden_vk(0x5C));
    }

    #[test]
    fn nothing_is_injected_without_grant_or_stream() {
        let (mut e, calls) = engine(Some(MON));
        e.handle(&peer("a"), InputEvent::MouseMove { x: 0.5, y: 0.5 });
        e.handle(&peer("a"), InputEvent::Text { text: "x".into() });
        assert!(take(&calls).is_empty(), "not granted");
        e.set_granted([peer("a")].into());
        e.handle(&peer("b"), InputEvent::MouseMove { x: 0.5, y: 0.5 });
        assert!(take(&calls).is_empty(), "other peer");
        e.set_streaming(false);
        e.handle(&peer("a"), InputEvent::MouseMove { x: 0.5, y: 0.5 });
        assert!(take(&calls).is_empty(), "not streaming");
    }

    #[test]
    fn mouse_events_are_mapped_and_focus_on_press() {
        let (mut e, calls) = engine(Some(MON));
        e.set_granted([peer("a")].into());
        e.handle(&peer("a"), InputEvent::MouseMove { x: 0.0, y: 0.0 });
        e.handle(&peer("a"), InputEvent::MouseButton { button: MouseButton::Left, down: true });
        e.handle(&peer("a"), InputEvent::MouseButton { button: MouseButton::Left, down: false });
        e.handle(&peer("a"), InputEvent::Wheel { dx: 0.0, dy: -2.0 });
        let (ax, ay) = to_virtual_abs(1920, 0, VS);
        // The mapped position is asserted again before every button / wheel event.
        assert_eq!(
            take(&calls),
            vec![
                Call::Abs(ax, ay),
                Call::Abs(ax, ay),
                Call::Focus(CaptureTarget::Monitor(1)),
                Call::Button(MouseButton::Left, true),
                Call::Abs(ax, ay),
                Call::Button(MouseButton::Left, false),
                Call::Abs(ax, ay),
                Call::Wheel(0, -240),
            ]
        );
    }

    #[test]
    fn move_is_dropped_when_the_target_is_gone() {
        let (mut e, calls) = engine(None);
        e.set_granted([peer("a")].into());
        e.handle(&peer("a"), InputEvent::MouseMove { x: 0.5, y: 0.5 });
        assert!(take(&calls).is_empty());
    }

    #[test]
    fn windows_keys_and_blocked_keyboard() {
        let (mut e, calls) = engine(Some(MON));
        e.set_granted([peer("a")].into());
        e.set_keyboard_blocked(true);
        e.handle(&peer("a"), InputEvent::Key { key: InputKey::Enter, down: true });
        e.handle(&peer("a"), InputEvent::Text { text: "abc".into() });
        assert!(take(&calls).is_empty(), "blocked");
        // Mouse still works while the keyboard is blocked.
        e.handle(&peer("a"), InputEvent::MouseMove { x: 0.5, y: 0.5 });
        e.handle(&peer("a"), InputEvent::MouseButton { button: MouseButton::Right, down: true });
        assert_eq!(take(&calls).len(), 4, "move, re-assert, focus, press");
        e.set_keyboard_blocked(false);
        e.handle(&peer("a"), InputEvent::Key { key: InputKey::Enter, down: true });
        assert_eq!(take(&calls), vec![Call::Key(0x0D, true, false)]);
    }

    #[test]
    fn text_is_typed_as_unicode_units() {
        let (mut e, calls) = engine(Some(MON));
        e.set_granted([peer("a")].into());
        e.handle(&peer("a"), InputEvent::Text { text: "çŞ\n😀".into() });
        assert_eq!(
            take(&calls),
            vec![Call::Unicode(0x00E7), Call::Unicode(0x015E), Call::Unicode(0xD83D), Call::Unicode(0xDE00)]
        );
    }

    #[test]
    fn held_input_is_released_on_release_all_revoke_and_stream_stop() {
        let (mut e, calls) = engine(Some(MON));
        e.set_granted([peer("a"), peer("b")].into());
        e.handle(&peer("a"), InputEvent::Key { key: InputKey::Control, down: true });
        e.handle(&peer("a"), InputEvent::Key { key: InputKey::Left, down: true });
        e.handle(&peer("a"), InputEvent::MouseMove { x: 0.5, y: 0.5 });
        e.handle(&peer("a"), InputEvent::MouseButton { button: MouseButton::Left, down: true });
        e.handle(&peer("b"), InputEvent::Key { key: InputKey::Shift, down: true });
        take(&calls);
        e.handle(&peer("a"), InputEvent::ReleaseAll);
        let c = take(&calls);
        assert!(c.contains(&Call::Key(0x11, false, false)));
        assert!(c.contains(&Call::Key(0x25, false, true)));
        assert!(c.contains(&Call::Button(MouseButton::Left, false)));
        assert_eq!(c.len(), 3, "b's shift untouched: {c:?}");
        // Releasing again does nothing.
        e.handle(&peer("a"), InputEvent::ReleaseAll);
        assert!(take(&calls).is_empty());
        // Revoking one peer releases only theirs.
        e.set_granted([peer("a")].into());
        assert_eq!(take(&calls), vec![Call::Key(0x10, false, false)]);
        // Panic releases everything and removes every grant.
        e.handle(&peer("a"), InputEvent::Key { key: InputKey::Alt, down: true });
        take(&calls);
        e.revoke_all();
        assert_eq!(take(&calls), vec![Call::Key(0x12, false, false)]);
        assert!(!e.has_grants());
        e.handle(&peer("a"), InputEvent::Key { key: InputKey::Alt, down: true });
        assert!(take(&calls).is_empty());
        // Stream stop releases too.
        e.set_granted([peer("a")].into());
        e.handle(&peer("a"), InputEvent::Key { key: InputKey::Shift, down: true });
        take(&calls);
        e.set_streaming(false);
        assert_eq!(take(&calls), vec![Call::Key(0x10, false, false)]);
    }

    #[test]
    fn key_up_still_goes_through_when_blocked_after_press() {
        let (mut e, calls) = engine(Some(MON));
        e.set_granted([peer("a")].into());
        e.handle(&peer("a"), InputEvent::Key { key: InputKey::Shift, down: true });
        e.set_keyboard_blocked(true);
        take(&calls);
        e.handle(&peer("a"), InputEvent::Key { key: InputKey::Shift, down: false });
        assert_eq!(take(&calls), vec![Call::Key(0x10, false, false)]);
    }

    #[test]
    fn unheld_key_and_button_releases_are_dropped() {
        let (mut e, calls) = engine(Some(MON));
        e.set_granted([peer("a"), peer("b")].into());
        // The streamer's own physical Ctrl must survive a flood of injected Ctrl-ups.
        for _ in 0..50 {
            e.handle(&peer("a"), key(InputKey::Control, false));
            e.handle(&peer("a"), key(InputKey::Alt, false));
            e.handle(&peer("a"), key(InputKey::Letter(16), false));
        }
        e.handle(&peer("a"), InputEvent::MouseMove { x: 0.1, y: 0.1 });
        e.handle(&peer("a"), InputEvent::MouseButton { button: MouseButton::Left, down: false });
        let c = take(&calls);
        assert!(!c.iter().any(|c| matches!(c, Call::Key(..) | Call::Button(..))), "{c:?}");
        // Held by b only: a's up of the same key is still dropped, b's goes through once.
        e.handle(&peer("b"), key(InputKey::Control, true));
        take(&calls);
        e.handle(&peer("a"), key(InputKey::Control, false));
        assert!(take(&calls).is_empty());
        e.handle(&peer("b"), key(InputKey::Control, false));
        assert_eq!(take(&calls), vec![Call::Key(0x11, false, false)]);
        e.handle(&peer("b"), key(InputKey::Control, false));
        assert!(take(&calls).is_empty(), "second up of the same key");
    }

    #[test]
    fn confinement_gates_every_event_type_and_releases_what_is_held() {
        let (mut e, calls) = engine(Some(MON));
        e.set_granted([peer("a")].into());
        e.handle(&peer("a"), InputEvent::MouseMove { x: 0.5, y: 0.5 });
        e.handle(&peer("a"), key(InputKey::Shift, true));
        e.handle(&peer("a"), InputEvent::MouseButton { button: MouseButton::Left, down: true });
        take(&calls);
        // The shared window got minimized / closed: nothing is injected any more.
        e.backend.rect = None;
        e.handle(&peer("a"), InputEvent::MouseMove { x: 0.5, y: 0.5 });
        let c = take(&calls);
        assert!(c.contains(&Call::Key(0x10, false, false)) && c.contains(&Call::Button(MouseButton::Left, false)), "{c:?}");
        assert!(!c.iter().any(|c| matches!(c, Call::Abs(..) | Call::Focus(..))));
        for ev in [
            InputEvent::MouseButton { button: MouseButton::Left, down: true },
            InputEvent::Wheel { dx: 0.0, dy: 1.0 },
            key(InputKey::Enter, true),
            InputEvent::Text { text: "x".into() },
        ] {
            e.handle(&peer("a"), ev);
        }
        assert!(take(&calls).is_empty(), "no event type may act while the area is unavailable");
        // Back again: works, and a click without a known position is dropped, not guessed.
        e.backend.rect = Some(MON);
        e.handle(&peer("a"), InputEvent::MouseButton { button: MouseButton::Right, down: true });
        let (ax, ay) = to_virtual_abs(1920 + 960, 540, VS);
        assert_eq!(take(&calls), vec![Call::Abs(ax, ay), Call::Focus(CaptureTarget::Monitor(1)), Call::Button(MouseButton::Right, true)]);
        // A peer that never moved cannot click.
        e.set_granted([peer("a"), peer("z")].into());
        e.handle(&peer("z"), InputEvent::MouseButton { button: MouseButton::Left, down: true });
        e.handle(&peer("z"), InputEvent::Wheel { dx: 0.0, dy: 1.0 });
        assert!(take(&calls).is_empty());
    }

    #[test]
    fn window_share_keys_need_the_shared_window_in_the_foreground() {
        let (mut e, calls) = win_engine(Some(MON));
        e.set_granted([peer("a")].into());
        e.backend.fg = false;
        e.handle(&peer("a"), key(InputKey::Enter, true));
        e.handle(&peer("a"), InputEvent::Text { text: "x".into() });
        assert!(take(&calls).is_empty(), "another window has the focus");
        e.backend.fg = true;
        e.handle(&peer("a"), key(InputKey::Shift, true));
        e.handle(&peer("a"), InputEvent::Text { text: "x".into() });
        assert_eq!(take(&calls), vec![Call::Key(0x10, true, false), Call::Unicode(b'x' as u16)]);
        // Focus is lost while Shift is held: held keys are released, the new key is dropped.
        e.backend.fg = false;
        e.handle(&peer("a"), key(InputKey::Letter(0), true));
        assert_eq!(take(&calls), vec![Call::Key(0x10, false, false)]);
        // A monitor share does not care.
        let (mut m, calls) = engine(Some(MON));
        m.backend.fg = false;
        m.set_granted([peer("a")].into());
        m.handle(&peer("a"), key(InputKey::Enter, true));
        assert_eq!(take(&calls), vec![Call::Key(0x0D, true, false)]);
    }

    #[test]
    fn shell_chords_are_blocked_on_window_shares_only() {
        let held = |ks: &[u16]| ks.iter().copied().collect::<HashSet<u16>>();
        assert!(is_shell_chord(0x1B, &held(&[0x11])), "Ctrl+Esc");
        assert!(is_shell_chord(0x1B, &held(&[0x11, 0x10])), "Ctrl+Shift+Esc");
        assert!(is_shell_chord(0x1B, &held(&[0x12])), "Alt+Esc");
        assert!(is_shell_chord(0x09, &held(&[0x12])), "Alt+Tab");
        assert!(is_shell_chord(0x73, &held(&[0x12])), "Alt+F4");
        assert!(is_shell_chord(0x20, &held(&[0x12])), "Alt+Space");
        assert!(!is_shell_chord(0x1B, &held(&[])), "plain Esc");
        assert!(!is_shell_chord(0x09, &held(&[0x11])), "Ctrl+Tab stays (tabs)");
        assert!(!is_shell_chord(0x73, &held(&[0x11])), "Ctrl+F4 stays");
        assert!(!is_shell_chord(0x20, &held(&[0x10])));

        let chords = [
            (InputKey::Control, InputKey::Escape),
            (InputKey::Alt, InputKey::Tab),
            (InputKey::Alt, InputKey::Escape),
            (InputKey::Alt, InputKey::F(4)),
            (InputKey::Alt, InputKey::Space),
        ];
        for (m, k) in chords {
            let (mut e, calls) = win_engine(Some(MON));
            e.set_granted([peer("a")].into());
            e.handle(&peer("a"), key(m, true));
            take(&calls);
            e.handle(&peer("a"), key(k, true));
            assert!(take(&calls).is_empty(), "{m:?}+{k:?} must be dropped on a window share");
            e.handle(&peer("a"), key(k, false));
            assert!(take(&calls).is_empty(), "the up of a dropped key is dropped too");
            // Modifier tracking stays consistent: the modifier is still released normally.
            e.handle(&peer("a"), key(m, false));
            assert_eq!(take(&calls), vec![Call::Key(vk_of(m), false, false)]);
            // Same chord on a monitor share: allowed (full control is the point).
            let (mut e, calls) = engine(Some(MON));
            e.set_granted([peer("a")].into());
            e.handle(&peer("a"), key(m, true));
            e.handle(&peer("a"), key(k, true));
            let c = take(&calls);
            assert!(c.contains(&Call::Key(vk_of(k), true, is_extended_vk(vk_of(k)))), "{m:?}+{k:?} on monitor: {c:?}");
        }
        // Escape on its own and the Windows keys behave as before.
        let (mut e, calls) = win_engine(Some(MON));
        e.set_granted([peer("a")].into());
        e.handle(&peer("a"), key(InputKey::Escape, true));
        assert_eq!(take(&calls), vec![Call::Key(0x1B, true, false)]);
    }

    #[test]
    fn watchdog_releases_what_a_silent_controller_holds() {
        let (mut e, calls) = engine(Some(MON));
        e.set_granted([peer("a"), peer("b")].into());
        let t0 = Instant::now();
        e.handle_at(&peer("a"), InputEvent::MouseMove { x: 0.5, y: 0.5 }, t0);
        e.handle_at(&peer("a"), key(InputKey::Control, true), t0);
        e.handle_at(&peer("a"), InputEvent::MouseButton { button: MouseButton::Left, down: true }, t0);
        e.handle_at(&peer("b"), InputEvent::MouseMove { x: 0.1, y: 0.1 }, t0); // holds nothing
        take(&calls);
        assert!(e.tick(t0 + Duration::from_millis(2900)).is_empty());
        // A heartbeat (never injected) keeps the controller alive.
        e.handle_at(&peer("a"), InputEvent::Heartbeat, t0 + Duration::from_millis(2900));
        assert!(take(&calls).is_empty(), "heartbeats are not injected");
        assert!(e.tick(t0 + Duration::from_millis(5000)).is_empty());
        // Silence for 3 s: released, once.
        assert_eq!(e.tick(t0 + Duration::from_millis(5900)), vec![peer("a")]);
        let c = take(&calls);
        assert!(c.contains(&Call::Key(0x11, false, false)) && c.contains(&Call::Button(MouseButton::Left, false)), "{c:?}");
        assert_eq!(c.len(), 2);
        assert!(e.tick(t0 + Duration::from_secs(60)).is_empty(), "b held nothing, a already released");
        assert!(take(&calls).is_empty());
    }

    #[test]
    fn phys_chord_needs_all_four_physical_keys_and_ignores_injected_ones() {
        let mut c = PhysChord::new();
        // Left Ctrl, left Alt, left Shift, Q (physical).
        assert!(!c.feed(0xA2, true, false));
        assert!(!c.feed(0xA4, true, false));
        assert!(!c.feed(0xA0, true, false));
        assert!(c.feed(0x51, true, false), "completes on the last key");
        assert!(!c.feed(0x51, true, false), "auto-repeat does not fire again");
        assert!(!c.feed(0x51, false, false));
        assert!(c.feed(0x51, true, false), "fires again after Q was released and pressed");
        // Injected events never count, in either direction.
        let mut c = PhysChord::new();
        for vk in [0xA2, 0xA4, 0xA0, 0x51] {
            assert!(!c.feed(vk, true, true));
        }
        assert!(!c.complete());
        // Physical Ctrl+Alt+Q only (no Shift): no.
        let mut c = PhysChord::new();
        for vk in [0xA2, 0xA4] {
            c.feed(vk, true, false);
        }
        assert!(!c.feed(0x51, true, false), "Ctrl+Alt+Q (AltGr+Q = @) must not panic");
        // A flood of injected ups cannot hide the physical chord.
        let mut c = PhysChord::new();
        c.feed(0xA2, true, false);
        c.feed(0xA4, true, false);
        c.feed(0xA0, true, false);
        for _ in 0..20 {
            for vk in [0xA2, 0xA3, 0x11, 0xA4, 0xA5, 0x12, 0xA0, 0xA1, 0x10] {
                c.feed(vk, false, true);
            }
        }
        assert!(c.feed(0x51, true, false));
        // Right-hand modifiers and the generic codes work too; releasing one breaks it.
        let mut c = PhysChord::new();
        for vk in [0xA3, 0xA5, 0xA1] {
            c.feed(vk, true, false);
        }
        assert!(c.feed(0x51, true, false));
        c.feed(0xA5, false, false);
        assert!(!c.complete());
        // AltGr on a Turkish keyboard is LCtrl + RAlt (and Shift+Q makes it a chord on purpose).
        let mut c = PhysChord::new();
        for vk in [0xA2, 0xA5, 0x10] {
            c.feed(vk, true, false);
        }
        assert!(c.feed(0x51, true, false));
        assert!(!PhysChord::new().feed(0x41, true, false), "unrelated key");
    }

    #[test]
    fn release_backlog_keeps_releases_when_the_channel_is_full() {
        let (tx, mut rx) = tokio::sync::mpsc::channel::<InputEvent>(1);
        let mut b = ReleaseBacklog::default();
        let send = |b: &mut ReleaseBacklog, ev| b.send(ev, |e| tx.try_send(e).is_ok());
        send(&mut b, InputEvent::MouseMove { x: 0.0, y: 0.0 }); // fills the channel
        send(&mut b, InputEvent::MouseMove { x: 1.0, y: 1.0 }); // dropped: not a release
        send(&mut b, key(InputKey::Control, false)); // kept
        send(&mut b, key(InputKey::Control, false)); // deduplicated
        send(&mut b, InputEvent::MouseButton { button: MouseButton::Left, down: false }); // kept
        assert_eq!(b.len(), 2);
        assert!(matches!(rx.try_recv(), Ok(InputEvent::MouseMove { .. })));
        send(&mut b, InputEvent::Heartbeat); // flushes one release, heartbeat dropped (full)
        assert_eq!(rx.try_recv().unwrap(), key(InputKey::Control, false));
        send(&mut b, InputEvent::Heartbeat);
        assert_eq!(rx.try_recv().unwrap(), InputEvent::MouseButton { button: MouseButton::Left, down: false });
        assert_eq!(b.len(), 0);
        send(&mut b, InputEvent::Heartbeat);
        assert_eq!(rx.try_recv().unwrap(), InputEvent::Heartbeat);
    }

    #[test]
    fn heartbeat_is_never_injected() {
        let (mut e, calls) = engine(Some(MON));
        e.set_granted([peer("a")].into());
        e.handle(&peer("a"), InputEvent::Heartbeat);
        assert!(take(&calls).is_empty());
    }

    #[test]
    fn altgr_text_is_typed_while_ctrl_and_alt_are_held() {
        // AltGr+Q ("@" on a Turkish keyboard) arrives as Ctrl+Alt down, then the text.
        let (mut e, calls) = engine(Some(MON));
        e.set_granted([peer("a")].into());
        e.handle(&peer("a"), key(InputKey::Control, true));
        e.handle(&peer("a"), key(InputKey::Alt, true));
        e.handle(&peer("a"), InputEvent::Text { text: "@".into() });
        let c = take(&calls);
        assert!(c.contains(&Call::Unicode(b'@' as u16)), "{c:?}");
    }

    #[test]
    fn chord_edge_fires_once_per_press() {
        let mut c = ChordEdge::default();
        assert!(!c.update(false));
        assert!(c.update(true));
        assert!(!c.update(true));
        assert!(!c.update(false));
        assert!(c.update(true));
    }

    #[test]
    fn panic_watcher_revokes_everything_and_stops_when_idle() {
        let (ctx, mut crx) = tokio::sync::mpsc::unbounded_channel();
        let pending: Arc<Mutex<Vec<NetEvent>>> = Arc::default();
        let fire = Arc::new(AtomicBool::new(false));
        let f = fire.clone();
        let ic = InputControl::with_probe(ctx, pending.clone(), Arc::new(move || f.load(Ordering::Relaxed)));
        ic.set_stream(Some(CaptureTarget::Monitor(1)), true);
        ic.set_granted(&[peer("a")]);
        assert!(*lock(&ic.shared.watcher_running));
        std::thread::sleep(Duration::from_millis(150));
        assert!(lock(&pending).is_empty(), "no chord, no panic");
        fire.store(true, Ordering::Relaxed);
        let t0 = std::time::Instant::now();
        while lock(&pending).is_empty() {
            assert!(t0.elapsed() < Duration::from_secs(2), "panic not detected");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(matches!(lock(&pending)[0], NetEvent::FullControlPanic));
        assert!(matches!(crx.try_recv(), Ok(NetCommand::RevokeAllFullControl)));
        assert!(!lock(&ic.shared.engine).has_grants());
        // The watcher exits on its own once nothing is granted.
        let t0 = std::time::Instant::now();
        while *lock(&ic.shared.watcher_running) {
            assert!(t0.elapsed() < Duration::from_secs(2), "watcher did not stop");
            std::thread::sleep(Duration::from_millis(10));
        }
        // A panic without grants is a no-op.
        ic.panic();
        assert_eq!(lock(&pending).len(), 1);
    }
}
