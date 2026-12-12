//! Viewer side of full control: turns iced keyboard / mouse input into [`InputEvent`]s and
//! tracks what the remote machine currently has pressed. Pure logic, no UI, unit-tested.

use std::collections::HashSet;

use iced::keyboard::key::Physical;
use iced::keyboard::{Key, Modifiers};
use iced::mouse::ScrollDelta;
use lumora_proto::{InputEvent, InputKey, MouseButton};

mod esc;
mod keys;

pub use esc::*;
pub use keys::*;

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
mod tests;
