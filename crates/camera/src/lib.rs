#![allow(clippy::chunks_exact_to_as_chunks)]
//! Webcam capture (Media Foundation on Windows), producing BGRA8 frames.

use lumora_proto::CapturedFrame;

pub mod convert;
#[cfg(windows)]
mod mf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CameraInfo {
    pub id: String,
    pub name: String,
}

/// Lists available cameras (empty on error / unsupported platforms).
pub fn list_cameras() -> Vec<CameraInfo> {
    #[cfg(windows)]
    {
        mf::list_cameras()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// Running capture; dropping it stops the capture thread (joined).
pub struct CameraSession {
    #[cfg(windows)]
    inner: mf::Session,
}

impl CameraSession {
    pub fn resolution(&self) -> (u32, u32) {
        #[cfg(windows)]
        {
            self.inner.resolution()
        }
        #[cfg(not(windows))]
        {
            (0, 0)
        }
    }
    pub fn stop(self) {}
}

/// Opens `id` (None = first camera) with the mode closest to width×height@fps
/// (never above 1280×720) and delivers BGRA frames from a capture thread.
/// `on_error` is called at most once if the device fails mid-stream.
pub fn start(
    id: Option<&str>,
    width: u32,
    height: u32,
    fps: u32,
    on_frame: impl FnMut(CapturedFrame) + Send + 'static,
    on_error: impl FnOnce(String) + Send + 'static,
) -> anyhow::Result<CameraSession> {
    #[cfg(windows)]
    {
        let inner = mf::Session::start(id, width, height, fps, Box::new(on_frame), Box::new(on_error))?;
        Ok(CameraSession { inner })
    }
    #[cfg(not(windows))]
    {
        let _ = (id, width, height, fps, on_frame, on_error);
        anyhow::bail!("bu platform henüz desteklenmiyor")
    }
}
