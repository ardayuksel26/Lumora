use super::*;
use lumora_proto::CaptureTarget;
use tokio::sync::mpsc::UnboundedReceiver;

fn wait<T>(rx: &mut UnboundedReceiver<NetEvent>, what: &str, mut f: impl FnMut(&NetEvent) -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        match rx.try_recv() {
            Ok(ev) => {
                if let Some(v) = f(&ev) {
                    return v;
                }
            }
            Err(_) => std::thread::sleep(Duration::from_millis(10)),
        }
    }
}

#[test]
#[ignore = "needs a desktop session, GPU and network"]
fn e2e_share_and_watch() {
    let a = lumora_net::start_ephemeral();
    let b = lumora_net::start_ephemeral();
    let (mut a_ev, mut b_ev) = (a.events, b.events);
    let a_id = wait(&mut a_ev, "A ready", |e| match e {
        NetEvent::Ready { me } => Some(me.id.clone()),
        _ => None,
    });
    a.commands.send(NetCommand::CreateRoom { display_name: "A".into() }).unwrap();
    let ticket = wait(&mut a_ev, "room", |e| match e {
        NetEvent::RoomJoined { ticket, .. } => Some(ticket.clone()),
        _ => None,
    });
    b.commands.send(NetCommand::JoinRoom { ticket, display_name: "B".into() }).unwrap();
    wait(&mut b_ev, "B sees A", |e| matches!(e, NetEvent::PeerJoined(p) if p.id == a_id).then_some(()));

    let sink_b = FrameSink::new();
    let mut media_a = Media::new(a.commands.clone(), a.video, a.audio);
    let mut media_b = Media::new(b.commands.clone(), b.video, b.audio);

    let sources = Media::list_sources();
    let source = sources
        .iter()
        .find(|s| matches!(s.target, CaptureTarget::Monitor(_)) && s.is_primary)
        .expect("primary monitor")
        .clone();
    println!("sharing {} {}x{}", source.title, source.width, source.height);
    let settings = StreamSettings { max_height: 1080, fps: 60, audio: false };
    media_a.start_stream(&source, settings).expect("start stream");

    let peer = wait(&mut b_ev, "StreamAvailable", |e| match e {
        NetEvent::StreamAvailable(info) => Some(info.peer.clone()),
        _ => None,
    });
    let t0 = Instant::now();
    media_b.watch(peer, sink_b.clone());
    wait(&mut b_ev, "Watching", |e| matches!(e, NetEvent::Watching { .. }).then_some(()));
    while sink_b.pushed_count() == 0 {
        assert!(t0.elapsed() < Duration::from_secs(15), "no frame decoded");
        std::thread::sleep(Duration::from_millis(5));
    }
    println!("first frame after {:?}", t0.elapsed());

    let _ = media_a.stats();
    let _ = media_b.stats();
    let start = sink_b.pushed_count();
    std::thread::sleep(Duration::from_secs(5));
    let got = sink_b.pushed_count() - start;
    let (sa, sb) = (media_a.stats(), media_b.stats());
    println!("streamer: {:?}", sa.streaming);
    println!("viewer:   {:?}", sb.watching);
    println!("decoded {got} frames in 5 s ({:.1} fps)", got as f32 / 5.0);
    let (_, f) = sink_b.latest().expect("frame");
    println!("last frame {}x{}", f.width, f.height);
    assert!(f.width > 0 && f.height > 0);
    assert!(got > 0);

    media_a.stop_stream();
    wait(&mut b_ev, "StreamEnded", |e| matches!(e, NetEvent::StreamEnded(_)).then_some(()));
}

