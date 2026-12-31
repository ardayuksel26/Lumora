//! Lumora network layer: iroh endpoint + gossip-based rooms, presence and chat,
//! plus screen-share signaling (gossip) and the video data plane (`video`, own ALPN).

mod identity;
mod input;
mod node;
mod roomctl;
mod skew;
mod social;
mod store;
mod ticket;
mod video;
mod voice;
mod wire;

use lumora_proto::{AudioPacket, EncodedPacket, InputEvent, NetCommand, NetEvent, PeerId};
use std::sync::Arc;
use tokio::sync::mpsc;

pub struct NetHandle {
    pub commands: mpsc::UnboundedSender<NetCommand>,
    pub events: mpsc::UnboundedReceiver<NetEvent>,
    pub video: VideoIo,
    pub audio: AudioIo,
    pub input: InputIo,
}

/// Channels of the full-control input plane (remote mouse + keyboard). Usable from std threads.
pub struct InputIo {
    /// Controller (viewer): events for the streamer we control (after `StartControlling`).
    /// Bounded (~512); use `try_send`. Mouse moves are coalesced to <= ~120 Hz by the net layer;
    /// events are dropped while no control connection is up.
    pub outgoing: mpsc::Sender<InputEvent>,
    /// Streamer: validated, rate-limited events of peers that hold a full-control grant,
    /// plus `InputEvent::ReleaseAll` when such a peer's connection ended. Bounded (~256).
    pub incoming: mpsc::Receiver<(PeerId, InputEvent)>,
}

/// Channels of the audio data plane (voice chat + stream audio). Usable from std threads.
pub struct AudioIo {
    /// Voice packets go to every peer in the room (except deafened ones); Stream packets go
    /// to the current viewers of our screen share. Bounded (~64); use `try_send`; never blocks.
    pub outgoing: mpsc::Sender<AudioPacket>,
    /// Packets from others: Voice from anyone in the room, Stream only from the peer we are
    /// watching. Bounded (~256); when full, new packets are dropped.
    pub incoming: mpsc::Receiver<(PeerId, AudioPacket)>,
}

/// Writes friends / DM changes that are still waiting to be batched to disk. Call once
/// before the process exits: the network thread is not joined.
pub fn flush_storage() {
    store::flush_all();
}

/// Number of live voice connections in this process (diagnostics / tests only).
#[doc(hidden)]
pub fn debug_voice_connections() -> usize {
    voice::live_connections()
}

/// Channels of the video data plane. All are usable from plain std threads
/// (`try_send`, `blocking_recv`, `try_recv`).
pub struct VideoIo {
    /// Streamer: push encoded packets here (use `try_send`; it's bounded, ~8). The net
    /// layer fans them out to all current viewers. Never blocks the encoder.
    pub outgoing: mpsc::Sender<Arc<EncodedPacket>>,
    /// Viewer: packets from streams we are watching, in decode order. Bounded (~32); if the
    /// consumer is slow, packets are dropped and the stream resyncs at the next keyframe.
    pub incoming: mpsc::Receiver<(PeerId, EncodedPacket)>,
    /// Streamer: someone needs a keyframe (new viewer, or a viewer lost data). Coalesced;
    /// the encoder should force a keyframe on its next frame.
    pub keyframe_requests: mpsc::Receiver<()>,
    /// Camera (after `StartCamera`): push encoded packets here (`try_send`, bounded ~4). Sent
    /// to every peer that called `WatchCamera` on us.
    pub camera_outgoing: mpsc::Sender<Arc<EncodedPacket>>,
    /// Camera: a subscriber needs a keyframe (new subscriber or lost data). Coalesced.
    pub camera_keyframe_requests: mpsc::Receiver<()>,
    /// Camera packets of every camera we watch, tagged with the owner (bounded ~64; when the
    /// consumer is slow packets are dropped and the stream resyncs at the next keyframe).
    pub camera_incoming: mpsc::Receiver<(PeerId, EncodedPacket)>,
}

/// Direct-child edges of the screen-share relay trees in this process, as
/// `(parent id, child id)` (diagnostics / tests only).
#[doc(hidden)]
pub fn debug_tree_edges() -> Vec<(String, String)> {
    video::debug_tree_edges()
}

/// Starts the network layer on its own thread with its own tokio runtime.
/// Dropping `commands` shuts it down. The identity is persisted in the config dir.
pub fn start() -> NetHandle {
    spawn(
        false,
        social::SocialInit { dir: store::default_dir(), ..Default::default() },
    )
}

/// Like [`start`] but with a throw-away random identity (nothing is read or written on disk;
/// profile/friends/DMs live in memory only).
pub fn start_ephemeral() -> NetHandle {
    spawn(true, social::SocialInit::default())
}

/// Test-only: fixed identity `secret` and storage in `dir` (so a node can be "restarted"),
/// with an in-process address registry so friends are found without internet discovery.
#[doc(hidden)]
pub fn start_with(secret: [u8; 32], dir: std::path::PathBuf) -> NetHandle {
    spawn(
        true,
        social::SocialInit { dir: Some(dir), secret: Some(secret), test_registry: true },
    )
}

fn spawn(ephemeral: bool, social_init: social::SocialInit) -> NetHandle {
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (ev_tx, ev_rx) = mpsc::unbounded_channel();
    let (out_tx, out_rx) = mpsc::channel(8);
    let (in_tx, in_rx) = mpsc::channel(32);
    let (key_tx, key_rx) = mpsc::channel(1);
    let (aout_tx, aout_rx) = mpsc::channel(64);
    let (ain_tx, ain_rx) = mpsc::channel(256);
    let (cout_tx, cout_rx) = mpsc::channel(4);
    let (cin_tx, cin_rx) = mpsc::channel(64);
    let (ckey_tx, ckey_rx) = mpsc::channel(1);
    let (iout_tx, iout_rx) = mpsc::channel(512);
    let (iin_tx, iin_rx) = mpsc::channel(256);
    let backend = node::VideoBackend {
        input_outgoing: iout_rx,
        input_incoming: iin_tx,
        outgoing: out_rx,
        incoming: in_tx,
        key_tx,
        audio_out: aout_rx,
        audio_in: ain_tx,
        camera_outgoing: cout_rx,
        camera_incoming: cin_tx,
        camera_key_tx: ckey_tx,
    };
    let spawned = std::thread::Builder::new()
        .name("lumora-net".into())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = ev_tx.send(NetEvent::Error(format!("Ağ başlatılamadı: {e}")));
                    return;
                }
            };
            rt.block_on(node::run(cmd_rx, ev_tx, ephemeral, backend, social_init));
        });
    if let Err(e) = spawned {
        tracing::error!("failed to spawn network thread: {e}");
    }
    NetHandle {
        commands: cmd_tx,
        events: ev_rx,
        video: VideoIo {
            outgoing: out_tx,
            incoming: in_rx,
            keyframe_requests: key_rx,
            camera_outgoing: cout_tx,
            camera_keyframe_requests: ckey_rx,
            camera_incoming: cin_rx,
        },
        audio: AudioIo { outgoing: aout_tx, incoming: ain_rx },
        input: InputIo { outgoing: iout_tx, incoming: iin_rx },
    }
}
