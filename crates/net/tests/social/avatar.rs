use crate::common::{boot, fresh, friend, make_friends, none_within, wait, wait_friend};
use lumora_proto::{MAX_AVATAR_BYTES, NetCommand, NetEvent};
use std::time::Duration;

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
