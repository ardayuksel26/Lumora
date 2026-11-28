//! H.264 decoder: D3D11VA hardware decode with software fallback, NV12 output in CPU memory.
#![allow(unsafe_code)]

use crate::annexb;
use crate::ff::{self, AVPixelFormat, BufRef, CodecCtx, Frame, Packet, check};
use anyhow::{Result, anyhow, bail};
use ffmpeg_sys_next as sys;
use lumora_proto::{EncodedPacket, VideoCodec, VideoFrame};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecBackend {
    D3d11va,
    Software,
}

pub struct Decoder {
    ctx: CodecCtx,
    _hw_dev: Option<BufRef>,
    hw: bool,
    pkt: Packet,
    frame: Frame,
    sw_frame: Frame,
    /// Wait for a keyframe before feeding the decoder (start of stream / after an error).
    need_key: bool,
    produced: bool,
}

unsafe extern "C" fn pick_hw_format(
    _ctx: *mut sys::AVCodecContext,
    fmts: *const AVPixelFormat,
) -> AVPixelFormat {
    unsafe {
        let mut p = fmts;
        while *p != AVPixelFormat::AV_PIX_FMT_NONE {
            if *p == AVPixelFormat::AV_PIX_FMT_D3D11 {
                return *p;
            }
            p = p.add(1);
        }
    }
    AVPixelFormat::AV_PIX_FMT_NONE
}

impl Decoder {
    pub fn new(codec: VideoCodec) -> Result<Self> {
        if codec != VideoCodec::H264 {
            bail!("only H.264 is supported for now (requested {codec:?})");
        }
        if cfg!(windows) {
            match Self::with_backend(DecBackend::D3d11va) {
                Ok(d) => return Ok(d),
                Err(e) => log::warn!("hardware decoder unavailable ({e:#}), using software"),
            }
        }
        Self::with_backend(DecBackend::Software)
    }

    pub fn backend_name(&self) -> &str {
        if self.hw {
            "D3D11VA (h264, hardware)"
        } else {
            "Software (ffmpeg h264)"
        }
    }

    pub fn with_backend(backend: DecBackend) -> Result<Self> {
        ff::init();
        let codec = unsafe { sys::avcodec_find_decoder(sys::AVCodecID::AV_CODEC_ID_H264) };
        if codec.is_null() {
            bail!("no h264 decoder in this FFmpeg");
        }
        let ctx = unsafe { sys::avcodec_alloc_context3(codec) };
        if ctx.is_null() {
            bail!("avcodec_alloc_context3 failed");
        }
        let ctx = CodecCtx(ctx);
        let mut hw_dev = None;
        unsafe {
            let c = &mut *ctx.0;
            c.flags |= sys::AV_CODEC_FLAG_LOW_DELAY as i32;
            c.flags2 |= sys::AV_CODEC_FLAG2_FAST;
            match backend {
                DecBackend::D3d11va => {
                    let mut dev: *mut sys::AVBufferRef = std::ptr::null_mut();
                    check(
                        sys::av_hwdevice_ctx_create(
                            &mut dev,
                            sys::AVHWDeviceType::AV_HWDEVICE_TYPE_D3D11VA,
                            std::ptr::null(),
                            std::ptr::null_mut(),
                            0,
                        ),
                        "av_hwdevice_ctx_create(d3d11va)",
                    )?;
                    let dev = BufRef(dev);
                    c.hw_device_ctx = sys::av_buffer_ref(dev.0);
                    c.get_format = Some(pick_hw_format);
                    c.extra_hw_frames = 2;
                    c.thread_count = 1;
                    hw_dev = Some(dev);
                }
                DecBackend::Software => {
                    // Slice threading adds no latency (frame threading would add N-1 frames).
                    c.thread_count = std::thread::available_parallelism()
                        .map(|n| n.get())
                        .unwrap_or(2)
                        .clamp(1, 4) as i32;
                    c.thread_type = sys::FF_THREAD_SLICE;
                }
            }
            check(
                sys::avcodec_open2(ctx.0, codec, std::ptr::null_mut()),
                "avcodec_open2(h264 decoder)",
            )?;
        }
        Ok(Self {
            ctx,
            _hw_dev: hw_dev,
            hw: backend == DecBackend::D3d11va,
            pkt: Packet::alloc()?,
            frame: Frame::alloc()?,
            sw_frame: Frame::alloc()?,
            need_key: true,
            produced: false,
        })
    }

