//! Hardware (and generic) H.264 encoders through FFmpeg: NVENC, AMF, QuickSync, Media Foundation.
#![allow(unsafe_code)]

use crate::ff::{self, AVPixelFormat, CodecCtx, Dict, Frame, Packet, Scaler, check};
use crate::{EncoderConfig, annexb};
use anyhow::{Result, bail};
use ffmpeg_sys_next as sys;
use lumora_proto::{CapturedFrame, EncodedPacket, VideoCodec};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FfKind {
    Nvenc,
    Amf,
    Qsv,
    MediaFoundation,
}

impl FfKind {
    pub fn codec_name(self) -> &'static str {
        match self {
            FfKind::Nvenc => "h264_nvenc",
            FfKind::Amf => "h264_amf",
            FfKind::Qsv => "h264_qsv",
            FfKind::MediaFoundation => "h264_mf",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            FfKind::Nvenc => "NVENC (h264_nvenc)",
            FfKind::Amf => "AMF (h264_amf)",
            FfKind::Qsv => "QuickSync (h264_qsv)",
            FfKind::MediaFoundation => "Media Foundation (h264_mf)",
        }
    }
}

const RING: usize = 64;

pub struct FfEncoder {
    kind: FfKind,
    ctx: CodecCtx,
    frame: Frame,
    pkt: Packet,
    scaler: Scaler,
    cfg: EncoderConfig,
    next_idx: i64,
    ts_ring: [u64; RING],
    extradata: Vec<u8>,
    /// Outputs still owed by probe frames; dropped before real output is returned.
    discard: usize,
}

impl FfEncoder {
    pub fn open(kind: FfKind, cfg: &EncoderConfig) -> Result<Self> {
        ff::init();
        let codec = ff::find_encoder(kind.codec_name())?;
        let ctx = unsafe { sys::avcodec_alloc_context3(codec) };
        if ctx.is_null() {
            bail!("avcodec_alloc_context3 failed");
        }
        let ctx = CodecCtx(ctx);
        let bitrate = cfg.bitrate_kbps as i64 * 1000;
        let mut opts = Dict::new();
        unsafe {
            let c = &mut *ctx.0;
            c.width = cfg.width as i32;
            c.height = cfg.height as i32;
            c.time_base = sys::AVRational {
                num: 1,
                den: cfg.fps as i32,
            };
            c.framerate = sys::AVRational {
                num: cfg.fps as i32,
                den: 1,
            };
            c.pix_fmt = AVPixelFormat::AV_PIX_FMT_NV12;
            c.gop_size = (cfg.fps * 4) as i32; // long GOP; keyframes on demand
            c.max_b_frames = 0;
            c.has_b_frames = 0;
            c.bit_rate = bitrate;
            c.rc_max_rate = bitrate;
            c.rc_buffer_size = (bitrate / 3).max(100_000) as i32; // ~0.33 s VBV: bounded keyframe latency
            c.thread_count = 1;
            c.color_range = sys::AVColorRange::AVCOL_RANGE_MPEG;
            c.colorspace = sys::AVColorSpace::AVCOL_SPC_BT709;
            c.color_primaries = sys::AVColorPrimaries::AVCOL_PRI_BT709;
            c.color_trc = sys::AVColorTransferCharacteristic::AVCOL_TRC_BT709;
            c.flags |= sys::AV_CODEC_FLAG_LOW_DELAY as i32;
            // no AV_CODEC_FLAG_GLOBAL_HEADER: parameter sets stay in-band on every keyframe.
        }
        match kind {
            FfKind::Nvenc => {
                opts.set("preset", "p4");
                opts.set("tune", "ll");
                opts.set("rc", "cbr");
                opts.set("zerolatency", "1");
                opts.set("delay", "0");
                opts.set("rc-lookahead", "0");
                opts.set("forced-idr", "1");
                opts.set("profile", "high");
                opts.set("spatial-aq", "1");
                opts.set("bf", "0");
                opts.set("surfaces", "4");
            }
            FfKind::Amf => {
                opts.set("usage", "ultralowlatency");
                opts.set("quality", "balanced");
                opts.set("rc", "cbr");
                opts.set("forced_idr", "1");
                opts.set("header_insertion_mode", "idr");
                opts.set("preanalysis", "0");
                opts.set("profile", "high");
                opts.set("async_depth", "1");
            }
            FfKind::Qsv => {
                opts.set("preset", "veryfast");
                opts.set("low_power", "1");
                opts.set("look_ahead", "0");
                opts.set("async_depth", "1");
                opts.set("forced_idr", "1");
                opts.set("idr_interval", "0");
                opts.set("scenario", "livestreaming");
                opts.set("profile", "high");
                opts.set("low_delay_brc", "1");
            }
            FfKind::MediaFoundation => {
                opts.set("hw_encoding", "1");
                opts.set("rate_control", "cbr");
                opts.set("scenario", "live_streaming");
            }
        }
        let r = unsafe { sys::avcodec_open2(ctx.0, codec, &mut opts.0) };
        if r < 0 {
            bail!("avcodec_open2({}): {}", kind.codec_name(), ff::err_str(r));
        }
        let frame = Frame::with_buffers(AVPixelFormat::AV_PIX_FMT_NV12, cfg.width, cfg.height)?;
        let extradata = unsafe {
            let c = &*ctx.0;
            if c.extradata.is_null() || c.extradata_size <= 0 {
                Vec::new()
            } else {
                std::slice::from_raw_parts(c.extradata, c.extradata_size as usize).to_vec()
            }
        };
        Ok(Self {
            kind,
            ctx,
            frame,
            pkt: Packet::alloc()?,
            scaler: Scaler::new(ff::scale_threads()),
            cfg: cfg.clone(),
            next_idx: 0,
            ts_ring: [0; RING],
            extradata,
            discard: 0,
        })
    }

