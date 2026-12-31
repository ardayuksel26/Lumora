//! MOCK-ONLY: full control, camera, remote-control and pointer commands.

use super::*;
use super::camera::{CH, CW, peer_hue};

impl Media {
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
        self.local_cam = Some(CamGen::start(hue, Some(self.cam_mirror.clone())));
        self.send(NetCommand::StartCamera { meta: CameraMeta { width: CW as u32, height: CH as u32, fps: 30 } });
        Ok(())
    }

    pub fn stop_camera(&mut self) {
        if self.local_cam.take().is_some() {
            self.send(NetCommand::StopCamera);
        }
    }

    /// Sender's choice: do others see my camera mirrored? Applies live.
    pub fn set_camera_mirrored(&mut self, on: bool) {
        self.cam_mirror.store(on, Ordering::Relaxed);
    }

    /// Self-preview sink while the camera is on (the UI mirrors it unless the sender-side
    /// mirror is on).
    pub fn local_camera(&self) -> Option<FrameSink> {
        self.local_cam.as_ref().map(|c| c.sink.clone())
    }

    pub fn watch_camera(&mut self, peer: PeerId) -> FrameSink {
        self.send(NetCommand::WatchCamera { peer: peer.clone() });
        let hue = peer_hue(&peer);
        self.cams.entry(peer).or_insert_with(|| CamGen::start(hue, None)).sink.clone()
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
        self.mock_moderation_command(cmd);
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
}
