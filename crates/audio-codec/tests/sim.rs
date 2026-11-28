//! Simulated-network tests (virtual clock, no sleeping).

use lumora_audio_codec::{AudioEncoder, JitterStats, jitter_buffer};
use lumora_proto::{AudioKind, AudioPacket};
use std::f32::consts::PI;
use std::time::Instant;

const SR: f32 = 48_000.0;
const PTS0: u64 = 1_000_000;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn f(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// 440 Hz sine, amplitude 0.5, gated by `active(t_s)`.
fn tone(n0: usize, n: usize, ch: usize, active: &dyn Fn(f32) -> bool) -> Vec<f32> {
    let mut v = Vec::with_capacity(n * ch);
    for i in n0..n0 + n {
        let t = i as f32 / SR;
        let s = if active(t) {
            0.5 * (2.0 * PI * 440.0 * t).sin()
        } else {
            0.0
        };
        for _ in 0..ch {
            v.push(s);
        }
    }
    v
}

fn encode(
    enc: &mut AudioEncoder,
    secs: f32,
    ch: usize,
    chunk: usize,
    pts0: u64,
    active: &dyn Fn(f32) -> bool,
) -> Vec<AudioPacket> {
    let total = (secs * SR) as usize;
    let mut out = Vec::new();
    let mut n = 0;
    while n + chunk <= total {
        let pcm = tone(n, chunk, ch, active);
        out.extend(enc.push(&pcm, pts0 + (n as u64 * 1_000_000 / 48_000)));
        n += chunk;
    }
    out
}

struct Net {
    jitter_us: f64,
    loss: f64,
    base_us: u64,
}

struct SimResult {
    left: Vec<f32>,
    pts: Vec<Option<u64>>,
    mid_stats: JitterStats,
}

/// Deliver `packets` through the simulated network and pull 10 ms per tick.
fn simulate(kind: AudioKind, packets: &[AudioPacket], net: &Net, ticks: usize, seed: u64) -> SimResult {
    let mut rng = Rng(seed);
    let mut arr: Vec<(u64, AudioPacket)> = Vec::new();
    for p in packets {
        if rng.f() < net.loss {
            continue;
        }
        let send = p.pts_us + 20_000;
        let a = send + net.base_us + (rng.f() * net.jitter_us) as u64;
        arr.push((a, p.clone()));
    }
    arr.sort_by_key(|x| x.0);
    let (prod, mut cons) = jitter_buffer(kind);
    let mut idx = 0;
    let mut left = Vec::new();
    let mut pts = Vec::new();
    let mut buf = vec![0.0f32; 960];
    let mut mid_stats = JitterStats::default();
    for k in 0..ticks {
        if k == 470 {
            mid_stats = cons.stats();
        }
        let t = PTS0 + k as u64 * 10_000;
        while idx < arr.len() && arr[idx].0 <= t {
            prod.push_at(arr[idx].1.clone(), arr[idx].0);
            idx += 1;
        }
        pts.push(cons.playout_pts_us());
        cons.fill(&mut buf);
        left.extend(buf.iter().step_by(2));
    }
    SimResult {
        left,
        pts,
        mid_stats,
    }
}

fn goertzel_amp(x: &[f32], freq: f32) -> f32 {
    let w = 2.0 * PI as f64 * freq as f64 / SR as f64;
    let (mut re, mut im) = (0.0f64, 0.0f64);
    for (i, s) in x.iter().enumerate() {
        re += *s as f64 * (w * i as f64).cos();
        im += *s as f64 * (w * i as f64).sin();
    }
    (2.0 * (re * re + im * im).sqrt() / x.len() as f64) as f32
}

fn longest_silence_ms(x: &[f32]) -> f32 {
    let (mut best, mut run) = (0, 0);
    for s in x {
        if s.abs() < 1e-3 {
            run += 1;
            best = best.max(run);
        } else {
            run = 0;
        }
    }
    best as f32 / 48.0
}

fn check_network_case(kind: AudioKind) {
    let (mut enc, ch, chunk) = match kind {
        AudioKind::Voice => (AudioEncoder::voice().unwrap(), 1, 480),
        AudioKind::Stream => (AudioEncoder::stream().unwrap(), 2, 1024),
    };
    let packets = encode(&mut enc, 5.0, ch, chunk, PTS0, &|_| true);
    let bytes: usize = packets.iter().map(|p| p.data.len()).sum();
    println!(
        "{kind:?}: {} packets, {:.1} kbps",
        packets.len(),
        bytes as f32 * 8.0 / 5.0 / 1000.0
    );
    let net = Net {
        jitter_us: 60_000.0,
        loss: 0.05,
        base_us: 15_000,
    };
    let r = simulate(kind, &packets, &net, 560, 12345);
    let win = &r.left[48_000..48_000 * 5 - 24_000];
    let amp = goertzel_amp(win, 440.0);
    let sil = longest_silence_ms(win);
    let st = r.mid_stats;
    println!("{kind:?}: amp440={amp:.3} longest_silence={sil:.1}ms stats={st:?}");
    assert!(amp > 0.38, "tone too weak: {amp}");
    assert!(amp < 0.6);
    assert!(sil < 12.0, "silence run {sil} ms");
    let p: Vec<u64> = r.pts.iter().flatten().copied().collect();
    assert!(p.len() > 400);
    let span = (p[p.len() - 1] - p[0]) as f64 / (p.len() - 1) as f64;
    println!("{kind:?}: mean pts step {span:.0} us over {} ticks", p.len());
    assert!((span - 10_000.0).abs() < 300.0, "mean step {span}");
    let bad = p
        .windows(2)
        .filter(|w| !(2_000..=18_000).contains(&(w[1] as i64 - w[0] as i64)))
        .count();
    println!("{kind:?}: irregular pts steps: {bad}");
    assert!(bad < 10, "{bad} irregular pts steps");
    let k = 470;
    let lat = (PTS0 + k as u64 * 10_000) as i64 - r.pts[k].unwrap() as i64;
    println!("{kind:?}: playout latency vs capture {} ms", lat / 1000);
    let (lo, hi) = if kind == AudioKind::Voice {
        (20.0, 200.0)
    } else {
        (40.0, 300.0)
    };
    assert!(st.target_delay_ms >= lo && st.target_delay_ms <= hi);
    assert!(st.buffered_ms <= hi + 60.0, "buffered {}", st.buffered_ms);
    assert!(st.concealed_pct < 20.0);
}

#[test]
fn voice_jitter_loss() {
    check_network_case(AudioKind::Voice);
}

#[test]
fn stream_jitter_loss() {
    check_network_case(AudioKind::Stream);
}

#[test]
fn voice_dtx_resume() {
    let mut enc = AudioEncoder::voice().unwrap();
    // speech 0-1 s, silence 1-3 s, speech 3-4 s
    let active = |t: f32| !(1.0..3.0).contains(&t);
    let packets = encode(&mut enc, 4.0, 1, 480, PTS0, &active);
    let in_silence = packets
        .iter()
        .filter(|p| (PTS0 + 1_300_000..PTS0 + 3_000_000).contains(&p.pts_us))
        .count();
    println!(
        "DTX: {} packets total, {in_silence} during 1.3-3.0 s of silence",
        packets.len()
    );
    for p in packets.iter().filter(|p| (PTS0 + 1_000_000..PTS0 + 3_000_000).contains(&p.pts_us)) {
        println!("  silence-period packet pts+{}ms len {}", (p.pts_us - PTS0) / 1000, p.data.len());
    }
    assert!(in_silence <= 6, "DTX not effective: {in_silence}");
    let net = Net {
        jitter_us: 10_000.0,
        loss: 0.0,
        base_us: 10_000,
    };
    let r = simulate(AudioKind::Voice, &packets, &net, 440, 7);
    let mid = &r.left[48_000 * 2 - 9_600..48_000 * 3 - 9_600];
    let peak = mid.iter().fold(0.0f32, |a, b| a.max(b.abs()));
    assert!(peak < 0.02, "noise during DTX silence: {peak}");
    let first = packets
        .iter()
        .find(|p| p.pts_us >= PTS0 + 3_000_000)
        .unwrap();
    let arrival_tick = ((first.pts_us + 20_000 + 10_000 - PTS0) / 10_000) as usize;
    let out_tick = (arrival_tick..440)
        .find(|&k| r.left[k * 480..(k + 1) * 480].iter().any(|s| s.abs() > 0.1))
        .expect("speech never resumed");
    let delay_ms = (out_tick - arrival_tick) * 10;
    println!("DTX: speech audible {delay_ms} ms after first resumed packet arrival");
    assert!(delay_ms <= 100);
    let tail = &r.left[48_000 * 3 + 48_000 / 2..48_000 * 4 - 4_800];
    assert!(goertzel_amp(tail, 440.0) > 0.4);
}

#[test]
fn sender_restart() {
    let mut a = AudioEncoder::voice().unwrap();
    let p1 = encode(&mut a, 2.0, 1, 480, PTS0, &|_| true);
    let mut b = AudioEncoder::voice().unwrap();
    // Restarted process: seq from 0, media clock restarted near 0.
    let p2 = encode(&mut b, 2.0, 1, 480, 50_000, &|_| true);
    let (prod, mut cons) = jitter_buffer(AudioKind::Voice);
    let mut buf = vec![0.0; 960];
    let mut left = Vec::new();
    let mut all: Vec<(u64, AudioPacket)> =
        p1.into_iter().map(|p| (p.pts_us + 30_000, p)).collect();
    for p in p2 {
        all.push((PTS0 + 2_000_000 + (p.pts_us - 50_000) + 30_000, p));
    }
    let mut idx = 0;
    for k in 0..420 {
        let t = PTS0 + k as u64 * 10_000;
        while idx < all.len() && all[idx].0 <= t {
            prod.push_at(all[idx].1.clone(), all[idx].0);
            idx += 1;
        }
        cons.fill(&mut buf);
        left.extend(buf.iter().step_by(2));
    }
    let tail = &left[48_000 * 3..48_000 * 4];
    let amp = goertzel_amp(tail, 440.0);
    println!("restart: amp after restart {amp:.3}, stats {:?}", cons.stats());
    assert!(amp > 0.45);
}

#[test]
fn cost_and_bitrate() {
    for (kind, ch) in [(AudioKind::Voice, 1usize), (AudioKind::Stream, 2)] {
        let mut enc = if ch == 1 {
            AudioEncoder::voice().unwrap()
        } else {
            AudioEncoder::stream().unwrap()
        };
        // speech/music-ish: harmonics + slow AM + noise
        let mut rng = Rng(99);
        let total = 48_000 * 10;
        let mut pcm = Vec::with_capacity(total * ch);
        for i in 0..total {
            let t = i as f32 / SR;
            let am = 0.5 + 0.5 * (2.0 * PI * 3.0 * t).sin();
            let mut s = 0.0;
            for h in 1..8 {
                s += (2.0 * PI * 140.0 * h as f32 * t).sin() / h as f32;
            }
            let s = 0.25 * am * s + 0.02 * (rng.f() as f32 - 0.5);
            for _ in 0..ch {
                pcm.push(s);
            }
        }
        let t0 = Instant::now();
        let mut packets = Vec::new();
        for (i, c) in pcm.chunks(480 * ch).enumerate() {
            packets.extend(enc.push(c, PTS0 + i as u64 * 10_000));
        }
        let enc_t = t0.elapsed();
        let bytes: usize = packets.iter().map(|p| p.data.len()).sum();
        let (prod, mut cons) = jitter_buffer(kind);
        for p in &packets {
            prod.push_at(p.clone(), p.pts_us + 20_000);
        }
        let t1 = Instant::now();
        let mut buf = vec![0.0; 960];
        for _ in 0..1000 {
            cons.fill(&mut buf);
        }
        let dec_t = t1.elapsed();
        println!(
            "{kind:?}: {:.1} kbps, encode {:.1} us/frame, decode+jitter {:.1} us/10ms pull ({} packets)",
            bytes as f32 * 8.0 / 10.0 / 1000.0,
            enc_t.as_micros() as f32 / packets.len() as f32,
            dec_t.as_micros() as f32 / 1000.0,
            packets.len()
        );
    }
}

#[test]
fn clean_network_baseline() {
    for kind in [AudioKind::Voice, AudioKind::Stream] {
        let (mut enc, ch, chunk) = match kind {
            AudioKind::Voice => (AudioEncoder::voice().unwrap(), 1, 480),
            AudioKind::Stream => (AudioEncoder::stream().unwrap(), 2, 1024),
        };
        let packets = encode(&mut enc, 5.0, ch, chunk, PTS0, &|_| true);
        let net = Net {
            jitter_us: 2_000.0,
            loss: 0.0,
            base_us: 5_000,
        };
        let r = simulate(kind, &packets, &net, 560, 1);
        let amp = goertzel_amp(&r.left[48_000..48_000 * 4], 440.0);
        println!("{kind:?} clean: amp440={amp:.3} stats={:?}", r.mid_stats);
        assert!(amp > 0.45, "{kind:?} clean amp {amp}");
        assert!(r.mid_stats.concealed_pct < 1.0);
    }
}
