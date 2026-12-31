//! MOCK-ONLY: room moderation with fake peers. The real network layer does not know them, so
//! kicking one is answered here; everything else goes to the network layer as usual.

use super::*;

/// Kicks of fake peers waiting for the next poll.
pub(super) type Kicks = Arc<Mutex<Vec<PeerId>>>;

fn route(cmd: NetCommand, net: &UnboundedSender<NetCommand>, kicks: &Kicks) {
    match cmd {
        NetCommand::KickPeer { peer } if peer.0.starts_with("mock-") => {
            kicks.lock().unwrap_or_else(|e| e.into_inner()).push(peer);
        }
        other => {
            let _ = net.send(other);
        }
    }
}

/// A room code that looks like a real one, different on every call.
fn fake_ticket() -> String {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz234567";
    let mut x = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(1, |d| d.as_nanos() as u64)
        | 1;
    let body: String = (0..96)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            ALPHABET[(x % 32) as usize] as char
        })
        .collect();
    format!("lumora1{body}")
}

impl Media {
    /// The command channel the UI should use in mock builds (see the module docs).
    pub fn intercept_moderation(&self) -> UnboundedSender<NetCommand> {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let (net, kicks) = (self.commands.clone(), self.kicks.clone());
        // Ends (and lets the network layer shut down) once the UI drops its sender.
        std::thread::spawn(move || {
            while let Some(cmd) = rx.blocking_recv() {
                route(cmd, &net, &kicks);
            }
        });
        tx
    }

    /// Commands the room queued itself (they bypass the channel above).
    pub(super) fn mock_moderation_command(&self, cmd: &NetCommand) {
        if matches!(cmd, NetCommand::KickPeer { .. } | NetCommand::RotateRoomCode) {
            route(cmd.clone(), &self.commands, &self.kicks);
        }
    }

    /// Turns queued kicks into the events the network layer would have produced.
    pub(super) fn poll_moderation(&mut self) {
        let due = std::mem::take(&mut *self.kicks.lock().unwrap_or_else(|e| e.into_inner()));
        for peer in due {
            if !self.announced || self.kicked.contains(&peer) {
                continue;
            }
            self.kicked.push(peer.clone());
            self.cams.remove(&peer);
            if peer == fake_peer() {
                self.pending.push(NetEvent::StreamEnded(peer.clone()));
            }
            self.pending.push(NetEvent::CameraEnded(peer.clone()));
            self.pending.push(NetEvent::RoomMoved { ticket: fake_ticket(), kicked: Some(peer) });
        }
    }

    /// Fake events of removed peers never reach the UI.
    pub(super) fn drop_kicked(&self, events: &mut Vec<NetEvent>) {
        events.retain(|e| {
            let from = match e {
                NetEvent::Reaction { from, .. }
                | NetEvent::Pointer { from, .. }
                | NetEvent::RemoteControlRequested { from, .. }
                | NetEvent::RemoteControlAccessRequested { from }
                | NetEvent::RemoteControlAccess { from, .. }
                | NetEvent::FullControlRequested { from }
                | NetEvent::FullControlAccess { from, .. } => from,
                _ => return true,
            };
            !self.kicked.contains(from)
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screens::room;

    /// Intercepted kick of a fake peer, through the mock events, into the room state.
    #[test]
    fn kicking_a_fake_peer_moves_the_room() {
        let net = lumora_net::start_ephemeral();
        let mut media = Media::new(net.commands.clone(), net.video, net.audio);
        let commands = media.intercept_moderation();
        let me = PeerInfo { id: PeerId("me".into()), name: "Ben".into() };
        let mut st = room::State::new("lumora1old".into(), true, me, vec![], Default::default());
        let apply = |st: &mut room::State, media: &mut Media| {
            for e in media.poll_events(true) {
                let _ = st.on_event(e, media);
            }
        };
        apply(&mut st, &mut media);
        media.joined_at = Some(Instant::now() - FAKE_STREAM_DELAY);
        apply(&mut st, &mut media);
        assert!(st.peers.iter().any(|p| p.id == fake_peer()));
        let count = st.peers.len();

        commands.send(NetCommand::KickPeer { peer: fake_peer() }).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while st.ticket == "lumora1old" {
            assert!(Instant::now() < deadline, "no RoomMoved");
            std::thread::sleep(Duration::from_millis(20));
            apply(&mut st, &mut media);
        }
        assert!(st.ticket.starts_with("lumora1"));
        assert_eq!(st.peers.len(), count - 1);
        assert!(!st.peers.iter().any(|p| p.id == fake_peer()));
        assert!(!media.speaking().0.contains(&fake_peer()));

        let _ = st.on_event(NetEvent::ClockSkew { peer: fake_peer(), ahead_secs: -400 }, &mut media);
        assert_eq!(st.clock_skew, Some((fake_peer(), -400)));
    }
}
