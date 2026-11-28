//! Real media backend: capture → encode → net (streaming) and
//! net → decode → `FrameSink` (watching).
//!
//! Threads:
//! - `lumora-capture` (owned by the capture crate) hands frames to the encoder
//!   through a single-slot "latest frame wins" mailbox, so a slow encoder never
//!   builds up latency.
//! - `lumora-encode` (one per stream) encodes and pushes packets to the net.
//! - `lumora-decode` (one for the app's lifetime) drains `VideoIo::incoming`
//!   and decodes only the peer currently being watched.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use lumora_net::VideoIo;
use lumora_proto::{
    CaptureSource, CapturedFrame, EncodedPacket, NetCommand, NetEvent, PeerId, StreamMeta, StreamSettings,
    VideoCodec,
};
use tokio::sync::mpsc::{Receiver, Sender, UnboundedSender};

use super::{MediaStats, StreamStats, output_size};
use crate::video::FrameSink;

pub struct Media {
    commands: UnboundedSender<NetCommand>,
    outgoing: Sender<Arc<EncodedPacket>>,
    /// Shared by successive streams (only one encoder thread runs at a time).
    keyframe_requests: Arc<Mutex<Receiver<()>>>,
    stream: Option<Stream>,
    watch: Arc<WatchShared>,
    watching: Option<PeerId>,
    /// Events produced locally (e.g. the shared window was closed).
    pending: Arc<Mutex<Vec<NetEvent>>>,
}

/// Counters updated by worker threads, turned into rates by `stats()`.
#[derive(Default)]
struct Counters {
    frames: AtomicU64,
    bytes: AtomicU64,
    width: AtomicU32,
    height: AtomicU32,
    backend: Mutex<String>,
    /// (instant, frames, bytes) at the last `stats()` call.
    last: Mutex<Option<(Instant, u64, u64)>>,
    /// Last computed (fps, kbps), reused when polled faster than ~0.5 s.
    rate: Mutex<(f32, u32)>,
}

impl Counters {
    fn snapshot(&self) -> StreamStats {
        let now = Instant::now();
        let frames = self.frames.load(Ordering::Relaxed);
        let bytes = self.bytes.load(Ordering::Relaxed);
        let mut last = self.last.lock().unwrap();
        let mut rate = self.rate.lock().unwrap();
        match *last {
            Some((t, f, b)) if now.duration_since(t) >= Duration::from_millis(500) => {
                let secs = now.duration_since(t).as_secs_f32();
                *rate = ((frames - f) as f32 / secs, ((bytes - b) as f32 * 8.0 / 1000.0 / secs) as u32);
                *last = Some((now, frames, bytes));
            }
            Some(_) => {}
            None => *last = Some((now, frames, bytes)),
        }
        StreamStats {
            backend: self.backend.lock().unwrap().clone(),
            width: self.width.load(Ordering::Relaxed),
            height: self.height.load(Ordering::Relaxed),
            fps: rate.0,
            bitrate_kbps: rate.1,
            latency_ms: None,
        }
    }
}

struct Stream {
    capture: Option<lumora_capture::CaptureSession>,
    mailbox: Arc<Mailbox>,
    encoder: Option<std::thread::JoinHandle<()>>,
    counters: Arc<Counters>,
    closed: Arc<AtomicBool>,
}

impl Stream {
    fn stop(mut self) {
        if let Some(c) = self.capture.take() {
            c.stop();
        }
        self.mailbox.close();
        if let Some(t) = self.encoder.take() {
            let _ = t.join();
        }
    }
}

/// Single-slot frame handoff: the newest frame replaces an unconsumed one.
#[derive(Default)]
struct Mailbox {
    slot: Mutex<(Option<CapturedFrame>, bool)>,
    cv: Condvar,
}

impl Mailbox {
    fn put(&self, frame: CapturedFrame) {
        self.slot.lock().unwrap().0 = Some(frame);
        self.cv.notify_one();
    }
    fn close(&self) {
        self.slot.lock().unwrap().1 = true;
        self.cv.notify_one();
    }
    /// Blocks until a frame arrives; `None` once closed.
    fn take(&self) -> Option<CapturedFrame> {
        let mut g = self.slot.lock().unwrap();
        loop {
            if g.1 {
                return None;
            }
            if let Some(f) = g.0.take() {
                return Some(f);
            }
            g = self.cv.wait(g).unwrap();
        }
    }
}

/// State shared with the decode thread.
#[derive(Default)]
struct WatchShared {
    /// Peer whose packets we decode; others are discarded.
    peer: Mutex<Option<PeerId>>,
    /// Bumped on every watch change so the decoder resets.
    generation: AtomicU64,
    counters: Counters,
}

