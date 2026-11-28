//! lumora-codec: low-latency H.264 encode/decode for screen sharing.
//!
//! * Encoder backends (tried in order): NVENC, AMF, QuickSync, Media Foundation (all via FFmpeg),
//!   then OpenH264 software. Each candidate is open-tested with real frames before being accepted.
//! * Decoder: D3D11VA hardware decode (software fallback), NV12 output.
//!
//! `Encoder` and `Decoder` are `Send` (move each to its own thread); they are not `Sync`.

mod annexb;
mod dec;
mod enc_ff;
mod enc_sw;
mod ff;

use anyhow::{Result, bail};
use lumora_proto::{CapturedFrame, EncodedPacket, VideoCodec};

pub use dec::{DecBackend, Decoder};

#[derive(Debug, Clone)]
pub struct EncoderConfig {
    pub codec: VideoCodec,
    /// Output size (input frames are scaled to this). Must be even.
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
}

/// Bitrate tuned for screen / movie content with a low-latency (no B-frame, tight VBV) encoder.
pub fn recommended_bitrate_kbps(width: u32, height: u32, fps: u32) -> u32 {
    // ~0.07 bits per pixel at 60 fps scales roughly linearly with pixel rate:
    // 1080p60 ~ 8.7 Mbps, 1080p30 ~ 4.4 Mbps, 720p30 ~ 1.9 Mbps, 1440p60 ~ 15.5 Mbps.
    let px_rate = width as f64 * height as f64 * fps as f64;
    ((px_rate * 0.07 / 1000.0).round() as u32).clamp(1_000, 30_000)
}

/// Output size for a source size and a max height (keep aspect, even dims, never upscale).
pub fn output_size(src_w: u32, src_h: u32, max_height: u32) -> (u32, u32) {
    let src_w = src_w.max(2);
    let src_h = src_h.max(2);
    if src_h <= max_height.max(2) {
        return (src_w & !1, src_h & !1);
    }
    let h = max_height.max(2) & !1;
    let w = ((src_w as f64 * h as f64 / src_h as f64).round() as u32).max(2) & !1;
    (w, h)
}

/// Encoder implementations, in default priority order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EncoderBackend {
    Nvenc,
    Amf,
    QuickSync,
    MediaFoundation,
    Software,
}

impl EncoderBackend {
    pub const ALL: [EncoderBackend; 5] = [
        Self::Nvenc,
        Self::Amf,
        Self::QuickSync,
        Self::MediaFoundation,
        Self::Software,
    ];
}

enum Imp {
    Ff(Box<enc_ff::FfEncoder>),
    Sw(Box<enc_sw::SwEncoder>),
}

pub struct Encoder {
    imp: Imp,
    backend: EncoderBackend,
    cfg: EncoderConfig,
    name: String,
    /// Next output must be a keyframe (fresh / re-opened encoder).
    force_next: bool,
}

fn validate(cfg: &EncoderConfig) -> Result<()> {
    if cfg.codec != VideoCodec::H264 {
        bail!("codec {:?} is not supported yet (H.264 only)", cfg.codec);
    }
    if cfg.width < 16
        || cfg.height < 16
        || !cfg.width.is_multiple_of(2)
        || !cfg.height.is_multiple_of(2)
    {
        bail!(
            "invalid output size {}x{} (must be even, >= 16)",
            cfg.width,
            cfg.height
        );
    }
    if cfg.fps == 0 || cfg.fps > 240 || cfg.bitrate_kbps == 0 {
        bail!("invalid fps/bitrate");
    }
    Ok(())
}

impl Encoder {
    /// Picks the best available backend: NVENC, AMF, QuickSync, Media Foundation, software.
    /// Env var `LUMORA_ENCODER=nvenc|amf|qsv|mf|software` restricts the choice (debugging).
    pub fn new(cfg: EncoderConfig) -> Result<Self> {
        validate(&cfg)?;
        let forced = std::env::var("LUMORA_ENCODER").ok().and_then(|v| {
            match v.to_ascii_lowercase().as_str() {
                "nvenc" => Some(EncoderBackend::Nvenc),
                "amf" => Some(EncoderBackend::Amf),
                "qsv" | "quicksync" => Some(EncoderBackend::QuickSync),
                "mf" => Some(EncoderBackend::MediaFoundation),
                "software" | "sw" => Some(EncoderBackend::Software),
                _ => None,
            }
        });
        let mut errors = Vec::new();
        for b in EncoderBackend::ALL {
            if forced.is_some_and(|f| f != b) {
                continue;
            }
            match Self::with_backend(cfg.clone(), b) {
                Ok(e) => return Ok(e),
                Err(err) => {
                    log::info!("encoder backend {b:?} unavailable: {err:#}");
                    errors.push(format!("{b:?}: {err:#}"));
                }
            }
        }
        bail!(
            "no H.264 encoder could be opened:\n  {}",
            errors.join("\n  ")
        )
    }

