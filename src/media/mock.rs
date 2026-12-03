//! MOCK-ONLY backend: fake capture sources, a synthetic 1080p60 NV12 feed and a
//! fake remote streamer. Replaced by `real.rs` later (same public API).

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lumora_proto::{
    CameraMeta, CaptureSource, CaptureTarget, NetCommand, NetEvent, PeerId, PeerInfo, RemoteAction, StreamInfo,
    StreamMeta, StreamSettings, Thumbnail, VideoFrame,
};
use tokio::sync::mpsc::UnboundedSender;

use super::input_inject::InputControl;
use super::{CameraDevice, AudioDevices, AudioSettings, MediaStats, StreamStats, output_size};
use crate::video::FrameSink;

const W: usize = 1920;
const H: usize = 1080;
/// Deliberately padded strides so the renderer's stride handling is exercised.
const Y_STRIDE: usize = W + 64;
const UV_STRIDE: usize = W + 64;
/// How long after joining a room the fake streamer shows up.
const FAKE_STREAM_DELAY: Duration = Duration::from_secs(3);

pub struct Media {
    commands: UnboundedSender<NetCommand>,
    frames: FrameSink,
    streaming: Option<StreamStats>,
    watching: Option<Watch>,
    // MOCK-ONLY state for the fake remote streamer.
    pending: Vec<NetEvent>,
    joined_at: Option<Instant>,
    announced: bool,
    /// Forward commands to the real network layer too (`LUMORA_MOCK_FORWARD=1`).
    /// Off by default: today's net answers every video command with an error line.
    forward: bool,
    // MOCK-ONLY voice state.
    started: Instant,
    muted: bool,
    deafened: bool,
    audio: AudioSettings,
    peer_volumes: HashMap<PeerId, f32>,
    stream_volume: f32,
    // MOCK-ONLY camera / watch-party state.
    local_cam: Option<CamGen>,
    cams: HashMap<PeerId, CamGen>,
    remote_control: bool,
    pointer_allowed: bool,
    stream_meta: Option<StreamMeta>,
    /// MOCK-ONLY: when my stream started (fake viewers react relative to it).
    stream_started: Option<Instant>,
    /// MOCK-ONLY: fake streamers answer my access requests at these times.
    access_answers: Vec<(Instant, PeerId, bool)>,
    /// MOCK-ONLY: how many fake viewer events were sent for the current stream.
    requests_sent: u8,
    /// How many fake peers have a camera (`LUMORA_MOCK_CAMS`, default 1; 3 adds a third peer).
    cam_peers: usize,
    polls: u32,
    /// Full control (the injector is a no-op off Windows; MOCK answers requests itself).
    input: InputControl,
    input_pending: Arc<Mutex<Vec<NetEvent>>>,
    /// MOCK-ONLY: fake streamers answer my full-control requests at these times.
    fc_answers: Vec<(Instant, PeerId, bool)>,
}

