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
fn phys_esc_hold_needs_five_continuous_physical_seconds() {
    let t0 = Instant::now();
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    let mut c = PhysChord::new();
    assert!(!c.held_long(at(10_000)), "nothing pressed");
    c.feed(0x1B, true, false, at(0));
    assert!(!c.held_long(at(4_999)));
    assert!(c.held_long(at(5_000)));
    // Auto-repeat key-downs do not restart the timer.
    c.feed(0x1B, true, false, at(4_000));
    assert!(c.held_long(at(5_000)));
    // Releasing re-arms: a new hold counts from its own press.
    c.feed(0x1B, false, false, at(6_000));
    assert!(!c.held_long(at(7_000)));
    c.feed(0x1B, true, false, at(8_000));
    assert!(!c.held_long(at(12_999)));
    assert!(c.held_long(at(13_000)));
    // Other keys are irrelevant, in both directions.
    c.feed(0x41, false, false, at(13_100));
    c.feed(0x41, true, false, at(13_100));
    assert!(c.held_long(at(13_200)));
    c.reset();
    assert!(!c.held_long(at(20_000)));
}

#[test]
fn injected_esc_never_counts() {
    let t0 = Instant::now();
    let mut c = PhysChord::new();
    c.feed(0x1B, true, true, t0);
    assert!(!c.held_long(t0 + Duration::from_secs(60)), "injected press does not start a hold");
    // A flood of injected Esc-ups cannot hide (reset) the physical hold.
    c.feed(0x1B, true, false, t0);
    for i in 0..20 {
        c.feed(0x1B, false, true, t0 + Duration::from_millis(i * 100));
    }
    assert!(c.held_long(t0 + Duration::from_secs(5)));
    // ... and injected downs cannot fake one after a physical release.
    c.feed(0x1B, false, false, t0 + Duration::from_secs(6));
    c.feed(0x1B, true, true, t0 + Duration::from_secs(6));
    assert!(!c.held_long(t0 + Duration::from_secs(60)));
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
    assert!(lock(&pending).is_empty(), "no hold, no panic");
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