    /// Opens (and test-encodes with) one specific backend. Used by `new`, tests and benchmarks.
    pub fn with_backend(cfg: EncoderConfig, backend: EncoderBackend) -> Result<Self> {
        validate(&cfg)?;
        let (imp, name) = match backend {
            EncoderBackend::Software => {
                let e = enc_sw::SwEncoder::open(&cfg)?;
                (Imp::Sw(Box::new(e)), "Software (OpenH264)".to_string())
            }
            b => {
                let kind = match b {
                    EncoderBackend::Nvenc => enc_ff::FfKind::Nvenc,
                    EncoderBackend::Amf => enc_ff::FfKind::Amf,
                    EncoderBackend::QuickSync => enc_ff::FfKind::Qsv,
                    _ => enc_ff::FfKind::MediaFoundation,
                };
                let e = enc_ff::FfEncoder::open(kind, &cfg)?;
                (Imp::Ff(Box::new(e)), kind.label().to_string())
            }
        };
        let mut enc = Self {
            imp,
            backend,
            cfg,
            name,
            force_next: true,
        };
        enc.probe()?;
        Ok(enc)
    }

    /// Real open-test: pushes black frames through the encoder until it produces a keyframe.
    fn probe(&mut self) -> Result<()> {
        let (w, h) = (self.cfg.width, self.cfg.height);
        let black = CapturedFrame {
            width: w,
            height: h,
            stride: w * 4,
            data: vec![0u8; (w * h * 4) as usize],
            timestamp_us: 0,
        };
        match &mut self.imp {
            Imp::Sw(e) => {
                let p = e.encode(&black, true)?;
                if !p.iter().any(|p| p.keyframe) {
                    bail!("software encoder produced no keyframe");
                }
            }
            Imp::Ff(e) => e.probe(&black)?,
        }
        self.force_next = true;
        Ok(())
    }

    pub fn backend_name(&self) -> &str {
        &self.name
    }

    pub fn backend(&self) -> EncoderBackend {
        self.backend
    }

    pub fn config(&self) -> &EncoderConfig {
        &self.cfg
    }

    /// Converts/scales BGRA to NV12 BT.709 limited, encodes, returns 0..n packets.
    /// The first packet after construction or `set_bitrate` is always a keyframe.
    pub fn encode(
        &mut self,
        frame: &CapturedFrame,
        force_keyframe: bool,
    ) -> Result<Vec<EncodedPacket>> {
        let key = force_keyframe || std::mem::take(&mut self.force_next);
        match &mut self.imp {
            Imp::Ff(e) => e.encode(frame, key),
            Imp::Sw(e) => e.encode(frame, key),
        }
    }

    /// Changes the target bitrate. Re-opens the encoder (the next output is a keyframe).
    /// On failure the old encoder keeps running.
    pub fn set_bitrate(&mut self, kbps: u32) -> Result<()> {
        let kbps = kbps.clamp(300, 100_000);
        if kbps == self.cfg.bitrate_kbps {
            return Ok(());
        }
        let cfg = EncoderConfig {
            bitrate_kbps: kbps,
            ..self.cfg.clone()
        };
        let fresh = Self::with_backend(cfg, self.backend)?;
        *self = fresh;
        Ok(())
    }
}

/// Benchmark helper: average milliseconds for one BGRA -> NV12 BT.709 conversion (+scale to `out`).
#[doc(hidden)]
pub fn bench_convert_ms(frame: &CapturedFrame, out_w: u32, out_h: u32, iters: u32) -> Result<f64> {
    ff::init();
    let mut dst = ff::Frame::with_buffers(ff::AVPixelFormat::AV_PIX_FMT_NV12, out_w, out_h)?;
    let mut sc = ff::Scaler::new(ff::scale_threads());
    sc.convert_bgra(
        &frame.data,
        frame.stride as usize,
        frame.width,
        frame.height,
        &mut dst,
    )?;
    let t = std::time::Instant::now();
    for _ in 0..iters {
        sc.convert_bgra(
            &frame.data,
            frame.stride as usize,
            frame.width,
            frame.height,
            &mut dst,
        )?;
    }
    Ok(t.elapsed().as_secs_f64() * 1000.0 / iters as f64)
}
