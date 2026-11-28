//! Stub backend for platforms without a capture implementation yet
//! (macOS: ScreenCaptureKit, Linux: PipeWire portal).

use crate::CaptureStatsInner;
use lumora_proto::{CaptureSource, CaptureTarget, CapturedFrame};
use std::sync::Arc;

pub struct Session;

pub fn list_sources(_thumbnails: bool) -> anyhow::Result<Vec<CaptureSource>> {
    anyhow::bail!("bu platform henüz desteklenmiyor")
}

pub fn start(
    _target: CaptureTarget,
    _max_fps: u32,
    _on_frame: Box<dyn FnMut(CapturedFrame) + Send>,
    _on_closed: Box<dyn FnOnce() + Send>,
    _stats: Arc<CaptureStatsInner>,
) -> anyhow::Result<Session> {
    anyhow::bail!("bu platform henüz desteklenmiyor")
}
