//! Viewer side of full control: turns iced keyboard / mouse input into [`InputEvent`]s and
//! tracks what the remote machine currently has pressed. Pure logic, no UI, unit-tested.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use iced::keyboard::key::{Code, Named, Physical};
use iced::keyboard::{Key, Modifiers};
use iced::mouse::ScrollDelta;
use lumora_proto::{InputEvent, InputKey, MAX_INPUT_TEXT_CHARS, MouseButton};

const LETTERS: [Code; 26] = [
    Code::KeyA, Code::KeyB, Code::KeyC, Code::KeyD, Code::KeyE, Code::KeyF, Code::KeyG, Code::KeyH,
    Code::KeyI, Code::KeyJ, Code::KeyK, Code::KeyL, Code::KeyM, Code::KeyN, Code::KeyO, Code::KeyP,
    Code::KeyQ, Code::KeyR, Code::KeyS, Code::KeyT, Code::KeyU, Code::KeyV, Code::KeyW, Code::KeyX,
    Code::KeyY, Code::KeyZ,
];

const DIGITS: [Code; 10] = [
    Code::Digit0, Code::Digit1, Code::Digit2, Code::Digit3, Code::Digit4, Code::Digit5, Code::Digit6,
    Code::Digit7, Code::Digit8, Code::Digit9,
];

/// Pixels per wheel notch when the platform reports pixel deltas.
const PIXELS_PER_NOTCH: f32 = 40.0;

/// What a key press turns into on the remote machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Typed {
    /// Typed characters (injected as Unicode, so Turkish letters work on any layout).
    Text(String),
    /// A named / shortcut key (held until released).
    Key(InputKey),
}

fn is_modifier_key(n: &Named) -> bool {
    matches!(
        n,
        Named::Shift | Named::Control | Named::Alt | Named::AltGraph | Named::Super | Named::Meta | Named::Hyper
    )
}

fn named_key(n: &Named) -> Option<InputKey> {
    Some(match n {
        Named::Enter => InputKey::Enter,
        Named::Backspace => InputKey::Backspace,
        Named::Tab => InputKey::Tab,
        Named::Escape => InputKey::Escape,
        Named::Delete => InputKey::Delete,
        Named::Insert => InputKey::Insert,
        Named::Home => InputKey::Home,
        Named::End => InputKey::End,
        Named::PageUp => InputKey::PageUp,
        Named::PageDown => InputKey::PageDown,
        Named::ArrowLeft => InputKey::Left,
        Named::ArrowRight => InputKey::Right,
        Named::ArrowUp => InputKey::Up,
        Named::ArrowDown => InputKey::Down,
        Named::Space => InputKey::Space,
        Named::F1 => InputKey::F(1),
        Named::F2 => InputKey::F(2),
        Named::F3 => InputKey::F(3),
        Named::F4 => InputKey::F(4),
        Named::F5 => InputKey::F(5),
        Named::F6 => InputKey::F(6),
        Named::F7 => InputKey::F(7),
        Named::F8 => InputKey::F(8),
        Named::F9 => InputKey::F(9),
        Named::F10 => InputKey::F(10),
        Named::F11 => InputKey::F(11),
        Named::F12 => InputKey::F(12),
        _ => return None,
    })
}

/// Letter / digit key for shortcuts (Ctrl+C ...). Uses the logical character when it is an
/// ASCII letter / digit, else the physical position (so AltGr / non-Latin layouts still work).
fn letter_digit(key: &Key, physical: &Physical) -> Option<InputKey> {
    if let Key::Character(c) = key.as_ref() {
        let mut it = c.chars();
        if let (Some(ch), None) = (it.next(), it.next()) {
            if ch.is_ascii_alphabetic() {
                return Some(InputKey::Letter(ch.to_ascii_lowercase() as u8 - b'a'));
            }
            if ch.is_ascii_digit() {
                return Some(InputKey::Digit(ch as u8 - b'0'));
            }
        }
    }
    if let Physical::Code(code) = physical {
        if let Some(i) = LETTERS.iter().position(|c| c == code) {
            return Some(InputKey::Letter(i as u8));
        }
        if let Some(i) = DIGITS.iter().position(|c| c == code) {
            return Some(InputKey::Digit(i as u8));
        }
    }
    None
}

