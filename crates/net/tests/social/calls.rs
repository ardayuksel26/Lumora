use crate::common::{T, fresh, make_friends, none_within, wait, wait_err, wait_friend};
use lumora_proto::{NetCommand, NetEvent};
use std::time::Duration;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn room_invite_delivers_joinable_ticket() {
    let mut a = fresh().await;
    let mut b = fresh().await;
    make_friends(&mut a, &mut b).await;

    // Not in a room yet: error.
    a.h.commands.send(NetCommand::InviteToRoom { to: b.id.clone() }).unwrap();
    wait_err(&mut a).await;

    a.h.commands.send(NetCommand::CreateRoom { display_name: "Alice".into() }).unwrap();
    let ticket = wait(&mut a, "A room", |e| match e {
        NetEvent::RoomJoined { ticket, .. } => Some(ticket.clone()),
        _ => None,
    })
    .await;
    wait_friend(&mut b, "B sees A in_room", &a.id, |f| f.in_room).await;
    a.h.commands.send(NetCommand::InviteToRoom { to: b.id.clone() }).unwrap();
    let (from, inv) = wait(&mut b, "B invite", |e| match e {
        NetEvent::RoomInvite { from, ticket } => Some((from.clone(), ticket.clone())),
        _ => None,
    })
    .await;
    assert_eq!((from.id, from.name.as_str()), (a.id.clone(), "Alice"));
    assert_eq!(inv, ticket);
    b.h.commands.send(NetCommand::JoinRoom { ticket: inv, display_name: "Bob".into() }).unwrap();
    wait(&mut b, "B joined", |e| matches!(e, NetEvent::RoomJoined { .. }).then_some(())).await;
    a.h.commands.send(NetCommand::LeaveRoom).unwrap();
    wait_friend(&mut b, "B sees A left room", &a.id, |f| !f.in_room).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn direct_call_invite_cancel_decline_busy() {
    let mut a = fresh().await;
    let mut b = fresh().await;
    make_friends(&mut a, &mut b).await;

    // Not in a room yet: a call-specific failure (not a generic Error).
    a.h.commands.send(NetCommand::CallFriend { to: b.id.clone() }).unwrap();
    let reason = wait(&mut a, "A call failed", |e| match e {
        NetEvent::CallFailed { to, reason } if *to == b.id => Some(reason.clone()),
        _ => None,
    })
    .await;
    assert_eq!(reason, "Bir odada değilsiniz");

    a.h.commands.send(NetCommand::CreateRoom { display_name: "Alice".into() }).unwrap();
    let ticket = wait(&mut a, "A room", |e| match e {
        NetEvent::RoomJoined { ticket, .. } => Some(ticket.clone()),
        _ => None,
    })
    .await;
    wait_friend(&mut b, "B sees A in_room", &a.id, |f| f.in_room).await;

    // A calls B: B gets a joinable ticket.
    a.h.commands.send(NetCommand::CallFriend { to: b.id.clone() }).unwrap();
    let id1 = wait(&mut a, "A outgoing", |e| match e {
        NetEvent::OutgoingCall { to, call_id } if *to == b.id => Some(*call_id),
        _ => None,
    })
    .await;
    let (from, id, tk) = wait(&mut b, "B incoming", |e| match e {
        NetEvent::IncomingCall { from, call_id, ticket } => Some((from.clone(), *call_id, ticket.clone())),
        _ => None,
    })
    .await;
    assert_eq!((from.id.clone(), from.name.as_str(), id, tk.as_str()), (a.id.clone(), "Alice", id1, ticket.as_str()));

    // B declines.
    b.h.commands.send(NetCommand::DeclineCall { from: a.id.clone(), call_id: id1, busy: false }).unwrap();
    let (by, did, busy) = wait(&mut a, "A declined", |e| match e {
        NetEvent::CallDeclined { by, call_id, busy } => Some((by.clone(), *call_id, *busy)),
        _ => None,
    })
    .await;
    assert_eq!((by.id, by.name.as_str(), did, busy), (b.id.clone(), "Bob", id1, false));

    // A calls again and cancels: B sees the cancellation.
    a.h.commands.send(NetCommand::CallFriend { to: b.id.clone() }).unwrap();
    let id2 = wait(&mut a, "A outgoing 2", |e| match e {
        NetEvent::OutgoingCall { call_id, .. } => Some(*call_id),
        _ => None,
    })
    .await;
    assert_ne!(id1, id2);
    wait(&mut b, "B incoming 2", |e| matches!(e, NetEvent::IncomingCall { call_id, .. } if *call_id == id2).then_some(())).await;
    a.h.commands.send(NetCommand::CancelCall { to: b.id.clone(), call_id: id2 }).unwrap();
    let (cf, cid) = wait(&mut b, "B cancelled", |e| match e {
        NetEvent::CallCancelled { from, call_id } => Some((from.clone(), *call_id)),
        _ => None,
    })
    .await;
    assert_eq!((cf, cid), (a.id.clone(), id2));

    // Busy decline carries the flag.
    a.h.commands.send(NetCommand::CallFriend { to: b.id.clone() }).unwrap();
    let id3 = wait(&mut a, "A outgoing 3", |e| match e {
        NetEvent::OutgoingCall { call_id, .. } => Some(*call_id),
        _ => None,
    })
    .await;
    wait(&mut b, "B incoming 3", |e| matches!(e, NetEvent::IncomingCall { .. }).then_some(())).await;
    b.h.commands.send(NetCommand::DeclineCall { from: a.id.clone(), call_id: id3, busy: true }).unwrap();
    let busy = wait(&mut a, "A busy", |e| match e {
        NetEvent::CallDeclined { call_id, busy, .. } if *call_id == id3 => Some(*busy),
        _ => None,
    })
    .await;
    assert!(busy);

    // Accepting = joining the ticket.
    a.h.commands.send(NetCommand::CallFriend { to: b.id.clone() }).unwrap();
    let tk = wait(&mut b, "B incoming 4", |e| match e {
        NetEvent::IncomingCall { ticket, .. } => Some(ticket.clone()),
        _ => None,
    })
    .await;
    b.h.commands.send(NetCommand::JoinRoom { ticket: tk, display_name: "Bob".into() }).unwrap();
    wait(&mut b, "B joined", |e| matches!(e, NetEvent::RoomJoined { .. }).then_some(())).await;
    wait(&mut a, "A sees B", |e| matches!(e, NetEvent::PeerJoined(p) if p.id == b.id).then_some(())).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn call_offline_or_non_friend_is_an_error() {
    let mut a = fresh().await;
    let mut b = fresh().await;
    a.h.commands.send(NetCommand::CreateRoom { display_name: "Alice".into() }).unwrap();
    wait(&mut a, "A room", |e| matches!(e, NetEvent::RoomJoined { .. }).then_some(())).await;
    // Not a friend.
    a.h.commands.send(NetCommand::CallFriend { to: b.id.clone() }).unwrap();
    let reason = wait(&mut a, "A not-friend failure", |e| match e {
        NetEvent::CallFailed { reason, .. } => Some(reason.clone()),
        _ => None,
    })
    .await;
    assert_eq!(reason, "Bu kişi arkadaşınız değil");
    assert!(none_within(&mut b, Duration::from_millis(500), |e| matches!(e, NetEvent::IncomingCall { .. })).await);

    // Friend, but offline.
    make_friends(&mut a, &mut b).await;
    let (b_id, _) = (b.id.clone(), ());
    drop(b);
    wait_friend(&mut a, "A sees B offline", &b_id, |f| !f.online).await;
    let b_id2 = b_id.clone();
    a.h.commands.send(NetCommand::CallFriend { to: b_id }).unwrap();
    let e = loop {
        if let NetEvent::CallFailed { to, reason } = tokio::time::timeout(T, a.h.events.recv()).await.unwrap().unwrap() {
            assert_eq!(to, b_id2);
            break reason;
        }
    };
    assert_eq!(e, "Arkadaşın çevrimdışı");
}
