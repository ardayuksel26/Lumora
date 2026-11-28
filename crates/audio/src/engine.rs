//! Audio engine: cpal streams, mixer, mic DSP thread.
//!
//! Threads:
//! * owner thread ("lumora-audio"): owns the (non-Send) cpal streams, handles
//!   reconfigure / device-loss rebuilds.
//! * cpal output callback: runs the mixer (lock-free, no allocation), publishes the
//!   far-end reference for AEC.
//! * cpal input callback: downmix + resample to 48 kHz mono, push into a ring.
//! * DSP thread ("lumora-mic-dsp"): AEC / NS / AGC / VAD, then calls `on_mic`.

use crate::clock::{self, ClockTracker};
use crate::devices::{find_input, find_output};
use crate::dsp::{FRAME, MicProcessor};
use crate::mixer::{self, Cmd, Mixer};
use crate::resample::StreamResampler;
use crate::{EngineConfig, MicFrame, PlaybackSource};
use anyhow::{Context, anyhow};
use cpal::traits::{DeviceTrait, StreamTrait};
use cpal::{BufferSize, FromSample, Sample, SampleFormat, SizedSample, StreamConfig};
use lumora_proto::media_clock_us;
use parking_lot::Mutex;
use rtrb::{Consumer, Producer, RingBuffer};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

const RATE: u32 = lumora_proto::AUDIO_SAMPLE_RATE;
/// Requested WASAPI buffer for the output stream, in frames (20 ms).
const OUT_BUFFER_FRAMES: u32 = 480;
const PREROLL_FRAMES: usize = 3;

type MicCallback = Box<dyn FnMut(MicFrame) + Send>;

struct Shared {
    muted: AtomicBool,
    deafened: AtomicBool,
    aec: AtomicBool,
    ns: AtomicBool,
    vad: AtomicU32,
    mic_level: AtomicU32,
    out_latency_us: AtomicU64,
    /// Clock offset published by the input callback (see `clock`).
    mic_offset_us: AtomicI64,
    mic_dropped: AtomicU64,
}

enum Msg {
    Reconfigure(EngineConfig, Sender<anyhow::Result<()>>),
    Rebuild,
    Shutdown,
}

struct Inner {
    shared: Arc<Shared>,
    tx: Sender<Msg>,
    cmd_tx: Sender<Cmd>,
    levels: Mutex<HashMap<u64, Arc<AtomicU32>>>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        let _ = self.tx.send(Msg::Shutdown);
        if let Some(h) = self.thread.lock().take() {
            let _ = h.join();
        }
    }
}

/// Cheap, cloneable handle. `Send + Sync`.
#[derive(Clone)]
pub struct AudioEngine {
    inner: Arc<Inner>,
}

impl AudioEngine {
    pub fn start(
        cfg: EngineConfig,
        on_mic: impl FnMut(MicFrame) + Send + 'static,
    ) -> anyhow::Result<Self> {
        let shared = Arc::new(Shared {
            muted: AtomicBool::new(false),
            deafened: AtomicBool::new(false),
            aec: AtomicBool::new(cfg.echo_cancellation),
            ns: AtomicBool::new(cfg.noise_suppression),
            vad: AtomicU32::new(cfg.vad_threshold.clamp(0.0, 1.0).to_bits()),
            mic_level: AtomicU32::new(0),
            out_latency_us: AtomicU64::new(0),
            mic_offset_us: AtomicI64::new(0),
            mic_dropped: AtomicU64::new(0),
        });
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (trash_tx, trash_rx) = mpsc::channel();
        let mixer = Arc::new(Mutex::new(Mixer::new(cmd_rx, trash_tx)));
        let trash_rx = Arc::new(Mutex::new(trash_rx));
        let on_mic: Arc<Mutex<MicCallback>> = Arc::new(Mutex::new(Box::new(on_mic)));
        let (tx, rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();

        let ctx = Ctx { shared: shared.clone(), mixer, trash_rx, on_mic, msg_tx: tx.clone() };
        let handle = thread::Builder::new()
            .name("lumora-audio".into())
            .spawn(move || owner_main(ctx, cfg, rx, ready_tx))
            .context("audio thread")?;
        match ready_rx.recv() {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                let _ = handle.join();
                return Err(e);
            }
            Err(_) => return Err(anyhow!("audio thread died during start")),
        }
        Ok(Self {
            inner: Arc::new(Inner {
                shared,
                tx,
                cmd_tx,
                levels: Mutex::new(HashMap::new()),
                thread: Mutex::new(Some(handle)),
            }),
        })
    }

