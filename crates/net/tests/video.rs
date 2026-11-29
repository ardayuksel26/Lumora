use lumora_net::{NetHandle, start_ephemeral};
use lumora_proto::{EncodedPacket, NetCommand, NetEvent, PeerId, StreamMeta, VideoCodec};
use std::{
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const T: Duration = Duration::from_secs(60);

async fn wait<R>(h: &mut tokio::sync::mpsc::UnboundedReceiver<NetEvent>, what: &str, mut f: impl FnMut(&NetEvent) -> Option<R>) -> R {
    loop {
        let ev = tokio::time::timeout(T, h.recv())
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
            .expect("event channel closed");
        eprintln!("[{what}] {ev:?}");
        if let NetEvent::Error(e) = &ev {
            panic!("unexpected error while waiting for {what}: {e}");
        }
        if let Some(r) = f(&ev) {
            return r;
        }
    }
}

fn now_us() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_micros() as u64
}

/// Two nodes in one room; A is host. Returns (A, B, A's id).
async fn setup() -> (NetHandle, NetHandle, PeerId) {
    let mut a = start_ephemeral();
    let mut b = start_ephemeral();
    let a_id = wait(&mut a.events, "A ready", |e| match e {
        NetEvent::Ready { me } => Some(me.id.clone()),
        _ => None,
    })
    .await;
    wait(&mut b.events, "B ready", |e| matches!(e, NetEvent::Ready { .. }).then_some(())).await;
    a.commands.send(NetCommand::CreateRoom { display_name: "Alice".into() }).unwrap();
    let ticket = wait(&mut a.events, "A room", |e| match e {
        NetEvent::RoomJoined { ticket, .. } => Some(ticket.clone()),
        _ => None,
    })
    .await;
    b.commands.send(NetCommand::JoinRoom { ticket, display_name: "Bob".into() }).unwrap();
    wait(&mut b.events, "B room", |e| matches!(e, NetEvent::RoomJoined { .. }).then_some(())).await;
    wait(&mut a.events, "A sees Bob", |e| matches!(e, NetEvent::PeerJoined(_)).then_some(())).await;
    wait(&mut b.events, "B sees Alice", |e| matches!(e, NetEvent::PeerJoined(_)).then_some(())).await;
    (a, b, a_id)
}

fn meta() -> StreamMeta {
    StreamMeta { title: "Film".into(), width: 1920, height: 1080, fps: 60, has_audio: false, remote_control: false, pointer_allowed: true }
}

/// Deterministic pseudo-random size in `lo..hi`.
fn size_for(i: u32, lo: usize, hi: usize) -> usize {
    let x = i.wrapping_mul(2654435761) >> 8;
    lo + (x as usize % (hi - lo))
}

fn make_packet(i: u32, key: bool) -> EncodedPacket {
    let len = if key { 300_000 } else { size_for(i, 20_000, 150_000) };
    let mut data = vec![(i % 251) as u8; len];
    data[..4].copy_from_slice(&i.to_le_bytes());
    EncodedPacket {
        codec: VideoCodec::H264,
        data,
        pts_us: now_us(),
        keyframe: key,
        width: 1920,
        height: 1080,
    }
}

fn idx(p: &EncodedPacket) -> u32 {
    u32::from_le_bytes(p.data[..4].try_into().unwrap())
}

