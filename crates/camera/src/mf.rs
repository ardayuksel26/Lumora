//! Media Foundation source-reader backend.

use crate::{CameraInfo, convert};
use anyhow::{Result, anyhow};
use lumora_proto::{CapturedFrame, media_clock_us};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{
    COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::core::GUID;

type FrameCb = Box<dyn FnMut(CapturedFrame) + Send>;
type ErrCb = Box<dyn FnOnce(String) + Send>;

struct MfGuard;
impl MfGuard {
    fn new() -> Result<Self> {
        unsafe {
            // S_FALSE / RPC_E_CHANGED_MODE are fine for our purposes.
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            MFStartup(MF_VERSION, MFSTARTUP_FULL)
                .map_err(|e| anyhow!("Media Foundation başlatılamadı: {e}"))?;
        }
        Ok(MfGuard)
    }
}
impl Drop for MfGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
            CoUninitialize();
        }
    }
}

fn friendly(e: &windows::core::Error) -> String {
    let c = e.code().0 as u32;
    match c {
        0x80070005 | 0x80070006 => {
            "Kameraya erişim engellendi — Windows Ayarlar > Gizlilik > Kamera".into()
        }
        0x80070020 | 0xC00D3704 | 0xC00D3EA3 | 0xC00D3E85 | 0xC00D36B2 => {
            "Kamera başka bir uygulama tarafından kullanılıyor".into()
        }
        0xC00D3EA2 | 0x80070490 | 0xC00D3E8C | 0x8007048F => "Kamera bağlantısı kesildi".into(),
        _ => format!("Kamera hatası: {e}"),
    }
}

fn enum_devices() -> Result<Vec<IMFActivate>> {
    unsafe {
        let mut attrs: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut attrs, 1)?;
        let attrs = attrs.ok_or_else(|| anyhow!("MFCreateAttributes"))?;
        attrs.SetGUID(
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
        )?;
        let mut arr: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut n = 0u32;
        MFEnumDeviceSources(&attrs, &mut arr, &mut n).map_err(|e| anyhow!(friendly(&e)))?;
        let mut out = Vec::new();
        if !arr.is_null() {
            for i in 0..n as usize {
                // take ownership so Release happens on drop
                if let Some(a) = std::ptr::read(arr.add(i)) {
                    out.push(a);
                }
            }
            CoTaskMemFree(Some(arr as *const _));
        }
        Ok(out)
    }
}

fn get_string(a: &IMFActivate, key: &GUID) -> Option<String> {
    unsafe {
        let mut p = windows::core::PWSTR::null();
        let mut len = 0u32;
        a.GetAllocatedString(key, &mut p, &mut len).ok()?;
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(p.0, len as usize));
        CoTaskMemFree(Some(p.0 as *const _));
        Some(s)
    }
}

