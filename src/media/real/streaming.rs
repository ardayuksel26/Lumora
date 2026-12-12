//! Streaming side: capture, encoder thread and the stream lifecycle.

use super::*;

impl Media {
    /// Blocking; call from `spawn_blocking`. Includes thumbnails.
    pub fn list_sources() -> Vec<CaptureSource> {
        match lumora_capture::list_sources(true) {
            Ok(list) => list,
            Err(e) => {
                tracing::error!("list_sources: {e:#}");
                Vec::new()
            }
        }
    }

    pub fn start_stream(&mut self, source: &CaptureSource, settings: StreamSettings) -> Result<(), String> {
        self.stop_stream();
        let (w, h) = output_size(source.width, source.height, settings.max_height);
        if w == 0 || h == 0 {
            return Err("Geçersiz kaynak".into());
        }
        let fps = settings.fps.max(1);
        let mailbox = Arc::new(Mailbox::default());
        let counters = Arc::new(Counters::default());
        counters.width.store(w, Ordering::Relaxed);
        counters.height.store(h, Ordering::Relaxed);
        *counters.backend.lock().unwrap() = "başlatılıyor…".into();
        let closed = Arc::new(AtomicBool::new(false));

        // Encoder thread first, so frames have somewhere to go.
        let encoder = {
            let (mailbox, counters) = (mailbox.clone(), counters.clone());
            let (outgoing, keyframes) = (self.outgoing.clone(), self.keyframe_requests.clone());
            let max_height = settings.max_height;
            let pending = self.pending.clone();
            let commands = self.commands.clone();
            let closed = closed.clone();
            std::thread::Builder::new()
                .name("lumora-encode".into())
                .spawn(move || {
                    let err = encode_loop(mailbox, counters, outgoing, keyframes, max_height, fps);
                    if let Err(e) = err {
                        tracing::error!("encoder: {e:#}");
                        if !closed.swap(true, Ordering::Relaxed) {
                            let _ = commands.send(NetCommand::StopStream);
                            pending.lock().unwrap().push(NetEvent::Error(format!("Yayın durdu: {e}")));
                        }
                    }
                })
                .map_err(|e| e.to_string())?
        };

        let on_frame = {
            let mailbox = mailbox.clone();
            // Restamp on the shared media clock so video pts and stream-audio
            // pts are comparable on the viewer (A/V sync).
            move |mut frame: CapturedFrame| {
                frame.timestamp_us = media_clock_us();
                mailbox.put(frame)
            }
        };
        let on_closed = {
            let (closed, commands, pending, mailbox) =
                (closed.clone(), self.commands.clone(), self.pending.clone(), mailbox.clone());
            let stop_input = self.input.stream_stopper();
            move || {
                mailbox.close();
                // The window is gone: no more injection, held keys released, grants dropped.
                stop_input();
                if !closed.swap(true, Ordering::Relaxed) {
                    let _ = commands.send(NetCommand::StopStream);
                    pending
                        .lock()
                        .unwrap()
                        .push(NetEvent::Error("Paylaşılan pencere kapandı, yayın durduruldu".into()));
                }
            }
        };
        let capture = match lumora_capture::start(source.target, fps, on_frame, on_closed) {
            Ok(c) => c,
            Err(e) => {
                mailbox.close();
                let _ = encoder.join();
                return Err(format!("{e:#}"));
            }
        };

        let loopback = if settings.audio {
            match self.voice.start_stream_audio(source.target) {
                Ok(l) => Some(l),
                Err(e) => {
                    tracing::warn!("stream audio unavailable: {e}");
                    self.pending.lock().unwrap().push(NetEvent::Error(format!("Yayın sesi alınamadı: {e}")));
                    None
                }
            }
        } else {
            None
        };
        let has_audio = loopback.is_some();
        let meta = StreamMeta {
            title: source.title.clone(),
            width: w,
            height: h,
            fps,
            has_audio,
            remote_control: self.remote_allowed,
            pointer_allowed: self.pointer_allowed,
        };
        let _ = self.commands.send(NetCommand::StartStream { info: meta.clone() });
        self.input.set_stream(Some(source.target), true);
        self.stream = Some(Stream {
            capture: Some(capture),
            mailbox,
            encoder: Some(encoder),
            counters,
            closed,
            loopback,
            meta,
            target: source.target,
        });
        Ok(())
    }

    pub fn stop_stream(&mut self) {
        self.input.set_stream(None, false);
        if let Some(s) = self.stream.take() {
            if !s.closed.swap(true, Ordering::Relaxed) {
                let _ = self.commands.send(NetCommand::StopStream);
            }
            s.stop();
        }
    }
}

fn encode_loop(
    mailbox: Arc<Mailbox>,
    counters: Arc<Counters>,
    outgoing: Sender<Arc<EncodedPacket>>,
    keyframes: Arc<Mutex<Receiver<()>>>,
    max_height: u32,
    fps: u32,
) -> anyhow::Result<()> {
    let keyframes = keyframes.lock().unwrap();
    let mut keyframes = keyframes;
    // Drop stale requests from a previous stream; the first output is a keyframe anyway.
    while keyframes.try_recv().is_ok() {}

    let mut encoder: Option<lumora_codec::Encoder> = None;
    while let Some(frame) = mailbox.take() {
        if encoder.is_none() {
            let (w, h) = output_size(frame.width, frame.height, max_height);
            let cfg = lumora_codec::EncoderConfig {
                codec: VideoCodec::H264,
                width: w,
                height: h,
                fps,
                bitrate_kbps: lumora_codec::recommended_bitrate_kbps(w, h, fps),
            };
            let enc = lumora_codec::Encoder::new(cfg)?;
            tracing::info!("encoder: {} {w}x{h}@{fps}", enc.backend_name());
            *counters.backend.lock().unwrap() = enc.backend_name().to_string();
            counters.width.store(w, Ordering::Relaxed);
            counters.height.store(h, Ordering::Relaxed);
            encoder = Some(enc);
        }
        let enc = encoder.as_mut().expect("encoder set above");
        let mut force = false;
        while keyframes.try_recv().is_ok() {
            force = true;
        }
        for pkt in enc.encode(&frame, force)? {
            counters.frames.fetch_add(1, Ordering::Relaxed);
            counters.bytes.fetch_add(pkt.data.len() as u64, Ordering::Relaxed);
            // Never block: if the net is backed up, it resyncs viewers at the next keyframe.
            let _ = outgoing.try_send(Arc::new(pkt));
        }
    }
    Ok(())
}
