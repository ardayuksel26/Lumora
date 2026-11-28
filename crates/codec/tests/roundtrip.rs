//! Round-trip tests: synthetic BGRA -> every available encoder backend -> decoder.

use lumora_codec::{
    DecBackend, Decoder, Encoder, EncoderBackend, EncoderConfig, output_size,
    recommended_bitrate_kbps,
};
use lumora_proto::{CapturedFrame, EncodedPacket, VideoCodec, VideoFrame};

const W: u32 = 1920;
const H: u32 = 1080;
/// Static region (x, y, size) filled with a solid colour, never touched by the moving content.
const REGION: (u32, u32, u32) = (64, 64, 128);
const REGION_RGB: (u8, u8, u8) = (200, 60, 40);

fn base_frame(w: u32, h: u32) -> CapturedFrame {
    let mut data = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let i = ((y * w + x) * 4) as usize;
            let v = ((x * 255 / w) as u8, (y * 255 / h) as u8, 90u8);
            data[i] = v.2; // B
            data[i + 1] = v.1; // G
            data[i + 2] = v.0; // R
            data[i + 3] = 255;
        }
    }
    let (rx, ry, rs) = if w == W { REGION } else { (64, 64, 64) };
    for y in ry..ry + rs {
        for x in rx..rx + rs {
            let i = ((y * w + x) * 4) as usize;
            data[i] = REGION_RGB.2;
            data[i + 1] = REGION_RGB.1;
            data[i + 2] = REGION_RGB.0;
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

/// Draws a moving white square (x sweeps along the bottom half).
fn draw(base: &CapturedFrame, out: &mut CapturedFrame, n: u32) {
    out.data.copy_from_slice(&base.data);
    let (w, h) = (base.width, base.height);
    let size = 160;
    let x0 = (n * 23) % (w - size);
    let y0 = h / 2 + (n * 7) % (h / 2 - size);
    for y in y0..y0 + size {
        let row = (y * w + x0) as usize * 4;
        out.data[row..row + size as usize * 4].fill(255);
    }
    out.timestamp_us = n as u64 * 1_000_000 / 60;
}

fn bt709_limited(r: u8, g: u8, b: u8) -> (f64, f64, f64) {
    let (r, g, b) = (r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0);
    let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    let cb = (b - y) / 1.8556;
    let cr = (r - y) / 1.5748;
    (16.0 + 219.0 * y, 128.0 + 224.0 * cb, 128.0 + 224.0 * cr)
}

fn check_region(f: &VideoFrame, (rx, ry, rs): (u32, u32, u32)) {
    let (ey, ecb, ecr) = bt709_limited(REGION_RGB.0, REGION_RGB.1, REGION_RGB.2);
    let (mut sy, mut scb, mut scr, mut ny, mut nc) = (0f64, 0f64, 0f64, 0f64, 0f64);
    // Inner area only (stay away from block edges).
    let (m, e) = (8, rs - 8);
    for y in ry + m..ry + e {
        for x in rx + m..rx + e {
            sy += f.y[(y * f.y_stride + x) as usize] as f64;
            ny += 1.0;
        }
    }
    for y in (ry + m) / 2..(ry + e) / 2 {
        for x in (rx + m) / 2..(rx + e) / 2 {
            let i = (y * f.uv_stride + x * 2) as usize;
            scb += f.uv[i] as f64;
            scr += f.uv[i + 1] as f64;
            nc += 1.0;
        }
    }
    let (my, mcb, mcr) = (sy / ny, scb / nc, scr / nc);
    assert!((my - ey).abs() < 6.0, "luma {my:.1} vs expected {ey:.1}");
    assert!((mcb - ecb).abs() < 8.0, "Cb {mcb:.1} vs expected {ecb:.1}");
    assert!((mcr - ecr).abs() < 8.0, "Cr {mcr:.1} vs expected {ecr:.1}");
}

fn cfg() -> EncoderConfig {
    EncoderConfig {
        codec: VideoCodec::H264,
        width: W,
        height: H,
        fps: 60,
        bitrate_kbps: recommended_bitrate_kbps(W, H, 60),
    }
}

fn available_backends() -> Vec<EncoderBackend> {
    let mut v = Vec::new();
    for b in EncoderBackend::ALL {
        match Encoder::with_backend(cfg(), b) {
            Ok(e) => {
                eprintln!("backend available: {:?} -> {}", b, e.backend_name());
                v.push(b)
            }
            Err(e) => eprintln!("backend unavailable: {b:?}: {e:#}"),
        }
    }
    assert!(
        v.contains(&EncoderBackend::Software),
        "software fallback must always work"
    );
    v
}

fn encode_all(
    backend: EncoderBackend,
    frames: u32,
    keyframe_at: Option<u32>,
) -> Vec<EncodedPacket> {
    let mut enc = Encoder::with_backend(cfg(), backend).unwrap();
    let base = base_frame(W, H);
    let mut cur = base.clone();
    let mut pkts = Vec::new();
    for n in 0..frames {
        draw(&base, &mut cur, n);
        pkts.extend(enc.encode(&cur, keyframe_at == Some(n)).unwrap());
    }
    pkts
}

fn decode_all(dec: &mut Decoder, pkts: &[EncodedPacket]) -> Vec<VideoFrame> {
    let mut out = Vec::new();
    for p in pkts {
        out.extend(dec.decode(p).unwrap());
    }
    out
}

#[test]
fn roundtrip_all_backends() {
    for b in available_backends() {
        let pkts = encode_all(b, 120, None);
        // Media Foundation MFTs buffer a few frames internally (no flush API here): tolerate pipeline delay.
        let delay = if b == EncoderBackend::MediaFoundation {
            8
        } else {
            0
        };
        assert!(
            pkts.len() <= 120 && pkts.len() + delay >= 120,
            "{b:?}: packet count {}",
            pkts.len()
        );
        assert!(pkts[0].keyframe, "{b:?}: first packet must be a keyframe");
        assert!(
            pkts[0]
                .data
                .windows(4)
                .any(|w| w == [0, 0, 0, 1] || w[..3] == [0, 0, 1]),
            "Annex-B start codes"
        );
        assert!(
            pkts.iter().skip(1).filter(|p| p.keyframe).count() == 0,
            "{b:?}: no extra keyframes inside a 4 s GOP"
        );
        for p in &pkts {
            assert_eq!((p.width, p.height), (W, H));
        }
        for db in [DecBackend::D3d11va, DecBackend::Software] {
            let Ok(mut dec) = Decoder::with_backend(db) else {
                eprintln!("decoder {db:?} unavailable");
                continue;
            };
            let frames = decode_all(&mut dec, &pkts);
            assert_eq!(frames.len(), pkts.len(), "{b:?}/{db:?}: frame count");
            for f in &frames {
                assert_eq!((f.width, f.height), (W, H), "{b:?}/{db:?}: dims");
            }
            check_region(&frames[0], REGION);
            check_region(frames.last().unwrap(), REGION);
            eprintln!(
                "{b:?} -> {db:?}: OK ({} bytes total)",
                pkts.iter().map(|p| p.data.len()).sum::<usize>()
            );
        }
        if let Ok(path) = std::env::var("LUMORA_DUMP_H264") {
            let p = format!("{path}.{b:?}.h264");
            std::fs::write(
                &p,
                pkts.iter()
                    .flat_map(|p| p.data.iter().copied())
                    .collect::<Vec<u8>>(),
            )
            .unwrap();
        }
    }
}

#[test]
fn forced_keyframe_starts_fresh_decoder() {
    for b in available_backends() {
        let pkts = encode_all(b, 40, Some(25));
        let idx = pkts
            .iter()
            .position(|p| p.keyframe && p.pts_us > 0)
            .expect("forced keyframe missing");
        if b != EncoderBackend::MediaFoundation {
            assert_eq!(idx, 25, "{b:?}: forced keyframe position");
        }
        assert!(
            pkts[idx]
                .data
                .windows(4)
                .any(|w| w[0] == 0 && w[1] == 0 && w[2] == 1 && w[3] & 0x1f == 7),
            "SPS in-band on forced keyframe"
        );
        let mut dec = Decoder::new(VideoCodec::H264).unwrap();
        // Delta frames before the keyframe are ignored, then decoding starts cleanly.
        let before = decode_all(&mut dec, &pkts[idx - 5..idx]);
        assert!(before.is_empty());
        let frames = decode_all(&mut dec, &pkts[idx..]);
        assert_eq!(
            frames.len(),
            pkts.len() - idx,
            "{b:?}: frames after forced keyframe"
        );
        check_region(frames.last().unwrap(), REGION);
        eprintln!(
            "{b:?}: forced keyframe OK (decoder: {})",
            dec.backend_name()
        );
    }
}

#[test]
fn input_size_changes_are_rescaled() {
    let b = EncoderBackend::Software;
    let mut enc = Encoder::with_backend(cfg(), b).unwrap();
    let mut dec = Decoder::new(VideoCodec::H264).unwrap();
    let mut n = 0;
    for (w, h) in [(1920, 1080), (1280, 720), (2560, 1440), (1920, 1080)] {
        let base = base_frame(w, h);
        let mut cur = base.clone();
        for i in 0..3 {
            draw(&base, &mut cur, i);
            for p in enc.encode(&cur, false).unwrap() {
                for f in dec.decode(&p).unwrap() {
                    assert_eq!((f.width, f.height), (W, H));
                    n += 1;
                }
            }
        }
    }
    assert_eq!(n, 12);
}

#[test]
fn set_bitrate_reopens_with_keyframe() {
    let mut enc = Encoder::with_backend(cfg(), EncoderBackend::Software).unwrap();
    let base = base_frame(W, H);
    let mut cur = base.clone();
    draw(&base, &mut cur, 0);
    enc.encode(&cur, false).unwrap();
    enc.set_bitrate(3000).unwrap();
    draw(&base, &mut cur, 1);
    let p = enc.encode(&cur, false).unwrap();
    assert!(p[0].keyframe);
}

#[test]
fn decoder_recovers_after_garbage() {
    let pkts = encode_all(EncoderBackend::Software, 10, None);
    let mut dec = Decoder::new(VideoCodec::H264).unwrap();
    assert_eq!(decode_all(&mut dec, &pkts[..3]).len(), 3);
    let mut bad = pkts[3].clone();
    for b in bad.data.iter_mut().skip(40).step_by(3) {
        *b ^= 0x5a;
    }
    let _ = dec.decode(&bad); // may or may not error; must not panic
    let mut key = pkts[0].clone();
    key.pts_us = 1;
    // Fresh keyframe always recovers.
    assert!(!dec.decode(&key).unwrap().is_empty());
}

#[test]
fn sizing_helpers() {
    assert_eq!(output_size(3840, 2160, 1080), (1920, 1080));
    assert_eq!(output_size(1920, 1080, 1440), (1920, 1080));
    assert_eq!(output_size(2560, 1080, 720), (1706, 720));
    assert_eq!(output_size(1921, 1081, 4000), (1920, 1080));
    assert!(recommended_bitrate_kbps(1920, 1080, 60) > recommended_bitrate_kbps(1920, 1080, 30));
}
