//! DSP thread: AEC / NS / AGC / VAD on the mic ring, then the `on_mic` callback.

use super::*;

pub(super) fn dsp_main(ctx: Ctx, stop: Arc<AtomicBool>, mut mic: Consumer<f32>, mut far: Consumer<f32>) {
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