struct Watch {
    peer: PeerId,
    stop: Arc<AtomicBool>,
    fps: Arc<AtomicU32>,
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Media {
    pub fn new(commands: UnboundedSender<NetCommand>, frames: FrameSink, _video: lumora_net::VideoIo, _audio: lumora_net::AudioIo) -> Self {
        let input_pending: Arc<Mutex<Vec<NetEvent>>> = Arc::default();
        Self {
            input: InputControl::new(commands.clone(), input_pending.clone()),
            input_pending,
            fc_answers: Vec::new(),
            commands,
            frames,
            streaming: None,
            watching: None,
            pending: Vec::new(),
            joined_at: None,
            announced: false,
            forward: std::env::var_os("LUMORA_MOCK_FORWARD").is_some(),
            started: Instant::now(),
            muted: false,
            deafened: false,
            audio: AudioSettings::default(),
            peer_volumes: HashMap::new(),
            stream_volume: 1.0,
            local_cam: None,
            cams: HashMap::new(),
            remote_control: false,
            pointer_allowed: true,
            stream_meta: None,
            stream_started: None,
            access_answers: Vec::new(),
            requests_sent: 0,
            cam_peers: std::env::var("LUMORA_MOCK_CAMS").ok().and_then(|v| v.parse().ok()).unwrap_or(1),
            polls: 0,
        }
    }

    // --- full control (mouse + keyboard) ---------------------------------------------
    pub fn attach_input(&mut self, io: lumora_net::InputIo) {
        self.input.attach(io);
    }
    pub fn set_full_control(&mut self, peers: &[PeerId]) {
        self.input.set_granted(peers);
    }
    #[allow(dead_code)]
    pub fn set_input_keyboard_blocked(&mut self, blocked: bool) {
        self.input.set_keyboard_blocked(blocked);
    }
    pub fn send_input(&self, event: lumora_proto::InputEvent) {
        self.input.send(event);
    }

    // --- camera -----------------------------------------------------------------
    /// Blocking; call from `spawn_blocking`.
    pub fn cameras() -> Vec<CameraDevice> {
        std::thread::sleep(Duration::from_millis(200));
        vec![
            CameraDevice { id: "cam0".into(), name: "Tümleşik Kamera".into() },
            CameraDevice { id: "cam1".into(), name: "USB Web Kamerası (1080p)".into() },
        ]
    }

    pub fn start_camera(&mut self, device: Option<String>) -> Result<(), String> {
        let hue = device.as_deref().map_or(210.0, |d| d.bytes().map(f32::from).sum::<f32>() * 7.0 % 360.0);
        self.local_cam = Some(CamGen::start(hue));
        self.send(NetCommand::StartCamera { meta: CameraMeta { width: CW as u32, height: CH as u32, fps: 30 } });
        Ok(())
    }

    pub fn stop_camera(&mut self) {
        if self.local_cam.take().is_some() {
            self.send(NetCommand::StopCamera);
        }
    }

    /// Self-preview sink (mirrored by the UI) while the camera is on.
    pub fn local_camera(&self) -> Option<FrameSink> {
        self.local_cam.as_ref().map(|c| c.sink.clone())
    }

    pub fn watch_camera(&mut self, peer: PeerId) -> FrameSink {
        self.send(NetCommand::WatchCamera { peer: peer.clone() });
        let hue = peer_hue(&peer);
        self.cams.entry(peer).or_insert_with(|| CamGen::start(hue)).sink.clone()
    }

    pub fn stop_watching_camera(&mut self, peer: &PeerId) {
        if self.cams.remove(peer).is_some() {
            self.send(NetCommand::StopWatchingCamera { peer: peer.clone() });
        }
    }

    /// Streamer: allow viewers to control playback (re-announces the stream meta).
    /// MOCK: the real backend presses a media key here.
    pub fn execute_remote(&mut self, _action: RemoteAction) {}

    /// Streamer: allow / forbid laser pointers on my stream (re-announces the meta).
    pub fn set_pointer_allowed(&mut self, allowed: bool) {
        self.pointer_allowed = allowed;
        if let Some(meta) = &mut self.stream_meta {
            meta.pointer_allowed = allowed;
            let info = meta.clone();
            self.send(NetCommand::StartStream { info });
        }
    }

    /// MOCK-ONLY: stands in for the net layer's remote-access commands.
    /// A viewer request is granted by the fake streamer after ~3 s.
    pub fn mock_access_command(&mut self, cmd: &NetCommand) {
        match cmd {
            NetCommand::RequestFullControl { target } => {
                let grant = std::env::var_os("LUMORA_MOCK_DENY").is_none();
                self.fc_answers.push((Instant::now() + Duration::from_secs(2), target.clone(), grant));
            }
            NetCommand::StartControlling { target } => {
                self.pending.push(NetEvent::ControlState { peer: target.clone(), connected: true });
            }
            NetCommand::StopControlling => {
                self.pending.push(NetEvent::ControlState { peer: fake_peer(), connected: false });
            }
            _ => {}
        }
        if let NetCommand::RequestRemoteControl { target } = cmd {
            let grant = std::env::var_os("LUMORA_MOCK_DENY").is_none();
            let delay = std::env::var("LUMORA_MOCK_ANSWER_DELAY").ok().and_then(|v| v.parse().ok()).unwrap_or(3);
            self.access_answers.push((Instant::now() + Duration::from_secs(delay), target.clone(), grant));
        }
    }

    pub fn set_remote_control(&mut self, allowed: bool) {
        self.remote_control = allowed;
        if let Some(meta) = &mut self.stream_meta {
            meta.remote_control = allowed;
            let info = meta.clone();
            self.send(NetCommand::StartStream { info });
        }
    }

    /// Blocking; call from `spawn_blocking`.
    pub fn audio_devices() -> AudioDevices {
        std::thread::sleep(Duration::from_millis(300)); // pretend enumeration takes time
        AudioDevices {
            inputs: vec!["Mikrofon (Realtek High Definition Audio)".into(), "Kulaklık Mikrofonu (USB)".into()],
            outputs: vec!["Hoparlör (Realtek High Definition Audio)".into(), "Kulaklık (USB)".into()],
            default_input: Some("Mikrofon (Realtek High Definition Audio)".into()),
            default_output: Some("Hoparlör (Realtek High Definition Audio)".into()),
        }
    }

    pub fn set_audio_settings(&mut self, s: AudioSettings) {
        self.audio = s;
    }

    pub fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
        self.send_voice_state();
    }