    /// Open-test: encodes black frames until a keyframe packet appears (the encoder may buffer a few).
    pub fn probe(&mut self, black: &CapturedFrame) -> Result<()> {
        let mut sent = 0usize;
        let mut got = 0usize;
        for _ in 0..12 {
            sent += 1;
            let pk = self.encode(black, sent == 1)?;
            got += pk.len();
            if pk.iter().any(|p| p.keyframe) {
                self.discard = sent.saturating_sub(got);
                return Ok(());
            }
        }
        bail!(
            "{} produced no keyframe after {sent} test frames",
            self.kind.codec_name()
        )
    }

    pub fn encode(&mut self, f: &CapturedFrame, force_key: bool) -> Result<Vec<EncodedPacket>> {
        self.frame.make_writable()?;
        self.scaler.convert_bgra(
            &f.data,
            f.stride as usize,
            f.width,
            f.height,
            &mut self.frame,
        )?;
        let idx = self.next_idx;
        self.next_idx += 1;
        self.ts_ring[idx as usize % RING] = f.timestamp_us;
        unsafe {
            let fr = &mut *self.frame.0;
            fr.pts = idx;
            if force_key {
                fr.pict_type = sys::AVPictureType::AV_PICTURE_TYPE_I;
                fr.flags |= sys::AV_FRAME_FLAG_KEY;
            } else {
                fr.pict_type = sys::AVPictureType::AV_PICTURE_TYPE_NONE;
                fr.flags &= !sys::AV_FRAME_FLAG_KEY;
            }
            check(
                sys::avcodec_send_frame(self.ctx.0, self.frame.0),
                "avcodec_send_frame",
            )?;
        }
        self.drain()
    }

    fn drain(&mut self) -> Result<Vec<EncodedPacket>> {
        let mut out = Vec::new();
        loop {
            let r = unsafe { sys::avcodec_receive_packet(self.ctx.0, self.pkt.0) };
            if ff::is_eagain(r) || ff::is_eof(r) {
                break;
            }
            check(r, "avcodec_receive_packet")?;
            let (flags, pts) = unsafe { ((*self.pkt.0).flags, (*self.pkt.0).pts) };
            let keyframe = flags & sys::AV_PKT_FLAG_KEY != 0;
            let mut data = self.pkt.data().to_vec();
            if keyframe && !self.extradata.is_empty() && !annexb::has_sps(&data) {
                let mut v = self.extradata.clone();
                v.extend_from_slice(&data);
                data = v;
            }
            self.pkt.unref();
            if self.discard > 0 {
                self.discard -= 1;
                continue;
            }
            let pts_us = self.ts_ring[pts.max(0) as usize % RING];
            out.push(EncodedPacket {
                codec: VideoCodec::H264,
                data,
                pts_us,
                keyframe,
                width: self.cfg.width,
                height: self.cfg.height,
            });
        }
        Ok(out)
    }
}