impl Media {
    pub fn new(commands: UnboundedSender<NetCommand>, frames: FrameSink, video: VideoIo) -> Self {
        let VideoIo { outgoing, incoming, keyframe_requests } = video;
        let watch = Arc::new(WatchShared::default());
        let shared = watch.clone();
        let spawned = std::thread::Builder::new()
            .name("lumora-decode".into())
            .spawn(move || decode_loop(incoming, shared, frames));
        if let Err(e) = spawned {
            tracing::error!("decode thread: {e}");
        }
        Self {
            commands,
            outgoing,
            keyframe_requests: Arc::new(Mutex::new(keyframe_requests)),
            stream: None,
            watch,
            watching: None,
            pending: Arc::default(),
        }
    }

    /// Blocking; call from `spawn_blocking`. Includes thumbnails.
    pub fn list_sources() -> Vec<CaptureSource> {
        match lumora_capture::list_sources(true) {
            Ok(list) => list,
            Err(e) => {
                tracing::error!("list_sources: {e:#}");
                Vec::new()
            }
        }
    }

    pub fn start_stream(&mut self, source: &CaptureSource, settings: StreamSettings) -> Result<(), String> {
        self.stop_stream();
        let (w, h) = output_size(source.width, source.height, settings.max_height);
        if w == 0 || h == 0 {
            return Err("Geçersiz kaynak".into());
        }
        let fps = settings.fps.max(1);
        let mailbox = Arc::new(Mailbox::default());
        let counters = Arc::new(Counters::default());
        counters.width.store(w, Ordering::Relaxed);
        counters.height.store(h, Ordering::Relaxed);
        *counters.backend.lock().unwrap() = "başlatılıyor…".into();
        let closed = Arc::new(AtomicBool::new(false));

        // Encoder thread first, so frames have somewhere to go.
        let encoder = {
            let (mailbox, counters) = (mailbox.clone(), counters.clone());
            let (outgoing, keyframes) = (self.outgoing.clone(), self.keyframe_requests.clone());
            let max_height = settings.max_height;
            let pending = self.pending.clone();
            let commands = self.commands.clone();
            let closed = closed.clone();
            std::thread::Builder::new()
                .name("lumora-encode".into())
                .spawn(move || {
                    let err = encode_loop(mailbox, counters, outgoing, keyframes, max_height, fps);
                    if let Err(e) = err {
                        tracing::error!("encoder: {e:#}");
                        if !closed.swap(true, Ordering::Relaxed) {
                            let _ = commands.send(NetCommand::StopStream);
                            pending.lock().unwrap().push(NetEvent::Error(format!("Yayın durdu: {e}")));
                        }
                    }
                })
                .map_err(|e| e.to_string())?
        };

        let on_frame = {
            let mailbox = mailbox.clone();
            move |frame: CapturedFrame| mailbox.put(frame)
        };
        let on_closed = {
            let (closed, commands, pending, mailbox) =
                (closed.clone(), self.commands.clone(), self.pending.clone(), mailbox.clone());
            move || {
                mailbox.close();
                if !closed.swap(true, Ordering::Relaxed) {
                    let _ = commands.send(NetCommand::StopStream);
                    pending
                        .lock()
                        .unwrap()
                        .push(NetEvent::Error("Paylaşılan pencere kapandı, yayın durduruldu".into()));
                }
            }
        };
        let capture = match lumora_capture::start(source.target, fps, on_frame, on_closed) {
            Ok(c) => c,
            Err(e) => {
                mailbox.close();
                let _ = encoder.join();
                return Err(format!("{e:#}"));
            }
        };

        let _ = self.commands.send(NetCommand::StartStream {
            info: StreamMeta { title: source.title.clone(), width: w, height: h, fps, has_audio: false },
        });
        self.stream = Some(Stream { capture: Some(capture), mailbox, encoder: Some(encoder), counters, closed });
        Ok(())
    }

    pub fn stop_stream(&mut self) {
        if let Some(s) = self.stream.take() {
            if !s.closed.swap(true, Ordering::Relaxed) {
                let _ = self.commands.send(NetCommand::StopStream);
            }
            s.stop();
        }
    }

    /// Starts receiving `peer`; stops watching any other peer first.
    pub fn watch(&mut self, peer: PeerId) {
        self.stop_watching();
        *self.watch.peer.lock().unwrap() = Some(peer.clone());
        self.watch.generation.fetch_add(1, Ordering::Relaxed);
        let _ = self.commands.send(NetCommand::Watch { peer: peer.clone() });
        self.watching = Some(peer);
    }

    pub fn stop_watching(&mut self) {
        if let Some(peer) = self.watching.take() {
            *self.watch.peer.lock().unwrap() = None;
            self.watch.generation.fetch_add(1, Ordering::Relaxed);
            let _ = self.commands.send(NetCommand::StopWatching { peer });
        }
    }

    /// Cheap; polled ~1x/s by the UI.
    pub fn stats(&self) -> MediaStats {
        let streaming = self
            .stream
            .as_ref()
            .filter(|s| !s.closed.load(Ordering::Relaxed))
            .map(|s| s.counters.snapshot());
        let watching = self.watching.as_ref().map(|_| self.watch.counters.snapshot());
        MediaStats { streaming, watching }
    }