    /// Deafening implies muting; undeafening leaves the mute state alone.
    pub fn set_deafened(&mut self, deafened: bool) {
        self.deafened = deafened;
        if deafened {
            self.muted = true;
        }
        self.send_voice_state();
    }

    pub fn set_peer_volume(&mut self, peer: &PeerId, volume: f32) {
        self.peer_volumes.insert(peer.clone(), volume.clamp(0.0, 2.0));
    }

    pub fn set_stream_volume(&mut self, volume: f32) {
        self.stream_volume = volume.clamp(0.0, 2.0);
    }

    /// MOCK-ONLY: the fake streamer talks for ~2.4 s out of every 4 s; I "speak"
    /// whenever the fake mic is above the threshold (and not muted).
    pub fn speaking(&self) -> (Vec<PeerId>, bool) {
        let t = self.started.elapsed().as_secs_f32();
        let peers = if t % 4.0 < 2.4 && self.announced { vec![fake_peer()] } else { Vec::new() };
        (peers, !self.muted && self.mic_level() > self.audio.vad_threshold)
    }

    /// MOCK-ONLY: wobbling fake level.
    pub fn mic_level(&self) -> f32 {
        let t = self.started.elapsed().as_secs_f32();
        let v = 0.5 + 0.28 * (t * 2.3).sin() + 0.17 * (t * 7.1).sin() + 0.1 * (t * 13.7).sin();
        v.clamp(0.0, 1.0)
    }

    fn send_voice_state(&self) {
        self.send(NetCommand::SetVoiceState { muted: self.muted, deafened: self.deafened });
    }

    /// Blocking; call from `spawn_blocking`. Includes thumbnails.
    pub fn list_sources() -> Vec<CaptureSource> {
        std::thread::sleep(Duration::from_millis(600)); // pretend enumeration takes time
        let mut out = Vec::new();
        for (i, (w, h)) in [(2560u32, 1440u32), (1920, 1080)].into_iter().enumerate() {
            out.push(CaptureSource {
                target: CaptureTarget::Monitor(i as u64 + 1),
                title: format!("Ekran {}", i + 1),
                app_name: String::new(),
                width: w,
                height: h,
                is_primary: i == 0,
                thumbnail: Some(gradient_thumbnail(i as u32 * 3, false)),
            });
        }
        let windows = [
            ("Netflix - Google Chrome", "chrome.exe"),
            ("Lumora - Visual Studio Code", "Code.exe"),
            ("Spotify Premium", "Spotify.exe"),
            ("movie_night_2160p.mkv - VLC media player", "vlc.exe"),
            ("#genel | Discord", "Discord.exe"),
        ];
        for (i, (title, app)) in windows.into_iter().enumerate() {
            out.push(CaptureSource {
                target: CaptureTarget::Window(100 + i as u64),
                title: title.into(),
                app_name: app.into(),
                width: 1600,
                height: 900,
                is_primary: false,
                thumbnail: Some(gradient_thumbnail(i as u32 * 2 + 1, true)),
            });
        }
        out
    }

