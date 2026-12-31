//! Kick / room-code rotation with several in-process nodes in one room.

use lumora_net::{NetHandle, start_ephemeral};
use lumora_proto::{
    AudioKind, AudioPacket, CameraMeta, EncodedPacket, NetCommand, NetEvent, PeerId, StreamMeta, VideoCodec,
    media_clock_us,
};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::mpsc;

const T: Duration = Duration::from_secs(60);
const KICKED: &str = "Oda sahibi seni odadan çıkardı";

/// `(sender, arrival)` of everything a media plane delivered.
type Log = Arc<Mutex<Vec<(PeerId, Instant)>>>;

struct Node {
    cmd: mpsc::UnboundedSender<NetCommand>,
    events: mpsc::UnboundedReceiver<NetEvent>,
    /// Every event taken from `events` so far.
    seen: Vec<NetEvent>,
    id: PeerId,
    video: Log,
    camera: Log,
    voice: Log,
}

fn collect<M: Send + 'static>(mut rx: mpsc::Receiver<(PeerId, M)>) -> Log {
    let log: Log = Arc::default();
    let l = log.clone();
    tokio::spawn(async move {
        while let Some((peer, _)) = rx.recv().await {
            l.lock().unwrap().push((peer, Instant::now()));
        }
    });
    log
}

/// A fake encoder: 30 small frames per second, a keyframe whenever one is asked for.
fn encoder(out: mpsc::Sender<Arc<EncodedPacket>>, mut keys: mpsc::Receiver<()>) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_millis(33));
        let mut i = 0u32;
        loop {
            tick.tick().await;
            let mut keyframe = i.is_multiple_of(60);
            while keys.try_recv().is_ok() {
                keyframe = true;
            }
            i += 1;
            let p = EncodedPacket {
                codec: VideoCodec::H264,
                data: vec![7; 2000],
                pts_us: media_clock_us(),
                keyframe,
                width: 640,
                height: 360,
            };
            if matches!(out.try_send(Arc::new(p)), Err(mpsc::error::TrySendError::Closed(_))) {
                break;
            }
        }
    });
}

/// Speaks continuously (50 packets per second).
fn talker(out: mpsc::Sender<AudioPacket>) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_millis(20));
        for seq in 0.. {
            tick.tick().await;
            let p = AudioPacket { kind: AudioKind::Voice, seq, pts_us: media_clock_us(), data: vec![1; 60] };
            if matches!(out.try_send(p), Err(mpsc::error::TrySendError::Closed(_))) {
                break;
            }
        }
    });
}

async fn node() -> Node {
    let NetHandle { commands, mut events, video, audio, .. } = start_ephemeral();
    let id = match tokio::time::timeout(T, events.recv()).await.expect("ready").expect("open") {
        NetEvent::Ready { me } => me.id,
        other => panic!("expected Ready, got {other:?}"),
    };
    encoder(video.outgoing, video.keyframe_requests);
    encoder(video.camera_outgoing, video.camera_keyframe_requests);
    talker(audio.outgoing);
    Node {
        cmd: commands,
        events,
        seen: Vec::new(),
        id,
        video: collect(video.incoming),
        camera: collect(video.camera_incoming),
        voice: collect(audio.incoming),
    }
}

impl Node {
    fn send(&self, c: NetCommand) {
        self.cmd.send(c).unwrap();
    }

    async fn wait<R>(&mut self, what: &str, mut f: impl FnMut(&NetEvent) -> Option<R>) -> R {
        loop {
            let ev = tokio::time::timeout(T, self.events.recv())
                .await
                .unwrap_or_else(|_| panic!("timed out waiting for {what}; saw {:?}", self.seen))
                .expect("event channel closed");
            self.seen.push(ev.clone());
            if let Some(r) = f(&ev) {
                return r;
            }
        }
    }

    /// Takes whatever arrives during `d`.
    async fn listen(&mut self, d: Duration) -> Vec<NetEvent> {
        let end = tokio::time::Instant::now() + d;
        let mut got = Vec::new();
        while let Ok(Some(ev)) = tokio::time::timeout_at(end, self.events.recv()).await {
            got.push(ev);
        }
        self.seen.extend(got.iter().cloned());
        got
    }

    async fn moved(&mut self) -> (String, Option<PeerId>) {
        self.wait("RoomMoved", |e| match e {
            NetEvent::RoomMoved { ticket, kicked } => Some((ticket.clone(), kicked.clone())),
            _ => None,
        })
        .await
    }

    async fn chat_from(&mut self, from: &PeerId, text: &str) {
        self.wait("chat", |e| matches!(e, NetEvent::Chat(m) if &m.from.id == from && m.text == text).then_some(())).await;
    }

