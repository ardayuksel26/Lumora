//! Thin RAII helpers over the raw FFmpeg API (ffmpeg-sys-next).
#![allow(unsafe_code)]

use anyhow::{Result, anyhow, bail};
use ffmpeg_sys_next as sys;
use std::ffi::CString;
use std::ptr;
use std::sync::Once;

pub use sys::AVPixelFormat;

static INIT: Once = Once::new();

pub fn init() {
    INIT.call_once(|| unsafe {
        sys::av_log_set_level(sys::AV_LOG_ERROR);
    });
}

pub fn err_str(code: i32) -> String {
    let mut buf = [0 as std::ffi::c_char; 256];
    unsafe {
        sys::av_strerror(code, buf.as_mut_ptr(), buf.len());
        std::ffi::CStr::from_ptr(buf.as_ptr())
            .to_string_lossy()
            .into_owned()
    }
}

pub fn check(code: i32, what: &str) -> Result<i32> {
    if code < 0 {
        bail!("{what}: {} ({code})", err_str(code));
    }
    Ok(code)
}

/// Worker threads for BGRA->YUV conversion: half the cores, 1..=4.
pub fn scale_threads() -> i64 {
    (std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2)
        / 2)
    .clamp(1, 4) as i64
}

pub fn is_eagain(code: i32) -> bool {
    code == sys::AVERROR(sys::EAGAIN)
}
pub fn is_eof(code: i32) -> bool {
    code == sys::AVERROR_EOF
}

/// Owned AVFrame.
pub struct Frame(pub *mut sys::AVFrame);
unsafe impl Send for Frame {}

impl Frame {
    pub fn alloc() -> Result<Self> {
        let p = unsafe { sys::av_frame_alloc() };
        if p.is_null() {
            bail!("av_frame_alloc failed");
        }
        Ok(Self(p))
    }
    /// Allocates a frame with its own buffers, tagged BT.709 limited range.
    pub fn with_buffers(fmt: AVPixelFormat, w: u32, h: u32) -> Result<Self> {
        let f = Self::alloc()?;
        unsafe {
            (*f.0).format = fmt as i32;
            (*f.0).width = w as i32;
            (*f.0).height = h as i32;
            check(sys::av_frame_get_buffer(f.0, 32), "av_frame_get_buffer")?;
            (*f.0).color_range = sys::AVColorRange::AVCOL_RANGE_MPEG;
            (*f.0).colorspace = sys::AVColorSpace::AVCOL_SPC_BT709;
            (*f.0).color_primaries = sys::AVColorPrimaries::AVCOL_PRI_BT709;
            (*f.0).color_trc = sys::AVColorTransferCharacteristic::AVCOL_TRC_BT709;
        }
        Ok(f)
    }
    pub fn make_writable(&mut self) -> Result<()> {
        check(
            unsafe { sys::av_frame_make_writable(self.0) },
            "av_frame_make_writable",
        )?;
        Ok(())
    }
    pub fn unref(&mut self) {
        unsafe { sys::av_frame_unref(self.0) }
    }
}
impl Drop for Frame {
    fn drop(&mut self) {
        unsafe { sys::av_frame_free(&mut self.0) }
    }
}

/// Owned AVPacket.
pub struct Packet(pub *mut sys::AVPacket);
unsafe impl Send for Packet {}
impl Packet {
    pub fn alloc() -> Result<Self> {
        let p = unsafe { sys::av_packet_alloc() };
        if p.is_null() {
            bail!("av_packet_alloc failed");
        }
        Ok(Self(p))
    }
    pub fn data(&self) -> &[u8] {
        unsafe {
            let p = &*self.0;
            if p.data.is_null() || p.size <= 0 {
                &[]
            } else {
                std::slice::from_raw_parts(p.data, p.size as usize)
            }
        }
    }
    pub fn unref(&mut self) {
        unsafe { sys::av_packet_unref(self.0) }
    }
}
impl Drop for Packet {
    fn drop(&mut self) {
        unsafe { sys::av_packet_free(&mut self.0) }
    }
}

