//! Viewer side of the [`Hub`]: attaching to a streamer / relay and receiving frames.

use super::*;

impl Hub {
    pub(in crate::video) async fn attach(
        &self,
        target: PublicKey,
        streamer: PublicKey,
        topic: TopicId,
        exclude: &[PublicKey],
    ) -> Result<Attach> {
        let conn = tokio::time::timeout(CONNECT_TIMEOUT, self.endpoint.connect(target, self.kind.alpn()))
            .await
            .context("connect timeout")??;
        let (mut tx, mut rx) = conn.open_bi().await?;
        let ex = &exclude[..exclude.len().min(MAX_EXCLUDE)];
        let mut hello = Vec::with_capacity(HELLO_HEAD + ex.len() * 32);
        hello.extend_from_slice(MAGIC);
        hello.extend_from_slice(topic.as_bytes());
        hello.extend_from_slice(streamer.as_bytes());
        hello.push(ex.len() as u8);
        for e in ex {
            hello.extend_from_slice(e.as_bytes());
        }
        tx.write_all(&hello).await?;
        let mut ack = [0u8; 1];
        tokio::time::timeout(HANDSHAKE_TIMEOUT, rx.read_exact(&mut ack))
            .await
            .context("handshake timeout")??;
        match ack[0] {
            ACK_OK => Ok(Attach::Accepted(conn, tx, rx)),
            ACK_REDIRECT => {
                let mut id = [0u8; 32];
                tokio::time::timeout(HANDSHAKE_TIMEOUT, rx.read_exact(&mut id))
                    .await
                    .context("redirect timeout")??;
                conn.close(VarInt::from_u32(CLOSE_NORMAL), b"redirected");
                Ok(Attach::Redirect(PublicKey::from_bytes(&id).map_err(|e| anyhow::anyhow!("{e}"))?))
            }
            _ => {
                conn.close(VarInt::from_u32(CLOSE_NORMAL), b"rejected");
                Ok(Attach::Rejected)
            }
        }
    }