fn printable(text: Option<&str>) -> Option<String> {
    let t: String = text?.chars().filter(|c| !c.is_control()).take(MAX_INPUT_TEXT_CHARS).collect();
    (!t.is_empty()).then_some(t)
}

/// How long Esc must be held to leave control mode.
pub const ESC_HOLD: Duration = Duration::from_secs(5);

/// What releasing Esc means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EscRelease {
    /// Esc was not being tracked (nothing to do).
    None,
    /// Released before the hold time: forward a normal Esc tap to the remote machine.
    Tap,
    /// The hold already completed (or completes exactly now): forward nothing.
    Held,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum EscPhase {
    #[default]
    Idle,
    Down(Instant),
    /// The hold completed; stays until the key is released so auto-repeat is swallowed.
    Done,
}

/// "Hold Esc for 5 seconds to leave control mode". Esc is never forwarded on press: a short
/// tap is forwarded on release, a long hold exits. Times are passed in (unit-testable).
#[derive(Debug, Default)]
pub struct EscHold {
    phase: EscPhase,
}

impl EscHold {
    /// Esc went down. Returns `true` for a fresh press, `false` for OS auto-repeat.
    pub fn press(&mut self, now: Instant) -> bool {
        if self.phase == EscPhase::Idle {
            self.phase = EscPhase::Down(now);
            true
        } else {
            false
        }
    }

    /// Esc went up.
    pub fn release(&mut self, now: Instant) -> EscRelease {
        match std::mem::take(&mut self.phase) {
            EscPhase::Idle => EscRelease::None,
            EscPhase::Down(t) if now.saturating_duration_since(t) < ESC_HOLD => EscRelease::Tap,
            EscPhase::Down(_) | EscPhase::Done => EscRelease::Held,
        }
    }

    /// Timer tick; `true` exactly once when the hold time has just been reached.
    pub fn tick(&mut self, now: Instant) -> bool {
        match self.phase {
            EscPhase::Down(t) if now.saturating_duration_since(t) >= ESC_HOLD => {
                self.phase = EscPhase::Done;
                true
            }
            _ => false,
        }
    }

    /// Esc is down and the exit has not fired yet (a countdown is showing).
    pub fn holding(&self) -> bool {
        matches!(self.phase, EscPhase::Down(_))
    }

    /// Esc is physically down (counting or already fired): its repeats must be swallowed.
    pub fn is_down(&self) -> bool {
        self.phase != EscPhase::Idle
    }

    /// Whole seconds left (5, 4, ... 1) while counting down.
    pub fn remaining_secs(&self, now: Instant) -> Option<u32> {
        match self.phase {
            EscPhase::Down(t) => {
                let left = ESC_HOLD.saturating_sub(now.saturating_duration_since(t));
                Some(left.as_millis().div_ceil(1000).max(1) as u32)
            }
            _ => None,
        }
    }

    pub fn reset(&mut self) {
        self.phase = EscPhase::Idle;
    }

    /// Marks a hold in progress as finished (control mode was left): the still-held key's
    /// auto-repeats and its final release are swallowed. No-op while Idle.
    pub fn mark_done(&mut self) {
        if self.phase != EscPhase::Idle {
            self.phase = EscPhase::Done;
        }
    }
}

