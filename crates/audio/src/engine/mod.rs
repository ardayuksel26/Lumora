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

mod dsp_thread;
mod input;
mod output;
mod owner;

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
            .spawn(move || owner::owner_main(ctx, cfg, rx, ready_tx))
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