    async fn join(&mut self, ticket: &str, name: &str) {
        self.send(NetCommand::JoinRoom { ticket: ticket.into(), display_name: name.into() });
        self.wait("RoomJoined", |e| matches!(e, NetEvent::RoomJoined { .. }).then_some(())).await;
    }

    fn has_seen(&self, id: &PeerId) -> bool {
        self.seen.iter().any(|e| matches!(e, NetEvent::PeerJoined(p) if &p.id == id))
    }
}

/// `nodes[0]` hosts, the others join; everybody sees everybody.
async fn room(n: usize) -> (Vec<Node>, String) {
    let mut nodes = Vec::new();
    for _ in 0..n {
        nodes.push(node().await);
    }
    nodes[0].send(NetCommand::CreateRoom { display_name: "P0".into() });
    let ticket = nodes[0]
        .wait("room", |e| match e {
            NetEvent::RoomJoined { ticket, .. } => Some(ticket.clone()),
            _ => None,
        })
        .await;
    for (i, node) in nodes.iter_mut().enumerate().skip(1) {
        node.join(&ticket, &format!("P{i}")).await;
    }
    for node in &mut nodes {
        while node.seen.iter().filter(|e| matches!(e, NetEvent::PeerJoined(_))).count() < n - 1 {
            node.wait("peers", |e| matches!(e, NetEvent::PeerJoined(_)).then_some(())).await;
        }
    }
    (nodes, ticket)
}

