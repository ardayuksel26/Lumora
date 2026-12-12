//! Key mapping: iced key events to [`InputKey`] / typed text, and scroll normalisation.

use iced::keyboard::key::{Code, Named, Physical};
use iced::keyboard::{Key, Modifiers};
use iced::mouse::ScrollDelta;
use lumora_proto::{InputKey, MAX_INPUT_TEXT_CHARS};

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
pub(super) fn release_key(key: &Key, physical: &Physical) -> Option<InputKey> {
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
