//! Shared helpers: node boot, event waiting, friend setup.

use lumora_net::{NetHandle, start_with};
use lumora_proto::{FriendInfo, FriendStatus, NetCommand, NetEvent, PeerId};
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

pub const T: Duration = Duration::from_secs(40);

pub struct N {
    pub h: NetHandle,
    pub id: PeerId,
    pub secret: [u8; 32],
    pub dir: PathBuf,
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

pub async fn wait<R>(n: &mut N, what: &str, mut f: impl FnMut(&NetEvent) -> Option<R>) -> R {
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
pub async fn none_within(n: &mut N, d: Duration, mut f: impl FnMut(&NetEvent) -> bool) -> bool {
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

pub async fn boot(secret: [u8; 32], dir: PathBuf) -> N {
    let mut h = start_with(secret, dir.clone());
    let id = loop {
        if let NetEvent::Ready { me } = tokio::time::timeout(T, h.events.recv()).await.expect("ready timeout").expect("closed") {
            break me.id;
        }
    };
    N { h, id, secret, dir }
}

pub async fn fresh() -> N {
    boot(secret(), temp_dir()).await
}

pub fn friend<'a>(l: &'a [FriendInfo], id: &PeerId) -> Option<&'a FriendInfo> {
    l.iter().find(|f| &f.id == id)
}

pub async fn wait_friend(n: &mut N, what: &str, other: &PeerId, p: impl Fn(&FriendInfo) -> bool) -> FriendInfo {
    let other = other.clone();
    wait(n, what, move |e| match e {
        NetEvent::FriendsUpdated(l) => friend(l, &other).filter(|f| p(f)).cloned(),
        _ => None,
    })
    .await
}

/// A sends a request, B accepts; both end up with an online Friend entry.
pub async fn make_friends(a: &mut N, b: &mut N) {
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

pub async fn wait_err(n: &mut N) {
    loop {
        if let NetEvent::Error(_) = tokio::time::timeout(T, n.h.events.recv()).await.unwrap().unwrap() {
            return;
        }
    }
}
