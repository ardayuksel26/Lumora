use super::*;

use iroh::{Endpoint, PublicKey};
use iroh_gossip::TopicId;
use lumora_proto::{InputEvent, InputKey, MAX_INPUT_TEXT_CHARS, MouseButton, NetEvent, PeerId};
use std::{collections::HashSet, sync::{Arc, atomic::{AtomicUsize, Ordering}}, time::{Duration, Instant}};
use tokio::sync::mpsc;

#[test]
fn frames_roundtrip() {
    let evs = [
        InputEvent::MouseMove { x: 0.25, y: 0.75 },
        InputEvent::MouseButton { button: MouseButton::Middle, down: true },
        InputEvent::Wheel { dx: 0.0, dy: -3.0 },
        InputEvent::Key { key: InputKey::Letter(2), down: false },
        InputEvent::Key { key: InputKey::F(12), down: true },
        InputEvent::Text { text: "şğüıİöç 日本".into() },
        InputEvent::Heartbeat,
    ];
    for ev in evs {
        let f = encode_frame(&ev).unwrap();
        let n = u16::from_le_bytes([f[0], f[1]]) as usize;
        assert_eq!(n, f.len() - 2);
        assert_eq!(decode_payload(&f[2..]).unwrap(), ev);
    }
    assert!(encode_frame(&InputEvent::ReleaseAll).is_none(), "ReleaseAll is local-only");
}

#[test]
fn releases_are_identified() {
    assert!(is_release(&InputEvent::Key { key: InputKey::Shift, down: false }));
    assert!(is_release(&InputEvent::MouseButton { button: MouseButton::Left, down: false }));
    assert!(!is_release(&InputEvent::Key { key: InputKey::Shift, down: true }));
    assert!(!is_release(&InputEvent::MouseButton { button: MouseButton::Left, down: true }));
    assert!(!is_release(&InputEvent::Heartbeat));
    assert!(!is_release(&InputEvent::MouseMove { x: 0.0, y: 0.0 }));
}

#[test]
fn preauth_slots_are_capped_and_released() {
    let ctr = AtomicUsize::new(0);
    let guards: Vec<_> = (0..MAX_PREAUTH).map(|_| PreauthGuard::try_new(&ctr).unwrap()).collect();
    assert!(PreauthGuard::try_new(&ctr).is_none(), "cap reached");
    assert_eq!(ctr.load(Ordering::SeqCst), MAX_PREAUTH, "a refused attempt does not leak a slot");
    drop(guards);
    assert!(PreauthGuard::try_new(&ctr).is_some());
    assert_eq!(ctr.load(Ordering::SeqCst), 0);
}

#[test]
fn coordinates_are_validated() {
    assert_eq!(
        sanitize(WireInput::MouseMove { x: -3.0, y: 9.0 }),
        Some(InputEvent::MouseMove { x: 0.0, y: 1.0 })
    );
    assert_eq!(sanitize(WireInput::MouseMove { x: f32::NAN, y: 0.5 }), None);
    assert_eq!(sanitize(WireInput::MouseMove { x: 0.5, y: f32::INFINITY }), None);
    assert_eq!(sanitize(WireInput::Wheel { dx: f32::NAN, dy: 0.0 }), None);
    assert_eq!(
        sanitize(WireInput::Wheel { dx: 1e9, dy: -1e9 }),
        Some(InputEvent::Wheel { dx: MAX_WHEEL, dy: -MAX_WHEEL })
    );
}

#[test]
fn keys_and_buttons_are_validated() {
    assert_eq!(sanitize(WireInput::MouseButton { button: 3, down: true }), None);
    assert_eq!(sanitize(WireInput::Key { code: 0, down: true }), None);
    assert_eq!(sanitize(WireInput::Key { code: 200, down: true }), None);
    assert_eq!(
        sanitize(WireInput::Key { code: InputKey::Enter.code(), down: true }),
        Some(InputEvent::Key { key: InputKey::Enter, down: true })
    );
}

