//! Keyboard shortcuts of the room screen.

use iced::keyboard;

/// Keyboard shortcuts the room cares about (see [`key_action`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyAction {
    Escape,
    Fullscreen,
    Stats,
    ToggleMute,
    ToggleDeafen,
    /// Space: play / pause the shared stream (remote control).
    PlayPause,
}

/// Maps a key press to a room shortcut. `captured` = a focused widget (the
/// chat input) already consumed the key, so plain letters must not trigger.
pub fn key_action(key: &keyboard::Key, modifiers: keyboard::Modifiers, captured: bool) -> Option<KeyAction> {
    let chord = modifiers.control() && modifiers.shift() && !modifiers.alt();
    use keyboard::key::Named;
    match key.as_ref() {
        keyboard::Key::Named(Named::Escape) => Some(KeyAction::Escape),
        keyboard::Key::Named(Named::Space)
            if !captured && !modifiers.control() && !modifiers.alt() && !modifiers.command() =>
        {
            Some(KeyAction::PlayPause)
        }
        keyboard::Key::Character(c) if !captured => {
            if c.eq_ignore_ascii_case("f") && !modifiers.control() && !modifiers.alt() && !modifiers.command() {
                Some(KeyAction::Fullscreen)
            } else if c.eq_ignore_ascii_case("s") && modifiers.control() && modifiers.shift() {
                Some(KeyAction::Stats)
            } else if c.eq_ignore_ascii_case("m") && chord {
                Some(KeyAction::ToggleMute)
            } else if c.eq_ignore_ascii_case("d") && chord {
                Some(KeyAction::ToggleDeafen)
            } else {
                None
            }
        }
        _ => None,
    }
}
