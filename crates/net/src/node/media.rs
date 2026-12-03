//! Screen share and camera bookkeeping of the room node.

use super::*;

use crate::wire;
use lumora_proto::{NetEvent, PeerId, StreamInfo, StreamMeta};
use lumora_proto::CameraMeta;

impl Node {
    pub(super) async fn start_stream(&mut self, info: StreamMeta) {
        if self.room.is_none() {
            self.err("Bir odada değilsiniz");
            return;
        }
        self.local_stream = Some(info.clone());
        // A new stream never inherits full-control grants of an earlier one.
        self.fc_granted.clear();
        self.sync_allowed();
        self.hub.start_stream();
        self.media_seq += 1;
        self.broadcast(wire::Msg::StreamStart { meta: (&info).into(), seq: self.media_seq })
            .await;
    }

    pub(super) async fn stop_stream(&mut self) {
        if self.local_stream.take().is_none() {
            return;
        }
        self.hub.stop_stream();
        self.media_seq += 1;
        self.broadcast(wire::Msg::StreamStop { seq: self.media_seq }).await;
        // Best effort: tell granted viewers their access is gone.
        for to in std::mem::take(&mut self.rc_granted) {
            self.broadcast(wire::Msg::RespondRemoteControl { to, granted: false }).await;
        }
        for to in std::mem::take(&mut self.fc_granted) {
            self.broadcast(wire::Msg::RespondFullControl { to, granted: false }).await;
        }
        self.sync_allowed();
    }

    /// False if the stream's currently known meta forbids the laser pointer.
    pub(super) fn pointer_allowed(&self, stream_of: &iroh::PublicKey) -> bool {
        let meta = if *stream_of == self.me { self.local_stream.as_ref() } else { self.remote_streams.get(stream_of) };
        meta.is_none_or(|m| m.pointer_allowed)
    }

    pub(super) fn watch(&mut self, peer: PeerId) {
        let Some(room) = &self.room else {
            self.err("Bir odada değilsiniz");
            return;
        };
        let key = match peer.0.parse::<iroh::PublicKey>() {
            Ok(k) if k != self.me => k,
            _ => {
                self.err("Geçersiz yayıncı");
                return;
            }
        };
        if !self.remote_streams.contains_key(&key) {
            self.err("Yayın bulunamadı");
            return;
        }
        self.hub.watch(key, room.topic);
    }

    /// Records a peer's voice state; emits an event only on change.
    pub(super) fn note_voice(&mut self, from: iroh::PublicKey, state: (bool, bool)) {
        let old = self.remote_voice.insert(from, state).unwrap_or((false, false));
        if old != state {
            self.emit(NetEvent::VoiceState { peer: pid(&from), muted: state.0, deafened: state.1 });
        }
    }

    /// Records a peer's announced stream state; emits events only on change.
    /// True if `seq` is not older than the last stream/camera announcement seen
    /// from `from` (gossip may reorder a periodic Hello behind a StreamStart).
    pub(super) fn fresh_media(&mut self, from: iroh::PublicKey, seq: u64) -> bool {
        let last = self.peer_media_seq.entry(from).or_insert(0);
        if seq < *last {
            return false;
        }
        *last = seq;
        true
    }

    pub(super) fn note_stream(&mut self, from: iroh::PublicKey, meta: Option<StreamMeta>) {
        match (meta, self.remote_streams.get(&from)) {
            (Some(m), old) if old != Some(&m) => {
                self.remote_streams.insert(from, m.clone());
                self.emit(NetEvent::StreamAvailable(StreamInfo { peer: pid(&from), meta: m }));
            }
            (None, Some(_)) => self.stream_gone(from),
            _ => {}
        }
    }

    pub(super) async fn start_camera(&mut self, meta: CameraMeta) {
        if self.room.is_none() {
            self.err("Bir odada değilsiniz");
            return;
        }
        self.local_camera = Some(meta);
        self.cam_hub.start_stream();
        self.media_seq += 1;
        self.broadcast(wire::Msg::CameraStart {
            meta: (meta.width, meta.height, meta.fps),
            seq: self.media_seq,
        })
        .await;
    }

    pub(super) async fn stop_camera(&mut self) {
        if self.local_camera.take().is_none() {
            return;
        }
        self.cam_hub.stop_stream();
        self.media_seq += 1;
        self.broadcast(wire::Msg::CameraStop { seq: self.media_seq }).await;
    }

    pub(super) fn watch_camera(&mut self, peer: PeerId) {
        let Ok(key) = peer.0.parse::<iroh::PublicKey>() else { return };
        if key == self.me {
            return;
        }
        self.wanted_cameras.insert(key);
        if self.remote_cameras.contains_key(&key)
            && let Some(room) = &self.room
        {
            self.cam_hub.watch(key, room.topic);
        }
    }

    /// Records a peer's announced camera; emits events only on change.
    pub(super) fn note_camera(&mut self, from: iroh::PublicKey, meta: Option<CameraMeta>) {
        match (meta, self.remote_cameras.get(&from).copied()) {
            (Some(m), old) if old != Some(m) => {
                self.remote_cameras.insert(from, m);
                self.emit(NetEvent::CameraAvailable { peer: pid(&from), meta: m });
                if self.wanted_cameras.contains(&from)
                    && let Some(room) = &self.room
                {
                    self.cam_hub.watch(from, room.topic);
                }
            }
            (None, Some(_)) => self.camera_gone(from),
            _ => {}
        }
    }

    pub(super) fn camera_gone(&mut self, from: iroh::PublicKey) {
        if self.remote_cameras.remove(&from).is_some() {
            self.emit(NetEvent::CameraEnded(pid(&from)));
            self.cam_hub.stop_watching(&from, None);
        }
    }

    pub(super) fn stream_gone(&mut self, from: iroh::PublicKey) {
        if self.remote_streams.remove(&from).is_some() {
            self.emit(NetEvent::StreamEnded(pid(&from)));
            self.hub.stop_watching(&from, Some("Yayın sona erdi".into()));
        }
    }
}
