//! Serving side of the [`Hub`]: accepting viewers and running their control loop.

use super::*;

impl Hub {
    pub(in crate::video) async fn serve(self: &Arc<Self>, conn: Connection) -> Result<()> {
        let remote = conn.remote_id();
        let (mut ctl_tx, mut ctl_rx) = tokio::time::timeout(HANDSHAKE_TIMEOUT, conn.accept_bi())
            .await
            .context("no control stream")??;
        let mut head = [0u8; HELLO_HEAD];
        tokio::time::timeout(HANDSHAKE_TIMEOUT, ctl_rx.read_exact(&mut head))
            .await
            .context("hello timeout")??;
        if &head[..4] != MAGIC {
            conn.close(VarInt::from_u32(CLOSE_REJECTED), b"bad hello");
            bail!("bad hello");
        }
        let mut topic = [0u8; 32];
        topic.copy_from_slice(&head[4..36]);
        let topic = TopicId::from_bytes(topic);
        let streamer = PublicKey::from_bytes(head[36..68].try_into().unwrap())
            .map_err(|e| anyhow::anyhow!("bad streamer id: {e}"))?;
        let n = (head[68] as usize).min(MAX_EXCLUDE);
        let mut raw = vec![0u8; n * 32];
        tokio::time::timeout(HANDSHAKE_TIMEOUT, ctl_rx.read_exact(&mut raw))
            .await
            .context("hello timeout")??;
        let exclude: Vec<PublicKey> = raw
            .as_chunks::<32>()
            .0
            .iter()
            .filter_map(|c| PublicKey::from_bytes(c).ok())
            .collect();

        // The viewer may have learned about the stream a moment before we learned about
        // the viewer (gossip ordering), so allow a short grace period.
        let deadline = Instant::now() + Duration::from_secs(2);
        let authorized = loop {
            let ok = {
                let a = lock(&self.allowed);
                a.topic == Some(topic) && a.peers.contains(&remote)
            };
            if ok {
                break true;
            }
            if Instant::now() >= deadline {
                break false;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        let fan = if authorized { self.fanout_for(&streamer) } else { None };
        let Some(fan) = fan else {
            conn.close(VarInt::from_u32(CLOSE_REJECTED), b"rejected");
            bail!("viewer {} rejected (authorized={authorized})", remote.fmt_short());
        };

        let session = self.session_ctr.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel(VIEWER_QUEUE);
        let overflow = Arc::new(AtomicBool::new(false));
        let child =
            Child { session, tx, overflow: overflow.clone(), conn: conn.clone(), subtree: None };
        match fan.admit(remote, child, &exclude) {
            Admit::Reject => {
                ctl_tx.write_all(&[ACK_REJECT]).await?;
                linger(&conn).await;
                return Ok(());
            }
            Admit::Redirect(target) => {
                tracing::debug!("redirecting {} to {}", remote.fmt_short(), target.fmt_short());
                let mut msg = vec![ACK_REDIRECT];
                msg.extend_from_slice(target.as_bytes());
                ctl_tx.write_all(&msg).await?;
                linger(&conn).await;
                return Ok(());
            }
            Admit::Accepted(old) => {
                if let Some(old) = old {
                    old.conn.close(VarInt::from_u32(CLOSE_NORMAL), b"replaced");
                }
            }
        }
        // The room may have moved (or the viewer been removed) while we were admitting it.
        let still_member = {
            let a = lock(&self.allowed);
            a.topic == Some(topic) && a.peers.contains(&remote)
        };
        if !still_member {
            fan.remove_child(&remote, session);
            conn.close(VarInt::from_u32(CLOSE_MOVED), b"room moved");
            return Ok(());
        }
        if let Err(e) = ctl_tx.write_all(&[ACK_OK]).await {
            fan.remove_child(&remote, session);
            return Err(e.into());
        }
        log_path(if fan.root { "streamer" } else { "relay" }, &conn);
        let _ = fan.key_tx.try_send(());

        let sender = tokio::spawn(viewer_send_loop(conn.clone(), rx, overflow, fan.key_tx.clone()));

        // Control loop: keyframe requests, subtree reports, heartbeats.
        let mut hb = tokio::time::interval(HEARTBEAT);
        hb.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut op = [0u8; 1];
        loop {
            tokio::select! {
                r = ctl_rx.read_exact(&mut op) => match r {
                    Ok(()) => match op[0] {
                        OP_KEY => { let _ = fan.key_tx.try_send(()); }
                        OP_REPORT => {
                            let nodes = tokio::time::timeout(HANDSHAKE_TIMEOUT, read_report(&mut ctl_rx)).await;
                            match nodes {
                                Ok(Ok(nodes)) => {
                                    let members = self.member_ids();
                                    let nodes = sanitize_report(
                                        nodes, &self.me, &remote, &members, self.kind.relay_slots() as u8,
                                    );
                                    fan.set_subtree(&remote, session, nodes)
                                }
                                _ => break,
                            }
                        }
                        _ => {}
                    },
                    Err(_) => break,
                },
                _ = conn.closed() => break,
                _ = hb.tick() => {
                    if ctl_tx.write_all(&[OP_HEARTBEAT]).await.is_err() { break; }
                }
            }
        }
        sender.abort();
        fan.remove_child(&remote, session);
        conn.close(VarInt::from_u32(CLOSE_NORMAL), b"bye");
        Ok(())
    }
}

pub(in crate::video) async fn read_report(rx: &mut RecvStream) -> Result<Vec<TreeNode>> {
    let mut n = [0u8; 2];
    rx.read_exact(&mut n).await?;
    let n = (u16::from_le_bytes(n) as usize).min(MAX_REPORT_NODES);
    let mut buf = vec![0u8; n * NODE_LEN];
    rx.read_exact(&mut buf).await?;
    Ok(parse_nodes(&buf))
}