    /// Switch devices / toggles live. Toggle-only changes are instant; device changes rebuild streams.
    pub fn reconfigure(&self, cfg: EngineConfig) -> anyhow::Result<()> {
        let (rtx, rrx) = mpsc::channel();
        self.inner.tx.send(Msg::Reconfigure(cfg, rtx)).map_err(|_| anyhow!("audio engine stopped"))?;
        rrx.recv().map_err(|_| anyhow!("audio engine stopped"))?
    }

    pub fn add_source(&self, id: u64, source: Box<dyn PlaybackSource>) {
        let level = Arc::new(AtomicU32::new(0));
        self.inner.levels.lock().insert(id, level.clone());
        let _ = self.inner.cmd_tx.send(Cmd::Add { id, source, level });
    }

    pub fn remove_source(&self, id: u64) {
        self.inner.levels.lock().remove(&id);
        let _ = self.inner.cmd_tx.send(Cmd::Remove(id));
    }

    /// 0.0..=2.0, ramped over one callback to avoid clicks.
    pub fn set_source_gain(&self, id: u64, gain: f32) {
        let _ = self.inner.cmd_tx.send(Cmd::Gain(id, gain));
    }

    /// While muted no `MicFrame`s are delivered.
    pub fn set_mic_muted(&self, muted: bool) {
        self.inner.shared.muted.store(muted, Ordering::Relaxed);
    }

    /// Output is silent; sources are still pulled so their buffers keep draining.
    pub fn set_deafened(&self, deafened: bool) {
        self.inner.shared.deafened.store(deafened, Ordering::Relaxed);
    }

    /// Level (0..1, -60..0 dBFS mapped) of what the source played over the last ~50-100 ms.
    pub fn source_level(&self, id: u64) -> f32 {
        self.inner
            .levels
            .lock()
            .get(&id)
            .map(|l| f32::from_bits(l.load(Ordering::Relaxed)))
            .unwrap_or(0.0)
    }

    pub fn mic_level(&self) -> f32 {
        f32::from_bits(self.inner.shared.mic_level.load(Ordering::Relaxed))
    }

    /// Time from `PlaybackSource::fill` until the sample is audible (device buffer + driver).
    pub fn output_latency_us(&self) -> u64 {
        self.inner.shared.out_latency_us.load(Ordering::Relaxed)
    }
}

// ---------------------------------------------------------------------------------------------

#[derive(Clone)]
struct Ctx {
    shared: Arc<Shared>,
    mixer: Arc<Mutex<Mixer>>,
    trash_rx: Arc<Mutex<Receiver<Box<dyn PlaybackSource>>>>,
    on_mic: Arc<Mutex<MicCallback>>,
    msg_tx: Sender<Msg>,
}

struct Streams {
    // field order = drop order: streams first, then the DSP thread.
    _out: Option<cpal::Stream>,
    _inp: Option<cpal::Stream>,
    _dsp: Option<DspHandle>,
}

struct DspHandle {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl Drop for DspHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            h.thread().unpark();
            let _ = h.join();
        }
    }
}