/// Maps a key press. Modifier keys themselves are handled via [`ControlState::on_modifiers`];
/// the Windows / Super key is never forwarded.
pub fn map_press(key: &Key, physical: &Physical, modifiers: Modifiers, text: Option<&str>) -> Option<Typed> {
    if modifiers.logo() {
        return None;
    }
    match key.as_ref() {
        Key::Named(n) => {
            if is_modifier_key(&n) {
                return None;
            }
            named_key(&n).map(Typed::Key)
        }
        Key::Character(c) => {
            let typed = printable(text);
            let (ctrl, alt) = (modifiers.control(), modifiers.alt());
            // Exactly one of Ctrl / Alt = a shortcut. Both together is AltGr on many layouts:
            // that types a character (e.g. "@"), unless there is no text (a real Ctrl+Alt chord).
            let shortcut = ctrl != alt || (ctrl && alt && typed.is_none());
            if shortcut {
                letter_digit(key, physical).map(Typed::Key)
            } else {
                typed.or_else(|| printable(Some(c))).map(Typed::Text)
            }
        }
        Key::Unidentified => None,
    }
}

/// Key that a release event refers to (named keys, letters, digits).
fn release_key(key: &Key, physical: &Physical) -> Option<InputKey> {
    match key.as_ref() {
        Key::Named(n) if !is_modifier_key(&n) => named_key(&n),
        Key::Named(_) => None,
        _ => letter_digit(key, physical),
    }
}

/// Wheel notches of a scroll event (positive `y` = up, like iced / winit).
pub fn scroll_notches(delta: ScrollDelta) -> (f32, f32) {
    match delta {
        ScrollDelta::Lines { x, y } => (x, y),
        ScrollDelta::Pixels { x, y } => (x / PIXELS_PER_NOTCH, y / PIXELS_PER_NOTCH),
    }
}

/// Everything the viewer has pressed on the remote machine, plus the mode flags.
#[derive(Debug, Default)]
pub struct ControlState {
    /// "Kontrol modu" is on: input is forwarded.
    pub on: bool,
    /// The input connection to the streamer is up.
    pub connected: bool,
    down_keys: HashSet<InputKey>,
    /// shift, control, alt
    mods: [bool; 3],
    buttons: [bool; 3],
    /// Esc hold-to-exit tracking (Esc is not forwarded on press).
    pub esc: EscHold,
}

const MOD_KEYS: [InputKey; 3] = [InputKey::Shift, InputKey::Control, InputKey::Alt];

fn button_ix(b: MouseButton) -> usize {
    match b {
        MouseButton::Left => 0,
        MouseButton::Right => 1,
        MouseButton::Middle => 2,
    }
}

impl ControlState {
    /// Input is forwarded only while the mode is on and the connection is up.
    pub fn active(&self) -> bool {
        self.on && self.connected
    }

    /// Mouse position over the video (normalized), `None` = outside it.
    pub fn on_move(&self, pos: Option<(f32, f32)>) -> Option<InputEvent> {
        let (x, y) = pos?;
        self.active().then_some(InputEvent::MouseMove { x, y })
    }

    /// A button press needs a position inside the video; a release always goes through.
    pub fn on_button(&mut self, button: MouseButton, down: bool, pos: Option<(f32, f32)>) -> Vec<InputEvent> {
        let i = button_ix(button);
        if down {
            let Some((x, y)) = pos else { return vec![] };
            if !self.active() {
                return vec![];
            }
            self.buttons[i] = true;
            vec![InputEvent::MouseMove { x, y }, InputEvent::MouseButton { button, down: true }]
        } else if std::mem::take(&mut self.buttons[i]) {
            vec![InputEvent::MouseButton { button, down: false }]
        } else {
            vec![]
        }
    }

    pub fn on_scroll(&self, delta: ScrollDelta, pos: Option<(f32, f32)>) -> Option<InputEvent> {
        pos?;
        if !self.active() {
            return None;
        }
        let (dx, dy) = scroll_notches(delta);
        (dx != 0.0 || dy != 0.0).then_some(InputEvent::Wheel { dx, dy })
    }

    pub fn on_press(&mut self, key: &Key, physical: &Physical, modifiers: Modifiers, text: Option<&str>) -> Vec<InputEvent> {
        if !self.active() {
            return vec![];
        }
        match map_press(key, physical, modifiers, text) {
            Some(Typed::Text(text)) => vec![InputEvent::Text { text }],
            Some(Typed::Key(k)) => {
                self.down_keys.insert(k);
                vec![InputEvent::Key { key: k, down: true }]
            }
            None => vec![],
        }
    }

