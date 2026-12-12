use crate::common::{N, T, boot, fresh, friend, make_friends, wait, wait_err, wait_friend};
use lumora_proto::{FriendStatus, NetCommand, NetEvent};
use std::time::{Duration, Instant};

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