    /// Returns (reason the watch ended (None = we asked for it), whether the stream ended).
    pub(in crate::video) async fn run_viewer(
        &self,
        peer: PublicKey,
        topic: TopicId,
        fan: &Arc<Fanout>,
        mut kreq_rx: mpsc::Receiver<()>,
        mut stop: oneshot::Receiver<Option<String>>,
    ) -> (Option<String>, bool) {
        let mut target = peer;
        let mut exclude: Vec<PublicKey> = Vec::new();
        let mut announced = false;
        let mut attempts = 0u32;
        let mut topic = topic;
        let mut topic_rx = self.topic_tx.subscribe();
        // Set while a room move is in progress: failures are retried until then.
        let mut grace: Option<Instant> = None;
        loop {
            let current = *topic_rx.borrow_and_update();
            if let Some(t) = current
                && t != topic
            {
                topic = t;
                grace = Some(Instant::now() + MOVE_GRACE);
                attempts = 0;
                target = peer;
                exclude.clear();
            }
            let moving = grace.is_some_and(|g| Instant::now() < g);
            attempts += 1;
            if attempts > MAX_REDIRECTS * 2 && !moving {
                return (Some("Yayına katılınamadı".into()), false);
            }
            let att = tokio::select! {
                r = self.attach(target, peer, topic, &exclude) => r,
                s = &mut stop => return (s.unwrap_or(None), false),
            };
            // A streamer / relay that has not moved yet refuses us: try again shortly.
            if moving && matches!(att, Err(_) | Ok(Attach::Rejected)) {
                target = peer;
                exclude.clear();
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_millis(300)) => continue,
                    s = &mut stop => return (s.unwrap_or(None), false),
                }
            }
            match att {
                Err(e) => {
                    tracing::warn!("watch {} via {}: {e:#}", peer.fmt_short(), target.fmt_short());
                    if target != peer {
                        exclude.push(target);
                        target = peer;
                        continue;
                    }
                    if announced && attempts < 6 {
                        tokio::select! {
                            _ = tokio::time::sleep(Duration::from_millis(250)) => continue,
                            s = &mut stop => return (s.unwrap_or(None), false),
                        }
                    }
                    let msg = if announced { "Yayına yeniden bağlanılamadı" } else { "Yayıncıya bağlanılamadı" };
                    return (Some(msg.into()), false);
                }
                Ok(Attach::Redirect(next)) => {
                    // Only follow redirects to room members (never to ourselves).
                    let ok = next != self.me
                        && tokio::select! {
                            m = self.is_member_soon(&next) => m,
                            s = &mut stop => return (s.unwrap_or(None), false),
                        };
                    if !ok {
                        tracing::warn!("ignoring redirect to non-member {}", next.fmt_short());
                        if target != peer {
                            exclude.push(target);
                            target = peer;
                            continue;
                        }
                        return (Some("Yayına katılım reddedildi".into()), false);
                    }
                    target = next;
                    continue;
                }
                Ok(Attach::Rejected) => {
                    if target != peer {
                        exclude.push(target);
                        target = peer;
                        continue;
                    }
                    return (Some("Yayına katılım reddedildi".into()), false);
                }
                Ok(Attach::Accepted(conn, mut ctl_tx, mut ctl_rx)) => {
                    attempts = 0;
                    grace = None;
                    log_path("viewer", &conn);
                    fan.active.store(true, Ordering::Relaxed);
                    if !announced {
                        announced = true;
                        if self.kind == Kind::Screen {
                            let _ = self.events.send(NetEvent::Watching { peer: PeerId(peer.to_string()) });
                        }
                    }
                    let parent = conn.remote_id();
                    let outcome = self
                        .view_loop(&conn, peer, topic, &mut ctl_tx, &mut ctl_rx, &mut stop, fan, &mut kreq_rx)
                        .await;
                    fan.active.store(false, Ordering::Relaxed);
                    conn.close(VarInt::from_u32(CLOSE_NORMAL), b"bye");
                    match outcome {
                        Outcome::Stop(r) => return (r, false),
                        Outcome::Ended(r) => return (Some(r), true),
                        Outcome::Moved => {
                            fan.close_all(CLOSE_MOVED, b"room moved");
                            // The other side moved first: wait until we have moved too.
                            if *topic_rx.borrow() == Some(topic) {
                                tokio::select! {
                                    r = tokio::time::timeout(MOVE_GRACE, topic_rx.changed()) => {
                                        if !matches!(r, Ok(Ok(()))) {
                                            return (Some("Yayına yeniden bağlanılamadı".into()), false);
                                        }
                                        topic_rx.mark_changed();
                                    }
                                    s = &mut stop => return (s.unwrap_or(None), false),
                                }
                            }
                            grace = Some(Instant::now() + MOVE_GRACE);
                            target = peer;
                            exclude.clear();
                        }
                        Outcome::Lost(r) => {
                            if parent == peer {
                                return (Some(r), false);
                            }
                            tracing::info!(
                                "relay {} lost ({r}), re-attaching at streamer {}",
                                parent.fmt_short(),
                                peer.fmt_short()
                            );
                            exclude = fan.subtree_ids();
                            exclude.push(parent);
                            target = peer;
                        }
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::video) async fn view_loop(
        &self,
        conn: &Connection,
        streamer: PublicKey,
        topic: TopicId,
        ctl_tx: &mut SendStream,
        ctl_rx: &mut RecvStream,
        stop: &mut oneshot::Receiver<Option<String>>,
        fan: &Arc<Fanout>,
        kreq_rx: &mut mpsc::Receiver<()>,
    ) -> Outcome {
        let pid = PeerId(streamer.to_string());
        let (rd_tx, mut rd_rx) = mpsc::channel::<(u64, SignedPacket)>(64);
        let frame_slots = Arc::new(Semaphore::new(MAX_CONCURRENT_FRAMES));
        let mut re = Reassembler::new();
        let mut key_req = KeyRequester::new();
        let mut tick = tokio::time::interval(Duration::from_millis(20));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut ctl_buf = [0u8; 1];
        let mut last_rx = Instant::now();
        let mut report_due = true;
        let mut last_report = Instant::now() - REPORT_MIN_INTERVAL;
        let mut child_key = false;
        let mut last_up_key = Instant::now() - Duration::from_secs(1);
        let mut topic_rx = self.topic_tx.subscribe();
        topic_rx.mark_changed(); // it may have changed while we were attaching
        loop {
            tokio::select! {
                Ok(()) = topic_rx.changed() => {
                    if topic_rx.borrow_and_update().is_some_and(|t| t != topic) {
                        return Outcome::Moved;
                    }
                }
                s = &mut *stop => return Outcome::Stop(s.unwrap_or(None)),
                err = conn.closed() => return closed_outcome(&err),
                r = ctl_rx.read_exact(&mut ctl_buf) => match r {
                    Ok(()) => last_rx = Instant::now(),
                    Err(_) => {
                        // The parent finished/reset the control stream: it is going away.
                        return match tokio::time::timeout(Duration::from_millis(300), conn.closed()).await {
                            Ok(err) => closed_outcome(&err),
                            Err(_) => Outcome::Lost("Bağlantı koptu".into()),
                        };
                    }
                },
                st = conn.accept_uni() => {
                    let Ok(mut rs) = st else { continue };
                    // Bound concurrent reads: no free slot means the frame is dropped
                    // (the reassembler requests a keyframe for the gap).
                    let permit = match frame_slots.clone().try_acquire_owned() {
                        Ok(p) => p,
                        Err(TryAcquireError::NoPermits | TryAcquireError::Closed) => {
                            let _ = rs.stop(VarInt::from_u32(0));
                            continue;
                        }
                    };
                    let tx = rd_tx.clone();
                    let kind = self.kind;
                    tokio::spawn(async move {
                        let _permit = permit;
                        match read_frame(kind, &mut rs, &streamer, &topic).await {
                            Ok(item) => {
                                let _ = tx.send(item).await;
                            }
                            Err(_) => {
                                let _ = rs.stop(VarInt::from_u32(0));
                            }
                        }
                    });
                }
                Some((seq, pkt)) = rd_rx.recv() => {
                    last_rx = Instant::now();
                    re.push(seq, pkt);
                }
                d = conn.read_datagram() => {
                    last_rx = Instant::now();
                    if self.kind == Kind::Screen
                        && let Ok(b) = d
                        && let Some(p) = verify_audio(self.kind, &streamer, &topic, &b)
                        && p.kind == AudioKind::Stream
                    {
                        fan.push_audio(&b);
                        let _ = self.audio_in.try_send((pid.clone(), p));
                    }
                }
                Some(()) = kreq_rx.recv() => child_key = true,
                _ = fan.changed.notified() => report_due = true,
                _ = tick.tick() => {}
            }
            // Deliver whatever is deliverable, handle gaps / full consumer.
            match re.advance(&self.incoming, &pid, fan) {
                Advance::ConsumerGone => return Outcome::Stop(Some("Alıcı kapandı".into())),
                Advance::Ok { delivered_key } => {
                    if delivered_key {
                        key_req.on_keyframe();
                    }
                }
            }
            if last_rx.elapsed() > STALL {
                return Outcome::Lost("Yayıncıdan veri gelmiyor".into());
            }
            let mut want_key = false;
            if (re.check_gap() || (re.waiting_key && key_req.due())) && key_req.fire() {
                want_key = true;
            }
            if child_key && last_up_key.elapsed() >= Duration::from_millis(100) {
                child_key = false;
                want_key = true;
            }
            if want_key {
                last_up_key = Instant::now();
                let _ = ctl_tx.write_all(&[OP_KEY]).await;
            }
            if report_due && last_report.elapsed() >= REPORT_MIN_INTERVAL {
                report_due = false;
                last_report = Instant::now();
                let rtt = selected_rtt(conn).as_millis().min(65_000) as u16;
                let _ = ctl_tx.write_all(&write_report(&fan.report(rtt))).await;
            }
        }
    }
}

pub(in crate::video) fn closed_outcome(e: &ConnectionError) -> Outcome {
    if let ConnectionError::ApplicationClosed(c) = e {
        match u64::from(c.error_code) as u32 {
            CLOSE_ENDED => return Outcome::Ended("Yayın sona erdi".into()),
            CLOSE_MOVED => return Outcome::Moved,
            _ => {}
        }
    }
    Outcome::Lost(close_reason(e))
}
