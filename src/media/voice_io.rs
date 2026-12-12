//! Real audio wiring: mic → Opus → net (voice), net → jitter buffers → mixer,
//! screen-share loopback → Opus → net (stream audio), and the audio clock the
//! video presenter uses for A/V sync.
//!
//! Threads: the audio crate's DSP thread runs `on_mic` (Opus encode + send);
//! `lumora-audio-rx` drains `AudioIo::incoming` into per-(peer, kind) jitter
//! buffers; the mixer (audio callback) pulls them through [`JitterSource`].

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lumora_audio::{AudioEngine, EngineConfig, LoopbackSession, LoopbackTarget, PlaybackSource};
use lumora_audio_codec::{AudioEncoder, JitterConsumer, JitterProducer, jitter_buffer};
use lumora_proto::{AudioKind, AudioPacket, CaptureTarget, NetCommand, PeerId, media_clock_us};
use tokio::sync::mpsc::{Receiver, Sender, UnboundedSender};

use super::AudioSettings;

/// `source_level` (−60..0 dBFS mapped to 0..1) above which a peer "speaks".
const SPEAKING_LEVEL: f32 = 0.3;
/// Jitter buffers idle this long are removed from the mixer.
const SOURCE_IDLE: Duration = Duration::from_secs(15);
const NONE: u64 = u64::MAX;

/// Playout position of one watched stream's audio, written by the mixer (one clock per
/// watched stream, so several streams can be watched with their own A/V sync).
pub struct StreamClock {
    /// Sender pts of the first sample of the last `fill` (NONE = not playing).
    pts: AtomicU64,
    /// Local media clock when that `fill` ran.
    at: AtomicU64,
}

impl StreamClock {
    fn new() -> Self {
        Self { pts: AtomicU64::new(NONE), at: AtomicU64::new(0) }
    }

    fn reset(&self) {
        self.pts.store(NONE, Ordering::Relaxed);
    }

    /// Sender-clock pts that is audible right now, if this stream's audio is playing.
    /// `engine_latency_us` is the output device latency. Video frames with
    /// `pts <= this` are due.
    fn now_us(&self, engine_latency_us: u64) -> Option<u64> {
        let pts = self.pts.load(Ordering::Relaxed);
        if pts == NONE {
            return None;
        }
        let now = media_clock_us();
        let since = now.saturating_sub(self.at.load(Ordering::Relaxed));
        if since > 200_000 {
            return None; // mixer stopped pulling (device lost?)
        }
        // `fill` runs once per device buffer; extrapolate at most one buffer's worth.
        Some((pts + since.min(50_000)).saturating_sub(engine_latency_us))
    }
}

struct Entry {
    id: u64,
    producer: JitterProducer,
    last: Instant,
}

pub struct Shared {
    engine: Mutex<Option<AudioEngine>>,
    sources: Mutex<HashMap<(PeerId, AudioKind), Entry>>,
    peer_volumes: Mutex<HashMap<PeerId, f32>>,
    stream_volume: Mutex<f32>,
    /// Peers whose stream audio is played (every watched stream).
    watching: Mutex<HashSet<PeerId>>,
    /// One playout clock per watched peer (see [`Shared::stream_clock`]).
    stream_clocks: Mutex<HashMap<PeerId, Arc<StreamClock>>>,
    /// Media clock of the last mic frame with voice activity.
    self_voice_at: AtomicU64,
    next_id: AtomicU64,
}

impl Shared {
    /// The playout clock of `peer`'s stream audio (created on first use). The video
    /// presenter of that stream keeps the handle for lock-free A/V sync.
    pub fn stream_clock(&self, peer: &PeerId) -> Arc<StreamClock> {
        self.stream_clocks.lock().unwrap().entry(peer.clone()).or_insert_with(|| Arc::new(StreamClock::new())).clone()
    }

    /// Sender-clock pts audible right now in the stream of `clock`, if its audio is playing.
    pub fn stream_audio_now(&self, clock: &StreamClock) -> Option<u64> {
        let latency = self.engine.lock().unwrap().as_ref().map_or(0, |e| e.output_latency_us());
        clock.now_us(latency)
    }
}

/// Mixer source wrapping one jitter buffer.
struct JitterSource {
    consumer: JitterConsumer,
    /// Only for a watched stream's audio: the clock of that stream.
    clock: Option<Arc<StreamClock>>,
}

