//! Input stream: downmix + resample to 48 kHz mono into the DSP ring.

use super::*;
use super::owner::error_cb;

struct InputState {
    ch: usize,
    mono: Vec<f32>,
    resampled: Vec<f32>,
    rs: StreamResampler,
    prod: Producer<f32>,
    shared: Arc<Shared>,
    clock: ClockTracker,
    n: u64,
    dsp: thread::Thread,
}

impl InputState {
    fn push<T: Sample>(&mut self, data: &[T], info: &cpal::InputCallbackInfo)
    where
        f32: FromSample<T>,
    {
        self.mono.clear();
        if self.ch == 1 {
            self.mono.extend(data.iter().map(|&s| f32::from_sample(s)));
        } else {
            let inv = 1.0 / self.ch as f32;
            for f in data.chunks_exact(self.ch) {
                self.mono.push(f.iter().map(|&s| f32::from_sample(s)).sum::<f32>() * inv);
            }
        }
        self.resampled.clear();
        self.rs.process(&self.mono, &mut self.resampled);
        if self.resampled.is_empty() {
            return;
        }
        let ts = info.timestamp();
        let lag = ts.callback.saturating_duration_since(ts.capture).as_micros() as u64;
        let capture_us = media_clock_us().saturating_sub(lag);
        let off = self.clock.observe(self.n, capture_us);
        self.shared.mic_offset_us.store(off, Ordering::Relaxed);
        let mut dropped = 0u64;
        for &s in &self.resampled {
            if self.prod.push(s).is_err() {
                dropped += 1;
            }
        }
        if dropped > 0 {
            self.shared.mic_dropped.fetch_add(dropped, Ordering::Relaxed);
        }
        self.n += self.resampled.len() as u64;
        self.dsp.unpark();
    }
}

pub(super) fn build_input(
    ctx: &Ctx,
    name: Option<&str>,
    prod: Producer<f32>,
    dsp: thread::Thread,
) -> anyhow::Result<cpal::Stream> {
    let t0 = std::time::Instant::now();
    let dev = find_input(name).ok_or_else(|| anyhow!("no input device"))?;
    tracing::debug!("find_input {:?}", t0.elapsed());
    let dname = crate::devices::device_name(&dev);
    let def = dev.default_input_config().map_err(|e| anyhow!("default input config: {e}"))?;
    tracing::debug!("default_input_config {:?}", t0.elapsed());
    let conf = StreamConfig {
        channels: def.channels(),
        sample_rate: def.sample_rate(),
        buffer_size: BufferSize::Default,
    };
    let fmt = def.sample_format();
    let st = InputState {
        ch: conf.channels as usize,
        mono: Vec::with_capacity(8192),
        resampled: Vec::with_capacity(8192),
        rs: StreamResampler::new(conf.sample_rate, RATE, 1)?,
        prod,
        shared: ctx.shared.clone(),
        clock: ClockTracker::new(),
        n: 0,
        dsp,
    };
    let err = error_cb(ctx.msg_tx.clone(), "input");
    macro_rules! build {
        ($t:ty) => {{
            let mut st = st;
            dev.build_input_stream::<$t, _, _>(conf, move |d, i| st.push(d, i), err, None)
        }};
    }
    let stream = match fmt {
        SampleFormat::F32 => build!(f32),
        SampleFormat::I16 => build!(i16),
        SampleFormat::I32 => build!(i32),
        other => return Err(anyhow!("unsupported input sample format {other:?}")),
    }
    .map_err(|e| anyhow!("input device '{dname}': {e}"))?;
    tracing::debug!("build_input_stream {:?}", t0.elapsed());
    stream.play().map_err(|e| anyhow!("play: {e}"))?;
    tracing::info!("input '{dname}': {} ch @ {} Hz ({fmt:?})", conf.channels, conf.sample_rate);
    Ok(stream)
}