    /// A plain Esc tap for the remote machine (Esc is held back until its release).
    pub fn esc_tap(&self) -> Vec<InputEvent> {
        if !self.active() {
            return vec![];
        }
        vec![
            InputEvent::Key { key: InputKey::Escape, down: true },
            InputEvent::Key { key: InputKey::Escape, down: false },
        ]
    }

    pub fn on_release(&mut self, key: &Key, physical: &Physical) -> Vec<InputEvent> {
        match release_key(key, physical) {
            Some(k) if self.down_keys.remove(&k) => vec![InputEvent::Key { key: k, down: false }],
            _ => vec![],
        }
    }

    /// Shift / Ctrl / Alt are forwarded as down / up when they change.
    pub fn on_modifiers(&mut self, m: Modifiers) -> Vec<InputEvent> {
        if !self.active() {
            return vec![];
        }
        let now = [m.shift(), m.control(), m.alt()];
        let mut out = Vec::new();
        for i in 0..3 {
            if now[i] != self.mods[i] {
                self.mods[i] = now[i];
                out.push(InputEvent::Key { key: MOD_KEYS[i], down: now[i] });
            }
        }
        out
    }

    /// Releases everything the remote machine still holds from us (mode off, connection lost).
    pub fn release_all(&mut self) -> Vec<InputEvent> {
        // Esc may still be physically held (hold-exit, revoke): keep swallowing it until released.
        self.esc.mark_done();
        let mut out = Vec::new();
        let mut keys: Vec<InputKey> = self.down_keys.drain().collect();
        keys.sort_by_key(|k| k.code());
        out.extend(keys.into_iter().map(|key| InputEvent::Key { key, down: false }));
        for i in 0..3 {
            if std::mem::take(&mut self.mods[i]) {
                out.push(InputEvent::Key { key: MOD_KEYS[i], down: false });
            }
        }
        for (i, b) in [MouseButton::Left, MouseButton::Right, MouseButton::Middle].into_iter().enumerate() {
            if std::mem::take(&mut self.buttons[i]) {
                out.push(InputEvent::MouseButton { button: b, down: false });
            }
        }
        out
    }