    pub fn start_stream(&mut self, source: &CaptureSource, settings: StreamSettings) -> Result<(), String> {
        if self.streaming.is_some() {
            self.stop_stream();
        }
        let (w, h) = output_size(source.width, source.height, settings.max_height);
        if w == 0 {
            return Err("Geçersiz kaynak".into());
        }
        let meta = StreamMeta {
            title: source.title.clone(),
            width: w,
            height: h,
            fps: settings.fps,
            has_audio: settings.audio,
            remote_control: self.remote_control,
            pointer_allowed: self.pointer_allowed,
        };
        self.stream_meta = Some(meta.clone());
        self.input.set_stream(Some(CaptureTarget::Monitor(0)), true);
        self.stream_started = Some(Instant::now());
        self.requests_sent = 0;
        self.send(NetCommand::StartStream { info: meta });
        self.streaming = Some(StreamStats {
            backend: "mock".into(),
            width: w,
            height: h,
            fps: settings.fps as f32,
            bitrate_kbps: (w * h / 1000) * settings.fps / 12,
            latency_ms: None,
        });
        self.pending.push(NetEvent::ViewerCount(0));
        Ok(())
    }

    pub fn stop_stream(&mut self) {
        if self.streaming.take().is_some() {
            self.stream_meta = None;
            self.input.set_stream(None, false);
            self.stream_started = None;
            self.send(NetCommand::StopStream);
        }
    }

    /// Starts receiving `peer`; stops watching any other peer first.
    pub fn watch(&mut self, peer: PeerId) {
        if self.watching.is_some() {
            self.stop_watching();
        }
        self.send(NetCommand::Watch { peer: peer.clone() });
        self.frames.clear();
        let stop = Arc::new(AtomicBool::new(false));
        let fps = Arc::new(AtomicU32::new(0));
        let (sink, s, f) = (self.frames.clone(), stop.clone(), fps.clone());
        let spawned = std::thread::Builder::new().name("lumora-mock-video".into()).spawn(move || generate(sink, s, f));
        if spawned.is_ok() {
            self.watching = Some(Watch { peer: peer.clone(), stop, fps });
            self.pending.push(NetEvent::Watching { peer });
        }
    }

    pub fn stop_watching(&mut self) {
        if let Some(w) = self.watching.take() {
            self.send(NetCommand::StopWatching { peer: w.peer.clone() });
            self.pending.push(NetEvent::StoppedWatching { peer: w.peer.clone(), reason: None });
            drop(w); // signals the generator thread
            self.frames.clear();
        }
    }

    /// Cheap; polled ~1x/s by the UI.
    pub fn stats(&self) -> MediaStats {
        MediaStats {
            streaming: self.streaming.clone(),
            watching: self.watching.as_ref().map(|w| StreamStats {
                backend: "mock (test pattern)".into(),
                width: W as u32,
                height: H as u32,
                fps: w.fps.load(Ordering::Relaxed) as f32,
                bitrate_kbps: 8000,
                latency_ms: Some(0),
            }),
        }
    }