/// Events that must never show up for members who just moved along.
fn disturbance(events: &[NetEvent]) -> Vec<&NetEvent> {
    events
        .iter()
        .filter(|e| {
            matches!(
                e,
                NetEvent::PeerJoined(_)
                    | NetEvent::PeerLeft(_)
                    | NetEvent::RoomLeft { .. }
                    | NetEvent::RoomJoined { .. }
                    | NetEvent::StreamAvailable(_)
                    | NetEvent::StreamEnded(_)
                    | NetEvent::Watching { .. }
                    | NetEvent::StoppedWatching { .. }
                    | NetEvent::CameraAvailable { .. }
                    | NetEvent::CameraEnded(_)
                    | NetEvent::Error(_)
            )
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn kick_removes_one_and_the_rest_carry_on() {
    let (mut n, old) = room(3).await;
    let mut c = n.pop().unwrap();
    let mut b = n.pop().unwrap();
    let mut a = n.pop().unwrap();
    let marks = [a.seen.len(), b.seen.len()];

    a.send(NetCommand::KickPeer { peer: c.id.clone() });
    let (new_a, kicked) = a.moved().await;
    assert_eq!(kicked.as_ref(), Some(&c.id));
    assert_ne!(new_a, old);
    // Sent at once, maybe before B has followed: it must still arrive.
    a.send(NetCommand::SendChat { text: "hemen".into() });
    let (new_b, kicked) = b.moved().await;
    assert_eq!((&new_b, kicked.as_ref()), (&new_a, Some(&c.id)));
    let reason = c
        .wait("RoomLeft", |e| match e {
            NetEvent::RoomLeft { reason } => Some(reason.clone()),
            _ => None,
        })
        .await;
    assert_eq!(reason.as_deref(), Some(KICKED));

    b.chat_from(&a.id, "hemen").await;
    b.send(NetCommand::SendChat { text: "duydum".into() });
    a.chat_from(&b.id, "duydum").await;

    // Longer than the lost-neighbour grace: nobody appears to leave or re-join.
    a.listen(Duration::from_secs(9)).await;
    b.listen(Duration::from_millis(100)).await;
    for (node, mark) in [(&a, marks[0]), (&b, marks[1])] {
        let d = disturbance(&node.seen[mark..]);
        assert!(d.is_empty(), "spurious events: {d:?}");
    }
    let chats: Vec<_> = b.seen.iter().filter(|e| matches!(e, NetEvent::Chat(_))).collect();
    assert_eq!(chats.len(), 1, "re-sent chat must not arrive twice: {chats:?}");
    let late = c.listen(Duration::from_millis(100)).await;
    assert!(!c.seen.iter().any(|e| matches!(e, NetEvent::Chat(_) | NetEvent::RoomMoved { .. })), "{late:?}");

    // The old code leads nowhere (not even to the removed peer).
    let mut d = node().await;
    d.send(NetCommand::JoinRoom { ticket: old, display_name: "D".into() });
    let err = d
        .wait("join error", |e| match e {
            NetEvent::Error(e) => Some(e.clone()),
            NetEvent::RoomJoined { .. } => panic!("joined with the old code"),
            _ => None,
        })
        .await;
    assert!(err.contains("zaman aşımı"), "{err}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn banned_peer_with_the_new_code_is_not_admitted() {
    let (mut n, _) = room(3).await;
    let mut c = n.pop().unwrap();
    let mut b = n.pop().unwrap();
    let mut a = n.pop().unwrap();
    a.send(NetCommand::KickPeer { peer: c.id.clone() });
    let (ticket, _) = a.moved().await;
    b.moved().await;
    c.wait("kicked", |e| matches!(e, NetEvent::RoomLeft { .. }).then_some(())).await;

    // The host cannot hand the code to the removed peer by accident.
    a.send(NetCommand::InviteToRoom { to: c.id.clone() });
    let e = a
        .wait("invite refused", |e| match e {
            NetEvent::Error(e) => Some(e.clone()),
            _ => None,
        })
        .await;
    assert_eq!(e, "Bu kişi bu odadan çıkarıldı, davet edilemez");
    a.send(NetCommand::CallFriend { to: c.id.clone() });
    let to = a
        .wait("call refused", |e| match e {
            NetEvent::CallFailed { to, .. } => Some(to.clone()),
            _ => None,
        })
        .await;
    assert_eq!(to, c.id);

    // A member joining after the kick learns the ban list from the host.
    let mut d = node().await;
    d.join(&ticket, "D").await;
    for n in [&mut a, &mut b] {
        n.wait("D", |e| matches!(e, NetEvent::PeerJoined(p) if p.id == d.id).then_some(())).await;
    }
    d.listen(Duration::from_secs(2)).await;

    let marks = [a.seen.len(), b.seen.len(), d.seen.len()];
    c.join(&ticket, "C").await;
    c.send(NetCommand::SendChat { text: "geri geldim".into() });
    let reason = c
        .wait("turned away", |e| match e {
            NetEvent::RoomLeft { reason } => Some(reason.clone()),
            _ => None,
        })
        .await;
    assert_eq!(reason.as_deref(), Some(KICKED));
    for (node, mark) in [&mut a, &mut b, &mut d].into_iter().zip(marks) {
        node.listen(Duration::from_secs(2)).await;
        assert!(
            !node.seen[mark..].iter().any(|e| matches!(e, NetEvent::Chat(_) | NetEvent::PeerJoined(_))),
            "banned peer got in: {:?}",
            &node.seen[mark..]
        );
    }
    assert!(!d.has_seen(&c.id));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rotate_keeps_everyone_and_only_the_host_may() {
    let (mut n, old) = room(3).await;
    let mut c = n.pop().unwrap();
    let mut b = n.pop().unwrap();
    let mut a = n.pop().unwrap();

    for cmd in [NetCommand::KickPeer { peer: c.id.clone() }, NetCommand::RotateRoomCode] {
        b.send(cmd);
        let e = b.wait("error", |e| match e {
            NetEvent::Error(e) => Some(e.clone()),
            _ => None,
        })
        .await;
        assert_eq!(e, "Bunu yalnızca oda sahibi yapabilir");
    }
    for (peer, expected) in [(a.id.clone(), "Kendinizi odadan çıkaramazsınız"), (node().await.id, "Bu kişi odada değil")] {
        a.send(NetCommand::KickPeer { peer });
        let e = a.wait("error", |e| match e {
            NetEvent::Error(e) => Some(e.clone()),
            _ => None,
        })
        .await;
        assert_eq!(e, expected);
    }
    for n in [&mut a, &mut b, &mut c] {
        let got = n.listen(Duration::from_millis(500)).await;
        assert!(!got.iter().any(|e| matches!(e, NetEvent::RoomMoved { .. } | NetEvent::RoomLeft { .. })));
    }

    // Twice in a row (past the host's minimum interval).
    let mut last = old;
    for round in 0..2 {
        let marks = [a.seen.len(), b.seen.len(), c.seen.len()];
        a.send(NetCommand::RotateRoomCode);
        let mut codes = Vec::new();
        for n in [&mut a, &mut b, &mut c] {
            let (ticket, kicked) = n.moved().await;
            assert_eq!(kicked, None);
            codes.push(ticket);
        }
        assert!(codes.iter().all(|t| *t == codes[0] && *t != last));
        last = codes.pop().unwrap();
        let text = format!("tur {round}");
        c.send(NetCommand::SendChat { text: text.clone() });
        a.chat_from(&c.id, &text).await;
        b.chat_from(&c.id, &text).await;
        for (n, mark) in [&mut a, &mut b, &mut c].into_iter().zip(marks) {
            n.listen(Duration::from_millis(1500)).await;
            let d = disturbance(&n.seen[mark..]);
            assert!(d.is_empty(), "spurious events: {d:?}");
        }
    }
    let mut d = node().await;
    d.join(&last, "D").await;
    a.wait("D", |e| matches!(e, NetEvent::PeerJoined(p) if p.id == d.id).then_some(())).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_who_leaves_right_after_kicking_still_gets_the_notice_out() {
    let (mut n, _) = room(2).await;
    let mut b = n.pop().unwrap();
    let a = n.pop().unwrap();
    a.send(NetCommand::KickPeer { peer: b.id.clone() });
    a.send(NetCommand::LeaveRoom);
    let reason = b
        .wait("kicked", |e| match e {
            NetEvent::RoomLeft { reason } => Some(reason.clone()),
            _ => None,
        })
        .await;
    assert_eq!(reason.as_deref(), Some(KICKED));
}

/// Waits until `log` got something from `from` after `since`.
async fn flows(log: &Log, from: &PeerId, since: Instant, what: &str) -> Duration {
    let start = Instant::now();
    loop {
        if log.lock().unwrap().iter().any(|(p, t)| p == from && *t > since) {
            return start.elapsed();
        }
        assert!(start.elapsed() < Duration::from_secs(15), "no {what} after the move");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn meta() -> StreamMeta {
    StreamMeta { title: "Film".into(), width: 640, height: 360, fps: 30, has_audio: false, remote_control: false, pointer_allowed: true }
}

/// Screen share with a relay (three viewers), a camera and voice all resume by themselves.
/// `kick`: the last viewer is removed instead of everybody moving along.
async fn media_survives(kick: bool) {
    let (mut n, _) = room(4).await;
    let a_id = n[0].id.clone();
    let b_id = n[1].id.clone();
    n[0].send(NetCommand::StartStream { info: meta() });
    n[1].send(NetCommand::StartCamera { meta: CameraMeta { width: 640, height: 360, fps: 30 } });
    n[0].send(NetCommand::WatchCamera { peer: b_id.clone() });
    for v in &mut n[1..] {
        v.wait("stream", |e| matches!(e, NetEvent::StreamAvailable(_)).then_some(())).await;
        v.send(NetCommand::Watch { peer: a_id.clone() });
        v.wait("watching", |e| matches!(e, NetEvent::Watching { .. }).then_some(())).await;
    }
    n[0].wait("3 viewers", |e| matches!(e, NetEvent::ViewerCount(3)).then_some(())).await;
    let start = Instant::now();
    for v in &n[1..] {
        flows(&v.video, &a_id, start, "video").await;
        flows(&v.voice, &a_id, start, "voice").await;
    }
    flows(&n[0].camera, &b_id, start, "camera").await;
    for v in &mut n {
        v.listen(Duration::from_millis(300)).await;
    }

    let marks: Vec<usize> = n.iter().map(|v| v.seen.len()).collect();
    let gone = kick.then(|| n[3].id.clone());
    let moved_at = Instant::now();
    match &gone {
        Some(peer) => n[0].send(NetCommand::KickPeer { peer: peer.clone() }),
        None => n[0].send(NetCommand::RotateRoomCode),
    }
    let stay = if kick { 3 } else { 4 };
    for v in &mut n[..stay] {
        v.moved().await;
    }
    if kick {
        n[3].wait("kicked", |e| matches!(e, NetEvent::RoomLeft { .. }).then_some(())).await;
    }
    // Past a margin, so nothing still in flight from before the move counts.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let after = Instant::now();
    for (i, v) in n[..stay].iter().enumerate() {
        let mut took = Vec::new();
        if i > 0 {
            took.push(flows(&v.video, &a_id, after, "video").await);
            took.push(flows(&v.voice, &a_id, after, "voice").await);
        } else {
            took.push(flows(&v.camera, &b_id, after, "camera").await);
            took.push(flows(&v.voice, &b_id, after, "voice").await);
        }
        eprintln!("node {i} resumed (after the margin): {took:?}, {:?} after the command", moved_at.elapsed());
    }
    for (i, v) in n[..stay].iter_mut().enumerate() {
        v.listen(Duration::from_secs(2)).await;
        let mut d = disturbance(&v.seen[marks[i]..]);
        // The removed peer's camera / stream may be reported as ended, nothing else.
        d.retain(|e| !matches!(e, NetEvent::CameraEnded(p) | NetEvent::StreamEnded(p) if Some(p) == gone.as_ref()));
        assert!(d.is_empty(), "node {i}: {d:?}");
    }
    assert_eq!(
        n[0].seen.iter().rev().find_map(|e| match e {
            NetEvent::ViewerCount(c) => Some(*c),
            _ => None,
        }),
        Some(stay as u32 - 1),
    );
    if let Some(gone) = gone {
        // The removed peer gets nothing any more.
        let cut = Instant::now() - Duration::from_secs(1);
        for (log, what) in [(&n[3].video, "video"), (&n[3].voice, "voice")] {
            assert!(!log.lock().unwrap().iter().any(|(_, t)| *t > cut), "kicked peer still gets {what}");
        }
        for v in &n[..stay] {
            assert!(!v.voice.lock().unwrap().iter().any(|(p, t)| p == &gone && *t > cut));
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn media_survives_a_rotation() {
    media_survives(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn media_survives_a_kick() {
    media_survives(true).await;
}