impl PlaybackSource for JitterSource {
    fn fill(&mut self, out: &mut [f32]) {
        let p0 = self.consumer.playout_pts_us();
        self.consumer.fill(out);
        if let Some(c) = &self.clock {
            c.pts.store(p0.unwrap_or(NONE), Ordering::Relaxed);
            c.at.store(media_clock_us(), Ordering::Relaxed);
        }
    }
}

pub struct VoiceIo {
    shared: Arc<Shared>,
    commands: UnboundedSender<NetCommand>,
    outgoing: Sender<AudioPacket>,
    muted: bool,
    deafened: bool,
    /// Serializes engine reconfiguration (device switches can block for seconds).
    reconfig: Arc<Mutex<()>>,
}

fn engine_config(s: &AudioSettings) -> EngineConfig {
    EngineConfig {
        input_device: s.input_device.clone(),
        output_device: s.output_device.clone(),
        noise_suppression: s.noise_suppression,
        echo_cancellation: s.echo_cancellation,
        vad_threshold: s.vad_threshold,
    }
}

impl VoiceIo {
    /// Starts the audio engine (errors are returned as a user-facing message
    /// but the app keeps working without audio).
    pub fn new(
        commands: UnboundedSender<NetCommand>,
        outgoing: Sender<AudioPacket>,
        incoming: Receiver<(PeerId, AudioPacket)>,
    ) -> (Self, Option<String>) {
        let shared = Arc::new(Shared {
            engine: Mutex::new(None),
            sources: Mutex::default(),
            peer_volumes: Mutex::default(),
            stream_volume: Mutex::new(1.0),
            watching: Mutex::default(),
            stream_clocks: Mutex::default(),
            self_voice_at: AtomicU64::new(0),
            next_id: AtomicU64::new(1),
        });

        let on_mic = {
            let out = outgoing.clone();
            let shared = shared.clone();
            let mut enc = AudioEncoder::voice().ok();
            move |frame: lumora_audio::MicFrame| {
                if frame.voice_active {
                    shared.self_voice_at.store(frame.timestamp_us.max(1), Ordering::Relaxed);
                }
                if let Some(enc) = enc.as_mut() {
                    for p in enc.push(&frame.samples, frame.timestamp_us) {
                        let _ = out.try_send(p);
                    }
                }
            }
        };
        let error = match AudioEngine::start(engine_config(&AudioSettings::default()), on_mic) {
            Ok(engine) => {
                *shared.engine.lock().unwrap() = Some(engine);
                None
            }
            Err(e) => {
                tracing::error!("audio engine: {e:#}");
                Some(format!("Ses başlatılamadı: {e}"))
            }
        };

        let rx_shared = shared.clone();
        let _ = std::thread::Builder::new().name("lumora-audio-rx".into()).spawn(move || rx_loop(incoming, rx_shared));

        let io = Self { shared, commands, outgoing, muted: false, deafened: false, reconfig: Arc::default() };
        (io, error)
    }

    pub fn shared(&self) -> Arc<Shared> {
        self.shared.clone()
    }

    fn engine(&self) -> Option<AudioEngine> {
        self.shared.engine.lock().unwrap().clone()
    }

    pub fn set_settings(&mut self, s: AudioSettings) {
        let Some(engine) = self.engine() else { return };
        let lock = self.reconfig.clone();
        let cfg = engine_config(&s);
        // Opening a mic can take seconds on some drivers: never block the UI.
        let _ = std::thread::Builder::new().name("lumora-audio-cfg".into()).spawn(move || {
            let _g = lock.lock().unwrap();
            if let Err(e) = engine.reconfigure(cfg) {
                tracing::error!("audio reconfigure: {e:#}");
            }
        });
    }

    fn publish_state(&self) {
        let muted = self.muted || self.deafened;
        if let Some(e) = self.engine() {
            e.set_mic_muted(muted);
            e.set_deafened(self.deafened);
        }
        let _ = self.commands.send(NetCommand::SetVoiceState { muted, deafened: self.deafened });
    }