    /// Events produced by the media layer itself (errors, shared window closed).
    /// Polled by the UI on a timer.
    pub fn poll_events(&mut self, _in_room: bool) -> Vec<NetEvent> {
        std::mem::take(&mut *self.pending.lock().unwrap())
    }
}

impl Drop for Media {
    fn drop(&mut self) {
        self.stop_stream();
        self.stop_watching();
    }
}

fn encode_loop(
    mailbox: Arc<Mailbox>,
    counters: Arc<Counters>,
    outgoing: Sender<Arc<EncodedPacket>>,
    keyframes: Arc<Mutex<Receiver<()>>>,
    max_height: u32,
    fps: u32,
) -> anyhow::Result<()> {
    let keyframes = keyframes.lock().unwrap();
    let mut keyframes = keyframes;
    // Drop stale requests from a previous stream; the first output is a keyframe anyway.
    while keyframes.try_recv().is_ok() {}

    let mut encoder: Option<lumora_codec::Encoder> = None;
    while let Some(frame) = mailbox.take() {
        if encoder.is_none() {
            let (w, h) = output_size(frame.width, frame.height, max_height);
            let cfg = lumora_codec::EncoderConfig {
                codec: VideoCodec::H264,
                width: w,
                height: h,
                fps,
                bitrate_kbps: lumora_codec::recommended_bitrate_kbps(w, h, fps),
            };
            let enc = lumora_codec::Encoder::new(cfg)?;
            tracing::info!("encoder: {} {w}x{h}@{fps}", enc.backend_name());
            *counters.backend.lock().unwrap() = enc.backend_name().to_string();
            counters.width.store(w, Ordering::Relaxed);
            counters.height.store(h, Ordering::Relaxed);
            encoder = Some(enc);
        }
        let enc = encoder.as_mut().expect("encoder set above");
        let mut force = false;
        while keyframes.try_recv().is_ok() {
            force = true;
        }
        for pkt in enc.encode(&frame, force)? {
            counters.frames.fetch_add(1, Ordering::Relaxed);
            counters.bytes.fetch_add(pkt.data.len() as u64, Ordering::Relaxed);
            // Never block: if the net is backed up, it resyncs viewers at the next keyframe.
            let _ = outgoing.try_send(Arc::new(pkt));
        }
    }
    Ok(())
}

fn decode_loop(mut incoming: Receiver<(PeerId, EncodedPacket)>, shared: Arc<WatchShared>, sink: FrameSink) {
    let mut decoder: Option<lumora_codec::Decoder> = None;
    let mut generation = u64::MAX;
    let mut need_key = true;
    while let Some((from, pkt)) = incoming.blocking_recv() {
        let current = shared.generation.load(Ordering::Relaxed);
        if current != generation {
            generation = current;
            decoder = None;
            need_key = true;
        }
        if shared.peer.lock().unwrap().as_ref() != Some(&from) {
            continue;
        }
        if need_key && !pkt.keyframe {
            continue;
        }
        if decoder.is_none() {
            match lumora_codec::Decoder::new(pkt.codec) {
                Ok(d) => {
                    tracing::info!("decoder: {}", d.backend_name());
                    *shared.counters.backend.lock().unwrap() = d.backend_name().to_string();
                    decoder = Some(d);
                }
                Err(e) => {
                    tracing::error!("decoder: {e:#}");
                    continue;
                }
            }
        }
        need_key = false;
        shared.counters.bytes.fetch_add(pkt.data.len() as u64, Ordering::Relaxed);
        match decoder.as_mut().expect("decoder set above").decode(&pkt) {
            Ok(frames) => {
                for f in frames {
                    shared.counters.frames.fetch_add(1, Ordering::Relaxed);
                    shared.counters.width.store(f.width, Ordering::Relaxed);
                    shared.counters.height.store(f.height, Ordering::Relaxed);
                    sink.push(Arc::new(f));
                }
            }
            Err(e) => {
                // Corrupt/missing reference: wait for the next keyframe (the net
                // layer requests one when it detects loss).
                tracing::warn!("decode error, waiting for keyframe: {e:#}");
                decoder = None;
                need_key = true;
            }
        }
    }
}

/// End-to-end check of the real pipeline without the UI: two ephemeral nodes
/// in one process, A shares the primary monitor, B watches and decodes.
/// Run: `cargo test -p lumora e2e -- --ignored --nocapture`
#[cfg(test)]
mod e2e {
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

        let sink_a = FrameSink::new();
        let sink_b = FrameSink::new();
        let mut media_a = Media::new(a.commands.clone(), sink_a, a.video);
        let mut media_b = Media::new(b.commands.clone(), sink_b.clone(), b.video);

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
        media_b.watch(peer);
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
}
