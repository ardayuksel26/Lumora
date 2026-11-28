//! Lumora network layer: iroh endpoint + gossip-based rooms, presence and chat,
//! plus screen-share signaling (gossip) and the video data plane (`video`, own ALPN).

mod identity;
mod node;
mod ticket;
mod video;
mod voice;
mod wire;

use lumora_proto::{AudioPacket, EncodedPacket, NetCommand, NetEvent, PeerId};
use std::sync::Arc;
use tokio::sync::mpsc;

pub struct NetHandle {
    pub commands: mpsc::UnboundedSender<NetCommand>,
    pub events: mpsc::UnboundedReceiver<NetEvent>,
    pub video: VideoIo,
    pub audio: AudioIo,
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
}

/// Starts the network layer on its own thread with its own tokio runtime.
/// Dropping `commands` shuts it down. The identity is persisted in the config dir.
pub fn start() -> NetHandle {
    spawn(false)
}

/// Like [`start`] but with a throw-away random identity (nothing is read or written on disk).
pub fn start_ephemeral() -> NetHandle {
    spawn(true)
}

fn spawn(ephemeral: bool) -> NetHandle {
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (ev_tx, ev_rx) = mpsc::unbounded_channel();
    let (out_tx, out_rx) = mpsc::channel(8);
    let (in_tx, in_rx) = mpsc::channel(32);
    let (key_tx, key_rx) = mpsc::channel(1);
    let (aout_tx, aout_rx) = mpsc::channel(64);
    let (ain_tx, ain_rx) = mpsc::channel(256);
    let backend = node::VideoBackend {
        outgoing: out_rx,
        incoming: in_tx,
        key_tx,
        audio_out: aout_rx,
        audio_in: ain_tx,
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
            rt.block_on(node::run(cmd_rx, ev_tx, ephemeral, backend));
        });
    if let Err(e) = spawned {
        tracing::error!("failed to spawn network thread: {e}");
    }
    NetHandle {
        commands: cmd_tx,
        events: ev_rx,
        video: VideoIo { outgoing: out_tx, incoming: in_rx, keyframe_requests: key_rx },
        audio: AudioIo { outgoing: aout_tx, incoming: ain_rx },
    }
}
