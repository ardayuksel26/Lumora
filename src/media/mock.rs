//! MOCK-ONLY backend: fake capture sources, a synthetic 1080p60 NV12 feed and a
//! fake remote streamer. Replaced by `real.rs` later (same public API).

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lumora_proto::{
    CaptureSource, CaptureTarget, NetCommand, NetEvent, PeerId, PeerInfo, StreamInfo, StreamMeta, StreamSettings,
    Thumbnail, VideoFrame,
};
use tokio::sync::mpsc::UnboundedSender;

use super::{AudioDevices, AudioSettings, MediaStats, StreamStats, output_size};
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
        Self {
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
        self.send(NetCommand::StartStream {
            info: StreamMeta { title: source.title.clone(), width: w, height: h, fps: settings.fps, has_audio: settings.audio, remote_control: false },
        });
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
    /// the room was joined. The UI polls this from one timer in `app.rs`.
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
            self.pending.push(NetEvent::StreamAvailable(StreamInfo {
                peer,
                meta: StreamMeta { title: "Test yayını".into(), width: W as u32, height: H as u32, fps: 60, has_audio: true, remote_control: true },
            }));
        }
        std::mem::take(&mut self.pending)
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
