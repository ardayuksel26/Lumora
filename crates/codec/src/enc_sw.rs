//! Software H.264 encoder fallback (Cisco OpenH264, built from source, BSD).
#![allow(unsafe_code)]

use crate::ff::{AVPixelFormat, Frame, Scaler};
use crate::{EncoderConfig, annexb};
use anyhow::{Result, anyhow};
use lumora_proto::{CapturedFrame, EncodedPacket, VideoCodec};
use openh264::encoder::{
    BitRate, Complexity, Encoder as OhEncoder, EncoderConfig as OhConfig, FrameRate, FrameType,
    IntraFramePeriod, RateControlMode, UsageType, VuiConfig,
};
use openh264::formats::YUVSource;

struct Yuv<'a> {
    w: usize,
    h: usize,
    s: (usize, usize, usize),
    y: &'a [u8],
    u: &'a [u8],
    v: &'a [u8],
}
impl YUVSource for Yuv<'_> {
    fn dimensions(&self) -> (usize, usize) {
        (self.w, self.h)
    }
    fn strides(&self) -> (usize, usize, usize) {
        self.s
    }
    fn y(&self) -> &[u8] {
        self.y
    }
    fn u(&self) -> &[u8] {
        self.u
    }
    fn v(&self) -> &[u8] {
        self.v
    }
}

pub struct SwEncoder {
    enc: OhEncoder,
    frame: Frame,
    scaler: Scaler,
    cfg: EncoderConfig,
}
// OpenH264's encoder is only ever used from one thread at a time; moving it between threads is fine.
unsafe impl Send for SwEncoder {}

impl SwEncoder {
    pub fn open(cfg: &EncoderConfig) -> Result<Self> {
        crate::ff::init();
        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(2)
            .clamp(1, 4) as u16;
        let oh = OhConfig::new()
            .bitrate(BitRate::from_bps(cfg.bitrate_kbps * 1000))
            .max_frame_rate(FrameRate::from_hz(cfg.fps as f32))
            .usage_type(UsageType::CameraVideoRealTime)
            .rate_control_mode(RateControlMode::Bitrate)
            .skip_frames(true) // required for OpenH264 to actually honour the bitrate
            .complexity(Complexity::Low)
            .intra_frame_period(IntraFramePeriod::from_num_frames(cfg.fps * 4))
            .adaptive_quantization(true)
            .background_detection(false)
            .num_threads(threads)
            .vui(VuiConfig::bt709());
        let enc = OhEncoder::with_api_config(openh264::OpenH264API::from_source(), oh)
            .map_err(|e| anyhow!("openh264 init: {e}"))?;
        let frame = Frame::with_buffers(AVPixelFormat::AV_PIX_FMT_YUV420P, cfg.width, cfg.height)?;
        Ok(Self {
            enc,
            frame,
            scaler: Scaler::new(crate::ff::scale_threads()),
            cfg: cfg.clone(),
        })
    }

    pub fn encode(&mut self, f: &CapturedFrame, force_key: bool) -> Result<Vec<EncodedPacket>> {
        self.scaler.convert_bgra(
            &f.data,
            f.stride as usize,
            f.width,
            f.height,
            &mut self.frame,
        )?;
        if force_key {
            self.enc.force_intra_frame();
        }
        let (w, h) = (self.cfg.width as usize, self.cfg.height as usize);
        let yuv = unsafe {
            let fr = &*self.frame.0;
            let ls = |i: usize| fr.linesize[i] as usize;
            Yuv {
                w,
                h,
                s: (ls(0), ls(1), ls(2)),
                y: std::slice::from_raw_parts(fr.data[0], ls(0) * h),
                u: std::slice::from_raw_parts(fr.data[1], ls(1) * (h / 2)),
                v: std::slice::from_raw_parts(fr.data[2], ls(2) * (h / 2)),
            }
        };
        let bs = self
            .enc
            .encode(&yuv)
            .map_err(|e| anyhow!("openh264 encode: {e}"))?;
        let ft = bs.frame_type();
        if matches!(ft, FrameType::Skip | FrameType::Invalid) {
            return Ok(Vec::new());
        }
        let data = bs.to_vec();
        if data.is_empty() {
            return Ok(Vec::new());
        }
        let keyframe = matches!(ft, FrameType::IDR | FrameType::I) || annexb::has_idr(&data);
        Ok(vec![EncodedPacket {
            codec: VideoCodec::H264,
            data,
            pts_us: f.timestamp_us,
            keyframe,
            width: self.cfg.width,
            height: self.cfg.height,
        }])
    }
}
