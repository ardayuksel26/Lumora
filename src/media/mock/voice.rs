//! MOCK-ONLY: audio devices, mute / deafen, volumes and the fake speaking / mic level.

use super::*;

impl Media {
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
        let peers = if t % 4.0 < 2.4 && self.announced && !self.kicked.contains(&fake_peer()) { vec![fake_peer()] } else { Vec::new() };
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
}
