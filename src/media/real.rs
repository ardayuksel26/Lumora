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

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use lumora_net::{AudioIo, VideoIo};
use lumora_proto::{
    CaptureSource, CapturedFrame, EncodedPacket, NetCommand, NetEvent, PeerId, StreamMeta, StreamSettings,
    VideoCodec, VideoFrame, media_clock_us,
};
use tokio::sync::mpsc::{Receiver, Sender, UnboundedSender};

use super::{AudioDevices, AudioSettings, MediaStats, StreamStats, output_size};
use super::camera_io::CameraIo;
use super::input_inject::InputControl;
use super::voice_io::{self, VoiceIo};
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
    voice: VoiceIo,
    presenter: Arc<Presenter>,
    camera: CameraIo,
    /// Viewers may control playback of our stream.
    remote_allowed: bool,
    /// Viewers may use the laser pointer on our stream.
    pointer_allowed: bool,
    /// Full control (mouse + keyboard): injector, panic hotkey, viewer-side sender.
    input: InputControl,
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
    loopback: Option<lumora_audio::LoopbackSession>,
    /// Last announced meta (re-sent when remote control is toggled).
    meta: StreamMeta,
    target: lumora_proto::CaptureTarget,
}

impl Stream {
    fn stop(mut self) {
        drop(self.loopback.take());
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
pub(super) struct Mailbox {
    slot: Mutex<(Option<CapturedFrame>, bool)>,
    cv: Condvar,
}

impl Mailbox {
    pub(super) fn put(&self, frame: CapturedFrame) {
        self.slot.lock().unwrap().0 = Some(frame);
        self.cv.notify_one();
    }
    pub(super) fn close(&self) {
        self.slot.lock().unwrap().1 = true;
        self.cv.notify_one();
    }
    /// Blocks until a frame arrives; `None` once closed.
    pub(super) fn is_closed(&self) -> bool {
        self.slot.lock().unwrap().1
    }
    pub(super) fn take(&self) -> Option<CapturedFrame> {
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
    pub fn new(commands: UnboundedSender<NetCommand>, frames: FrameSink, video: VideoIo, audio: AudioIo) -> Self {
        let VideoIo { outgoing, incoming, keyframe_requests, camera_outgoing, camera_keyframe_requests, camera_incoming } =
            video;
        let pending: Arc<Mutex<Vec<NetEvent>>> = Arc::default();
        let (voice, audio_error) = VoiceIo::new(commands.clone(), audio.outgoing, audio.incoming);
        if let Some(e) = audio_error {
            pending.lock().unwrap().push(NetEvent::Error(e));
        }
        let presenter = Arc::new(Presenter::default());
        {
            let (p, audio) = (presenter.clone(), voice.shared());
            let spawned = std::thread::Builder::new()
                .name("lumora-present".into())
                .spawn(move || present_loop(p, audio, frames));
            if let Err(e) = spawned {
                tracing::error!("present thread: {e}");
            }
        }
        let watch = Arc::new(WatchShared::default());
        let (shared, p) = (watch.clone(), presenter.clone());
        let spawned = std::thread::Builder::new()
            .name("lumora-decode".into())
            .spawn(move || decode_loop(incoming, shared, p));
        if let Err(e) = spawned {
            tracing::error!("decode thread: {e}");
        }
        let (commands_for_camera, pending_for_camera) = (commands.clone(), pending.clone());
        let input = InputControl::new(commands.clone(), pending.clone());
        Self {
            commands,
            outgoing,
            keyframe_requests: Arc::new(Mutex::new(keyframe_requests)),
            stream: None,
            watch,
            watching: None,
            pending,
            voice,
            presenter,
            camera: CameraIo::new(
                commands_for_camera,
                camera_outgoing,
                camera_keyframe_requests,
                camera_incoming,
                pending_for_camera,
            ),
            remote_allowed: false,
            pointer_allowed: true,
            input,
        }
    }

    // --- full control (mouse + keyboard) ---------------------------------------------
    /// Hands the net layer's input channels to the media layer (call once, after `new`).
    pub fn attach_input(&mut self, io: lumora_net::InputIo) {
        self.input.attach(io);
    }
    /// Streamer: the viewers that currently hold a full-control grant. While non-empty the
    /// physical Esc held for 5 s (panic) is watched; an empty list releases everything still held.
    pub fn set_full_control(&mut self, peers: &[PeerId]) {
        self.input.set_granted(peers);
    }
    /// Streamer: block every keyboard event of controllers (mouse still works).
    #[allow(dead_code)]
    pub fn set_input_keyboard_blocked(&mut self, blocked: bool) {
        self.input.set_keyboard_blocked(blocked);
    }
    /// Viewer: one input event for the streamer we control (`try_send`, never blocks).
    pub fn send_input(&self, event: lumora_proto::InputEvent) {
        self.input.send(event);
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
            // Restamp on the shared media clock so video pts and stream-audio
            // pts are comparable on the viewer (A/V sync).
            move |mut frame: CapturedFrame| {
                frame.timestamp_us = media_clock_us();
                mailbox.put(frame)
            }
        };
        let on_closed = {
            let (closed, commands, pending, mailbox) =
                (closed.clone(), self.commands.clone(), self.pending.clone(), mailbox.clone());
            let stop_input = self.input.stream_stopper();
            move || {
                mailbox.close();
                // The window is gone: no more injection, held keys released, grants dropped.
                stop_input();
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

        let loopback = if settings.audio {
            match self.voice.start_stream_audio(source.target) {
                Ok(l) => Some(l),
                Err(e) => {
                    tracing::warn!("stream audio unavailable: {e}");
                    self.pending.lock().unwrap().push(NetEvent::Error(format!("Yayın sesi alınamadı: {e}")));
                    None
                }
            }
        } else {
            None
        };
        let has_audio = loopback.is_some();
        let meta = StreamMeta {
            title: source.title.clone(),
            width: w,
            height: h,
            fps,
            has_audio,
            remote_control: self.remote_allowed,
            pointer_allowed: self.pointer_allowed,
        };
        let _ = self.commands.send(NetCommand::StartStream { info: meta.clone() });
        self.input.set_stream(Some(source.target), true);
        self.stream = Some(Stream {
            capture: Some(capture),
            mailbox,
            encoder: Some(encoder),
            counters,
            closed,
            loopback,
            meta,
            target: source.target,
        });
        Ok(())
    }

    pub fn stop_stream(&mut self) {
        self.input.set_stream(None, false);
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
        self.presenter.clear();
        self.voice.set_watching(Some(peer.clone()));
        let _ = self.commands.send(NetCommand::Watch { peer: peer.clone() });
        self.watching = Some(peer);
    }

    pub fn stop_watching(&mut self) {
        if let Some(peer) = self.watching.take() {
            *self.watch.peer.lock().unwrap() = None;
            self.watch.generation.fetch_add(1, Ordering::Relaxed);
            self.presenter.clear();
            self.voice.set_watching(None);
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

    // --- voice / stream audio ---------------------------------------------------
    /// Blocking; call from `spawn_blocking`.
    pub fn audio_devices() -> AudioDevices {
        let d = lumora_audio::list_devices();
        AudioDevices {
            inputs: d.inputs,
            outputs: d.outputs,
            default_input: d.default_input,
            default_output: d.default_output,
        }
    }
    pub fn set_audio_settings(&mut self, s: AudioSettings) {
        self.voice.set_settings(s);
    }
    /// Also sends `NetCommand::SetVoiceState`.
    pub fn set_muted(&mut self, muted: bool) {
        self.voice.set_muted(muted);
    }
    /// Deafen implies muted; also sends `NetCommand::SetVoiceState`.
    pub fn set_deafened(&mut self, deafened: bool) {
        self.voice.set_deafened(deafened);
    }
    pub fn set_peer_volume(&mut self, peer: &PeerId, volume: f32) {
        self.voice.set_peer_volume(peer, volume);
    }
    pub fn set_stream_volume(&mut self, volume: f32) {
        self.voice.set_stream_volume(volume);
    }
    /// Peers speaking right now + whether I am.
    pub fn speaking(&self) -> (Vec<PeerId>, bool) {
        self.voice.speaking()
    }
    pub fn mic_level(&self) -> f32 {
        self.voice.mic_level()
    }

    // --- camera ---------------------------------------------------------------------
    /// Blocking; call from `spawn_blocking`.
    pub fn cameras() -> Vec<super::CameraDevice> {
        CameraIo::devices()
    }
    /// Starts capture + encode and sends `NetCommand::StartCamera`.
    pub fn start_camera(&mut self, device: Option<String>) -> Result<(), String> {
        self.camera.start(device)
    }
    pub fn stop_camera(&mut self) {
        self.camera.stop();
    }
    /// Self-preview sink (mirrored by the UI) while the camera is on.
    pub fn local_camera(&self) -> Option<FrameSink> {
        self.camera.local_preview()
    }
    pub fn watch_camera(&mut self, peer: PeerId) -> FrameSink {
        self.camera.watch(peer)
    }
    pub fn stop_watching_camera(&mut self, peer: &PeerId) {
        self.camera.unwatch(peer);
    }

    // --- remote control -------------------------------------------------------------
    /// Streamer: allow viewers to control playback (re-announces the stream meta).
    pub fn set_remote_control(&mut self, allowed: bool) {
        self.remote_allowed = allowed;
        if let Some(s) = self.stream.as_mut().filter(|s| !s.closed.load(Ordering::Relaxed)) {
            s.meta.remote_control = allowed;
            let _ = self.commands.send(NetCommand::StartStream { info: s.meta.clone() });
        }
    }
    /// Streamer: allow / forbid laser pointers on our stream (re-announces the stream meta).
    pub fn set_pointer_allowed(&mut self, allowed: bool) {
        self.pointer_allowed = allowed;
        if let Some(s) = self.stream.as_mut().filter(|s| !s.closed.load(Ordering::Relaxed)) {
            s.meta.pointer_allowed = allowed;
            let _ = self.commands.send(NetCommand::StartStream { info: s.meta.clone() });
        }
    }
    /// Streamer: a viewer asked for a media key. The caller (room UI) already checked
    /// that the sender may control us (everyone allowed, or individually granted).
    pub fn execute_remote(&mut self, action: lumora_proto::RemoteAction) {
        let Some(s) = self.stream.as_ref().filter(|s| !s.closed.load(Ordering::Relaxed)) else { return };
        super::remote::execute(action, Some(s.target));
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

fn decode_loop(mut incoming: Receiver<(PeerId, EncodedPacket)>, shared: Arc<WatchShared>, presenter: Arc<Presenter>) {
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
                    presenter.push(Arc::new(f));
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

/// Decoded frames waiting for their presentation time (A/V sync).
#[derive(Default)]
struct Presenter {
    queue: Mutex<VecDeque<Arc<VideoFrame>>>,
    cv: Condvar,
}

/// More queued frames than this means we are far behind: drop the oldest.
const PRESENT_QUEUE_MAX: usize = 24;
/// Video ahead of audio by more than this is treated as a clock jump, not waited for.
const MAX_SYNC_WAIT_US: u64 = 1_000_000;

impl Presenter {
    fn push(&self, frame: Arc<VideoFrame>) {
        let mut q = self.queue.lock().unwrap();
        q.push_back(frame);
        while q.len() > PRESENT_QUEUE_MAX {
            q.pop_front();
        }
        self.cv.notify_one();
    }

    fn clear(&self) {
        self.queue.lock().unwrap().clear();
    }
}

/// Shows each frame when the watched stream's audio reaches its pts; without
/// stream audio, frames are shown as soon as they are decoded.
fn present_loop(p: Arc<Presenter>, audio: Arc<voice_io::Shared>, sink: FrameSink) {
    let mut q = p.queue.lock().unwrap();
    loop {
        let Some(front) = q.front() else {
            q = p.cv.wait(q).unwrap();
            continue;
        };
        let wait_us = match audio.stream_audio_now() {
            Some(now) if front.pts_us > now && front.pts_us - now < MAX_SYNC_WAIT_US => front.pts_us - now,
            _ => 0,
        };
        if wait_us > 1_000 {
            q = p.cv.wait_timeout(q, Duration::from_micros(wait_us.min(20_000))).unwrap().0;
            continue;
        }
        let frame = q.pop_front().expect("front exists");
        drop(q);
        sink.push(frame);
        q = p.queue.lock().unwrap();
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
        let mut media_a = Media::new(a.commands.clone(), sink_a, a.video, a.audio);
        let mut media_b = Media::new(b.commands.clone(), sink_b.clone(), b.video, b.audio);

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
        let mut media_a = Media::new(a.commands.clone(), FrameSink::new(), a.video, a.audio);
        let mut media_b = Media::new(b.commands.clone(), sink_b.clone(), b.video, b.audio);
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
        media_b.watch(info.peer);
        std::thread::sleep(Duration::from_secs(4));

        let audio = media_b.voice.shared();
        let mut offsets = Vec::new();
        let mut playing = 0;
        let start = sink_b.pushed_count();
        for _ in 0..150 {
            std::thread::sleep(Duration::from_millis(20));
            if let (Some(now), Some((_, f))) = (audio.stream_audio_now(), sink_b.latest()) {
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

        let mut media_a = Media::new(a.commands.clone(), FrameSink::new(), a.video, a.audio);
        let mut media_b = Media::new(b.commands.clone(), FrameSink::new(), b.video, b.audio);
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
}