    /// Releases just the mouse buttons (the pointer left the video while dragging).
    pub fn release_buttons(&mut self) -> Vec<InputEvent> {
        let mut out = Vec::new();
        for (i, b) in [MouseButton::Left, MouseButton::Right, MouseButton::Middle].into_iter().enumerate() {
            if std::mem::take(&mut self.buttons[i]) {
                out.push(InputEvent::MouseButton { button: b, down: false });
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ch(s: &str) -> Key {
        Key::Character(s.into())
    }
    fn code(c: Code) -> Physical {
        Physical::Code(c)
    }
    fn active() -> ControlState {
        ControlState { on: true, connected: true, ..Default::default() }
    }

    #[test]
    fn printable_characters_become_text_including_turkish() {
        let none = Modifiers::empty();
        assert_eq!(map_press(&ch("a"), &code(Code::KeyA), none, Some("a")), Some(Typed::Text("a".into())));
        assert_eq!(map_press(&ch("A"), &code(Code::KeyA), Modifiers::SHIFT, Some("A")), Some(Typed::Text("A".into())));
        assert_eq!(map_press(&ch("ş"), &code(Code::Semicolon), none, Some("ş")), Some(Typed::Text("ş".into())));
        assert_eq!(map_press(&ch("İ"), &code(Code::Quote), Modifiers::SHIFT, Some("İ")), Some(Typed::Text("İ".into())));
        // Text missing: falls back to the logical character.
        assert_eq!(map_press(&ch("ğ"), &code(Code::BracketLeft), none, None), Some(Typed::Text("ğ".into())));
    }

    #[test]
    fn altgr_types_characters_but_ctrl_and_alt_alone_are_shortcuts() {
        // AltGr + Q = "@" on a Turkish layout reports Ctrl+Alt with text.
        assert_eq!(
            map_press(&ch("@"), &code(Code::KeyQ), Modifiers::CTRL | Modifiers::ALT, Some("@")),
            Some(Typed::Text("@".into()))
        );
        assert_eq!(
            map_press(&ch("c"), &code(Code::KeyC), Modifiers::CTRL, Some("\u{3}")),
            Some(Typed::Key(InputKey::Letter(2)))
        );
        assert_eq!(
            map_press(&ch("c"), &code(Code::KeyC), Modifiers::CTRL, Some("c")),
            Some(Typed::Key(InputKey::Letter(2)))
        );
        assert_eq!(
            map_press(&ch("1"), &code(Code::Digit1), Modifiers::ALT, None),
            Some(Typed::Key(InputKey::Digit(1)))
        );
        // Ctrl + a key without an ASCII name falls back to its physical position.
        assert_eq!(
            map_press(&ch("ç"), &code(Code::KeyV), Modifiers::CTRL, None),
            Some(Typed::Key(InputKey::Letter(21)))
        );
    }

    #[test]
    fn named_keys_and_modifier_keys() {
        let none = Modifiers::empty();
        let k = |n| Key::Named(n);
        assert_eq!(map_press(&k(Named::Enter), &code(Code::Enter), none, Some("\r")), Some(Typed::Key(InputKey::Enter)));
        assert_eq!(map_press(&k(Named::ArrowLeft), &code(Code::ArrowLeft), none, None), Some(Typed::Key(InputKey::Left)));
        assert_eq!(map_press(&k(Named::F5), &code(Code::F5), none, None), Some(Typed::Key(InputKey::F(5))));
        assert_eq!(map_press(&k(Named::Space), &code(Code::Space), none, Some(" ")), Some(Typed::Key(InputKey::Space)));
        // Modifier keys come through ModifiersChanged, never as presses.
        assert_eq!(map_press(&k(Named::Shift), &code(Code::ShiftLeft), Modifiers::SHIFT, None), None);
        assert_eq!(map_press(&k(Named::Control), &code(Code::ControlLeft), Modifiers::CTRL, None), None);
        assert_eq!(map_press(&k(Named::CapsLock), &code(Code::CapsLock), none, None), None);
    }

    #[test]
    fn the_windows_key_is_never_forwarded() {
        assert_eq!(map_press(&ch("d"), &code(Code::KeyD), Modifiers::LOGO, Some("d")), None);
        assert_eq!(map_press(&Key::Named(Named::Super), &code(Code::SuperLeft), Modifiers::LOGO, None), None);
        let mut s = active();
        assert!(s.on_press(&ch("r"), &code(Code::KeyR), Modifiers::LOGO, Some("r")).is_empty());
    }

    #[test]
    fn esc_hold_tap_hold_and_repeat() {
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        // Short tap.
        let mut e = EscHold::default();
        assert!(e.press(t0));
        assert!(!e.press(t0 + ms(500)), "auto-repeat does not restart the timer");
        assert!(e.holding() && e.is_down());
        assert!(!e.tick(t0 + ms(4900)));
        assert_eq!(e.release(t0 + ms(4900)), EscRelease::Tap);
        assert!(!e.is_down());
        assert_eq!(e.release(t0 + ms(5000)), EscRelease::None);
        // Full hold: tick fires once, release forwards nothing, repeats are swallowed.
        assert!(e.press(t0));
        assert_eq!(e.remaining_secs(t0), Some(5));
        assert_eq!(e.remaining_secs(t0 + ms(1500)), Some(4));
        assert_eq!(e.remaining_secs(t0 + ms(4999)), Some(1));
        assert!(e.tick(t0 + ms(5000)));
        assert!(!e.tick(t0 + ms(5100)), "fires once");
        assert!(!e.holding() && e.is_down());
        assert!(!e.press(t0 + ms(5200)));
        assert_eq!(e.release(t0 + ms(6000)), EscRelease::Held);
        // Released exactly after the time without a tick in between: still an exit, no tap.
        assert!(e.press(t0));
        assert_eq!(e.release(t0 + ESC_HOLD), EscRelease::Held);
        // Reset drops the state.
        assert!(e.press(t0));
        e.reset();
        assert!(!e.is_down() && e.remaining_secs(t0).is_none());
    }

    #[test]
    fn esc_held_through_leaving_control_is_swallowed_until_release() {
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        let mut s = active();
        assert!(s.esc.press(t0));
        assert!(s.esc.tick(t0 + ESC_HOLD));
        assert!(s.release_all().is_empty());
        s.on = false;
        assert!(s.esc.is_down(), "auto-repeats after leaving are still swallowed");
        assert!(!s.esc.press(t0 + ESC_HOLD + ms(30)));
        assert!(!s.esc.holding() && !s.esc.tick(t0 + ESC_HOLD + ms(100)));
        assert_eq!(s.esc.release(t0 + ESC_HOLD + ms(500)), EscRelease::Held);
        assert!(!s.esc.is_down(), "next Esc works normally again");
        // Revoke while Esc is mid-countdown behaves the same.
        let mut s = active();
        s.esc.press(t0);
        s.release_all();
        assert!(!s.esc.holding() && s.esc.is_down());
        assert_eq!(s.esc.release(t0 + ms(100)), EscRelease::Held);
        // Idle stays idle.
        let mut s = active();
        s.release_all();
        assert!(!s.esc.is_down());
    }

    #[test]
    fn esc_tap_is_forwarded_whole_and_only_when_active() {
        let mut s = active();
        assert_eq!(
            s.esc_tap(),
            vec![
                InputEvent::Key { key: InputKey::Escape, down: true },
                InputEvent::Key { key: InputKey::Escape, down: false }
            ]
        );
        s.esc.press(Instant::now());
        assert!(s.release_all().is_empty(), "nothing is left pressed on the remote");
        assert!(s.esc.is_down() && !s.esc.holding(), "still-held Esc keeps being swallowed");
        assert_eq!(s.esc.release(Instant::now()), EscRelease::Held);
        assert!(!s.esc.is_down());
        assert!(ControlState::default().esc_tap().is_empty());
        let ca = Modifiers::CTRL | Modifiers::ALT;
        let mut s = active();
        s.on_modifiers(ca);
        assert_eq!(
            s.on_press(&ch("@"), &code(Code::KeyQ), ca, Some("@")),
            vec![InputEvent::Text { text: "@".into() }]
        );
    }

    #[test]
    fn keys_are_tracked_and_released() {
        let mut s = active();
        let ctrl = Modifiers::CTRL;
        assert_eq!(s.on_modifiers(ctrl), vec![InputEvent::Key { key: InputKey::Control, down: true }]);
        assert!(s.on_modifiers(ctrl).is_empty(), "no change, no event");
        assert_eq!(
            s.on_press(&ch("v"), &code(Code::KeyV), ctrl, Some("\u{16}")),
            vec![InputEvent::Key { key: InputKey::Letter(21), down: true }]
        );
        assert_eq!(
            s.on_release(&ch("v"), &code(Code::KeyV)),
            vec![InputEvent::Key { key: InputKey::Letter(21), down: false }]
        );
        assert!(s.on_release(&ch("v"), &code(Code::KeyV)).is_empty(), "never released twice");
        // Typed text has no release.
        s.on_modifiers(Modifiers::empty());
        assert_eq!(s.on_press(&ch("a"), &code(Code::KeyA), Modifiers::empty(), Some("a")), vec![InputEvent::Text { text: "a".into() }]);
        assert!(s.on_release(&ch("a"), &code(Code::KeyA)).is_empty());
        // Held keys + modifiers + buttons are all released on leave.
        s.on_modifiers(Modifiers::SHIFT);
        s.on_press(&Key::Named(Named::ArrowDown), &code(Code::ArrowDown), Modifiers::SHIFT, None);
        s.on_button(MouseButton::Left, true, Some((0.5, 0.5)));
        let out = s.release_all();
        assert!(out.contains(&InputEvent::Key { key: InputKey::Down, down: false }));
        assert!(out.contains(&InputEvent::Key { key: InputKey::Shift, down: false }));
        assert!(out.contains(&InputEvent::MouseButton { button: MouseButton::Left, down: false }));
        assert_eq!(out.len(), 3);
        assert!(s.release_all().is_empty());
    }

    #[test]
    fn nothing_is_sent_unless_active() {
        let mut s = ControlState { on: true, connected: false, ..Default::default() };
        assert!(s.on_press(&ch("a"), &code(Code::KeyA), Modifiers::empty(), Some("a")).is_empty());
        assert!(s.on_button(MouseButton::Left, true, Some((0.1, 0.1))).is_empty());
        assert!(s.on_move(Some((0.1, 0.1))).is_none());
        assert!(s.on_modifiers(Modifiers::CTRL).is_empty());
        s.connected = true;
        s.on = false;
        assert!(s.on_move(Some((0.1, 0.1))).is_none());
    }

    #[test]
    fn mouse_events_need_the_video_area() {
        let mut s = active();
        assert!(s.on_move(None).is_none(), "outside the video is ignored");
        assert_eq!(s.on_move(Some((0.25, 0.75))), Some(InputEvent::MouseMove { x: 0.25, y: 0.75 }));
        assert!(s.on_button(MouseButton::Right, true, None).is_empty(), "press outside the video");
        let down = s.on_button(MouseButton::Right, true, Some((0.5, 0.25)));
        assert_eq!(
            down,
            vec![
                InputEvent::MouseMove { x: 0.5, y: 0.25 },
                InputEvent::MouseButton { button: MouseButton::Right, down: true }
            ]
        );
        // The release is sent even when the pointer is outside the video now.
        assert_eq!(s.on_button(MouseButton::Right, false, None), vec![InputEvent::MouseButton { button: MouseButton::Right, down: false }]);
        assert!(s.on_button(MouseButton::Right, false, None).is_empty());
        assert!(s.on_scroll(ScrollDelta::Lines { x: 0.0, y: 1.0 }, None).is_none());
        assert_eq!(
            s.on_scroll(ScrollDelta::Lines { x: 0.0, y: -2.0 }, Some((0.5, 0.5))),
            Some(InputEvent::Wheel { dx: 0.0, dy: -2.0 })
        );
        assert_eq!(
            s.on_scroll(ScrollDelta::Pixels { x: 0.0, y: 80.0 }, Some((0.5, 0.5))),
            Some(InputEvent::Wheel { dx: 0.0, dy: 2.0 })
        );
        assert!(s.on_scroll(ScrollDelta::Pixels { x: 0.0, y: 0.0 }, Some((0.5, 0.5))).is_none());
    }

    #[test]
    fn widget_positions_map_through_letterbox_to_the_streamed_frame() {
        use crate::video::widget_to_video;
        let s = active();
        // 16:9 stream shown in a square widget: letterboxed, video spans y 0.21875..0.78125.
        let (size, video) = ((800.0, 800.0), (1920.0, 1080.0));
        assert!(widget_to_video((400.0, 50.0), size, video, 0.0).is_none(), "on the black bar");
        let mapped = widget_to_video((400.0, 400.0), size, video, 0.0);
        assert_eq!(s.on_move(mapped), Some(InputEvent::MouseMove { x: 0.5, y: 0.5 }));
        let top_left = widget_to_video((0.0, 175.0), size, video, 0.0).unwrap();
        assert!(top_left.0.abs() < 1e-4 && top_left.1.abs() < 1e-3, "{top_left:?}");
    }
}