#[test]
fn text_is_filtered_and_limited() {
    assert_eq!(
        sanitize(WireInput::Text { text: "a\nb\u{0}c\t\u{7f}".into() }),
        Some(InputEvent::Text { text: "abc".into() })
    );
    assert_eq!(sanitize(WireInput::Text { text: "\n\r\u{1b}".into() }), None);
    assert_eq!(sanitize(WireInput::Text { text: String::new() }), None);
    let ok = "ç".repeat(MAX_INPUT_TEXT_CHARS);
    assert!(sanitize(WireInput::Text { text: ok }).is_some());
    let long = "a".repeat(MAX_INPUT_TEXT_CHARS + 1);
    assert_eq!(sanitize(WireInput::Text { text: long }), None);
}

#[test]
fn garbage_and_oversized_payloads_are_rejected() {
    assert_eq!(decode_payload(&[]), None);
    assert_eq!(decode_payload(&[0xff, 0xff, 0xff]), None);
    assert_eq!(decode_payload(&vec![0u8; MAX_FRAME + 1]), None);
    // A text frame can never exceed the frame cap: 64 chars * 4 bytes + header.
    let ev = InputEvent::Text { text: "😀".repeat(MAX_INPUT_TEXT_CHARS) };
    assert!(encode_frame(&ev).unwrap().len() <= 2 + MAX_FRAME);
}

#[test]
fn rate_limiter_drops_excess_and_recovers() {
    let mut l = RateLimiter::new(600);
    let t0 = Instant::now();
    let allowed = (0..1000).filter(|_| l.allow_at(t0)).count();
    assert_eq!(allowed, 600);
    assert!(l.allow_at(t0 + Duration::from_millis(1001)));
}

#[test]
fn move_coalescer_limits_rate_and_keeps_order() {
    let mut c = MoveCoalescer::default();
    let t0 = Instant::now();
    let mv = |x: f32| InputEvent::MouseMove { x, y: 0.0 };
    assert_eq!(c.push(mv(0.1), t0), vec![mv(0.1)]);
    // Within the interval moves are held back; only the latest survives.
    assert!(c.push(mv(0.2), t0 + Duration::from_millis(2)).is_empty());
    assert!(c.push(mv(0.3), t0 + Duration::from_millis(4)).is_empty());
    assert!(c.wait(t0 + Duration::from_millis(4)).unwrap() > Duration::ZERO);
    assert!(c.flush(t0 + Duration::from_millis(4)).is_none());
    assert_eq!(c.flush(t0 + Duration::from_millis(9)), Some(mv(0.3)));
    assert_eq!(c.wait(t0 + Duration::from_millis(9)), None);
    // A click flushes the pending move first.
    assert!(c.push(mv(0.4), t0 + Duration::from_millis(10)).is_empty());
    let click = InputEvent::MouseButton { button: MouseButton::Left, down: true };
    assert_eq!(c.push(click.clone(), t0 + Duration::from_millis(11)), vec![mv(0.4), click]);
    // 1 s of 1 kHz moves produces <= ~125 events.
    let mut c = MoveCoalescer::default();
    let mut sent = 0;
    for ms in 0..1000u64 {
        let now = t0 + Duration::from_millis(ms);
        sent += c.push(mv(ms as f32 / 1000.0), now).len();
        sent += c.flush(now).into_iter().count();
    }
    assert!(sent <= 126 && sent >= 100, "sent {sent}");
}

#[test]
fn request_limiter_is_per_sender() {
    let a = iroh::SecretKey::generate().public();
    let b = iroh::SecretKey::generate().public();
    let mut l = RequestLimiter::default();
    assert!(l.allow(a));
    assert!(!l.allow(a));
    assert!(l.allow(b));
}

// --- transport-level tests with two raw endpoints -------------------------------

use iroh::{address_lookup::memory::MemoryLookup, endpoint::presets, protocol::Router};

struct TestNode {
    hub: Arc<InputHub>,
    key: PublicKey,
    events: mpsc::UnboundedReceiver<NetEvent>,
    input: mpsc::Receiver<(PeerId, InputEvent)>,
    _router: Router,
    endpoint: Endpoint,
    lookup: MemoryLookup,
}

async fn test_node() -> TestNode {
    let lookup = MemoryLookup::new();
    let endpoint = Endpoint::builder(presets::N0)
        .address_lookup(lookup.clone())
        .bind()
        .await
        .unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(5), endpoint.online()).await;
    let (itx, input) = mpsc::channel(256);
    let (etx, events) = mpsc::unbounded_channel();
    let hub = InputHub::new(endpoint.clone(), itx, etx);
    let _router = Router::builder(endpoint.clone()).accept(ALPN, InputHandler(hub.clone())).spawn();
    TestNode { hub, key: endpoint.id(), events, input, _router, endpoint, lookup }
}

