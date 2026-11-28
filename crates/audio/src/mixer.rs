//! Output mixer: sums sources, applies gains, soft-clips, tracks per-source levels.
//! Owned by the audio callback; control happens through a command channel, so the
//! audio thread never takes a contended lock.

use crate::PlaybackSource;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, Sender};

/// Level window in frames (50 ms at 48 kHz).
const LEVEL_WINDOW: usize = 2400;

pub enum Cmd {
    Add { id: u64, source: Box<dyn PlaybackSource>, level: Arc<AtomicU32> },
    Remove(u64),
    Gain(u64, f32),
}

struct Slot {
    id: u64,
    source: Box<dyn PlaybackSource>,
    gain: f32,
    target: f32,
    level: Arc<AtomicU32>,
    acc: f64,
    acc_frames: usize,
}

pub struct Mixer {
    slots: Vec<Slot>,
    scratch: Vec<f32>,
    rx: Receiver<Cmd>,
    trash: Sender<Box<dyn PlaybackSource>>,
}

/// dBFS-mapped meter value: -60 dB -> 0.0, 0 dB -> 1.0.
pub fn level_from_rms(rms: f32) -> f32 {
    if rms <= 1e-6 {
        return 0.0;
    }
    ((20.0 * rms.log10() + 60.0) / 60.0).clamp(0.0, 1.0)
}

/// Transparent below 0.8, smooth saturation to +-1.0 above.
#[inline]
pub fn soft_clip(x: f32) -> f32 {
    const T: f32 = 0.8;
    let a = x.abs();
    if a <= T {
        x
    } else {
        x.signum() * (T + (1.0 - T) * ((a - T) / (1.0 - T)).tanh())
    }
}

impl Mixer {
    pub fn new(rx: Receiver<Cmd>, trash: Sender<Box<dyn PlaybackSource>>) -> Self {
        Self { slots: Vec::new(), scratch: vec![0.0; 16384], rx, trash }
    }

