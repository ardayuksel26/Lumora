use lumora_net::{NetHandle, start_ephemeral};
use lumora_proto::{NetCommand, NetEvent};
use std::time::Duration;

const T: Duration = Duration::from_secs(60);

async fn next(h: &mut NetHandle) -> NetEvent {
    tokio::time::timeout(T, h.events.recv())
        .await
        .expect("timed out waiting for event")
        .expect("event channel closed")
}

/// Waits for the first event matching `f`, skipping others.
async fn wait<R>(h: &mut NetHandle, what: &str, mut f: impl FnMut(&NetEvent) -> Option<R>) -> R {
    loop {
        let ev = next(h).await;
        eprintln!("[{what}] {ev:?}");
        if let NetEvent::Error(e) = &ev {
            panic!("unexpected error while waiting for {what}: {e}");
        }
        if let Some(r) = f(&ev) {
            return r;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_peers_chat_and_leave() {
    let mut a = start_ephemeral();
    let mut b = start_ephemeral();
    let a_id = wait(&mut a, "A ready", |e| match e {
        NetEvent::Ready { me } => Some(me.id.clone()),
        _ => None,
    })
    .await;
    let b_id = wait(&mut b, "B ready", |e| match e {
        NetEvent::Ready { me } => Some(me.id.clone()),
        _ => None,
    })
    .await;
    assert_ne!(a_id, b_id, "identities must differ");

    a.commands.send(NetCommand::CreateRoom { display_name: "Alice".into() }).unwrap();
    let ticket = wait(&mut a, "A room", |e| match e {
        NetEvent::RoomJoined { ticket, is_host: true, .. } => Some(ticket.clone()),
        _ => None,
    })
    .await;

    b.commands
        .send(NetCommand::JoinRoom { ticket: ticket.clone(), display_name: "Bob".into() })
        .unwrap();
    let b_ticket = wait(&mut b, "B room", |e| match e {
        NetEvent::RoomJoined { ticket, is_host: false, .. } => Some(ticket.clone()),
        _ => None,
    })
    .await;
    assert_eq!(ticket, b_ticket);

    let p = wait(&mut a, "A sees Bob", |e| match e {
        NetEvent::PeerJoined(p) => Some(p.clone()),
        _ => None,
    })
    .await;
    assert_eq!((p.name.as_str(), &p.id), ("Bob", &b_id));
    let p = wait(&mut b, "B sees Alice", |e| match e {
        NetEvent::PeerJoined(p) => Some(p.clone()),
        _ => None,
    })
    .await;
    assert_eq!((p.name.as_str(), &p.id), ("Alice", &a_id));

    a.commands.send(NetCommand::SetTyping { typing: true }).unwrap();
    let (peer, typing) = wait(&mut b, "B typing", |e| match e {
        NetEvent::Typing { peer, typing } => Some((peer.clone(), *typing)),
        _ => None,
    })
    .await;
    assert_eq!((&peer, typing), (&a_id, true));

    a.commands.send(NetCommand::SendChat { text: "merhaba".into() }).unwrap();
    let m = wait(&mut b, "B chat", |e| match e {
        NetEvent::Chat(m) => Some(m.clone()),
        _ => None,
    })
    .await;
    assert_eq!((m.text.as_str(), m.from.name.as_str()), ("merhaba", "Alice"));

    b.commands.send(NetCommand::SendChat { text: "selam".into() }).unwrap();
    let m = wait(&mut a, "A chat", |e| match e {
        NetEvent::Chat(m) => Some(m.clone()),
        _ => None,
    })
    .await;
    assert_eq!((m.text.as_str(), m.from.name.as_str()), ("selam", "Bob"));

    b.commands.send(NetCommand::LeaveRoom).unwrap();
    wait(&mut b, "B left", |e| matches!(e, NetEvent::RoomLeft { .. }).then_some(())).await;
    let gone = wait(&mut a, "A sees Bob leave", |e| match e {
        NetEvent::PeerLeft(id) => Some(id.clone()),
        _ => None,
    })
    .await;
    assert_eq!(gone, b_id);

    // Bad ticket gives a Turkish error.
    b.commands
        .send(NetCommand::JoinRoom { ticket: "nonsense".into(), display_name: "Bob".into() })
        .unwrap();
    match next(&mut b).await {
        NetEvent::Error(e) => assert_eq!(e, "Geçersiz oda kodu"),
        other => panic!("expected error, got {other:?}"),
    }
}
