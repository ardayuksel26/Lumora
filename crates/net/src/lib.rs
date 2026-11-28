//! Lumora network layer: iroh endpoint + gossip-based rooms, presence and chat.
//!
//! Modules are split per protocol so later phases (video over direct QUIC
//! streams) can register extra ALPNs on the same `Router` in `node`.

mod identity;
mod node;
mod ticket;
mod wire;

use lumora_proto::{NetCommand, NetEvent};
use tokio::sync::mpsc;

pub struct NetHandle {
    pub commands: mpsc::UnboundedSender<NetCommand>,
    pub events: mpsc::UnboundedReceiver<NetEvent>,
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
            rt.block_on(node::run(cmd_rx, ev_tx, ephemeral));
        });
    if let Err(e) = spawned {
        tracing::error!("failed to spawn network thread: {e}");
    }
    NetHandle { commands: cmd_tx, events: ev_rx }
}
