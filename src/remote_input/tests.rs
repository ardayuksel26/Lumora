use super::*;
use iced::keyboard::key::{Code, Named};
use std::time::{Duration, Instant};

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