/// A/V: share an ffplay window (moving picture + 440 Hz tone) WITH audio,
/// check the viewer plays stream audio and shows video in sync with it.
/// Run: `cargo test -p lumora e2e_av -- --ignored --nocapture`
#[test]
#[ignore = "needs a desktop session, GPU, audio device and network"]
fn e2e_av_sync() {
    let mut ff = std::process::Command::new("ffplay")
        .args(["-loglevel", "quiet", "-window_title", "lumora-av-test", "-x", "960", "-y", "540", "-f", "lavfi", "-i"])
        .arg("testsrc2=size=1280x720:rate=60 [out0]; sine=frequency=440:sample_rate=48000 [out1]")
        .spawn()
        .expect("ffplay on PATH");
    std::thread::sleep(Duration::from_secs(2));

    let a = lumora_net::start_ephemeral();
    let b = lumora_net::start_ephemeral();
    let (mut a_ev, mut b_ev) = (a.events, b.events);
    let a_id = wait(&mut a_ev, "A ready", |e| match e {
        NetEvent::Ready { me } => Some(me.id.clone()),
        _ => None,
    });
    a.commands.send(NetCommand::CreateRoom { display_name: "A".into() }).unwrap();
    let ticket = wait(&mut a_ev, "room", |e| match e {
        NetEvent::RoomJoined { ticket, .. } => Some(ticket.clone()),
        _ => None,
    });
    b.commands.send(NetCommand::JoinRoom { ticket, display_name: "B".into() }).unwrap();
    wait(&mut b_ev, "B sees A", |e| matches!(e, NetEvent::PeerJoined(p) if p.id == a_id).then_some(()));

    let sink_b = FrameSink::new();
    let mut media_a = Media::new(a.commands.clone(), a.video, a.audio);
    let mut media_b = Media::new(b.commands.clone(), b.video, b.audio);
    let source = Media::list_sources()
        .into_iter()
        .find(|s| s.title.contains("lumora-av-test"))
        .expect("ffplay window listed");
    media_a.start_stream(&source, StreamSettings { max_height: 720, fps: 60, audio: true }).expect("start");
    println!("events A: {:?}", media_a.poll_events(true));

    let info = wait(&mut b_ev, "StreamAvailable", |e| match e {
        NetEvent::StreamAvailable(info) => Some(info.clone()),
        _ => None,
    });
    println!("meta: {:?}", info.meta);
    assert!(info.meta.has_audio, "stream should announce audio");
    media_b.watch(info.peer.clone(), sink_b.clone());
    std::thread::sleep(Duration::from_secs(4));

    let audio = media_b.voice.shared();
    let mut offsets = Vec::new();
    let mut playing = 0;
    let start = sink_b.pushed_count();
    for _ in 0..150 {
        std::thread::sleep(Duration::from_millis(20));
        if let (Some(now), Some((_, f))) = (audio.stream_audio_now(&audio.stream_clock(&info.peer)), sink_b.latest()) {
            playing += 1;
            offsets.push(now as i64 - f.pts_us as i64);
        }
    }
    let shown = sink_b.pushed_count() - start;
    offsets.sort();
    let pct = |q: f64| offsets.get(((offsets.len() as f64 - 1.0) * q) as usize).copied().unwrap_or(0) / 1000;
    println!("stream audio playing in {playing}/150 samples; video frames shown in 3 s: {shown}");
    println!("audio-minus-video offset ms: p5 {} p50 {} p95 {}", pct(0.05), pct(0.5), pct(0.95));
    println!("viewer: {:?}", media_b.stats().watching);
    let _ = ff.kill();
    let _ = ff.wait();
    assert!(playing > 100, "stream audio should be playing");
    assert!(shown > 90, "video should keep flowing (~60 fps)");
    assert!(pct(0.5).abs() < 60, "A/V offset too large");
}

/// Camera: A turns its webcam on, B watches it and decodes frames.
/// Run: `cargo test -p lumora e2e_camera -- --ignored --nocapture`
#[test]
#[ignore = "needs a webcam and network"]
fn e2e_camera() {
    let a = lumora_net::start_ephemeral();
    let b = lumora_net::start_ephemeral();
    let (mut a_ev, mut b_ev) = (a.events, b.events);
    let a_id = wait(&mut a_ev, "A ready", |e| match e {
        NetEvent::Ready { me } => Some(me.id.clone()),
        _ => None,
    });
    a.commands.send(NetCommand::CreateRoom { display_name: "A".into() }).unwrap();
    let ticket = wait(&mut a_ev, "room", |e| match e {
        NetEvent::RoomJoined { ticket, .. } => Some(ticket.clone()),
        _ => None,
    });
    b.commands.send(NetCommand::JoinRoom { ticket, display_name: "B".into() }).unwrap();
    wait(&mut b_ev, "B sees A", |e| matches!(e, NetEvent::PeerJoined(p) if p.id == a_id).then_some(()));

    let mut media_a = Media::new(a.commands.clone(), a.video, a.audio);
    let mut media_b = Media::new(b.commands.clone(), b.video, b.audio);
    // The dev machine's webcam is blocked: use the synthetic source unless told otherwise.
    if std::env::var_os("LUMORA_REAL_CAMERA").is_none() {
        // SAFETY: set before any camera thread starts; test is single-threaded here.
        unsafe { std::env::set_var("LUMORA_FAKE_CAMERA", "1") };
    }
    println!("cameras: {:?}", Media::cameras().iter().map(|c| &c.name).collect::<Vec<_>>());
    media_a.start_camera(None).expect("camera start");
    let meta = wait(&mut b_ev, "CameraAvailable", |e| match e {
        NetEvent::CameraAvailable { meta, .. } => Some(*meta),
        _ => None,
    });
    println!("camera meta: {meta:?}");
    let sink = media_b.watch_camera(a_id.clone());
    std::thread::sleep(Duration::from_secs(5));
    let got = sink.pushed_count();
    let preview = media_a.local_camera().map(|s| s.pushed_count()).unwrap_or(0);
    println!("B decoded {got} camera frames in 5 s; A preview frames {preview}");
    if let Some((_, f)) = sink.latest() {
        println!("frame {}x{}", f.width, f.height);
    }
    assert!(got > 0, "no camera frames received");
    media_a.stop_camera();
    wait(&mut b_ev, "CameraEnded", |e| matches!(e, NetEvent::CameraEnded(_)).then_some(()));
    media_b.stop_watching_camera(&a_id);
}
