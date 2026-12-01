//! Full-control input plane with three ephemeral nodes in one room:
//! A streams, B is granted full control, C is a member without a grant.

use lumora_net::{NetHandle, start_ephemeral};
use lumora_proto::{
    InputEvent, InputKey, MouseButton, NetCommand, NetEvent, PeerId, StreamMeta,
};
use std::time::Duration;

const T: Duration = Duration::from_secs(60);

async fn wait<R>(h: &mut NetHandle, what: &str, mut f: impl FnMut(&NetEvent) -> Option<R>) -> R {
    loop {
        let ev = tokio::time::timeout(T, h.events.recv())
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
            .expect("event channel closed");
        if let Some(r) = f(&ev) {
            return r;
        }
    }
}

async fn spawn_node() -> (NetHandle, PeerId) {
    let mut h = start_ephemeral();
    let id = wait(&mut h, "ready", |e| match e {
        NetEvent::Ready { me } => Some(me.id.clone()),
        _ => None,
    })
    .await;
    (h, id)
}

fn meta() -> StreamMeta {
    StreamMeta {
        title: "test".into(),
        width: 1280,
        height: 720,
        fps: 30,
        has_audio: false,
        remote_control: false,
        pointer_allowed: true,
    }
}

async fn recv_input(a: &mut NetHandle, what: &str) -> (PeerId, InputEvent) {
    tokio::time::timeout(Duration::from_secs(10), a.input.incoming.recv())
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
        .expect("input channel closed")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn full_control_grant_deliver_revoke() {
    let (mut a, a_id) = spawn_node().await;
    let (mut b, b_id) = spawn_node().await;
    let (mut c, c_id) = spawn_node().await;

    a.commands.send(NetCommand::CreateRoom { display_name: "A".into() }).unwrap();
    let ticket = wait(&mut a, "A room", |e| match e {
        NetEvent::RoomJoined { ticket, .. } => Some(ticket.clone()),
        _ => None,
    })
    .await;
    for (n, name) in [(&mut b, "B"), (&mut c, "C")] {
        n.commands
            .send(NetCommand::JoinRoom { ticket: ticket.clone(), display_name: name.into() })
            .unwrap();
        wait(n, "joined", |e| matches!(e, NetEvent::RoomJoined { .. }).then_some(())).await;
    }
    for n in [&mut a, &mut b, &mut c] {
        let mut seen = 0;
        while seen < 2 {
            wait(n, "peers", |e| matches!(e, NetEvent::PeerJoined(_)).then_some(())).await;
            seen += 1;
        }
    }

    a.commands.send(NetCommand::StartStream { info: meta() }).unwrap();
    for n in [&mut b, &mut c] {
        wait(n, "stream", |e| matches!(e, NetEvent::StreamAvailable(_)).then_some(())).await;
    }

    // --- C asks, is never auto-granted, cannot open the input connection -------------------
    c.commands.send(NetCommand::RequestFullControl { target: a_id.clone() }).unwrap();
    let from = wait(&mut a, "request", |e| match e {
        NetEvent::FullControlRequested { from } => Some(from.clone()),
        _ => None,
    })
    .await;
    assert_eq!(from, c_id);
    c.commands.send(NetCommand::StartControlling { target: a_id.clone() }).unwrap();
    wait(&mut c, "refusal", |e| matches!(e, NetEvent::Error(_)).then_some(())).await;
    let _ = c.input.outgoing.try_send(InputEvent::Text { text: "intruder".into() });
    assert!(
        tokio::time::timeout(Duration::from_millis(1500), a.input.incoming.recv()).await.is_err(),
        "events of a non-granted peer must not be delivered"
    );

    // --- B asks and is granted ----------------------------------------------------------------
    b.commands.send(NetCommand::RequestFullControl { target: a_id.clone() }).unwrap();
    wait(&mut a, "B request", |e| match e {
        NetEvent::FullControlRequested { from } if *from == b_id => Some(()),
        _ => None,
    })
    .await;
    a.commands.send(NetCommand::RespondFullControl { to: b_id.clone(), granted: true }).unwrap();
    wait(&mut b, "grant", |e| match e {
        NetEvent::FullControlAccess { from, granted: true } if *from == a_id => Some(()),
        _ => None,
    })
    .await;
    b.commands.send(NetCommand::StartControlling { target: a_id.clone() }).unwrap();
    wait(&mut b, "connected", |e| match e {
        NetEvent::ControlState { connected: true, .. } => Some(()),
        _ => None,
    })
    .await;

    let out = b.input.outgoing.clone();
    out.try_send(InputEvent::MouseButton { button: MouseButton::Left, down: true }).unwrap();
    out.try_send(InputEvent::Key { key: InputKey::Letter(2), down: true }).unwrap();
    out.try_send(InputEvent::Text { text: "çalış".into() }).unwrap();
    out.try_send(InputEvent::Heartbeat).unwrap();
    out.try_send(InputEvent::Key { key: InputKey::Letter(2), down: false }).unwrap();
    for (peer, want) in [
        (&b_id, InputEvent::MouseButton { button: MouseButton::Left, down: true }),
        (&b_id, InputEvent::Key { key: InputKey::Letter(2), down: true }),
        (&b_id, InputEvent::Text { text: "çalış".into() }),
        (&b_id, InputEvent::Heartbeat),
        (&b_id, InputEvent::Key { key: InputKey::Letter(2), down: false }),
    ] {
        let (from, ev) = recv_input(&mut a, "granted event").await;
        assert_eq!(&from, peer);
        assert_eq!(ev, want);
    }
    // A burst of moves is coalesced; the final position always arrives.
    for i in 0..=200 {
        out.try_send(InputEvent::MouseMove { x: i as f32 / 200.0, y: 0.5 }).unwrap();
    }
    let mut moves = 0;
    let mut last = None;
    while let Ok(Some((_, ev))) = tokio::time::timeout(Duration::from_millis(800), a.input.incoming.recv()).await {
        if let InputEvent::MouseMove { x, .. } = ev {
            moves += 1;
            last = Some(x);
        }
    }
    assert_eq!(last, Some(1.0), "last move must be delivered");
    assert!(moves < 201, "moves should be coalesced, got {moves}");

    // --- revoke: B's connection closes, A is told to release keys, nothing else arrives ------
    a.commands.send(NetCommand::RespondFullControl { to: b_id.clone(), granted: false }).unwrap();
    wait(&mut b, "control ended", |e| match e {
        NetEvent::ControlState { connected: false, .. } => Some(()),
        _ => None,
    })
    .await;
    let (from, ev) = recv_input(&mut a, "release").await;
    assert_eq!((from, ev), (b_id.clone(), InputEvent::ReleaseAll));
    let _ = out.try_send(InputEvent::Text { text: "late".into() });
    assert!(
        tokio::time::timeout(Duration::from_millis(1000), a.input.incoming.recv()).await.is_err(),
        "no events after revoke"
    );
    b.commands.send(NetCommand::StartControlling { target: a_id.clone() }).unwrap();
    wait(&mut b, "refusal after revoke", |e| matches!(e, NetEvent::Error(_)).then_some(())).await;

    // --- grant again, then stopping the stream ends control ----------------------------------
    a.commands.send(NetCommand::RespondFullControl { to: b_id.clone(), granted: true }).unwrap();
    wait(&mut b, "regrant", |e| matches!(e, NetEvent::FullControlAccess { granted: true, .. }).then_some(())).await;
    b.commands.send(NetCommand::StartControlling { target: a_id.clone() }).unwrap();
    wait(&mut b, "reconnected", |e| matches!(e, NetEvent::ControlState { connected: true, .. }).then_some(())).await;
    a.commands.send(NetCommand::StopStream).unwrap();
    wait(&mut b, "closed by stream stop", |e| match e {
        NetEvent::ControlState { connected: false, .. } => Some(()),
        _ => None,
    })
    .await;
}
