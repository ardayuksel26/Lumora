//! Owner thread: stream (re)building, reconfigure and device-loss handling.

use super::*;
use super::{dsp_thread::dsp_main, input::build_input, output::build_output};

pub(super) fn owner_main(ctx: Ctx, cfg: EngineConfig, rx: Receiver<Msg>, ready: Sender<anyhow::Result<()>>) {
    let mut cur = cfg;
    // `ready` fires as soon as the output is up: opening the mic can take seconds on some drivers.
    let mut ready = Some(ready);
    let mut streams: Option<Streams> = match build_streams(&ctx, &cur, &mut ready) {
        Ok(s) => {
            if let Some(r) = ready.take() {
                let _ = r.send(Ok(()));
            }
            Some(s)
        }
        Err(e) => {
            if let Some(r) = ready.take() {
                let _ = r.send(Err(e));
            }
            return;
        }
    };
    let mut retry_at: Option<std::time::Instant> = None;
    loop {
        let timeout = match retry_at {
            Some(t) => t.saturating_duration_since(std::time::Instant::now()),
            None => Duration::from_secs(3600),
        };
        let msg = match rx.recv_timeout(timeout) {
            Ok(m) => Some(m),
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        let mut do_rebuild = false;
        match msg {
            Some(Msg::Shutdown) => break,
            Some(Msg::Rebuild) => {
                // debounce bursts of error callbacks
                thread::sleep(Duration::from_millis(150));
                while let Ok(m) = rx.try_recv() {
                    if matches!(m, Msg::Shutdown) {
                        return;
                    }
                }
                do_rebuild = true;
            }
            Some(Msg::Reconfigure(new, reply)) => {
                let dev_changed =
                    new.input_device != cur.input_device || new.output_device != cur.output_device;
                ctx.shared.aec.store(new.echo_cancellation, Ordering::Relaxed);
                ctx.shared.ns.store(new.noise_suppression, Ordering::Relaxed);
                ctx.shared.vad.store(new.vad_threshold.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
                cur = new;
                if dev_changed || streams.is_none() {
                    streams = None;
                    let r = build_streams(&ctx, &cur, &mut None);
                    let res = match r {
                        Ok(s) => {
                            streams = Some(s);
                            retry_at = None;
                            Ok(())
                        }
                        Err(e) => {
                            retry_at = Some(std::time::Instant::now() + Duration::from_secs(2));
                            Err(e)
                        }
                    };
                    let _ = reply.send(res);
                } else {
                    let _ = reply.send(Ok(()));
                }
            }
            None => do_rebuild = true,
        }
        if do_rebuild {
            streams = None;
            match build_streams(&ctx, &cur, &mut None) {
                Ok(s) => {
                    tracing::info!("audio streams rebuilt");
                    streams = Some(s);
                    retry_at = None;
                }
                Err(e) => {
                    tracing::warn!("audio rebuild failed: {e:#}; retrying");
                    retry_at = Some(std::time::Instant::now() + Duration::from_secs(2));
                }
            }
        }
    }
    drop(streams);
}

fn build_streams(
    ctx: &Ctx,
    cfg: &EngineConfig,
    ready: &mut Option<Sender<anyhow::Result<()>>>,
) -> anyhow::Result<Streams> {
    let t0 = std::time::Instant::now();
    let (mic_prod, mic_cons) = RingBuffer::<f32>::new(RATE as usize);

    let (out, far_cons) = match build_output(ctx, cfg.output_device.as_deref()) {
        Ok((s, c)) => (Some(s), c),
        Err(e) => {
            tracing::warn!("output stream unavailable: {e:#}");
            (None, RingBuffer::<f32>::new(16).1)
        }
    };

    let stop = Arc::new(AtomicBool::new(false));
    let dsp_ctx = ctx.clone();
    let stop2 = stop.clone();
    let handle = thread::Builder::new()
        .name("lumora-mic-dsp".into())
        .spawn(move || dsp_main(dsp_ctx, stop2, mic_cons, far_cons))
        .context("dsp thread")?;
    let dsp_thread = handle.thread().clone();
    let dsp = DspHandle { stop, handle: Some(handle) };

    if out.is_some() {
        if let Some(r) = ready.take() {
            let _ = r.send(Ok(()));
        }
    }
    let inp = match build_input(ctx, cfg.input_device.as_deref(), mic_prod, dsp_thread) {
        Ok(s) => Some(s),
        Err(e) => {
            tracing::warn!("input stream unavailable: {e:#}");
            None
        }
    };
    tracing::info!("audio streams built in {:?}", t0.elapsed());
    if out.is_none() && inp.is_none() {
        return Err(anyhow!("no usable audio input or output device"));
    }
    Ok(Streams { _out: out, _inp: inp, _dsp: Some(dsp) })
}

pub(super) fn error_cb(msg_tx: Sender<Msg>, what: &'static str) -> impl FnMut(cpal::Error) + Send + 'static {
    move |e| {
        if e.kind() == cpal::ErrorKind::Xrun {
            tracing::debug!("{what} xrun");
            return;
        }
        tracing::warn!("{what} stream error: {e}");
        let _ = msg_tx.send(Msg::Rebuild);
    }
}