    /// MOCK-ONLY. Events the network layer would have produced: answers to our
    /// own watch/stop calls plus a fake streamer ("Deniz") appearing ~3 s after
    /// the room was joined. The UI polls this from one timer in `app/debug.rs`.
    pub fn poll_events(&mut self, in_room: bool) -> Vec<NetEvent> {
        if !in_room {
            self.joined_at = None;
            self.announced = false;
        } else if self.joined_at.is_none() {
            self.joined_at = Some(Instant::now());
        }
        if let Some(t) = self.joined_at
            && !self.announced
            && std::env::var_os("LUMORA_MOCK_ALONE").is_none()
            && t.elapsed() >= FAKE_STREAM_DELAY
        {
            self.announced = true;
            let peer = fake_peer();
            self.pending.push(NetEvent::PeerJoined(PeerInfo { id: peer.clone(), name: "Deniz".into() }));
            self.pending.push(NetEvent::VoiceState { peer: peer.clone(), muted: false, deafened: false });
            let elif = PeerId("mock-elif".into());
            self.pending.push(NetEvent::PeerJoined(PeerInfo { id: elif.clone(), name: "Elif".into() }));
            self.pending.push(NetEvent::VoiceState { peer: elif, muted: true, deafened: false });
            let meta = StreamMeta { title: "Test yayını".into(), width: W as u32, height: H as u32, fps: 60, has_audio: true, remote_control: std::env::var_os("LUMORA_MOCK_REMOTE").is_some(), pointer_allowed: true };
            self.pending.push(NetEvent::StreamAvailable(StreamInfo { peer: peer.clone(), meta }));
            // Fake cameras (`LUMORA_MOCK_CAMS`, default: only Deniz).
            let mut cam_owners = if self.cam_peers >= 1 { vec![peer] } else { Vec::new() };
            if self.cam_peers >= 2 {
                cam_owners.push(PeerId("mock-elif".into()));
            }
            if self.cam_peers >= 3 {
                let mert = PeerId("mock-mert".into());
                self.pending.push(NetEvent::PeerJoined(PeerInfo { id: mert.clone(), name: "Mert".into() }));
                self.pending.push(NetEvent::VoiceState { peer: mert.clone(), muted: false, deafened: false });
                cam_owners.push(mert);
            }
            for owner in cam_owners {
                let meta = CameraMeta { width: CW as u32, height: CH as u32, fps: 30 };
                self.pending.push(NetEvent::CameraAvailable { peer: owner, meta });
            }
        }
        if self.announced {
            self.fake_party_events();
        }
        let now = Instant::now();
        let mut due = Vec::new();
        self.fc_answers.retain(|(at, peer, grant)| {
            if *at <= now {
                due.push((peer.clone(), *grant));
                false
            } else {
                true
            }
        });
        for (from, granted) in due {
            self.pending.push(NetEvent::FullControlAccess { from, granted });
        }
        let mut out = std::mem::take(&mut self.pending);
        out.append(&mut self.input_pending.lock().unwrap());
        out
    }

    /// MOCK-ONLY: periodic incoming watch-party events (called once per poll, ~2/s).
    fn fake_party_events(&mut self) {
        const EMOJIS: [&str; 8] = ["😂", "😮", "😍", "👏", "🔥", "😢", "💀", "🍿"];
        self.polls += 1;
        let (deniz, elif) = (fake_peer(), PeerId("mock-elif".into()));
        if self.polls.is_multiple_of(3) {
            let from = if self.polls.is_multiple_of(2) { deniz.clone() } else { elif.clone() };
            let emoji = EMOJIS[(self.polls as usize / 3) % EMOJIS.len()].to_string();
            self.pending.push(NetEvent::Reaction { from, emoji });
        }
        if self.polls % 4 == 1 && self.watching.is_some() {
            let (x, y) = (0.25 + 0.5 * ((self.polls % 7) as f32 / 7.0), 0.3 + 0.4 * ((self.polls % 5) as f32 / 5.0));
            self.pending.push(NetEvent::Pointer { from: elif.clone(), stream_of: deniz.clone(), x, y });
        }
        if self.polls % 10 == 5 && self.streaming.is_some() {
            self.pending.push(NetEvent::RemoteControlRequested { from: deniz.clone(), action: RemoteAction::PlayPause });
        }
        // Fake viewers of my stream: two ask for remote control, one after the other.
        if let Some(t) = self.stream_started {
            let age = t.elapsed();
            if age >= Duration::from_secs(1) && self.requests_sent == 0 {
                self.pending.push(NetEvent::ViewerCount(2));
                self.requests_sent = 1;
            }
            if std::env::var_os("LUMORA_MOCK_NO_REQUEST").is_none() {
                if age >= Duration::from_secs(2) && self.requests_sent == 1 {
                    self.pending.push(NetEvent::RemoteControlAccessRequested { from: deniz });
                    self.requests_sent = 2;
                }
                if age >= Duration::from_secs(3) && self.requests_sent == 2 {
                    self.pending.push(NetEvent::RemoteControlAccessRequested { from: elif });
                    self.requests_sent = 3;
                }
                if age >= Duration::from_secs(5) && self.requests_sent == 3 {
                    self.pending.push(NetEvent::FullControlRequested { from: fake_peer() });
                    self.requests_sent = 4;
                }
            }
        }
        // Answers of fake streamers to my own requests.
        let now = Instant::now();
        let mut due = Vec::new();
        self.access_answers.retain(|(at, peer, grant)| {
            if *at <= now {
                due.push((peer.clone(), *grant));
                false
            } else {
                true
            }
        });
        for (from, granted) in due {
            self.pending.push(NetEvent::RemoteControlAccess { from, granted });
        }
    }

