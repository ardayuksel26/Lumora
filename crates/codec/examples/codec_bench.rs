//! Prints available backends and encode/decode timings.
//! Run: cargo run --release -p lumora-codec --example codec_bench
use lumora_codec::{
    DecBackend, Decoder, Encoder, EncoderBackend, EncoderConfig, bench_convert_ms,
    recommended_bitrate_kbps,
};
use lumora_proto::{CapturedFrame, VideoCodec};
use std::time::Instant;

fn make_base(w: u32, h: u32) -> CapturedFrame {
    let mut data = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let i = ((y * w + x) * 4) as usize;
            // gradient + fine texture so the encoder has real work (movie-ish detail)
            let tex = ((x * 7 + y * 13) % 29) as u8;
            data[i] = (x * 255 / w) as u8 / 2 + tex;
            data[i + 1] = (y * 255 / h) as u8 / 2 + tex;
            data[i + 2] = 90 + tex;
            data[i + 3] = 255;
        }
    }
    CapturedFrame {
        width: w,
        height: h,
        stride: w * 4,
        data,
        timestamp_us: 0,
    }
}

fn draw(base: &CapturedFrame, out: &mut CapturedFrame, n: u32) {
    out.data.copy_from_slice(&base.data);
    let (w, h) = (base.width, base.height);
    let size = h / 5;
    let x0 = (n * 31) % (w - size);
    let y0 = (n * 11) % (h - size);
    for y in y0..y0 + size {
        let row = (y * w + x0) as usize * 4;
        out.data[row..row + size as usize * 4].fill(235);
    }
    out.timestamp_us = n as u64 * 1_000_000 / 60;
}

fn main() {
    let (w0, h0) = (1920, 1080);
    let probe_cfg = EncoderConfig {
        codec: VideoCodec::H264,
        width: w0,
        height: h0,
        fps: 60,
        bitrate_kbps: 8000,
    };
    let convert_only = std::env::var("BENCH_CONVERT_ONLY").is_ok();
    println!("== available encoder backends ==");
    let mut avail = Vec::new();
    for b in EncoderBackend::ALL.into_iter().filter(|_| !convert_only) {
        match Encoder::with_backend(probe_cfg.clone(), b) {
            Ok(e) => {
                println!("  OK    {:?}: {}", b, e.backend_name());
                avail.push(b);
            }
            Err(e) => println!(
                "  FAIL  {:?}: {}",
                b,
                format!("{e:#}").lines().last().unwrap_or("")
            ),
        }
    }
    println!("== decoders ==");
    for d in [DecBackend::D3d11va, DecBackend::Software] {
        match Decoder::with_backend(d) {
            Ok(x) => println!("  OK    {:?}: {}", d, x.backend_name()),
            Err(e) => println!("  FAIL  {d:?}: {e:#}"),
        }
    }
    println!(
        "  default: {}",
        Decoder::new(VideoCodec::H264).unwrap().backend_name()
    );
    println!();

    for (w, h) in [(1920u32, 1080u32), (2560, 1440)] {
        let base = make_base(w, h);
        let mut cur = base.clone();
        let conv = bench_convert_ms(&base, w, h, 30).unwrap();
        let conv_down = if h > 1080 {
            bench_convert_ms(&base, 1920, 1080, 30).ok()
        } else {
            None
        };
        println!(
            "#### {w}x{h}@60 (BGRA->NV12 conversion alone: {conv:.2} ms{})",
            conv_down
                .map(|d| format!(", scaled to 1080p: {d:.2} ms"))
                .unwrap_or_default()
        );
        if std::env::var("BENCH_CONVERT_ONLY").is_ok() {
            continue;
        }
        println!(
            "{:<28} {:>8} {:>8} {:>10} {:>10} | {:>10} {:>10}",
            "backend", "enc avg", "enc max", "pkt avg KB", "key KB", "hw dec ms", "sw dec ms"
        );
        for &b in &avail {
            let cfg = EncoderConfig {
                codec: VideoCodec::H264,
                width: w,
                height: h,
                fps: 60,
                bitrate_kbps: recommended_bitrate_kbps(w, h, 60),
            };
            let mut enc = match Encoder::with_backend(cfg, b) {
                Ok(e) => e,
                Err(e) => {
                    println!("{b:?}: {e:#}");
                    continue;
                }
            };
            let n_frames = 180;
            let mut times = Vec::new();
            let mut pkts = Vec::new();
            for n in 0..n_frames {
                draw(&base, &mut cur, n);
                let t = Instant::now();
                let p = enc.encode(&cur, false).unwrap();
                times.push(t.elapsed().as_secs_f64() * 1000.0);
                pkts.extend(p);
            }
            // skip the first 10 frames (warm-up) for timing stats
            let t = &times[10..];
            let avg = t.iter().sum::<f64>() / t.len() as f64;
            let max = t.iter().cloned().fold(0.0, f64::max);
            let key = pkts
                .iter()
                .find(|p| p.keyframe)
                .map(|p| p.data.len())
                .unwrap_or(0);
            let deltas: Vec<_> = pkts.iter().filter(|p| !p.keyframe).collect();
            let avg_pkt = deltas.iter().map(|p| p.data.len()).sum::<usize>() as f64
                / deltas.len().max(1) as f64;
            let mut dec_ms = Vec::new();
            for d in [DecBackend::D3d11va, DecBackend::Software] {
                match Decoder::with_backend(d) {
                    Ok(mut dec) => {
                        let mut tm = Vec::new();
                        let mut cnt = 0;
                        for p in &pkts {
                            let t0 = Instant::now();
                            let f = dec.decode(p).unwrap();
                            tm.push(t0.elapsed().as_secs_f64() * 1000.0);
                            cnt += f.len();
                        }
                        assert_eq!(cnt, pkts.len());
                        let tm = &tm[10..];
                        dec_ms.push(format!("{:.2}", tm.iter().sum::<f64>() / tm.len() as f64));
                    }
                    Err(_) => dec_ms.push("n/a".into()),
                }
            }
            println!(
                "{:<28} {:>8.2} {:>8.2} {:>10.1} {:>10.1} | {:>10} {:>10}   ({} pkts, {} kbps target)",
                format!("{b:?}"),
                avg,
                max,
                avg_pkt / 1024.0,
                key as f64 / 1024.0,
                dec_ms[0],
                dec_ms[1],
                pkts.len(),
                recommended_bitrate_kbps(w, h, 60)
            );
        }
        println!();
    }
}
