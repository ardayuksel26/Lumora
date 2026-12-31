//! Relay tree (1 streamer + 6 viewers) and camera transport tests, all in one process.

use lumora_net::{NetHandle, debug_tree_edges, start_ephemeral};
use lumora_proto::{CameraMeta, EncodedPacket, NetCommand, NetEvent, PeerId, StreamMeta, VideoCodec};
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::mpsc;

const T: Duration = Duration::from_secs(60);

async fn wait<R>(
    h: &mut mpsc::UnboundedReceiver<NetEvent>,
    what: &str,
    mut f: impl FnMut(&NetEvent) -> Option<R>,
) -> R {
    loop {
        let ev = tokio::time::timeout(T, h.recv())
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

fn now_us() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_micros() as u64
}

fn meta() -> StreamMeta {
    StreamMeta { title: "Film".into(), width: 1920, height: 1080, fps: 60, has_audio: false, remote_control: false, pointer_allowed: true }
}

fn make_packet(i: u32, key: bool) -> EncodedPacket {
    let x = i.wrapping_mul(2654435761) >> 8;
    let len = if key { 60_000 } else { 4_000 + x as usize % 8_000 };
    let mut data = vec![(i % 251) as u8; len];
    data[..4].copy_from_slice(&i.to_le_bytes());
    EncodedPacket { codec: VideoCodec::H264, data, pts_us: now_us(), keyframe: key, width: 1920, height: 1080 }
}

fn idx(p: &EncodedPacket) -> u32 {
    u32::from_le_bytes(p.data[..4].try_into().unwrap())
}

/// Creates a room with `n` ephemeral nodes (node 0 hosts) and waits until all know each other.
async fn room(n: usize) -> (Vec<NetHandle>, Vec<PeerId>) {
    let mut nodes: Vec<NetHandle> = (0..n).map(|_| start_ephemeral()).collect();
    let mut ids = Vec::new();
    for h in nodes.iter_mut() {
        ids.push(
            wait(&mut h.events, "ready", |e| match e {
                NetEvent::Ready { me } => Some(me.id.clone()),
                _ => None,
            })
            .await,
        );
    }
    nodes[0].commands.send(NetCommand::CreateRoom { display_name: "n0".into() }).unwrap();
    let ticket = wait(&mut nodes[0].events, "room", |e| match e {
        NetEvent::RoomJoined { ticket, .. } => Some(ticket.clone()),
        _ => None,
    })
    .await;
    for (i, h) in nodes.iter_mut().enumerate().skip(1) {
        h.commands.send(NetCommand::JoinRoom { ticket: ticket.clone(), display_name: format!("n{i}") }).unwrap();
        wait(&mut h.events, "joined", |e| matches!(e, NetEvent::RoomJoined { .. }).then_some(())).await;
    }
    for h in nodes.iter_mut() {
        let mut seen = std::collections::HashSet::new();
        wait(&mut h.events, "all peers", |e| {
            if let NetEvent::PeerJoined(p) = e {
                seen.insert(p.id.clone());
            }
            (seen.len() == n - 1).then_some(())
        })
        .await;
    }
    (nodes, ids)
}

/// Pushes packets at `fps`, honouring keyframe requests; `progress` = index being sent.
async fn push(
    out: mpsc::Sender<Arc<EncodedPacket>>,
    mut kf: mpsc::Receiver<()>,
    n: u32,
    fps: u64,
    progress: Arc<AtomicU32>,
) {
    let start = Instant::now();
    let mut force = true;
    for i in 0..n {
        tokio::time::sleep_until((start + Duration::from_micros(i as u64 * 1_000_000 / fps)).into()).await;
        while kf.try_recv().is_ok() {
            force = true;
        }
        let key = i % 60 == 0 || force;
        force = false;
        progress.store(i, Ordering::Relaxed);
        let _ = out.try_send(Arc::new(make_packet(i, key)));
    }
}

struct Rx {
    idx: u32,
    at: Instant,
    lat_ms: f64,
}

async fn collect(mut rx: mpsc::Receiver<(PeerId, EncodedPacket)>) -> Vec<Rx> {
    let mut v = Vec::new();
    while let Ok(Some((_, p))) = tokio::time::timeout(Duration::from_millis(2500), rx.recv()).await {
        v.push(Rx { idx: idx(&p), at: Instant::now(), lat_ms: now_us().saturating_sub(p.pts_us) as f64 / 1000.0 });
    }
    v
}

fn depths(a: &str) -> HashMap<String, u32> {
    let edges = debug_tree_edges();
    let mut d = HashMap::new();
    d.insert(a.to_string(), 0);
    let mut frontier = vec![a.to_string()];
    while let Some(p) = frontier.pop() {
        for (par, ch) in &edges {
            if *par == p && !d.contains_key(ch) {
                d.insert(ch.clone(), d[&p] + 1);
                frontier.push(ch.clone());
            }
        }
    }
    d
}

/// These tests measure delivery at 60 fps between up to seven debug-build nodes; running them
/// at the same time only measures how busy the machine is.
static ONE_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Streamer = node 0, viewers = 1..=6, all attached and counted. Returns pieces.
struct Tree {
    a_cmds: mpsc::UnboundedSender<NetCommand>,
    a_events: mpsc::UnboundedReceiver<NetEvent>,
    a_out: mpsc::Sender<Arc<EncodedPacket>>,
    a_kf: mpsc::Receiver<()>,
    viewers: Vec<NetHandle>,
    ids: Vec<PeerId>,
}

async fn tree() -> Tree {
    let (mut nodes, ids) = room(7).await;
    let mut a = nodes.remove(0);
    a.commands.send(NetCommand::StartStream { info: meta() }).unwrap();
    for v in nodes.iter_mut() {
        wait(&mut v.events, "StreamAvailable", |e| matches!(e, NetEvent::StreamAvailable(_)).then_some(())).await;
    }
    for v in &nodes {
        v.commands.send(NetCommand::Watch { peer: ids[0].clone() }).unwrap();
    }
    for v in nodes.iter_mut() {
        wait(&mut v.events, "Watching", |e| matches!(e, NetEvent::Watching { .. }).then_some(())).await;
    }
    wait(&mut a.events, "ViewerCount(6)", |e| matches!(e, NetEvent::ViewerCount(6)).then_some(())).await;
    // Keep the encoder happy: keyframe requests accumulated so far are irrelevant.
    Tree {
        a_cmds: a.commands,
        a_events: a.events,
        a_out: a.video.outgoing,
        a_kf: a.video.keyframe_requests,
        viewers: nodes,
        ids,
    }
}

fn direct_children(a: &str) -> usize {
    debug_tree_edges().iter().filter(|(p, _)| p == a).count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn relay_tree_six_viewers() {
    let _one = ONE_AT_A_TIME.lock().await;
    let t = tree().await;
    let a_id = t.ids[0].0.clone();
    let direct = direct_children(&a_id);
    let depth = depths(&a_id);
    eprintln!("RESULT tree: streamer direct children = {direct}, depths = {:?}", {
        let mut v: Vec<_> = depth.iter().map(|(k, d)| (k[..6].to_string(), *d)).collect();
        v.sort();
        v
    });
    assert!(direct <= 2, "streamer must have <= 2 direct children, has {direct}");
    assert_eq!(depth.len(), 7, "all viewers must be in the tree");

    const N: u32 = 300;
    let progress = Arc::new(AtomicU32::new(0));
    let pusher = tokio::spawn(push(t.a_out.clone(), t.a_kf, N, 60, progress));
    let ids = t.ids.clone();
    let tasks: Vec<_> = t.viewers.into_iter().map(|v| (v.commands, tokio::spawn(collect(v.video.incoming)))).collect();
    pusher.await.unwrap();
    let mut per_depth: HashMap<u32, Vec<f64>> = HashMap::new();
    let mut _keep = Vec::new();
    for (i, (cmds, task)) in tasks.into_iter().enumerate() {
        let got = task.await.unwrap();
        _keep.push(cmds);
        let d = depth[&ids[i + 1].0];
        assert!(got.windows(2).all(|w| w[0].idx < w[1].idx), "viewer {i} out of order");
        let ratio = got.len() as f64 / N as f64;
        let mean = got.iter().map(|r| r.lat_ms).sum::<f64>() / got.len().max(1) as f64;
        eprintln!("RESULT viewer {} depth {d}: delivered {}/{N} ({:.1}%), mean latency {mean:.1} ms", i + 1, got.len(), ratio * 100.0);
        assert!(ratio >= 0.95, "viewer {i} (depth {d}) only got {:.1}%", ratio * 100.0);
        per_depth.entry(d).or_default().extend(got.iter().map(|r| r.lat_ms));
    }
    let mut ds: Vec<_> = per_depth.into_iter().collect();
    ds.sort_by_key(|(d, _)| *d);
    for (d, mut l) in ds {
        l.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let p = |q: f64| l[((l.len() as f64 - 1.0) * q).round() as usize];
        eprintln!("RESULT depth {d}: p50={:.1} p95={:.1} max={:.1} ms ({} packets)", p(0.5), p(0.95), p(1.0), l.len());
    }
    let mut a_events = t.a_events;
    let _ = t.a_cmds.send(NetCommand::StopStream);
    wait(&mut a_events, "ViewerCount(0)", |e| matches!(e, NetEvent::ViewerCount(0)).then_some(())).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn relay_failure_recovers() {
    let _one = ONE_AT_A_TIME.lock().await;
    let mut t = tree().await;
    let a_id = t.ids[0].0.clone();
    let edges = debug_tree_edges();
    // A depth-1 relay with children.
    let relay_id = edges
        .iter()
        .filter(|(p, _)| *p == a_id)
        .map(|(_, c)| c.clone())
        .find(|c| edges.iter().any(|(p, _)| p == c))
        .expect("a depth-1 relay with children");
    let orphans: Vec<String> = edges.iter().filter(|(p, _)| *p == relay_id).map(|(_, c)| c.clone()).collect();
    let relay_pos = t.ids.iter().position(|i| i.0 == relay_id).unwrap() - 1;
    eprintln!("RESULT killing relay {} with children {:?}", &relay_id[..6], orphans.iter().map(|o| &o[..6]).collect::<Vec<_>>());

    const N: u32 = 600;
    let progress = Arc::new(AtomicU32::new(0));
    let pusher = tokio::spawn(push(t.a_out.clone(), std::mem::replace(&mut t.a_kf, mpsc::channel(1).1), N, 60, progress.clone()));
    let mut victim_cmds = None;
    let mut tasks = Vec::new();
    for (i, v) in t.viewers.into_iter().enumerate() {
        if i == relay_pos {
            victim_cmds = Some(v.commands); // the relay's own packets are not checked
            drop(v.video.incoming);
            drop(v.events);
        } else {
            tasks.push((i + 1, v.commands, tokio::spawn(collect(v.video.incoming))));
        }
    }
    while progress.load(Ordering::Relaxed) < 200 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let kill_at = Instant::now();
    drop(victim_cmds); // node shuts down: its connections close
    pusher.await.unwrap();
    let mut ok = 0;
    for (n, _cmds, task) in tasks {
        let got = task.await.unwrap();
        let id = &t.ids[n].0;
        let is_orphan = orphans.contains(id);
        let max_gap = got.windows(2).map(|w| w[1].at.duration_since(w[0].at)).max().unwrap_or_default();
        let lost = (got.last().map(|r| r.idx).unwrap_or(0) + 1) as usize - got.len();
        let last = got.last().map(|r| r.idx).unwrap_or(0);
        eprintln!(
            "RESULT viewer {n}{}: delivered {}/{N}, lost-in-range {lost}, max gap {} ms, last idx {last}",
            if is_orphan { " (orphan)" } else { "" },
            got.len(),
            max_gap.as_millis()
        );
        assert!(got.windows(2).all(|w| w[0].idx < w[1].idx));
        assert!(last >= N - 30, "viewer {n} did not recover (last idx {last})");
        if is_orphan {
            assert!(max_gap < Duration::from_secs(4), "orphan gap too long: {max_gap:?}");
        }
        ok += 1;
    }
    assert_eq!(ok, 5);
    eprintln!("RESULT kill+recovery observed over {:?}", kill_at.elapsed());
    wait(&mut t.a_events, "ViewerCount(5)", |e| matches!(e, NetEvent::ViewerCount(5)).then_some(())).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cameras_all_watch_all() {
    let _one = ONE_AT_A_TIME.lock().await;
    let (mut nodes, ids) = room(3).await;
    let cam = CameraMeta { width: 640, height: 360, fps: 30 };
    for n in &nodes {
        n.commands.send(NetCommand::StartCamera { meta: cam }).unwrap();
    }
    for (i, n) in nodes.iter_mut().enumerate() {
        let mut seen = std::collections::HashSet::new();
        wait(&mut n.events, "CameraAvailable x2", |e| {
            if let NetEvent::CameraAvailable { peer, meta } = e {
                assert_eq!(*meta, cam);
                seen.insert(peer.clone());
            }
            (seen.len() == 2).then_some(())
        })
        .await;
        for (j, id) in ids.iter().enumerate() {
            if j != i {
                n.commands.send(NetCommand::WatchCamera { peer: id.clone() }).unwrap();
            }
        }
    }
    // Everyone pushes 90 packets at 30 fps; everyone collects.
    const N: u32 = 90;
    let mut collectors = Vec::new();
    let mut pushers = Vec::new();
    let mut keep = Vec::new();
    for n in nodes.into_iter() {
        let progress = Arc::new(AtomicU32::new(0));
        let mut kf = n.video.camera_keyframe_requests;
        let out = n.video.camera_outgoing.clone();
        pushers.push(tokio::spawn(async move {
            // Give subscriptions a moment to establish, honour keyframe requests.
            let start = Instant::now() + Duration::from_secs(2);
            let mut force = true;
            for i in 0..N {
                tokio::time::sleep_until((start + Duration::from_micros(i as u64 * 33_333)).into()).await;
                while kf.try_recv().is_ok() {
                    force = true;
                }
                let key = i % 30 == 0 || force;
                force = false;
                let _ = out.try_send(Arc::new(make_packet(i, key)));
            }
            let _ = progress;
        }));
        let mut rx = n.video.camera_incoming;
        collectors.push(tokio::spawn(async move {
            let mut per: HashMap<PeerId, Vec<u32>> = HashMap::new();
            while let Ok(Some((p, pkt))) = tokio::time::timeout(Duration::from_millis(3500), rx.recv()).await {
                per.entry(p).or_default().push(idx(&pkt));
            }
            per
        }));
        keep.push((n.commands, n.events));
    }
    for p in pushers {
        p.await.unwrap();
    }
    for (i, c) in collectors.into_iter().enumerate() {
        let per = c.await.unwrap();
        assert_eq!(per.len(), 2, "node {i} must receive from both others");
        for (peer, got) in &per {
            assert_ne!(peer, &ids[i]);
            assert!(got.windows(2).all(|w| w[0] < w[1]), "out of order");
            eprintln!("RESULT camera node {i} <- {}: {}/{N}", &peer.0[..6], got.len());
            assert!(got.len() as f64 >= N as f64 * 0.9, "node {i} got only {}/{N}", got.len());
        }
    }
    // Stop one camera -> CameraEnded for the others.
    keep[0].0.send(NetCommand::StopCamera).unwrap();
    for (j, (_, ev)) in keep.iter_mut().enumerate().skip(1) {
        wait(ev, "CameraEnded", |e| matches!(e, NetEvent::CameraEnded(p) if *p == ids[0]).then_some(())).await;
        let _ = j;
    }
}