    fn send(&self, cmd: NetCommand) {
        if self.forward {
            let _ = self.commands.send(cmd);
        }
    }
}

impl Drop for Media {
    fn drop(&mut self) {
        self.stop_watching();
    }
}

/// MOCK-ONLY id of the fake remote streamer.
pub fn fake_peer() -> PeerId {
    PeerId("mock-deniz".into())
}

// ---------------------------------------------------------------------------
// Synthetic content
// ---------------------------------------------------------------------------

/// BT.709 limited-range RGB (0..255) -> (Y, Cb, Cr).
fn rgb_to_yuv(r: u8, g: u8, b: u8) -> (u8, u8, u8) {
    let (r, g, b) = (r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0);
    let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    let cb = (b - y) / 1.8556;
    let cr = (r - y) / 1.5748;
    let q = |v: f32| v.round().clamp(0.0, 255.0) as u8;
    (q(16.0 + 219.0 * y), q(128.0 + 224.0 * cb), q(128.0 + 224.0 * cr))
}

const BARS: [(u8, u8, u8); 8] = [
    (255, 255, 255),
    (255, 255, 0),
    (0, 255, 255),
    (0, 255, 0),
    (255, 0, 255),
    (255, 0, 0),
    (0, 0, 255),
    (0, 0, 0),
];
const BAR_ROWS: usize = 648;
const RAMP_ROWS: usize = 756;
const BIT: usize = 56;

/// Static part of the test pattern: color bars, gray ramp, black footer.
fn base_planes() -> (Vec<u8>, Vec<u8>) {
    let mut y = vec![16u8; Y_STRIDE * H];
    let mut uv = vec![128u8; UV_STRIDE * (H / 2)];
    for row in 0..H {
        for x in 0..W {
            y[row * Y_STRIDE + x] = if row < BAR_ROWS {
                rgb_to_yuv(BARS[x * 8 / W].0, BARS[x * 8 / W].1, BARS[x * 8 / W].2).0
            } else if row < RAMP_ROWS {
                (16 + x * 219 / (W - 1)) as u8
            } else {
                16
            };
        }
    }
    for row in 0..BAR_ROWS / 2 {
        for cx in 0..W / 2 {
            let (r, g, b) = BARS[cx * 2 * 8 / W];
            let (_, cb, cr) = rgb_to_yuv(r, g, b);
            uv[row * UV_STRIDE + cx * 2] = cb;
            uv[row * UV_STRIDE + cx * 2 + 1] = cr;
        }
    }
    (y, uv)
}

/// Draws the per-frame parts: a sliding white bar and the frame counter as 16 binary cells.
fn draw_dynamic(y: &mut [u8], n: u64) {
    let x0 = (n as usize * 16) % W;
    for row in 780..900 {
        for dx in 0..64 {
            y[row * Y_STRIDE + (x0 + dx) % W] = 235;
        }
    }
    for bit in 0..16 {
        let v = if (n >> (15 - bit)) & 1 == 1 { 235 } else { 16 };
        let x0 = 40 + bit * (BIT + 8);
        for row in 960..960 + BIT {
            // Light frame around each cell so "0" cells stay visible.
            for x in x0..x0 + BIT {
                let edge = !(962..960 + BIT - 2).contains(&row) || !(x0 + 2..x0 + BIT - 2).contains(&x);
                y[row * Y_STRIDE + x] = if edge { 120 } else { v };
            }
        }
    }
}