    /// Decodes one access unit. Packets that arrive before the first keyframe are dropped
    /// (empty result). On corrupt input an error is returned and the decoder resets itself;
    /// further delta frames are dropped until the next keyframe.
    pub fn decode(&mut self, packet: &EncodedPacket) -> Result<Vec<VideoFrame>> {
        if packet.codec != VideoCodec::H264 {
            bail!("unsupported codec {:?}", packet.codec);
        }
        let is_key = packet.keyframe || annexb::has_sps(&packet.data);
        if self.need_key && !is_key {
            return Ok(Vec::new());
        }
        let r = self.decode_inner(packet);
        match r {
            Ok(v) => {
                self.need_key = false;
                Ok(v)
            }
            Err(e) if self.hw && !self.produced => {
                // Hardware path never worked on this machine/stream: fall back to software for good.
                log::warn!("D3D11VA decode failed ({e:#}); switching to software decoder");
                *self = Self::with_backend(DecBackend::Software)?;
                let v = self.decode_inner(packet)?;
                self.need_key = false;
                Ok(v)
            }
            Err(e) => {
                unsafe { sys::avcodec_flush_buffers(self.ctx.0) };
                self.need_key = true;
                Err(e)
            }
        }
    }

    fn decode_inner(&mut self, p: &EncodedPacket) -> Result<Vec<VideoFrame>> {
        unsafe {
            check(
                sys::av_new_packet(self.pkt.0, p.data.len() as i32),
                "av_new_packet",
            )?;
            std::ptr::copy_nonoverlapping(p.data.as_ptr(), (*self.pkt.0).data, p.data.len());
            (*self.pkt.0).pts = p.pts_us as i64;
            let r = sys::avcodec_send_packet(self.ctx.0, self.pkt.0);
            self.pkt.unref();
            check(r, "avcodec_send_packet")?;
        }
        let mut out = Vec::new();
        loop {
            let r = unsafe { sys::avcodec_receive_frame(self.ctx.0, self.frame.0) };
            if ff::is_eagain(r) || ff::is_eof(r) {
                break;
            }
            check(r, "avcodec_receive_frame")?;
            let vf = self.extract();
            self.frame.unref();
            out.push(vf?);
        }
        if !out.is_empty() {
            self.produced = true;
        }
        Ok(out)
    }

    /// Copies the decoded frame (hardware or software) into a tightly packed NV12 `VideoFrame`.
    fn extract(&mut self) -> Result<VideoFrame> {
        unsafe {
            let f = self.frame.0;
            let pts_us = (*f).pts.max(0) as u64;
            let fmt = (*f).format;
            let src = if fmt == AVPixelFormat::AV_PIX_FMT_D3D11 as i32 {
                self.sw_frame.unref();
                (*self.sw_frame.0).format = AVPixelFormat::AV_PIX_FMT_NV12 as i32;
                check(
                    sys::av_hwframe_transfer_data(self.sw_frame.0, f, 0),
                    "av_hwframe_transfer_data",
                )?;
                (*self.sw_frame.0).crop_top = (*f).crop_top;
                (*self.sw_frame.0).crop_bottom = (*f).crop_bottom;
                (*self.sw_frame.0).crop_left = (*f).crop_left;
                (*self.sw_frame.0).crop_right = (*f).crop_right;
                (*self.sw_frame.0).width = (*f).width;
                (*self.sw_frame.0).height = (*f).height;
                self.sw_frame.0
            } else {
                f
            };
            // Apply cropping (hardware surfaces are 16-aligned; software frames are usually already cropped).
            let (cl, ct) = ((*src).crop_left & !1, (*src).crop_top & !1);
            let w_full = (*src).width as usize;
            let h_full = (*src).height as usize;
            let w = w_full.saturating_sub(cl + (*src).crop_right) & !1;
            let h = h_full.saturating_sub(ct + (*src).crop_bottom) & !1;
            if w == 0 || h == 0 {
                bail!("decoded frame has empty size");
            }
            let sfmt = (*src).format;
            let mut y = vec![0u8; w * h];
            let mut uv = vec![0u8; w * h / 2];
            let ls = |i: usize| (*src).linesize[i] as usize;
            let plane = |i: usize, x: usize, yy: usize, len: usize| -> &[u8] {
                std::slice::from_raw_parts((*src).data[i].add(yy * ls(i) + x), len)
            };
            for row in 0..h {
                y[row * w..(row + 1) * w].copy_from_slice(plane(0, cl, ct + row, w));
            }
            if sfmt == AVPixelFormat::AV_PIX_FMT_NV12 as i32 {
                for row in 0..h / 2 {
                    uv[row * w..(row + 1) * w].copy_from_slice(plane(1, cl, ct / 2 + row, w));
                }
            } else if sfmt == AVPixelFormat::AV_PIX_FMT_YUV420P as i32
                || sfmt == AVPixelFormat::AV_PIX_FMT_YUVJ420P as i32
            {
                for row in 0..h / 2 {
                    let u = plane(1, cl / 2, ct / 2 + row, w / 2);
                    let v = plane(2, cl / 2, ct / 2 + row, w / 2);
                    let dst = &mut uv[row * w..(row + 1) * w];
                    for i in 0..w / 2 {
                        dst[2 * i] = u[i];
                        dst[2 * i + 1] = v[i];
                    }
                }
            } else {
                return Err(anyhow!("unsupported decoded pixel format {sfmt}"));
            }
            Ok(VideoFrame {
                width: w as u32,
                height: h as u32,
                y,
                y_stride: w as u32,
                uv,
                uv_stride: w as u32,
                pts_us,
            })
        }
    }
}
