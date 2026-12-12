//! Synthetic camera feed.

use super::*;
use super::synth::{hsv, rgb_to_yuv};

pub(super) const CW: usize = 640;
pub(super) const CH: usize = 360;
const CSTRIDE: usize = CW + 32;

/// Owns one fake camera generator thread; dropping it stops the thread.
pub(super) struct CamGen {
    pub(super) sink: FrameSink,
    stop: Arc<AtomicBool>,
}

impl CamGen {
    pub(super) fn start(hue: f32, mirror: Option<Arc<AtomicBool>>) -> Self {
        let sink = FrameSink::new();
        let stop = Arc::new(AtomicBool::new(false));
        let (s, st) = (sink.clone(), stop.clone());
        let _ = std::thread::Builder::new().name("lumora-mock-cam".into()).spawn(move || camera_generate(s, st, hue, mirror));
        Self { sink, stop }
    }
}

impl Drop for CamGen {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// 0 = background, 1 = person silhouette, 2 = corner badge (makes mirroring visible).
fn camera_kind(x: usize, y: usize) -> u8 {
    let (fx, fy) = (x as f32, y as f32);
    let head = (fx - 320.0).powi(2) + (fy - 140.0).powi(2) < 62.0 * 62.0;
    let body = ((fx - 320.0) / 150.0).powi(2) + ((fy - 372.0) / 140.0).powi(2) < 1.0;
    u8::from(head || body)
}

/// (gradient pattern 640x360, UV plane, silhouette spans (row, x0, x1, kind)).
type Span = (usize, usize, usize, u8);

fn camera_base(hue: f32) -> (Vec<u8>, Vec<u8>, Vec<Span>) {
    let tau = std::f32::consts::TAU;
    let mut pat = vec![0u8; CW * CH];
    for row in 0..CH {
        for x in 0..CW {
            let phase = x as f32 / CW as f32 + row as f32 / CH as f32 * 0.5;
            pat[row * CW + x] = (60.0 + 90.0 * (0.5 + 0.5 * (phase * tau).sin())) as u8;
        }
    }
    let (r, g, b) = hsv(hue, 0.55, 0.85);
    let (_, bcb, bcr) = rgb_to_yuv(r, g, b);
    let (_, scb, scr) = rgb_to_yuv(226, 178, 150);
    let mut uv = vec![128u8; CSTRIDE * (CH / 2)];
    for cy in 0..CH / 2 {
        for cx in 0..CW / 2 {
            let (cb, cr) = if camera_kind(cx * 2, cy * 2) == 0 { (bcb, bcr) } else { (scb, scr) };
            uv[cy * CSTRIDE + cx * 2] = cb;
            uv[cy * CSTRIDE + cx * 2 + 1] = cr;
        }
    }
    let mut spans = Vec::new();
    for row in 0..CH {
        let mut x = 0;
        while x < CW {
            let k = camera_kind(x, row);
            if k == 0 {
                x += 1;
                continue;
            }
            let start = x;
            while x < CW && camera_kind(x, row) == k {
                x += 1;
            }
            spans.push((row, start, x, k));
        }
    }
    (pat, uv, spans)
}

/// 30 fps, 640x360 NV12 producer: a drifting gradient behind a silhouette.
fn camera_generate(sink: FrameSink, stop: Arc<AtomicBool>, hue: f32, mirror: Option<Arc<AtomicBool>>) {
    let (pat, uv, spans) = camera_base(hue);
    let period = Duration::from_millis(33);
    let start = Instant::now();
    let mut n: u64 = 0;
    while !stop.load(Ordering::Relaxed) {
        let deadline = start + period * n as u32;
        if let Some(left) = deadline.checked_duration_since(Instant::now()) {
            std::thread::sleep(left);
        }
        let shift = (n as usize * 4) % CW;
        let mut y = vec![0u8; CSTRIDE * CH];
        for row in 0..CH {
            let src = &pat[row * CW..(row + 1) * CW];
            let dst = &mut y[row * CSTRIDE..row * CSTRIDE + CW];
            dst[..CW - shift].copy_from_slice(&src[shift..]);
            dst[CW - shift..].copy_from_slice(&src[..shift]);
        }
        for &(row, x0, x1, kind) in &spans {
            let v = if kind == 2 { 235 } else { 190 };
            y[row * CSTRIDE + x0..row * CSTRIDE + x1].fill(v);
        }
        let mut uv_out = uv.clone();
        if mirror.as_ref().is_some_and(|m| m.load(Ordering::Relaxed)) {
            super::super::flip::flip_nv12(&mut y, CSTRIDE, &mut uv_out, CSTRIDE, CW, CH);
        }
        sink.push(Arc::new(VideoFrame {
            width: CW as u32,
            height: CH as u32,
            y,
            y_stride: CSTRIDE as u32,
            uv: uv_out,
            uv_stride: CSTRIDE as u32,
            pts_us: n * 1_000_000 / 30,
        }));
        n += 1;
    }
}

/// Stable hue per peer id so fake cameras look different.
pub(super) fn peer_hue(id: &PeerId) -> f32 {
    id.0.bytes().fold(7u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32)) as f32 % 360.0
}
