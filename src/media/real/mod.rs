//! Real media backend: capture → encode → net (streaming) and
//! net → decode → `FrameSink` (watching).
//!
//! Threads:
//! - `lumora-capture` (owned by the capture crate) hands frames to the encoder
//!   through a single-slot "latest frame wins" mailbox, so a slow encoder never
//!   builds up latency.
//! - `lumora-encode` (one per stream) encodes and pushes packets to the net.
//! - `lumora-decode` (one for the app's lifetime) drains `VideoIo::incoming` and routes each
//!   packet to the pipe of the peer it came from (packets of unwatched peers are dropped).
//! - Every watched stream has its own pipe: `lumora-decode-N` (decoder) and
//!   `lumora-present-N` (A/V sync, then `FrameSink`). Leaving a stream tears down only
//!   that pipe.

use std::collections::{HashMap, VecDeque};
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

mod controls;
mod mailbox;
mod receive;
mod streaming;

pub(super) use mailbox::Mailbox;
use receive::{Presenter, route_loop};

/// End-to-end check of the real pipeline without the UI: two ephemeral nodes
/// in one process, A shares the primary monitor, B watches and decodes.
/// Run: `cargo test -p lumora e2e -- --ignored --nocapture`
#[cfg(test)]
mod e2e;

pub struct Media {
    commands: UnboundedSender<NetCommand>,
    outgoing: Sender<Arc<EncodedPacket>>,
    /// Shared by successive streams (only one encoder thread runs at a time).
    keyframe_requests: Arc<Mutex<Receiver<()>>>,
    stream: Option<Stream>,
    /// Decode pipes of the watched streams, keyed by streamer (shared with the router thread).
    pipes: Pipes,
    /// Watched streamers in the order the watches started.
    watching: Vec<PeerId>,
    /// Events produced locally (e.g. the shared window was closed).
    pending: Arc<Mutex<Vec<NetEvent>>>,
    voice: VoiceIo,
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

/// Packets queued per watched stream between the router and its decoder (~2 s at 60 fps).
const PIPE_QUEUE: usize = 128;

/// One watched stream: decoder + presenter threads and their counters.
struct Pipe {
    /// Encoded packets for this stream's decoder thread. Dropping it ends that thread.
    packets: Sender<EncodedPacket>,
    presenter: Arc<Presenter>,
    counters: Arc<Counters>,
    /// Set by the router when it had to drop a packet (queue full): the decoder resyncs at
    /// the next keyframe.
    lost: Arc<AtomicBool>,
}

impl Drop for Pipe {
    fn drop(&mut self) {
        self.presenter.close();
    }
}

type Pipes = Arc<Mutex<HashMap<PeerId, Pipe>>>;

impl Media {
    pub fn new(commands: UnboundedSender<NetCommand>, video: VideoIo, audio: AudioIo) -> Self {
        let VideoIo { outgoing, incoming, keyframe_requests, camera_outgoing, camera_keyframe_requests, camera_incoming } =
            video;
        let pending: Arc<Mutex<Vec<NetEvent>>> = Arc::default();
        let (voice, audio_error) = VoiceIo::new(commands.clone(), audio.outgoing, audio.incoming);
        if let Some(e) = audio_error {
            pending.lock().unwrap().push(NetEvent::Error(e));
        }
        let pipes: Pipes = Arc::default();
        let routed = pipes.clone();
        let spawned = std::thread::Builder::new().name("lumora-decode".into()).spawn(move || route_loop(incoming, routed));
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
            pipes,
            watching: Vec::new(),
            pending,
            voice,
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
}

impl Drop for Media {
    fn drop(&mut self) {
        self.stop_stream();
        self.stop_all_watching();
    }
}
