//! Friends, DMs, presence, invites and watch-party messages between in-process nodes.
//! Nodes use `start_with` (fixed key + own temp dir + in-process address registry), so no
//! internet discovery is needed.

use lumora_net::{NetHandle, start_with};
use lumora_proto::{
    FriendInfo, FriendStatus, MAX_AVATAR_BYTES, NetCommand, NetEvent, PeerId, RemoteAction, StreamMeta,
};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

const T: Duration = Duration::from_secs(40);

struct N {
    h: NetHandle,
    id: PeerId,
    secret: [u8; 32],
    dir: PathBuf,
}

fn temp_dir() -> PathBuf {
    let d = std::env::temp_dir().join(format!("lumora-test-{:016x}", rand_u64()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn rand_u64() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    let n = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos() as u64;
    n ^ (std::process::id() as u64).rotate_left(32) ^ (&n as *const u64 as u64)
}

fn secret() -> [u8; 32] {
    let mut s = [0u8; 32];
    for c in s.chunks_mut(8) {
        c.copy_from_slice(&rand_u64().to_le_bytes());
        std::thread::sleep(Duration::from_micros(50));
    }
    s
}

async fn wait<R>(n: &mut N, what: &str, mut f: impl FnMut(&NetEvent) -> Option<R>) -> R {
    loop {
        let ev = tokio::time::timeout(T, n.h.events.recv())
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
            .expect("event channel closed");
        if let NetEvent::Error(e) = &ev {
            panic!("unexpected error while waiting for {what}: {e}");
        }
        eprintln!("[{what}] {ev:?}");
        if let Some(r) = f(&ev) {
            return r;
        }
    }
}

/// True if no event matching `f` shows up within `d`.
async fn none_within(n: &mut N, d: Duration, mut f: impl FnMut(&NetEvent) -> bool) -> bool {
    let end = Instant::now() + d;
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        match tokio::time::timeout(left, n.h.events.recv()).await {
            Ok(Some(ev)) if f(&ev) => return false,
            Ok(Some(_)) => {}
            _ => break,
        }
    }
    true
}

async fn boot(secret: [u8; 32], dir: PathBuf) -> N {
    let mut h = start_with(secret, dir.clone());
    let id = loop {
        if let NetEvent::Ready { me } = tokio::time::timeout(T, h.events.recv()).await.expect("ready timeout").expect("closed") {
            break me.id;
        }
    };
    N { h, id, secret, dir }
}

async fn fresh() -> N {
    boot(secret(), temp_dir()).await
}

fn friend<'a>(l: &'a [FriendInfo], id: &PeerId) -> Option<&'a FriendInfo> {
    l.iter().find(|f| &f.id == id)
}

async fn wait_friend(n: &mut N, what: &str, other: &PeerId, p: impl Fn(&FriendInfo) -> bool) -> FriendInfo {
    let other = other.clone();
    wait(n, what, move |e| match e {
        NetEvent::FriendsUpdated(l) => friend(l, &other).filter(|f| p(f)).cloned(),
        _ => None,
    })
    .await
}

