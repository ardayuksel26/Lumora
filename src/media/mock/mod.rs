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

mod camera;
mod controls;
mod events;
mod moderation;
mod stream;
mod synth;
mod voice;

use camera::CamGen;

const W: usize = 1920;
const H: usize = 1080;
/// Deliberately padded strides so the renderer's stride handling is exercised.
const Y_STRIDE: usize = W + 64;
const UV_STRIDE: usize = W + 64;
/// How long after joining a room the fake streamer shows up.
const FAKE_STREAM_DELAY: Duration = Duration::from_secs(3);

pub struct Media {
    commands: UnboundedSender<NetCommand>,
    streaming: Option<StreamStats>,
    /// Watched streams (several at once, like the real backend).
    watching: Vec<Watch>,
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
    /// Sender-side camera mirror (shared with the fake camera thread of my own camera).
    cam_mirror: Arc<AtomicBool>,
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
    /// Room moderation: queued kicks, removed fake peers, and whether the fake clock-skew
    /// warning (`LUMORA_MOCK_SKEW=<seconds>`) was sent.
    kicks: moderation::Kicks,
    kicked: Vec<PeerId>,
    skew_sent: bool,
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
    pub fn new(commands: UnboundedSender<NetCommand>, _video: lumora_net::VideoIo, _audio: lumora_net::AudioIo) -> Self {
        let input_pending: Arc<Mutex<Vec<NetEvent>>> = Arc::default();
        Self {
            input: InputControl::new(commands.clone(), input_pending.clone()),
            input_pending,
            fc_answers: Vec::new(),
            kicks: Default::default(),
            kicked: Vec::new(),
            skew_sent: false,
            commands,
            streaming: None,
            watching: Vec::new(),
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
            cam_mirror: Arc::default(),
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

    fn send(&self, cmd: NetCommand) {
        if self.forward {
            let _ = self.commands.send(cmd);
        }
    }
}

impl Drop for Media {
    fn drop(&mut self) {
        self.stop_all_watching();
    }
}

/// MOCK-ONLY id of the fake remote streamer.
pub fn fake_peer() -> PeerId {
    PeerId("mock-deniz".into())
}
