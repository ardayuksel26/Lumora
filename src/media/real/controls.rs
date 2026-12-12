//! Full control, voice, camera and remote-control facade methods of `Media`.

use super::*;

impl Media {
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
    pub fn cameras() -> Vec<super::super::CameraDevice> {
        CameraIo::devices()
    }
    /// Starts capture + encode and sends `NetCommand::StartCamera`.
    pub fn start_camera(&mut self, device: Option<String>) -> Result<(), String> {
        self.camera.start(device)
    }
    pub fn stop_camera(&mut self) {
        self.camera.stop();
    }
    /// Sender's choice: do others see my camera mirrored? Applies live, no restart.
    pub fn set_camera_mirrored(&mut self, on: bool) {
        self.camera.set_mirror(on);
    }
    /// Self-preview sink while the camera is on: shows what others get (the UI mirrors it
    /// unless the sender-side mirror is on).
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
        super::super::remote::execute(action, Some(s.target));
    }

    /// Events produced by the media layer itself (errors, shared window closed).
    /// Polled by the UI on a timer.
    pub fn poll_events(&mut self, _in_room: bool) -> Vec<NetEvent> {
        std::mem::take(&mut *self.pending.lock().unwrap())
    }
}