/// A sends a request, B accepts; both end up with an online Friend entry.
async fn make_friends(a: &mut N, b: &mut N) {
    a.h.commands.send(NetCommand::SetProfileName { name: "Alice".into() }).unwrap();
    b.h.commands.send(NetCommand::SetProfileName { name: "Bob".into() }).unwrap();
    a.h.commands.send(NetCommand::SendFriendRequest { code: b.id.0.clone() }).unwrap();
    let from = wait(b, "B request", |e| match e {
        NetEvent::FriendRequest { from } => Some(from.clone()),
        _ => None,
    })
    .await;
    assert_eq!(from.id, a.id);
    b.h.commands.send(NetCommand::AcceptFriend { id: a.id.clone() }).unwrap();
    let fb = wait_friend(b, "B sees A online", &a.id, |f| f.status == FriendStatus::Friend && f.online).await;
    let fa = wait_friend(a, "A sees B online", &b.id, |f| f.status == FriendStatus::Friend && f.online).await;
    assert_eq!(fb.name, "Alice");
    assert_eq!(fa.name, "Bob");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn friends_dm_presence_and_offline_queue() {
    let mut a = fresh().await;
    let mut b = fresh().await;
    let t0 = Instant::now();
    make_friends(&mut a, &mut b).await;
    eprintln!("friend request -> both online: {:?}", t0.elapsed());

    // Invalid / own codes are errors.
    a.h.commands.send(NetCommand::SendFriendRequest { code: "garbage".into() }).unwrap();
    a.h.commands.send(NetCommand::SendFriendRequest { code: a.id.0.clone() }).unwrap();
    let mut errors = 0;
    while errors < 2 {
        if let NetEvent::Error(_) = tokio::time::timeout(T, a.h.events.recv()).await.unwrap().unwrap() {
            errors += 1;
        }
    }

    // DM A -> B with ack.
    let t = Instant::now();
    a.h.commands.send(NetCommand::SendDirectMessage { to: b.id.clone(), text: "hi bob".into() }).unwrap();
    let echo = wait(&mut a, "A echo", |e| match e {
        NetEvent::DirectMessage(m) => Some(m.clone()),
        _ => None,
    })
    .await;
    assert!(echo.outgoing && !echo.delivered && echo.text == "hi bob");
    let got = wait(&mut b, "B dm", |e| match e {
        NetEvent::DirectMessage(m) => Some(m.clone()),
        _ => None,
    })
    .await;
    let dm_latency = t.elapsed();
    assert!(!got.outgoing && got.text == "hi bob" && got.with == a.id);
    let acked = wait(&mut a, "A ack", |e| match e {
        NetEvent::DirectMessage(m) if m.delivered => Some(m.clone()),
        _ => None,
    })
    .await;
    eprintln!("DM latency {:?}, ack after {:?}", dm_latency, t.elapsed());
    assert!(acked.outgoing && acked.text == "hi bob");
    let fb = wait_friend(&mut b, "B unread", &a.id, |f| f.unread == 1).await;
    assert_eq!(fb.unread, 1);

    // DM B -> A.
    b.h.commands.send(NetCommand::SendDirectMessage { to: a.id.clone(), text: "hello alice".into() }).unwrap();
    let got = wait(&mut a, "A dm", |e| match e {
        NetEvent::DirectMessage(m) if !m.outgoing => Some(m.clone()),
        _ => None,
    })
    .await;
    assert_eq!(got.text, "hello alice");

    // Conversation + unread cleared.
    b.h.commands.send(NetCommand::LoadConversation { with: a.id.clone() }).unwrap();
    let msgs = wait(&mut b, "B conversation", |e| match e {
        NetEvent::Conversation { messages, .. } => Some(messages.clone()),
        _ => None,
    })
    .await;
    assert_eq!(msgs.len(), 2);
    wait_friend(&mut b, "B unread cleared", &a.id, |f| f.unread == 0).await;


    // B goes away: A sees it offline quickly.
    let t = Instant::now();
    let (b_secret, b_dir, b_id) = (b.secret, b.dir.clone(), b.id.clone());
    drop(b);
    wait_friend(&mut a, "A sees B offline", &b_id, |f| !f.online).await;
    eprintln!("presence offline detected after {:?}", t.elapsed());
    assert!(t.elapsed() < Duration::from_secs(5));

    // DM while B is offline is queued.
    a.h.commands.send(NetCommand::SendDirectMessage { to: b_id.clone(), text: "while away".into() }).unwrap();
    let echo = wait(&mut a, "A queued echo", |e| match e {
        NetEvent::DirectMessage(m) => Some(m.clone()),
        _ => None,
    })
    .await;
    assert!(!echo.delivered);

    // B restarts with the same identity and storage: friends/profile are loaded, DM arrives.
    let t = Instant::now();
    let mut b = boot(b_secret, b_dir).await;
    assert_eq!(b.id, b_id);
    let name = wait(&mut b, "B profile", |e| match e {
        NetEvent::Profile { name, .. } => Some(name.clone()),
        _ => None,
    })
    .await;
    assert_eq!(name, "Bob");
    let list = wait(&mut b, "B friends", |e| match e {
        NetEvent::FriendsUpdated(l) => Some(l.clone()),
        _ => None,
    })
    .await;
    assert_eq!(friend(&list, &a.id).unwrap().status, FriendStatus::Friend);
    let got = wait(&mut b, "B queued dm", |e| match e {
        NetEvent::DirectMessage(m) if !m.outgoing => Some(m.clone()),
        _ => None,
    })
    .await;
    assert_eq!(got.text, "while away");
    eprintln!("restart -> queued DM delivered after {:?}", t.elapsed());
    wait(&mut a, "A delivered ack", |e| match e {
        NetEvent::DirectMessage(m) if m.delivered && m.text == "while away" => Some(()),
        _ => None,
    })
    .await;
    // State persisted on disk.
    assert!(b.dir.join("friends.json").exists());
    assert!(b.dir.join("profile.json").exists());
    assert!(b.dir.join("dm").join(format!("{}.json", a.id.0)).exists());
}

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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reject_and_remove() {
    let mut a = fresh().await;
    let mut b = fresh().await;
    a.h.commands.send(NetCommand::SendFriendRequest { code: b.id.0.clone() }).unwrap();
    wait(&mut b, "B request", |e| matches!(e, NetEvent::FriendRequest { .. }).then_some(())).await;
    b.h.commands.send(NetCommand::RejectFriend { id: a.id.clone() }).unwrap();
    wait_empty_after_entry(&mut a).await;
    wait_empty_after_entry(&mut b).await;
    make_friends(&mut a, &mut b).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    while a.h.events.try_recv().is_ok() {}
    while b.h.events.try_recv().is_ok() {}
    a.h.commands.send(NetCommand::RemoveFriend { id: b.id.clone() }).unwrap();
    wait(&mut b, "B friend gone", |e| match e {
        NetEvent::FriendsUpdated(l) => l.is_empty().then_some(()),
        _ => None,
    })
    .await;
    // Non-friends cannot DM.
    b.h.commands.send(NetCommand::SendDirectMessage { to: a.id.clone(), text: "x".into() }).unwrap();
    wait_err(&mut b).await;
}

/// Waits for a friend list that has an entry, then for the one where it is gone again.
async fn wait_empty_after_entry(n: &mut N) {
    wait(n, "entry", |e| match e {
        NetEvent::FriendsUpdated(l) => (!l.is_empty()).then_some(()),
        _ => None,
    })
    .await;
    wait(n, "entry gone", |e| match e {
        NetEvent::FriendsUpdated(l) => l.is_empty().then_some(()),
        _ => None,
    })
    .await;
}

async fn wait_err(n: &mut N) {
    loop {
        if let NetEvent::Error(_) = tokio::time::timeout(T, n.h.events.recv()).await.unwrap().unwrap() {
            return;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn avatar_propagates_and_clears() {
    let mut a = fresh().await;
    let mut b = fresh().await;
    make_friends(&mut a, &mut b).await;

    // A sets an avatar: B sees the bytes show up in A's FriendInfo.
    let photo = vec![0xAAu8, 0xBB, 0xCC, 0xDD, 0xEE];
    a.h.commands.send(NetCommand::SetProfileAvatar { data: Some(photo.clone()) }).unwrap();
    let fb = wait_friend(&mut b, "B sees A's avatar", &a.id, |f| f.avatar.is_some()).await;
    assert_eq!(fb.avatar, Some(photo));

    // A removes it: B sees it cleared again.
    a.h.commands.send(NetCommand::SetProfileAvatar { data: None }).unwrap();
    let fb = wait_friend(&mut b, "B sees A's avatar cleared", &a.id, |f| f.avatar.is_none()).await;
    assert!(fb.avatar.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn avatar_sent_on_reconnect() {
    let mut a = fresh().await;
    let mut b = fresh().await;
    make_friends(&mut a, &mut b).await;

    let photo = vec![1u8, 2, 3, 4];
    a.h.commands.send(NetCommand::SetProfileAvatar { data: Some(photo.clone()) }).unwrap();
    wait_friend(&mut b, "B sees A's avatar", &a.id, |f| f.avatar.is_some()).await;

    // B drops and reconnects (fresh in-memory state): A's avatar is re-sent on the new
    // connection (it is not folded into the 5 s `Presence` heartbeat, so this exercises the
    // dedicated connect-time send in `on_conn`/`become_friend`).
    let (b_secret, b_dir, b_id) = (b.secret, b.dir.clone(), b.id.clone());
    drop(b);
    wait_friend(&mut a, "A sees B offline", &b_id, |f| !f.online).await;
    let mut b = boot(b_secret, b_dir).await;
    wait_friend(&mut b, "B sees A's avatar again after reconnect", &a.id, |f| f.avatar.as_deref() == Some(photo.as_slice())).await;
}

/// An oversized `Avatar` message (over `MAX_AVATAR_BYTES` but still under the transport's
/// 64 KiB cap) is dropped by the receiver (length check in `on_msg`, not panicking, not
/// propagated into `FriendInfo`), and the connection keeps working for later messages.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn oversized_avatar_is_rejected_without_corrupting_the_connection() {
    let mut a = fresh().await;
    let mut b = fresh().await;
    make_friends(&mut a, &mut b).await;

    // Oversized: over the avatar cap, but still comfortably under the 64 KiB wire cap.
    let oversized = vec![0x42u8; MAX_AVATAR_BYTES + 4096];
    a.h.commands.send(NetCommand::SetProfileAvatar { data: Some(oversized) }).unwrap();
    // Give it time to arrive and be rejected; B must not panic or show an avatar for A.
    assert!(
        none_within(&mut b, Duration::from_secs(2), |e| matches!(
            e,
            NetEvent::FriendsUpdated(l) if friend(l, &a.id).is_some_and(|f| f.avatar.is_some())
        ))
        .await,
        "an oversized avatar must never be accepted"
    );

    // The connection still works afterwards: a normal DM goes through.
    a.h.commands.send(NetCommand::SendDirectMessage { to: b.id.clone(), text: "still alive".into() }).unwrap();
    let got = wait(&mut b, "B dm after oversized avatar", |e| match e {
        NetEvent::DirectMessage(m) if !m.outgoing => Some(m.clone()),
        _ => None,
    })
    .await;
    assert_eq!(got.text, "still alive");

    // A well-sized avatar right after still works (the session was not torn down/desynced).
    let photo = vec![9u8; 1024];
    a.h.commands.send(NetCommand::SetProfileAvatar { data: Some(photo.clone()) }).unwrap();
    let fb = wait_friend(&mut b, "B sees A's avatar after recovery", &a.id, |f| f.avatar.is_some()).await;
    assert_eq!(fb.avatar, Some(photo));
}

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

/// Needs internet: friends are found purely through iroh's n0 discovery (no address registry).
/// Run with `cargo test -p lumora-net --test social -- --ignored --nocapture`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn real_discovery_friend_request() {
    async fn boot_ephemeral() -> N {
        let mut h = lumora_net::start_ephemeral();
        let id = loop {
            if let NetEvent::Ready { me } = h.events.recv().await.unwrap() {
                break me.id;
            }
        };
        N { h, id, secret: [0; 32], dir: PathBuf::new() }
    }
    let mut a = boot_ephemeral().await;
    let mut b = boot_ephemeral().await;
    // Give both endpoints time to publish their address to the discovery service.
    tokio::time::sleep(Duration::from_secs(5)).await;
    let t = Instant::now();
    make_friends(&mut a, &mut b).await;
    eprintln!("real discovery: request -> both online in {:?}", t.elapsed());
}
