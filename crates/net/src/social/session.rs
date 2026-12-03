//! One QUIC session per live friend connection: framing, heartbeat, the protocol handler.

use super::*;

use iroh::{PublicKey, endpoint::{Connection, VarInt}, protocol::{AcceptError, ProtocolHandler}};
use lumora_proto::NetCommand;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot};

// ---------------------------------------------------------------------------
// Sessions (one per live connection)
// ---------------------------------------------------------------------------

pub(super) enum Out {
    Msg(SMsg),
    Close,
}

pub(super) enum In {
    Start,
    Cmd(NetCommand),
    Room(Option<String>),
    Conn { peer: PublicKey, conn: Connection, dialed: bool, out: mpsc::UnboundedSender<Out> },
    Msg { peer: PublicKey, cid: usize, msg: SMsg },
    Closed { peer: PublicKey, cid: usize },
    DialDone(PublicKey),
    Shutdown(oneshot::Sender<()>),
}

pub(super) async fn send_msg(conn: &Connection, m: &SMsg) -> anyhow::Result<()> {
    let bytes = postcard::to_allocvec(m)?;
    tokio::time::timeout(IO_TIMEOUT, async {
        let mut s = conn.open_uni().await?;
        s.write_all(&bytes).await?;
        s.finish()?;
        anyhow::Ok(())
    })
    .await??;
    Ok(())
}

pub(super) async fn run_session(conn: Connection, dialed: bool, tx: mpsc::UnboundedSender<In>) {
    let peer = conn.remote_id();
    let cid = conn.stable_id();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel();
    if tx.send(In::Conn { peer, conn: conn.clone(), dialed, out: out_tx }).is_err() {
        conn.close(VarInt::from_u32(CLOSE_NORMAL), b"shutdown");
        return;
    }
    let mut hb = tokio::time::interval(HEARTBEAT);
    let mut last_rx = Instant::now();
    let closed = conn.closed();
    tokio::pin!(closed);
    loop {
        tokio::select! {
            _ = &mut closed => break,
            r = conn.accept_uni() => match r {
                Ok(mut s) => {
                    if let Ok(Ok(b)) = tokio::time::timeout(IO_TIMEOUT, s.read_to_end(MAX_MSG)).await {
                        last_rx = Instant::now();
                        match postcard::from_bytes::<SMsg>(&b) {
                            Ok(SMsg::Ping) | Err(_) => {}
                            Ok(msg) => { let _ = tx.send(In::Msg { peer, cid, msg }); }
                        }
                    }
                }
                Err(_) => break,
            },
            o = out_rx.recv() => match o {
                Some(Out::Msg(m)) => {
                    if let Err(e) = send_msg(&conn, &m).await {
                        tracing::debug!("social send failed: {e}");
                        break;
                    }
                }
                Some(Out::Close) => {
                    // Let already written streams drain before closing.
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    break;
                }
                None => break,
            },
            _ = hb.tick() => {
                if last_rx.elapsed() > DEAD_AFTER {
                    tracing::debug!("social peer {} timed out", peer.fmt_short());
                    break;
                }
                if send_msg(&conn, &SMsg::Ping).await.is_err() { break; }
            }
        }
    }
    conn.close(VarInt::from_u32(CLOSE_NORMAL), b"bye");
    let _ = tx.send(In::Closed { peer, cid });
}

#[derive(Clone, Debug)]
pub struct SocialHandler(pub(super) Social);

impl ProtocolHandler for SocialHandler {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        run_session(conn, false, self.0.tx.clone()).await;
        Ok(())
    }
}
