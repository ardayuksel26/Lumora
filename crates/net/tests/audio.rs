//! Audio plane + voice state with three ephemeral nodes in one room.

use lumora_net::{NetHandle, debug_voice_connections, start_ephemeral};
use lumora_proto::{
    AudioKind, AudioPacket, NetCommand, NetEvent, PeerId, StreamMeta, media_clock_us,
};
use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::mpsc;

const T: Duration = Duration::from_secs(60);

async fn wait<R>(
    h: &mut NetHandle,
    what: &str,
    mut f: impl FnMut(&NetEvent) -> Option<R>,
) -> R {
    loop {
        let ev = tokio::time::timeout(T, h.events.recv())
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
            .expect("event channel closed");
        if let NetEvent::Error(e) = &ev {
            panic!("unexpected error while waiting for {what}: {e}");
        }
        if let Some(r) = f(&ev) {
            return r;
        }
    }
}

#[derive(Clone, Copy)]
struct Rec {
    kind: AudioKind,
    seq: u32,
    latency_us: u64,
}

type Log = Arc<Mutex<Vec<(PeerId, Rec)>>>;

struct Node {
    h: NetHandle,
    id: PeerId,
    out: mpsc::Sender<AudioPacket>,
    log: Log,
}

async fn spawn_node() -> Node {
    let mut h = start_ephemeral();
    let id = wait(&mut h, "ready", |e| match e {
        NetEvent::Ready { me } => Some(me.id.clone()),
        _ => None,
    })
    .await;
    let log: Log = Arc::default();
    // Move the receiver into a collector task; leave a placeholder behind.
    let (_dummy_tx, dummy_rx) = mpsc::channel(1);
    let mut rx = std::mem::replace(&mut h.audio.incoming, dummy_rx);
    let l = log.clone();
    tokio::spawn(async move {
        while let Some((peer, p)) = rx.recv().await {
            let now = media_clock_us();
            l.lock().unwrap().push((
                peer,
                Rec { kind: p.kind, seq: p.seq, latency_us: now.saturating_sub(p.pts_us) },
            ));
        }
    });
    let out = h.audio.outgoing.clone();
    Node { h, id, out, log }
}

fn pct(v: &mut [f64], p: f64) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[((v.len() as f64 - 1.0) * p).round() as usize]
}

/// Sends `n` packets at 20 ms pace.
async fn send_burst(out: mpsc::Sender<AudioPacket>, kind: AudioKind, n: u32) -> u32 {
    let start = Instant::now();
    let mut sent = 0;
    for i in 0..n {
        tokio::time::sleep_until((start + Duration::from_millis(20) * i).into()).await;
        let p = AudioPacket {
            kind,
            seq: i,
            pts_us: media_clock_us(),
            data: vec![(i % 251) as u8; 120],
        };
        if out.try_send(p).is_ok() {
            sent += 1;
        }
    }
    sent
}

fn count(log: &Log, from: &PeerId, kind: AudioKind) -> (usize, Vec<f64>) {
    let l = log.lock().unwrap();
    let mut seqs = HashSet::new();
    let mut lat = vec![];
    for (p, r) in l.iter() {
        if p == from && r.kind == kind && seqs.insert(r.seq) {
            lat.push(r.latency_us as f64 / 1000.0);
        }
    }
    (seqs.len(), lat)
}