/// 60 fps frame producer with drift-free pacing.
fn generate(sink: FrameSink, stop: Arc<AtomicBool>, fps_out: Arc<AtomicU32>) {
    let (base_y, base_uv) = base_planes();
    let period = Duration::from_nanos(1_000_000_000 / 60);
    let start = Instant::now();
    let mut n: u64 = 0;
    let (mut window_start, mut window_frames) = (Instant::now(), 0u32);
    while !stop.load(Ordering::Relaxed) {
        let deadline = start + period * n as u32;
        loop {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let left = deadline - now;
            if left > Duration::from_micros(2500) {
                std::thread::sleep(left - Duration::from_micros(2000));
            } else {
                std::thread::yield_now();
            }
        }
        let mut y = base_y.clone();
        draw_dynamic(&mut y, n);
        sink.push(Arc::new(VideoFrame {
            width: W as u32,
            height: H as u32,
            y,
            y_stride: Y_STRIDE as u32,
            uv: base_uv.clone(),
            uv_stride: UV_STRIDE as u32,
            pts_us: n * 1_000_000 / 60,
        }));
        n += 1;
        window_frames += 1;
        if window_start.elapsed() >= Duration::from_secs(1) {
            fps_out.store(window_frames, Ordering::Relaxed);
            window_frames = 0;
            window_start = Instant::now();
        }
    }
}

/// 320x180 RGBA gradient; `window` adds a fake title bar so it reads as a window.
fn gradient_thumbnail(seed: u32, window: bool) -> Thumbnail {
    let (w, h) = (320u32, 180u32);
    let hue = (seed * 53 % 360) as f32;
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let t = (x + y) as f32 / (w + h) as f32;
            let (r, g, b) = hsv(hue + t * 60.0, 0.65, 0.35 + 0.55 * (1.0 - t));
            let bar = window && y < 14;
            let (r, g, b) = if bar { (30, 30, 38) } else { (r, g, b) };
            rgba.extend_from_slice(&[r, g, b, 255]);
        }
    }
    Thumbnail { width: w, height: h, rgba }
}

fn hsv(h: f32, s: f32, v: f32) -> (u8, u8, u8) {
    let h = h.rem_euclid(360.0) / 60.0;
    let c = v * s;
    let x = c * (1.0 - (h % 2.0 - 1.0).abs());
    let (r, g, b) = match h as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = v - c;
    let q = |f: f32| ((f + m) * 255.0).round() as u8;
    (q(r), q(g), q(b))
}

// ---------------------------------------------------------------------------
// Synthetic camera
// ---------------------------------------------------------------------------

const CW: usize = 640;
const CH: usize = 360;
const CSTRIDE: usize = CW + 32;

/// Owns one fake camera generator thread; dropping it stops the thread.
struct CamGen {
    sink: FrameSink,
    stop: Arc<AtomicBool>,
}

impl CamGen {
    fn start(hue: f32) -> Self {
        let sink = FrameSink::new();
        let stop = Arc::new(AtomicBool::new(false));
        let (s, st) = (sink.clone(), stop.clone());
        let _ = std::thread::Builder::new().name("lumora-mock-cam".into()).spawn(move || camera_generate(s, st, hue));
        Self { sink, stop }
    }
}