fn pct(v: &mut [f64], p: f64) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[((v.len() as f64 - 1.0) * p).round() as usize]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stream_flow_latency_and_stop() {
    let (mut a, mut b, a_id) = setup().await;

    // Signaling.
    a.commands.send(NetCommand::StartStream { info: meta() }).unwrap();
    let info = wait(&mut b.events, "B StreamAvailable", |e| match e {
        NetEvent::StreamAvailable(i) => Some(i.clone()),
        _ => None,
    })
    .await;
    assert_eq!(info.peer, a_id);
    assert_eq!(info.meta, meta());

    // Watch.
    b.commands.send(NetCommand::Watch { peer: a_id.clone() }).unwrap();
    wait(&mut b.events, "B Watching", |e| match e {
        NetEvent::Watching { peer } => (peer == &a_id).then_some(()),
        _ => None,
    })
    .await;
    wait(&mut a.events, "A ViewerCount(1)", |e| matches!(e, NetEvent::ViewerCount(1)).then_some(())).await;
    tokio::time::timeout(Duration::from_secs(5), a.video.keyframe_requests.recv())
        .await
        .expect("keyframe request for new viewer")
        .unwrap();

    // Push 300 packets at 60 fps.
    const N: u32 = 300;
    let out = a.video.outgoing.clone();
    let a_cmds = a.commands.clone();
    let mut kf = a.video.keyframe_requests;
    let mut a_ev = a.events;
    let pusher = tokio::spawn(async move {
        let start = Instant::now();
        let mut sent = 0u32;
        let mut total = 0usize;
        let mut force = true;
        for i in 0..N {
            tokio::time::sleep_until((start + Duration::from_micros(i as u64 * 16_667)).into())
                .await;
            while kf.try_recv().is_ok() {
                force = true;
            }
            let key = i == 0 || i % 60 == 0 || force;
            force = false;
            let p = make_packet(i, key);
            total += p.data.len();
            if out.try_send(Arc::new(p)).is_ok() {
                sent += 1;
            }
        }
        (sent, total, start.elapsed())
    });

    let mut lat_ms = Vec::new();
    let mut got = Vec::new();
    let mut bytes = 0usize;
    let deadline = Instant::now() + Duration::from_secs(15);
    while got.len() < N as usize && Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(1500), b.video.incoming.recv()).await {
            Ok(Some((peer, p))) => {
                assert_eq!(peer, a_id);
                lat_ms.push((now_us().saturating_sub(p.pts_us)) as f64 / 1000.0);
                bytes += p.data.len();
                got.push(idx(&p));
            }
            _ => break,
        }
    }
    let (sent, total, dur) = pusher.await.unwrap();
    assert!(got.windows(2).all(|w| w[0] < w[1]), "out of order: {got:?}");
    let ratio = got.len() as f64 / N as f64;
    eprintln!(
        "RESULT sent={sent}/{N} delivered={} ({:.1}%) payload={:.1}MB over {:.2}s = {:.1} Mbit/s",
        got.len(),
        ratio * 100.0,
        total as f64 / 1e6,
        dur.as_secs_f64(),
        bytes as f64 * 8.0 / 1e6 / dur.as_secs_f64()
    );
    eprintln!(
        "RESULT latency ms: p50={:.2} p95={:.2} max={:.2}",
        pct(&mut lat_ms.clone(), 0.5),
        pct(&mut lat_ms.clone(), 0.95),
        pct(&mut lat_ms, 1.0)
    );
    assert!(ratio >= 0.95, "only {:.1}% delivered", ratio * 100.0);

    // Stop.
    a_cmds.send(NetCommand::StopStream).unwrap();
    // StreamEnded and StoppedWatching may arrive in either order.
    let (mut ended, mut stopped) = (false, false);
    wait(&mut b.events, "B StreamEnded+StoppedWatching", |e| {
        match e {
            NetEvent::StreamEnded(p) if p == &a_id => ended = true,
            NetEvent::StoppedWatching { peer, .. } if peer == &a_id => stopped = true,
            _ => {}
        }
        (ended && stopped).then_some(())
    })
    .await;
    wait(&mut a_ev, "A ViewerCount(0)", |e| matches!(e, NetEvent::ViewerCount(0)).then_some(())).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn slow_consumer_drops_and_resyncs() {
    let (a, mut b, a_id) = setup().await;
    a.commands.send(NetCommand::StartStream { info: meta() }).unwrap();
    wait(&mut b.events, "B StreamAvailable", |e| matches!(e, NetEvent::StreamAvailable(_)).then_some(()))
        .await;
    b.commands.send(NetCommand::Watch { peer: a_id.clone() }).unwrap();
    wait(&mut b.events, "B Watching", |e| matches!(e, NetEvent::Watching { .. }).then_some(())).await;

    const N: u32 = 360; // 6 s at 60 fps
    let out = a.video.outgoing.clone();
    let mut kf = a.video.keyframe_requests;
    let pusher = tokio::spawn(async move {
        let start = Instant::now();
        let mut force = true;
        let mut requests = 0u32;
        for i in 0..N {
            tokio::time::sleep_until((start + Duration::from_micros(i as u64 * 16_667)).into())
                .await;
            while kf.try_recv().is_ok() {
                force = true;
                requests += 1;
            }
            let key = i % 120 == 0 || force;
            force = false;
            let _ = out.try_send(Arc::new(make_packet(i, key)));
        }
        requests
    });

    // Slow phase: 1 packet per 100 ms (~10 fps) for 3 s, then a fast phase.
    let mut got: Vec<(u32, bool)> = Vec::new();
    let start = Instant::now();
    let mut max_backlog = 0usize;
    loop {
        let slow = start.elapsed() < Duration::from_secs(3);
        match tokio::time::timeout(Duration::from_millis(2000), b.video.incoming.recv()).await {
            Ok(Some((_, p))) => {
                max_backlog = max_backlog.max(b.video.incoming.len());
                got.push((idx(&p), p.keyframe));
                if slow {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
            _ => break,
        }
    }
    let requests = pusher.await.unwrap();
    let in_order = got.windows(2).all(|w| w[0].0 < w[1].0);
    let bad_jumps = got.windows(2).filter(|w| w[1].0 != w[0].0 + 1 && !w[1].1).count();
    let last = got.last().map(|g| g.0).unwrap_or(0);
    eprintln!(
        "RESULT slow consumer: delivered {}/{N}, keyframe requests at A: {requests}, max backlog {max_backlog}, last idx {last}, jumps not on keyframe: {bad_jumps}",
        got.len()
    );
    assert!(in_order);
    assert_eq!(bad_jumps, 0, "every gap must resume on a keyframe");
    assert!(got.len() < N as usize, "slow consumer must cause drops");
    assert!(max_backlog <= 32, "backlog must stay bounded");
    assert!(requests >= 2, "drops must trigger keyframe requests");
    assert!(last >= N - 40, "stream must recover once the consumer is fast again (last {last})");
}