fn owner_main(ctx: Ctx, cfg: EngineConfig, rx: Receiver<Msg>, ready: Sender<anyhow::Result<()>>) {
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

fn error_cb(msg_tx: Sender<Msg>, what: &'static str) -> impl FnMut(cpal::Error) + Send + 'static {
    move |e| {
        if e.kind() == cpal::ErrorKind::Xrun {
            tracing::debug!("{what} xrun");
            return;
        }
        tracing::warn!("{what} stream error: {e}");
        let _ = msg_tx.send(Msg::Rebuild);
    }
}

// ---------------------------------------------------------------------------------------------
// Output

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

fn build_output(ctx: &Ctx, name: Option<&str>) -> anyhow::Result<(cpal::Stream, Consumer<f32>)> {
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

// ---------------------------------------------------------------------------------------------
// Input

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

fn build_input(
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

// ---------------------------------------------------------------------------------------------
// DSP thread

fn dsp_main(ctx: Ctx, stop: Arc<AtomicBool>, mut mic: Consumer<f32>, mut far: Consumer<f32>) {
    raise_priority();
    let sh = &ctx.shared;
    let mut proc = MicProcessor::new(sh.aec.load(Ordering::Relaxed), sh.ns.load(Ordering::Relaxed));
    let mut consumed: u64 = 0;
    let mut frame = vec![0.0f32; FRAME];
    let mut preroll: VecDeque<(Vec<f32>, u64)> = VecDeque::with_capacity(PREROLL_FRAMES + 1);
    let mut was_muted = false;
    let mut counter = 0u32;

    while !stop.load(Ordering::Relaxed) {
        // drop removed sources here, away from the audio thread
        if let Some(rx) = ctx.trash_rx.try_lock() {
            while rx.try_recv().is_ok() {}
        }

        let aec = sh.aec.load(Ordering::Relaxed);
        let ns = sh.ns.load(Ordering::Relaxed);
        proc.set_toggles(aec, ns);
        let muted = sh.muted.load(Ordering::Relaxed);
        let vad_t = f32::from_bits(sh.vad.load(Ordering::Relaxed));

        // far-end first
        while far.slots() >= FRAME {
            for s in frame.iter_mut() {
                *s = far.pop().unwrap_or(0.0);
            }
            if aec {
                proc.process_render(&frame);
            }
        }

        while mic.slots() >= FRAME {
            for s in frame.iter_mut() {
                *s = mic.pop().unwrap_or(0.0);
            }
            let idx = consumed + sh.mic_dropped.load(Ordering::Relaxed);
            consumed += FRAME as u64;
            if muted {
                was_muted = true;
                sh.mic_level.store(0, Ordering::Relaxed);
                continue;
            }
            if was_muted {
                was_muted = false;
                proc.vad = Default::default();
                preroll.clear();
            }
            counter = counter.wrapping_add(1);
            if counter.is_multiple_of(20) && aec {
                let lat_ms = (sh.out_latency_us.load(Ordering::Relaxed) / 1000) as i32;
                proc.set_delay_ms(lat_ms + 15);
            }
            let info = proc.process_capture(&mut frame, true);
            let lvl = mixer::level_from_rms(10f32.powf(info.rms_db / 20.0));
            let prev = f32::from_bits(sh.mic_level.load(Ordering::Relaxed));
            let smoothed = if lvl > prev { lvl } else { prev * 0.85 + lvl * 0.15 };
            sh.mic_level.store(smoothed.to_bits(), Ordering::Relaxed);

            let ts = clock::timestamp_us(sh.mic_offset_us.load(Ordering::Relaxed), idx);
            let was_active = proc.vad.active;
            let (deliver, voice) = proc.gate(vad_t, &info);
            let mut cb = ctx.on_mic.lock();
            if deliver {
                if vad_t > 0.0 && !was_active {
                    // gate just opened: replay the last few frames so word onsets are not clipped
                    for (s, t) in preroll.drain(..) {
                        cb(MicFrame { samples: s, timestamp_us: t, voice_active: true, level: lvl });
                    }
                }
                cb(MicFrame { samples: frame.clone(), timestamp_us: ts, voice_active: voice, level: lvl });
            } else {
                if preroll.len() == PREROLL_FRAMES {
                    preroll.pop_front();
                }
                preroll.push_back((frame.clone(), ts));
            }
        }
        thread::park_timeout(Duration::from_millis(10));
    }
}

#[cfg(windows)]
fn raise_priority() {
    use windows::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
    };
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
    }
}

#[cfg(not(windows))]
fn raise_priority() {}

#[allow(dead_code)]
fn _assert_sized<T: SizedSample>() {}
