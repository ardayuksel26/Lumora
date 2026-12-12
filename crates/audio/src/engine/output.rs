//! Output stream: mixer rendering into the device format.

use super::*;
use super::owner::error_cb;

/// Renders mixer output into whatever the device wants.
struct OutputRenderer {
    ctx: Ctx,
    far: Producer<f32>,
    channels: usize,
    /// None = device is 48 kHz stereo: mix straight into the device buffer.
    adapt: Option<OutAdapter>,
}

struct OutAdapter {
    rs: StreamResampler,
    block: Vec<f32>,
    stage: VecDeque<f32>, // stereo at device rate
    tmp: Vec<f32>,
}

impl OutputRenderer {
    fn mix_block(&mut self, buf: &mut [f32]) {
        let deaf = self.ctx.shared.deafened.load(Ordering::Relaxed);
        match self.ctx.mixer.try_lock() {
            Some(mut m) => m.mix(buf, deaf),
            None => buf.fill(0.0),
        }
        if self.ctx.shared.aec.load(Ordering::Relaxed) {
            for f in buf.chunks_exact(2) {
                let _ = self.far.push((f[0] + f[1]) * 0.5);
            }
        }
    }

    fn render(&mut self, out: &mut [f32]) {
        if self.adapt.is_none() {
            self.mix_block(out);
            return;
        }
        let ch = self.channels;
        let frames = out.len() / ch;
        let mut ad = self.adapt.take().unwrap();
        while ad.stage.len() < frames * 2 {
            ad.block.clear();
            ad.block.resize(FRAME * 2, 0.0);
            let mut blk = std::mem::take(&mut ad.block);
            self.mix_block(&mut blk);
            ad.tmp.clear();
            ad.rs.process(&blk, &mut ad.tmp);
            ad.stage.extend(ad.tmp.iter());
            ad.block = blk;
        }
        for f in out.chunks_exact_mut(ch) {
            let l = ad.stage.pop_front().unwrap_or(0.0);
            let r = ad.stage.pop_front().unwrap_or(0.0);
            match ch {
                1 => f[0] = (l + r) * 0.5,
                _ => {
                    f[0] = l;
                    f[1] = r;
                    for x in &mut f[2..] {
                        *x = 0.0;
                    }
                }
            }
        }
        self.adapt = Some(ad);
    }
}

pub(super) fn build_output(ctx: &Ctx, name: Option<&str>) -> anyhow::Result<(cpal::Stream, Consumer<f32>)> {
    let dev = find_output(name).ok_or_else(|| anyhow!("no output device"))?;
    let dname = crate::devices::device_name(&dev);

    // 1) exactly what we want: 48 kHz stereo f32 (WASAPI converts) with a small buffer;
    // 2) same with the default buffer; 3) device native format through our own adapter.
    let want = |buf| StreamConfig { channels: 2, sample_rate: RATE, buffer_size: buf };
    let mut attempts = vec![want(BufferSize::Fixed(OUT_BUFFER_FRAMES)), want(BufferSize::Default)];
    if let Ok(def) = dev.default_output_config() {
        if def.channels() != 2 || def.sample_rate() != RATE {
            attempts.push(StreamConfig {
                channels: def.channels(),
                sample_rate: def.sample_rate(),
                buffer_size: BufferSize::Default,
            });
        }
    }
    let mut last_err = anyhow!("no config");
    for conf in attempts {
        let direct = conf.channels == 2 && conf.sample_rate == RATE;
        let adapt = if direct {
            None
        } else {
            Some(OutAdapter {
                rs: StreamResampler::new(RATE, conf.sample_rate, 2)?,
                block: Vec::new(),
                stage: VecDeque::with_capacity(8192),
                tmp: Vec::with_capacity(4096),
            })
        };
        let (far_prod, far_cons) = RingBuffer::<f32>::new(RATE as usize);
        let mut renderer = OutputRenderer {
            ctx: ctx.clone(),
            far: far_prod,
            channels: conf.channels as usize,
            adapt,
        };
        let shared = ctx.shared.clone();
        let res = dev.build_output_stream::<f32, _, _>(
            conf,
            move |data, info| {
                let ts = info.timestamp();
                let lat = ts.playback.saturating_duration_since(ts.callback);
                shared.out_latency_us.store(lat.as_micros() as u64, Ordering::Relaxed);
                renderer.render(data);
            },
            error_cb(ctx.msg_tx.clone(), "output"),
            None,
        );
        match res {
            Ok(stream) => {
                stream.play().map_err(|e| anyhow!("play: {e}"))?;
                tracing::info!(
                    "output '{dname}': {} ch @ {} Hz, buffer {:?}",
                    conf.channels,
                    conf.sample_rate,
                    conf.buffer_size
                );
                return Ok((stream, far_cons));
            }
            Err(e) => {
                tracing::debug!("output config {conf:?} failed: {e}");
                last_err = anyhow!("{e}");
            }
        }
    }
    Err(last_err.context(format!("output device '{dname}'")))
}