    pub fn apply(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Add { id, source, level } => {
                if let Some(pos) = self.slots.iter().position(|s| s.id == id) {
                    let old = self.slots.remove(pos);
                    let _ = self.trash.send(old.source);
                }
                self.slots.push(Slot { id, source, gain: 1.0, target: 1.0, level, acc: 0.0, acc_frames: 0 });
            }
            Cmd::Remove(id) => {
                if let Some(pos) = self.slots.iter().position(|s| s.id == id) {
                    let old = self.slots.remove(pos);
                    old.level.store(0, Ordering::Relaxed);
                    let _ = self.trash.send(old.source);
                }
            }
            Cmd::Gain(id, g) => {
                if let Some(s) = self.slots.iter_mut().find(|s| s.id == id) {
                    s.target = g.clamp(0.0, 2.0);
                }
            }
        }
    }

    /// Fill `out` (interleaved stereo). Sources are always pulled; if `silent`, the result is zeroed.
    pub fn mix(&mut self, out: &mut [f32], silent: bool) {
        while let Ok(cmd) = self.rx.try_recv() {
            self.apply(cmd);
        }
        out.fill(0.0);
        let n = out.len() & !1;
        if self.scratch.len() < n {
            self.scratch.resize(n, 0.0); // only on unusually large callbacks
        }
        let frames = n / 2;
        for s in &mut self.slots {
            let buf = &mut self.scratch[..n];
            buf.fill(0.0);
            s.source.fill(buf);
            let (g0, g1) = (s.gain, s.target);
            let mut e = 0.0f64;
            if g0 == g1 {
                for (o, &x) in out[..n].iter_mut().zip(buf.iter()) {
                    let v = x * g0;
                    *o += v;
                    e += (v * v) as f64;
                }
            } else {
                let step = (g1 - g0) / frames.max(1) as f32;
                for (i, (o, &x)) in out[..n].iter_mut().zip(buf.iter()).enumerate() {
                    let v = x * (g0 + step * (i / 2) as f32);
                    *o += v;
                    e += (v * v) as f64;
                }
                s.gain = g1;
            }
            s.acc += e;
            s.acc_frames += frames;
            if s.acc_frames >= LEVEL_WINDOW {
                let rms = (s.acc / (s.acc_frames * 2) as f64).sqrt() as f32;
                s.level.store(level_from_rms(rms).to_bits(), Ordering::Relaxed);
                s.acc = 0.0;
                s.acc_frames = 0;
            }
        }
        if silent {
            out.fill(0.0);
        } else {
            for v in out[..n].iter_mut() {
                *v = soft_clip(*v);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    struct Const(f32);
    impl PlaybackSource for Const {
        fn fill(&mut self, out: &mut [f32]) {
            out.fill(self.0);
        }
    }

    fn mixer() -> (Mixer, Sender<Cmd>, std::sync::mpsc::Receiver<Box<dyn PlaybackSource>>) {
        let (tx, rx) = channel();
        let (ttx, trx) = channel();
        (Mixer::new(rx, ttx), tx, trx)
    }

    fn add(tx: &Sender<Cmd>, id: u64, v: f32) -> Arc<AtomicU32> {
        let level = Arc::new(AtomicU32::new(0));
        tx.send(Cmd::Add { id, source: Box::new(Const(v)), level: level.clone() }).unwrap();
        level
    }

    #[test]
    fn sums_sources() {
        let (mut m, tx, _t) = mixer();
        add(&tx, 1, 0.2);
        add(&tx, 2, 0.3);
        let mut out = vec![0.0; 64];
        m.mix(&mut out, false);
        assert!(out.iter().all(|&x| (x - 0.5).abs() < 1e-6));
    }

    #[test]
    fn gain_ramps_then_holds() {
        let (mut m, tx, _t) = mixer();
        add(&tx, 1, 0.5);
        tx.send(Cmd::Gain(1, 0.0)).unwrap();
        let mut out = vec![0.0; 960];
        m.mix(&mut out, false);
        assert!(out[0] > out[900] && out[900] > 0.0);
        m.mix(&mut out, false);
        assert!(out.iter().all(|&x| x == 0.0));
    }

    #[test]
    fn soft_clip_bounds_and_transparent() {
        assert_eq!(soft_clip(0.5), 0.5);
        assert!(soft_clip(5.0) <= 1.0 && soft_clip(5.0) > 0.99);
        assert!(soft_clip(-5.0) >= -1.0);
        assert!(soft_clip(0.9) > 0.8 && soft_clip(0.9) < 0.9);
    }

    #[test]
    fn deafened_silences_but_pulls_and_measures() {
        let (mut m, tx, _t) = mixer();
        let lvl = add(&tx, 1, 0.5);
        let mut out = vec![1.0; 9600];
        m.mix(&mut out, true);
        assert!(out.iter().all(|&x| x == 0.0));
        assert!(f32::from_bits(lvl.load(Ordering::Relaxed)) > 0.5);
    }

    #[test]
    fn level_mapping() {
        assert_eq!(level_from_rms(0.0), 0.0);
        assert!((level_from_rms(1.0) - 1.0).abs() < 1e-6);
        assert!((level_from_rms(0.001) - 0.0).abs() < 1e-3);
        assert!((level_from_rms(0.0316) - 0.5).abs() < 0.01);
    }

    #[test]
    fn remove_sends_source_to_trash() {
        let (mut m, tx, trash) = mixer();
        let lvl = add(&tx, 7, 0.5);
        let mut out = vec![0.0; 9600];
        m.mix(&mut out, false);
        tx.send(Cmd::Remove(7)).unwrap();
        m.mix(&mut out, false);
        assert!(trash.try_recv().is_ok());
        assert!(out.iter().all(|&x| x == 0.0));
        assert_eq!(lvl.load(Ordering::Relaxed), 0);
    }
}