pub fn list_cameras() -> Vec<CameraInfo> {
    let Ok(_g) = MfGuard::new() else {
        return Vec::new();
    };
    let Ok(devs) = enum_devices() else {
        return Vec::new();
    };
    devs.iter()
        .filter_map(|a| {
            let id = get_string(a, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK)?;
            let name = get_string(a, &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME)
                .unwrap_or_else(|| "Kamera".into());
            Some(CameraInfo { id, name })
        })
        .collect()
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Fmt {
    Nv12,
    Yuy2,
    Rgb32,
}

#[derive(Clone, Copy)]
struct Mode {
    index: u32,
    w: u32,
    h: u32,
    fps: u32,
    sub: GUID,
}

fn pack(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | lo as u64
}
fn unpack(v: u64) -> (u32, u32) {
    ((v >> 32) as u32, v as u32)
}

const VIDEO_STREAM: u32 = 0xFFFF_FFFC; // MF_SOURCE_READER_FIRST_VIDEO_STREAM

fn pick_mode(reader: &IMFSourceReader, tw: u32, th: u32, tfps: u32) -> Option<Mode> {
    let mut best: Option<(i64, Mode)> = None;
    let mut i = 0;
    while let Ok(t) = unsafe { reader.GetNativeMediaType(VIDEO_STREAM, i) } {
        let idx = i;
        i += 1;
        unsafe {
            let Ok(sub) = t.GetGUID(&MF_MT_SUBTYPE) else {
                continue;
            };
            let Ok(fs) = t.GetUINT64(&MF_MT_FRAME_SIZE) else {
                continue;
            };
            let (w, h) = unpack(fs);
            let fps = t
                .GetUINT64(&MF_MT_FRAME_RATE)
                .map(|v| {
                    let (n, d) = unpack(v);
                    (n + d / 2).checked_div(d).unwrap_or(0)
                })
                .unwrap_or(0);
            if w > 1280 || h > 720 || w == 0 || h == 0 {
                continue;
            }
            let fmt_pen = if sub == MFVideoFormat_NV12 || sub == MFVideoFormat_YUY2 {
                0
            } else if sub == MFVideoFormat_MJPG {
                30
            } else if sub == MFVideoFormat_RGB32 {
                10
            } else {
                60
            };
            let size = (w as i64 - tw as i64).abs() + (h as i64 - th as i64).abs();
            let fps_pen = if fps >= tfps {
                (fps - tfps) as i64 * 4
            } else {
                (tfps - fps) as i64 * 30
            };
            let score = size * 10 + fps_pen + fmt_pen;
            if best.as_ref().is_none_or(|(s, _)| score < *s) {
                best = Some((
                    score,
                    Mode {
                        index: idx,
                        w,
                        h,
                        fps,
                        sub,
                    },
                ));
            }
        }
    }
    best.map(|(_, m)| m)
}

struct Opened {
    reader: IMFSourceReader,
    fmt: Fmt,
    w: u32,
    h: u32,
    stride: usize,
    flip: bool,
    source: IMFMediaSource,
}

fn open(id: Option<&str>, tw: u32, th: u32, tfps: u32) -> Result<Opened> {
    let devs = enum_devices()?;
    if devs.is_empty() {
        return Err(anyhow!("Kamera bulunamadı"));
    }
    let act = match id {
        None => &devs[0],
        Some(id) => devs
            .iter()
            .find(|a| {
                get_string(a, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK).as_deref()
                    == Some(id)
            })
            .ok_or_else(|| anyhow!("Kamera bulunamadı"))?,
    };
    unsafe {
        let source: IMFMediaSource = act.ActivateObject().map_err(|e| anyhow!(friendly(&e)))?;
        let mut attrs: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut attrs, 2)?;
        let attrs = attrs.unwrap();
        attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
        let reader = MFCreateSourceReaderFromMediaSource(&source, &attrs)
            .map_err(|e| anyhow!(friendly(&e)))?;
        let mode = pick_mode(&reader, tw, th, tfps)
            .ok_or_else(|| anyhow!("Kamera desteklenen bir video modu sunmuyor"))?;
        tracing::debug!(
            "camera mode {}x{}@{} index {}",
            mode.w,
            mode.h,
            mode.fps,
            mode.index
        );
        let native = reader.GetNativeMediaType(VIDEO_STREAM, mode.index)?;
        reader
            .SetCurrentMediaType(VIDEO_STREAM, None, &native)
            .map_err(|e| anyhow!(friendly(&e)))?;
        let mut candidates: Vec<(GUID, Fmt)> = Vec::new();
        if mode.sub == MFVideoFormat_NV12 {
            candidates.push((MFVideoFormat_NV12, Fmt::Nv12));
        } else if mode.sub == MFVideoFormat_YUY2 {
            candidates.push((MFVideoFormat_YUY2, Fmt::Yuy2));
        }
        candidates.push((MFVideoFormat_NV12, Fmt::Nv12));
        candidates.push((MFVideoFormat_YUY2, Fmt::Yuy2));
        candidates.push((MFVideoFormat_RGB32, Fmt::Rgb32));
        let mut chosen = None;
        for (g, f) in candidates {
            let out = MFCreateMediaType()?;
            out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            out.SetGUID(&MF_MT_SUBTYPE, &g)?;
            out.SetUINT64(&MF_MT_FRAME_SIZE, pack(mode.w, mode.h))?;
            if reader
                .SetCurrentMediaType(VIDEO_STREAM, None, &out)
                .is_ok()
            {
                chosen = Some(f);
                break;
            }
        }
        let fmt = chosen.ok_or_else(|| anyhow!("Kamera biçimi dönüştürülemedi"))?;
        let cur = reader.GetCurrentMediaType(VIDEO_STREAM)?;
        let (w, h) = unpack(cur.GetUINT64(&MF_MT_FRAME_SIZE)?);
        let raw_stride = cur.GetUINT32(&MF_MT_DEFAULT_STRIDE).map(|v| v as i32).ok();
        let flip = fmt == Fmt::Rgb32 && raw_stride.is_none_or(|s| s < 0);
        let stride = raw_stride
            .map(|s| s.unsigned_abs() as usize)
            .filter(|s| *s > 0)
            .unwrap_or(match fmt {
                Fmt::Nv12 => w as usize,
                Fmt::Yuy2 => w as usize * 2,
                Fmt::Rgb32 => w as usize * 4,
            });
        let _ = reader.SetStreamSelection(VIDEO_STREAM, true);
        Ok(Opened {
            reader,
            fmt,
            w,
            h,
            stride,
            flip,
            source,
        })
    }
}