/// Owned AVCodecContext.
pub struct CodecCtx(pub *mut sys::AVCodecContext);
unsafe impl Send for CodecCtx {}
impl Drop for CodecCtx {
    fn drop(&mut self) {
        unsafe { sys::avcodec_free_context(&mut self.0) }
    }
}

/// Owned AVBufferRef (hw device context).
pub struct BufRef(pub *mut sys::AVBufferRef);
unsafe impl Send for BufRef {}
impl Drop for BufRef {
    fn drop(&mut self) {
        unsafe { sys::av_buffer_unref(&mut self.0) }
    }
}

/// AVDictionary builder consumed by avcodec_open2.
pub struct Dict(pub *mut sys::AVDictionary);
impl Dict {
    pub fn new() -> Self {
        Self(ptr::null_mut())
    }
    pub fn set(&mut self, k: &str, v: &str) {
        let (k, v) = (CString::new(k).unwrap(), CString::new(v).unwrap());
        unsafe { sys::av_dict_set(&mut self.0, k.as_ptr(), v.as_ptr(), 0) };
    }
}
impl Drop for Dict {
    fn drop(&mut self) {
        unsafe { sys::av_dict_free(&mut self.0) }
    }
}

pub fn find_encoder(name: &str) -> Result<*const sys::AVCodec> {
    let c = CString::new(name)?;
    let p = unsafe { sys::avcodec_find_encoder_by_name(c.as_ptr()) };
    if p.is_null() {
        Err(anyhow!("encoder {name} not compiled into this FFmpeg"))
    } else {
        Ok(p)
    }
}

/// Colour converter / scaler (swscale frame API, slice-threaded).
pub struct Scaler {
    ctx: *mut sys::SwsContext,
    src: Frame,
}
unsafe impl Send for Scaler {}

impl Scaler {
    pub fn new(threads: i64) -> Self {
        unsafe {
            let ctx = sys::sws_alloc_context();
            assert!(!ctx.is_null(), "sws_alloc_context failed");
            let set = |k: &str, v: i64| {
                let k = CString::new(k).unwrap();
                sys::av_opt_set_int(ctx.cast(), k.as_ptr(), v, 0);
            };
            // Bilinear: good speed/quality trade-off for downscaling video; exact copy when sizes match.
            set("sws_flags", sys::SwsFlags::SWS_BILINEAR as i64);
            set("threads", threads);
            Self {
                ctx,
                src: Frame::alloc().expect("av_frame_alloc"),
            }
        }
    }

    /// Converts a packed BGRA image into `dst` (planar/semi-planar YUV tagged BT.709 limited),
    /// scaling if sizes differ.
    pub fn convert_bgra(
        &mut self,
        data: &[u8],
        stride: usize,
        w: u32,
        h: u32,
        dst: &mut Frame,
    ) -> Result<()> {
        if w == 0
            || h == 0
            || stride < w as usize * 4
            || data.len() < stride * (h as usize - 1) + w as usize * 4
        {
            bail!(
                "captured frame buffer invalid ({w}x{h} stride {stride} len {})",
                data.len()
            );
        }
        unsafe {
            // Non-owning view of the captured pixels (no buf refs, so nothing to free).
            let f = &mut *self.src.0;
            f.format = AVPixelFormat::AV_PIX_FMT_BGRA as i32;
            f.width = w as i32;
            f.height = h as i32;
            f.data[0] = data.as_ptr().cast_mut();
            f.linesize[0] = stride as i32;
            f.color_range = sys::AVColorRange::AVCOL_RANGE_JPEG;
            f.colorspace = sys::AVColorSpace::AVCOL_SPC_RGB;
            check(
                sys::sws_scale_frame(self.ctx, dst.0, self.src.0),
                "sws_scale_frame",
            )?;
            f.data[0] = ptr::null_mut();
        }
        Ok(())
    }
}
impl Drop for Scaler {
    fn drop(&mut self) {
        unsafe { sys::sws_free_context(&mut self.ctx) }
    }
}