impl Drop for CamGen {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// 0 = background, 1 = person silhouette, 2 = corner badge (makes mirroring visible).
fn camera_kind(x: usize, y: usize) -> u8 {
    let (fx, fy) = (x as f32, y as f32);
    let head = (fx - 320.0).powi(2) + (fy - 140.0).powi(2) < 62.0 * 62.0;
    let body = ((fx - 320.0) / 150.0).powi(2) + ((fy - 372.0) / 140.0).powi(2) < 1.0;
    u8::from(head || body)
}

/// (gradient pattern 640x360, UV plane, silhouette spans (row, x0, x1, kind)).
type Span = (usize, usize, usize, u8);

fn camera_base(hue: f32) -> (Vec<u8>, Vec<u8>, Vec<Span>) {
    let tau = std::f32::consts::TAU;
    let mut pat = vec![0u8; CW * CH];
    for row in 0..CH {
        for x in 0..CW {
            let phase = x as f32 / CW as f32 + row as f32 / CH as f32 * 0.5;
            pat[row * CW + x] = (60.0 + 90.0 * (0.5 + 0.5 * (phase * tau).sin())) as u8;
        }
    }
    let (r, g, b) = hsv(hue, 0.55, 0.85);
    let (_, bcb, bcr) = rgb_to_yuv(r, g, b);
    let (_, scb, scr) = rgb_to_yuv(226, 178, 150);
    let mut uv = vec![128u8; CSTRIDE * (CH / 2)];
    for cy in 0..CH / 2 {
        for cx in 0..CW / 2 {
            let (cb, cr) = if camera_kind(cx * 2, cy * 2) == 0 { (bcb, bcr) } else { (scb, scr) };
            uv[cy * CSTRIDE + cx * 2] = cb;
            uv[cy * CSTRIDE + cx * 2 + 1] = cr;
        }
    }
    let mut spans = Vec::new();
    for row in 0..CH {
        let mut x = 0;
        while x < CW {
            let k = camera_kind(x, row);
            if k == 0 {
                x += 1;
                continue;
            }
            let start = x;
            while x < CW && camera_kind(x, row) == k {
                x += 1;
            }
            spans.push((row, start, x, k));
        }
    }
    (pat, uv, spans)
}

/// 30 fps, 640x360 NV12 producer: a drifting gradient behind a silhouette.
fn camera_generate(sink: FrameSink, stop: Arc<AtomicBool>, hue: f32) {
    let (pat, uv, spans) = camera_base(hue);
    let period = Duration::from_millis(33);
    let start = Instant::now();
    let mut n: u64 = 0;
    while !stop.load(Ordering::Relaxed) {
        let deadline = start + period * n as u32;
        if let Some(left) = deadline.checked_duration_since(Instant::now()) {
            std::thread::sleep(left);
        }
        let shift = (n as usize * 4) % CW;
        let mut y = vec![0u8; CSTRIDE * CH];
        for row in 0..CH {
            let src = &pat[row * CW..(row + 1) * CW];
            let dst = &mut y[row * CSTRIDE..row * CSTRIDE + CW];
            dst[..CW - shift].copy_from_slice(&src[shift..]);
            dst[CW - shift..].copy_from_slice(&src[..shift]);
        }
        for &(row, x0, x1, kind) in &spans {
            let v = if kind == 2 { 235 } else { 190 };
            y[row * CSTRIDE + x0..row * CSTRIDE + x1].fill(v);
        }
        sink.push(Arc::new(VideoFrame {
            width: CW as u32,
            height: CH as u32,
            y,
            y_stride: CSTRIDE as u32,
            uv: uv.clone(),
            uv_stride: CSTRIDE as u32,
            pts_us: n * 1_000_000 / 30,
        }));
        n += 1;
    }
}

/// Stable hue per peer id so fake cameras look different.
fn peer_hue(id: &PeerId) -> f32 {
    id.0.bytes().fold(7u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32)) as f32 % 360.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yuv_known_values() {
        assert_eq!(rgb_to_yuv(0, 0, 0), (16, 128, 128));
        assert_eq!(rgb_to_yuv(255, 255, 255), (235, 128, 128));
        let (y, cb, cr) = rgb_to_yuv(255, 0, 0);
        assert!((y as i32 - 63).abs() <= 1 && (cb as i32 - 102).abs() <= 1 && cr == 240, "{y} {cb} {cr}");
    }

    #[test]
    fn planes_have_expected_size() {
        let (y, uv) = base_planes();
        assert_eq!(y.len(), Y_STRIDE * H);
        assert_eq!(uv.len(), UV_STRIDE * H / 2);
    }

    #[test]
    fn counter_bits_follow_frame_number() {
        let (mut y, _) = base_planes();
        draw_dynamic(&mut y, 0b1000_0000_0000_0001);
        let cell = |bit: usize| y[(960 + BIT / 2) * Y_STRIDE + 40 + bit * (BIT + 8) + BIT / 2];
        assert_eq!(cell(0), 235);
        assert_eq!(cell(1), 16);
        assert_eq!(cell(15), 235);
    }

    #[test]
    fn sources_have_thumbnails() {
        // Skip the artificial delay by building directly.
        let t = gradient_thumbnail(1, true);
        assert_eq!(t.rgba.len(), (t.width * t.height * 4) as usize);
    }
}