async fn expect_state(n: &mut TestNode, want: bool) {
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(20), n.events.recv())
            .await
            .expect("timed out waiting for ControlState")
            .unwrap();
        if let NetEvent::ControlState { connected, .. } = ev
            && connected == want
        {
            return;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hub_rejects_ungranted_member_accepts_granted_and_closes_on_revoke() {
    let mut streamer = test_node().await;
    let mut viewer = test_node().await;
    viewer.lookup.add_endpoint_info(streamer.endpoint.addr());
    let topic = TopicId::from_bytes([7; 32]);
    let members: HashSet<_> = [viewer.key].into();

    // Not even a room member: rejected before any handshake byte is read.
    streamer.hub.set_state(Some(topic), HashSet::new(), [viewer.key].into(), true);
    assert!(!streamer.hub.may_connect(&viewer.key), "non-member is turned away up front");
    viewer.hub.set_state(Some(topic), [streamer.key].into(), HashSet::new(), false);
    let t0 = Instant::now();
    viewer.hub.start_controlling(streamer.key, topic);
    expect_state(&mut viewer, false).await;
    assert!(t0.elapsed() < Duration::from_secs(4), "rejection must be immediate, not after a grace period");
    viewer.hub.send_event(&InputEvent::Text { text: "x".into() });
    assert!(
        tokio::time::timeout(Duration::from_millis(300), streamer.input.recv()).await.is_err(),
        "non-member must not deliver events"
    );

    // Member of the room, but NOT granted: rejected, nothing delivered.
    streamer.hub.set_state(Some(topic), members.clone(), HashSet::new(), true);
    viewer.hub.set_state(Some(topic), [streamer.key].into(), HashSet::new(), false);
    viewer.hub.start_controlling(streamer.key, topic);
    expect_state(&mut viewer, false).await;
    viewer.hub.send_event(&InputEvent::Text { text: "x".into() });
    assert!(
        tokio::time::timeout(Duration::from_millis(500), streamer.input.recv()).await.is_err(),
        "ungranted peer must not deliver events"
    );

    // Granted but we are not streaming: rejected too.
    streamer.hub.set_state(Some(topic), members.clone(), [viewer.key].into(), false);
    viewer.hub.start_controlling(streamer.key, topic);
    expect_state(&mut viewer, false).await;

    // Granted + streaming: accepted, events flow.
    streamer.hub.set_state(Some(topic), members.clone(), [viewer.key].into(), true);
    viewer.hub.start_controlling(streamer.key, topic);
    expect_state(&mut viewer, true).await;
    viewer.hub.send_event(&InputEvent::Text { text: "merhaba".into() });
    viewer.hub.send_event(&InputEvent::Heartbeat);
    viewer.hub.send_event(&InputEvent::MouseMove { x: 5.0, y: -1.0 }); // unclamped on purpose
    let (from, ev) = tokio::time::timeout(Duration::from_secs(5), streamer.input.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(from, PeerId(viewer.key.to_string()));
    assert_eq!(ev, InputEvent::Text { text: "merhaba".into() });
    let (_, ev) = tokio::time::timeout(Duration::from_secs(5), streamer.input.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ev, InputEvent::Heartbeat);
    let (_, ev) = tokio::time::timeout(Duration::from_secs(5), streamer.input.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ev, InputEvent::MouseMove { x: 1.0, y: 0.0 }, "clamped on receive");

    // Revoke: connection closes, ReleaseAll is delivered, further events do not arrive.
    streamer.hub.set_state(Some(topic), members, HashSet::new(), true);
    expect_state(&mut viewer, false).await;
    let (_, ev) = tokio::time::timeout(Duration::from_secs(5), streamer.input.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ev, InputEvent::ReleaseAll);
    viewer.hub.send_event(&InputEvent::Text { text: "late".into() });
    assert!(
        tokio::time::timeout(Duration::from_millis(500), streamer.input.recv()).await.is_err(),
        "no events after revoke"
    );
}