pub struct Session {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    res: (u32, u32),
}

impl Session {
    pub fn start(
        id: Option<&str>,
        w: u32,
        h: u32,
        fps: u32,
        mut on_frame: FrameCb,
        on_error: ErrCb,
    ) -> Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let id = id.map(str::to_owned);
        let (tx, rx) = mpsc::channel::<Result<(u32, u32), String>>();
        let thread = std::thread::Builder::new()
            .name("lumora-camera".into())
            .spawn(move || {
                let _g = match MfGuard::new() {
                    Ok(g) => g,
                    Err(e) => {
                        let _ = tx.send(Err(e.to_string()));
                        return;
                    }
                };
                let o = match open(id.as_deref(), w, h, fps) {
                    Ok(o) => o,
                    Err(e) => {
                        let _ = tx.send(Err(e.to_string()));
                        return;
                    }
                };
                let _ = tx.send(Ok((o.w, o.h)));
                run(&o, &stop2, &mut on_frame, on_error);
                unsafe {
                    let _ = o.source.Shutdown();
                }
                drop(o);
            })?;
        match rx.recv() {
            Ok(Ok(res)) => Ok(Session {
                stop,
                thread: Some(thread),
                res,
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(anyhow!(e))
            }
            Err(_) => Err(anyhow!("Kamera iş parçacığı başlatılamadı")),
        }
    }

    pub fn resolution(&self) -> (u32, u32) {
        self.res
    }
}

fn run(o: &Opened, stop: &AtomicBool, on_frame: &mut FrameCb, on_error: ErrCb) {
    let (fw, fh) = (o.w as usize, o.h as usize);
    let mut bgra = vec![0u8; fw * fh * 4];
    let mut err_cb = Some(on_error);
    let mut fail = |msg: String| {
        if let Some(cb) = err_cb.take() {
            cb(msg);
        }
    };
    while !stop.load(Ordering::Relaxed) {
        let mut flags = 0u32;
        let mut sample: Option<IMFSample> = None;
        let r = unsafe {
            o.reader.ReadSample(
                VIDEO_STREAM,
                0,
                None,
                Some(&mut flags),
                None,
                Some(&mut sample),
            )
        };
        if stop.load(Ordering::Relaxed) {
            break;
        }
        if let Err(e) = r {
            fail(friendly(&e));
            break;
        }
        if flags & (MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 | MF_SOURCE_READERF_ERROR.0 as u32) != 0
        {
            fail("Kamera bağlantısı kesildi".into());
            break;
        }
        let Some(sample) = sample else { continue };
        let ts = media_clock_us();
        unsafe {
            let Ok(buf) = sample.ConvertToContiguousBuffer() else {
                continue;
            };
            let (mut p, mut max, mut len) = (std::ptr::null_mut::<u8>(), 0u32, 0u32);
            if buf.Lock(&mut p, Some(&mut max), Some(&mut len)).is_err() || p.is_null() {
                continue;
            }
            let src = std::slice::from_raw_parts(p, len as usize);
            let st = o.stride;
            let ok = match o.fmt {
                Fmt::Yuy2 if src.len() >= st * fh => {
                    convert::yuy2_to_bgra(src, st, fw, fh, &mut bgra);
                    true
                }
                Fmt::Nv12 if src.len() >= st * fh * 3 / 2 => {
                    convert::nv12_to_bgra(src, st, st * fh, fw, fh, &mut bgra);
                    true
                }
                Fmt::Rgb32 if src.len() >= st * fh => {
                    convert::rgb32_to_bgra(src, st, fw, fh, o.flip, &mut bgra);
                    true
                }
                _ => false,
            };
            let _ = buf.Unlock();
            if ok {
                on_frame(CapturedFrame {
                    width: o.w,
                    height: o.h,
                    stride: o.w * 4,
                    data: bgra.clone(),
                    timestamp_us: ts,
                });
            }
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