fn total(log: &Log, kind: AudioKind) -> usize {
    log.lock().unwrap().iter().filter(|(_, r)| r.kind == kind).count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn audio_mesh_state_and_stream() {
    let mut a = spawn_node().await;
    let mut b = spawn_node().await;
    let mut c = spawn_node().await;

    a.h.commands.send(NetCommand::CreateRoom { display_name: "A".into() }).unwrap();
    let ticket = wait(&mut a.h, "A room", |e| match e {
        NetEvent::RoomJoined { ticket, .. } => Some(ticket.clone()),
        _ => None,
    })
    .await;
    for (n, name) in [(&mut b, "B"), (&mut c, "C")] {
        n.h.commands
            .send(NetCommand::JoinRoom { ticket: ticket.clone(), display_name: name.into() })
            .unwrap();
        wait(&mut n.h, "joined", |e| matches!(e, NetEvent::RoomJoined { .. }).then_some(())).await;
    }
    // Everyone sees both others.
    for n in [&mut a, &mut b, &mut c] {
        let mut seen = HashSet::new();
        while seen.len() < 2 {
            let id = wait(&mut n.h, "peers", |e| match e {
                NetEvent::PeerJoined(p) => Some(p.id.clone()),
                _ => None,
            })
            .await;
            seen.insert(id);
        }
    }

    // ---- voice state propagation ----
    let before = Instant::now();
    b.h.commands.send(NetCommand::SetVoiceState { muted: true, deafened: false }).unwrap();
    for n in [&mut a, &mut c] {
        let bid = b.id.clone();
        wait(&mut n.h, "B VoiceState", |e| match e {
            NetEvent::VoiceState { peer, muted: true, deafened: false } => {
                (peer == &bid).then_some(())
            }
            _ => None,
        })
        .await;
    }
    eprintln!("voice state propagated to A and C in {:?}", before.elapsed());

    // ---- mesh ----
    let t0 = Instant::now();
    while debug_voice_connections() < 6 {
        assert!(
            t0.elapsed() < Duration::from_secs(30),
            "mesh not formed: {}",
            debug_voice_connections()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    eprintln!("voice mesh (6 endpoints) up {:?} after state propagation", t0.elapsed());
    const N: u32 = 250;
    let sends: Vec<_> = [&a, &b, &c]
        .iter()
        .map(|n| tokio::spawn(send_burst(n.out.clone(), AudioKind::Voice, N)))
        .collect();
    for s in sends {
        assert_eq!(s.await.unwrap(), N, "outgoing queue must not overflow at 20 ms pace");
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let nodes = [(&a, "A"), (&b, "B"), (&c, "C")];
    let mut all_lat = vec![];
    for (rx, rn) in nodes {
        for (tx, tn) in nodes {
            if rx.id == tx.id {
                continue;
            }
            let (got, mut lat) = count(&rx.log, &tx.id, AudioKind::Voice);
            eprintln!(
                "{tn} -> {rn}: {got}/{N} p50={:.2}ms p95={:.2}ms",
                pct(&mut lat, 0.5),
                pct(&mut lat, 0.95)
            );
            assert!(got as f64 >= N as f64 * 0.95, "{tn}->{rn}: only {got}/{N}");
            all_lat.extend(lat);
        }
    }
    eprintln!(
        "voice overall: p50={:.2}ms p95={:.2}ms max={:.2}ms",
        pct(&mut all_lat, 0.5),
        pct(&mut all_lat, 0.95),
        pct(&mut all_lat, 1.0)
    );
    assert_eq!(total(&a.log, AudioKind::Stream), 0);

    // ---- deafened peer gets no voice ----
    c.h.commands.send(NetCommand::SetVoiceState { muted: false, deafened: true }).unwrap();
    for n in [&mut a, &mut b] {
        let cid = c.id.clone();
        wait(&mut n.h, "C deafened", |e| match e {
            NetEvent::VoiceState { peer, deafened: true, .. } => (peer == &cid).then_some(()),
            _ => None,
        })
        .await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    for n in [&a, &b, &c] {
        n.log.lock().unwrap().clear();
    }
    send_burst(a.out.clone(), AudioKind::Voice, 50).await;
    send_burst(c.out.clone(), AudioKind::Voice, 50).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(total(&c.log, AudioKind::Voice), 0, "deafened C must not receive voice");
    assert!(count(&b.log, &a.id, AudioKind::Voice).0 >= 47, "B still hears A");
    assert!(count(&a.log, &c.id, AudioKind::Voice).0 >= 47, "deafened C can still talk");
    c.h.commands.send(NetCommand::SetVoiceState { muted: false, deafened: false }).unwrap();

    // ---- stream audio ----
    let meta = StreamMeta { title: "t".into(), width: 640, height: 360, fps: 30, has_audio: true, remote_control: false, pointer_allowed: true };
    a.h.commands.send(NetCommand::StartStream { info: meta }).unwrap();
    for n in [&mut b, &mut c] {
        wait(&mut n.h, "StreamAvailable", |e| {
            matches!(e, NetEvent::StreamAvailable(_)).then_some(())
        })
        .await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    for n in [&a, &b, &c] {
        n.log.lock().unwrap().clear();
    }
    c.h.commands.send(NetCommand::Watch { peer: a.id.clone() }).unwrap();
    let aid = a.id.clone();
    wait(&mut c.h, "C Watching", |e| match e {
        NetEvent::Watching { peer } => (peer == &aid).then_some(()),
        _ => None,
    })
    .await;
    wait(&mut a.h, "A ViewerCount(1)", |e| matches!(e, NetEvent::ViewerCount(1)).then_some(()))
        .await;
    send_burst(a.out.clone(), AudioKind::Stream, 100).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (got, mut lat) = count(&c.log, &a.id, AudioKind::Stream);
    eprintln!(
        "stream audio A -> C: {got}/100 p50={:.2}ms p95={:.2}ms",
        pct(&mut lat, 0.5),
        pct(&mut lat, 0.95),
    );
    assert!(got >= 95);
    assert_eq!(total(&b.log, AudioKind::Stream), 0, "non-viewer B must get no stream audio");

    // ---- leaving closes connections ----
    assert_eq!(debug_voice_connections(), 6);
    b.h.commands.send(NetCommand::LeaveRoom).unwrap();
    for n in [&mut a, &mut c] {
        let bid = b.id.clone();
        wait(&mut n.h, "B PeerLeft", |e| match e {
            NetEvent::PeerLeft(p) => (p == &bid).then_some(()),
            _ => None,
        })
        .await;
    }
    let t0 = Instant::now();
    while debug_voice_connections() > 2 {
        assert!(
            t0.elapsed() < Duration::from_secs(10),
            "connections not closed: {}",
            debug_voice_connections()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    eprintln!("B's voice connections closed {:?} after PeerLeft", t0.elapsed());
    b.log.lock().unwrap().clear();
    send_burst(a.out.clone(), AudioKind::Voice, 25).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(total(&b.log, AudioKind::Voice), 0, "B must receive nothing after leaving");
    assert!(count(&c.log, &a.id, AudioKind::Voice).0 >= 23);
}
