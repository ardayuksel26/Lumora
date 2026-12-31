//! MOCK-ONLY: the fake remote streamer and the events the network layer would have produced.

use super::*;
use super::camera::{CH, CW};

impl Media {
    /// MOCK-ONLY. Events the network layer would have produced: answers to our
    /// own watch/stop calls plus a fake streamer ("Deniz") appearing ~3 s after
    /// the room was joined. The UI polls this from one timer in `app/debug.rs`.
    pub fn poll_events(&mut self, in_room: bool) -> Vec<NetEvent> {
        if !in_room {
            self.joined_at = None;
            self.announced = false;
            self.kicked.clear();
            self.skew_sent = false;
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
            if !self.skew_sent
                && let Some(ahead_secs) = std::env::var("LUMORA_MOCK_SKEW").ok().and_then(|v| v.parse().ok())
            {
                self.skew_sent = true;
                self.pending.push(NetEvent::ClockSkew { peer: fake_peer(), ahead_secs });
            }
            self.fake_party_events();
        }
        self.poll_moderation();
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
        self.drop_kicked(&mut out);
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
        if self.polls % 4 == 1 && !self.watching.is_empty() {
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
}
