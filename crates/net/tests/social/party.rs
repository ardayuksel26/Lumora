use crate::common::{fresh, none_within, wait};
use lumora_proto::{NetCommand, NetEvent, RemoteAction, StreamMeta};
use std::time::Duration;

fn meta(rc: bool) -> StreamMeta {
    StreamMeta { title: "Film".into(), width: 1280, height: 720, fps: 30, has_audio: false, remote_control: rc, pointer_allowed: true }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn party_messages_in_three_node_room() {
    let mut a = fresh().await;
    let mut b = fresh().await;
    let mut c = fresh().await;
    a.h.commands.send(NetCommand::CreateRoom { display_name: "A".into() }).unwrap();
    let ticket = wait(&mut a, "A room", |e| match e {
        NetEvent::RoomJoined { ticket, .. } => Some(ticket.clone()),
        _ => None,
    })
    .await;
    for (n, name) in [(&mut b, "B"), (&mut c, "C")] {
        n.h.commands.send(NetCommand::JoinRoom { ticket: ticket.clone(), display_name: name.into() }).unwrap();
        wait(n, "joined", |e| matches!(e, NetEvent::RoomJoined { .. }).then_some(())).await;
    }
    for n in [&mut a, &mut b, &mut c] {
        for _ in 0..2 {
            wait(n, "peer joined", |e| matches!(e, NetEvent::PeerJoined(_)).then_some(())).await;
        }
    }

    // Reactions: oversized ones are dropped, no echo to the sender.
    b.h.commands.send(NetCommand::SendReaction { emoji: "x".repeat(17) }).unwrap();
    b.h.commands.send(NetCommand::SendReaction { emoji: "\u{1F389}".into() }).unwrap();
    for n in [&mut a, &mut c] {
        let (from, emoji) = wait(n, "reaction", |e| match e {
            NetEvent::Reaction { from, emoji } => Some((from.clone(), emoji.clone())),
            _ => None,
        })
        .await;
        assert_eq!((from, emoji.as_str()), (b.id.clone(), "\u{1F389}"));
    }
    assert!(none_within(&mut b, Duration::from_millis(500), |e| matches!(e, NetEvent::Reaction { .. })).await);

    // Pointer: clamped.
    b.h.commands.send(NetCommand::SendPointer { stream_of: a.id.clone(), x: 1.5, y: -2.0 }).unwrap();
    let (from, so, x, y) = wait(&mut c, "pointer", |e| match e {
        NetEvent::Pointer { from, stream_of, x, y } => Some((from.clone(), stream_of.clone(), *x, *y)),
        _ => None,
    })
    .await;
    assert_eq!((from, so, x, y), (b.id.clone(), a.id.clone(), 1.0, 0.0));

    // Countdown: out-of-range values are ignored.
    c.h.commands.send(NetCommand::StartCountdown { seconds: 0 }).unwrap();
    c.h.commands.send(NetCommand::StartCountdown { seconds: 11 }).unwrap();
    c.h.commands.send(NetCommand::StartCountdown { seconds: 3 }).unwrap();
    for n in [&mut a, &mut b] {
        let (from, s) = wait(n, "countdown", |e| match e {
            NetEvent::Countdown { from, seconds } => Some((from.clone(), *seconds)),
            _ => None,
        })
        .await;
        assert_eq!((from, s), (c.id.clone(), 3));
    }

    // Remote control: only delivered to the target and only if its stream allows it.
    a.h.commands.send(NetCommand::StartStream { info: meta(false) }).unwrap();
    wait(&mut b, "stream", |e| matches!(e, NetEvent::StreamAvailable(_)).then_some(())).await;
    b.h.commands
        .send(NetCommand::RemoteControl { target: a.id.clone(), action: RemoteAction::PlayPause })
        .unwrap();
    assert!(
        none_within(&mut a, Duration::from_secs(1), |e| matches!(e, NetEvent::RemoteControlRequested { .. })).await,
        "remote control must be refused while remote_control == false"
    );
    a.h.commands.send(NetCommand::StartStream { info: meta(true) }).unwrap();
    wait(&mut b, "stream meta update", |e| match e {
        NetEvent::StreamAvailable(i) if i.meta.remote_control => Some(()),
        _ => None,
    })
    .await;
    b.h.commands
        .send(NetCommand::RemoteControl { target: a.id.clone(), action: RemoteAction::SeekForward })
        .unwrap();
    let (from, action) = wait(&mut a, "remote control", |e| match e {
        NetEvent::RemoteControlRequested { from, action } => Some((from.clone(), *action)),
        _ => None,
    })
    .await;
    assert_eq!((from, action), (b.id.clone(), RemoteAction::SeekForward));
    assert!(
        none_within(&mut c, Duration::from_millis(500), |e| matches!(e, NetEvent::RemoteControlRequested { .. })).await,
        "non-targets must not get remote control requests"
    );
}

fn meta_ptr(rc: bool, pointer_allowed: bool) -> StreamMeta {
    StreamMeta { pointer_allowed, ..meta(rc) }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_control_access_and_pointer_toggle() {
    let mut a = fresh().await;
    let mut b = fresh().await;
    let mut c = fresh().await;
    a.h.commands.send(NetCommand::CreateRoom { display_name: "A".into() }).unwrap();
    let ticket = wait(&mut a, "A room", |e| match e {
        NetEvent::RoomJoined { ticket, .. } => Some(ticket.clone()),
        _ => None,
    })
    .await;
    for (n, name) in [(&mut b, "B"), (&mut c, "C")] {
        n.h.commands.send(NetCommand::JoinRoom { ticket: ticket.clone(), display_name: name.into() }).unwrap();
        wait(n, "joined", |e| matches!(e, NetEvent::RoomJoined { .. }).then_some(())).await;
    }
    for n in [&mut a, &mut b, &mut c] {
        for _ in 0..2 {
            wait(n, "peer joined", |e| matches!(e, NetEvent::PeerJoined(_)).then_some(())).await;
        }
    }

    // Requests while not streaming are ignored.
    b.h.commands.send(NetCommand::RequestRemoteControl { target: a.id.clone() }).unwrap();
    assert!(none_within(&mut a, Duration::from_secs(1), |e| matches!(e, NetEvent::RemoteControlAccessRequested { .. })).await);

    a.h.commands.send(NetCommand::StartStream { info: meta_ptr(false, true) }).unwrap();
    for n in [&mut b, &mut c] {
        wait(n, "stream", |e| matches!(e, NetEvent::StreamAvailable(_)).then_some(())).await;
    }

    // Request -> only the streamer sees it. (Wait out the 5 s limiter from the dropped request.)
    tokio::time::sleep(Duration::from_secs(5)).await;
    b.h.commands.send(NetCommand::RequestRemoteControl { target: a.id.clone() }).unwrap();
    let from = wait(&mut a, "access requested", |e| match e {
        NetEvent::RemoteControlAccessRequested { from } => Some(from.clone()),
        _ => None,
    })
    .await;
    assert_eq!(from, b.id);
    // Rate limit: an immediate second request is dropped.
    b.h.commands.send(NetCommand::RequestRemoteControl { target: a.id.clone() }).unwrap();
    assert!(none_within(&mut a, Duration::from_secs(1), |e| matches!(e, NetEvent::RemoteControlAccessRequested { .. })).await);
    assert!(none_within(&mut c, Duration::from_millis(300), |e| matches!(e, NetEvent::RemoteControlAccessRequested { .. })).await);

    // Grant B: B gets Access{true}; C does not.
    a.h.commands.send(NetCommand::RespondRemoteControl { to: b.id.clone(), granted: true }).unwrap();
    let (f, g) = wait(&mut b, "access granted", |e| match e {
        NetEvent::RemoteControlAccess { from, granted } => Some((from.clone(), *granted)),
        _ => None,
    })
    .await;
    assert_eq!((f, g), (a.id.clone(), true));
    assert!(none_within(&mut c, Duration::from_millis(300), |e| matches!(e, NetEvent::RemoteControlAccess { .. })).await);

    // Granted B reaches the streamer, ungranted C does not.
    c.h.commands.send(NetCommand::RemoteControl { target: a.id.clone(), action: RemoteAction::PlayPause }).unwrap();
    assert!(none_within(&mut a, Duration::from_secs(1), |e| matches!(e, NetEvent::RemoteControlRequested { .. })).await);
    b.h.commands.send(NetCommand::RemoteControl { target: a.id.clone(), action: RemoteAction::SeekBack }).unwrap();
    let (from, action) = wait(&mut a, "granted rc", |e| match e {
        NetEvent::RemoteControlRequested { from, action } => Some((from.clone(), *action)),
        _ => None,
    })
    .await;
    assert_eq!((from, action), (b.id.clone(), RemoteAction::SeekBack));

    // Revoke.
    a.h.commands.send(NetCommand::RespondRemoteControl { to: b.id.clone(), granted: false }).unwrap();
    let g = wait(&mut b, "access revoked", |e| match e {
        NetEvent::RemoteControlAccess { granted, .. } => Some(*granted),
        _ => None,
    })
    .await;
    assert!(!g);
    b.h.commands.send(NetCommand::RemoteControl { target: a.id.clone(), action: RemoteAction::PlayPause }).unwrap();
    assert!(none_within(&mut a, Duration::from_secs(1), |e| matches!(e, NetEvent::RemoteControlRequested { .. })).await);

    // Pointer allowed -> delivered.
    b.h.commands.send(NetCommand::SendPointer { stream_of: a.id.clone(), x: 0.5, y: 0.5 }).unwrap();
    wait(&mut c, "pointer delivered", |e| matches!(e, NetEvent::Pointer { .. }).then_some(())).await;
    // Pointer disabled -> dropped.
    a.h.commands.send(NetCommand::StartStream { info: meta_ptr(false, false) }).unwrap();
    for n in [&mut b, &mut c] {
        wait(n, "meta update", |e| match e {
            NetEvent::StreamAvailable(i) if !i.meta.pointer_allowed => Some(()),
            _ => None,
        })
        .await;
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    b.h.commands.send(NetCommand::SendPointer { stream_of: a.id.clone(), x: 0.5, y: 0.5 }).unwrap();
    assert!(none_within(&mut c, Duration::from_secs(1), |e| matches!(e, NetEvent::Pointer { .. })).await);

    // Stopping the stream revokes outstanding grants.
    a.h.commands.send(NetCommand::RespondRemoteControl { to: b.id.clone(), granted: true }).unwrap();
    wait(&mut b, "re-granted", |e| matches!(e, NetEvent::RemoteControlAccess { granted: true, .. }).then_some(())).await;
    a.h.commands.send(NetCommand::StopStream).unwrap();
    wait(&mut b, "revoked on stop", |e| matches!(e, NetEvent::RemoteControlAccess { granted: false, .. }).then_some(())).await;
}