    pub fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
        if !muted {
            self.deafened = false;
        }
        self.publish_state();
    }

    pub fn set_deafened(&mut self, deafened: bool) {
        self.deafened = deafened;
        self.publish_state();
    }

    pub fn set_peer_volume(&mut self, peer: &PeerId, volume: f32) {
        let v = volume.clamp(0.0, 2.0);
        self.shared.peer_volumes.lock().unwrap().insert(peer.clone(), v);
        let id = self.shared.sources.lock().unwrap().get(&(peer.clone(), AudioKind::Voice)).map(|e| e.id);
        if let (Some(id), Some(e)) = (id, self.engine()) {
            e.set_source_gain(id, v);
        }
    }

    pub fn set_stream_volume(&mut self, volume: f32) {
        let v = volume.clamp(0.0, 2.0);
        *self.shared.stream_volume.lock().unwrap() = v;
        let Some(engine) = self.engine() else { return };
        for ((_, kind), e) in self.shared.sources.lock().unwrap().iter() {
            if *kind == AudioKind::Stream {
                engine.set_source_gain(e.id, v);
            }
        }
    }

    /// Starts playing `peer`'s stream audio (other watched streams keep playing).
    pub fn add_watching(&mut self, peer: &PeerId) {
        self.shared.watching.lock().unwrap().insert(peer.clone());
        self.shared.stream_clock(peer).reset();
    }

    /// Stops `peer`'s stream audio only: drops its buffer and clock right away.
    pub fn remove_watching(&mut self, peer: &PeerId) {
        self.shared.watching.lock().unwrap().remove(peer);
        self.shared.stream_clocks.lock().unwrap().remove(peer);
        let engine = self.engine();
        self.shared.sources.lock().unwrap().retain(|(p, kind), e| {
            let keep = !(*kind == AudioKind::Stream && p == peer);
            if !keep && let Some(engine) = &engine {
                engine.remove_source(e.id);
            }
            keep
        });
    }

    pub fn speaking(&self) -> (Vec<PeerId>, bool) {
        let me = !(self.muted || self.deafened) && {
            let at = self.shared.self_voice_at.load(Ordering::Relaxed);
            at != 0 && media_clock_us().saturating_sub(at) < 300_000
        };
        let Some(engine) = self.engine() else { return (Vec::new(), me) };
        let peers = self
            .shared
            .sources
            .lock()
            .unwrap()
            .iter()
            .filter(|((_, kind), e)| *kind == AudioKind::Voice && engine.source_level(e.id) > SPEAKING_LEVEL)
            .map(|((p, _), _)| p.clone())
            .collect();
        (peers, me)
    }

    pub fn mic_level(&self) -> f32 {
        self.engine().map_or(0.0, |e| e.mic_level())
    }

    /// Starts sending the audio of what we share. `None` if unavailable.
    pub fn start_stream_audio(&self, target: CaptureTarget) -> Result<LoopbackSession, String> {
        let target = match target {
            CaptureTarget::Window(hwnd) => LoopbackTarget::Window(hwnd),
            CaptureTarget::Monitor(_) => LoopbackTarget::SystemExceptSelf,
        };
        let mut enc = AudioEncoder::stream().map_err(|e| e.to_string())?;
        let out = self.outgoing.clone();
        lumora_audio::start_loopback(target, move |pcm, ts| {
            for p in enc.push(pcm, ts) {
                let _ = out.try_send(p);
            }
        })
        .map_err(|e| format!("{e:#}"))
    }
}

fn rx_loop(mut incoming: Receiver<(PeerId, AudioPacket)>, shared: Arc<Shared>) {
    let mut last_prune = Instant::now();
    while let Some((peer, pkt)) = incoming.blocking_recv() {
        let kind = pkt.kind;
        if kind == AudioKind::Stream && !shared.watching.lock().unwrap().contains(&peer) {
            continue;
        }
        let Some(engine) = shared.engine.lock().unwrap().clone() else { continue };
        let mut sources = shared.sources.lock().unwrap();
        let entry = sources.entry((peer.clone(), kind)).or_insert_with(|| {
            let (producer, consumer) = jitter_buffer(kind);
            let id = shared.next_id.fetch_add(1, Ordering::Relaxed);
            let (gain, clock) = match kind {
                AudioKind::Voice => (shared.peer_volumes.lock().unwrap().get(&peer).copied().unwrap_or(1.0), None),
                AudioKind::Stream => (*shared.stream_volume.lock().unwrap(), Some(shared.stream_clock(&peer))),
            };
            engine.add_source(id, Box::new(JitterSource { consumer, clock }));
            engine.set_source_gain(id, gain);
            Entry { id, producer, last: Instant::now() }
        });
        entry.last = Instant::now();
        entry.producer.push(pkt);

        if last_prune.elapsed() > Duration::from_secs(2) {
            last_prune = Instant::now();
            sources.retain(|_, e| {
                let keep = e.last.elapsed() < SOURCE_IDLE;
                if !keep {
                    engine.remove_source(e.id);
                }
                keep
            });
        }
    }
}
