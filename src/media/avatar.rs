//! Profile-photo pipeline: user-chosen square crop -> resize -> JPEG-encode under
//! [`lumora_proto::MAX_AVATAR_BYTES`], plus the two ways to get a source image:
//! a one-shot webcam snapshot, or a file picked from disk.
//!
//! This is deliberately separate from `camera_io.rs` / `CameraIo`: that module is the
//! persistent room video-call camera pipeline (capture -> H.264 -> network). This module
//! only ever needs a single still frame and never touches the network or the room.
//!
//! All actual image decode/crop/resize/encode happens here, in the `lumora` binary crate.
//! `lumora-proto` and `lumora-net` stay dependency-free / pixel-blind: they only see the
//! final encoded bytes and a byte-length cap.

use image::{DynamicImage, RgbaImage, imageops, imageops::FilterType};
use lumora_proto::{CapturedFrame, MAX_AVATAR_BYTES};
use std::sync::{Arc, Mutex};

/// Target square size for a processed avatar.
const TARGET: u32 = 256;
/// Fallback size tried if `TARGET` cannot be encoded under the cap at any tried quality.
const FALLBACK: u32 = 192;
/// JPEG quality levels tried in order, highest first.
const QUALITIES: [u8; 3] = [80, 60, 40];

/// Longest side a picked photo is downscaled to before it enters the crop editor, so the
/// per-frame CPU preview stays cheap.
const MAX_SOURCE: u32 = 1024;
/// Side (px) of the crop editor's square preview.
pub const PREVIEW: u32 = 280;
/// Highest zoom factor of the crop editor (1.0 = the shorter side fills the crop square).
pub const MAX_ZOOM: f32 = 4.0;

/// A square region of the source image, in source pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CropRect {
    pub x: u32,
    pub y: u32,
    pub side: u32,
}

/// Pan/zoom state of the crop editor over a `w` x `h` source. Pure math: the visible crop
/// square has side `min(w, h) / zoom` and is always kept fully inside the image.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CropView {
    w: u32,
    h: u32,
    zoom: f32,
    /// Crop-square center, in source pixels.
    cx: f32,
    cy: f32,
}

impl CropView {
    /// Zoom 1.0, centered.
    pub fn new(w: u32, h: u32) -> Self {
        Self { w, h, zoom: 1.0, cx: w as f32 / 2.0, cy: h as f32 / 2.0 }
    }

    pub fn zoom(&self) -> f32 {
        self.zoom
    }

    fn side(&self) -> f32 {
        self.w.min(self.h) as f32 / self.zoom
    }

    /// Sets the zoom (clamped to `1.0..=MAX_ZOOM`) around the current center.
    pub fn set_zoom(&mut self, zoom: f32) {
        self.zoom = zoom.clamp(1.0, MAX_ZOOM);
        self.clamp();
    }

    /// Drags the image by `(dx, dy)` screen pixels in a `viewport`-pixel preview: the image
    /// follows the cursor, so the crop window moves the opposite way.
    pub fn pan(&mut self, dx: f32, dy: f32, viewport: f32) {
        let k = self.side() / viewport;
        self.cx -= dx * k;
        self.cy -= dy * k;
        self.clamp();
    }

    fn clamp(&mut self) {
        let half = self.side() / 2.0;
        self.cx = self.cx.clamp(half, (self.w as f32 - half).max(half));
        self.cy = self.cy.clamp(half, (self.h as f32 - half).max(half));
    }

    /// The selected region, rounded to whole pixels and inside the image.
    pub fn rect(&self) -> CropRect {
        let max_side = self.w.min(self.h).max(1);
        let side = (self.side().round() as u32).clamp(1, max_side);
        let origin = |c: f32, extent: u32| ((c - side as f32 / 2.0).round().max(0.0) as u32).min(extent.saturating_sub(side));
        CropRect { x: origin(self.cx, self.w), y: origin(self.cy, self.h), side }
    }
}

/// Downscales (never upscales) a decoded photo so its longest side is at most [`MAX_SOURCE`].
pub fn limit_source(img: DynamicImage) -> RgbaImage {
    if img.width().max(img.height()) > MAX_SOURCE {
        img.resize(MAX_SOURCE, MAX_SOURCE, FilterType::Triangle).to_rgba8()
    } else {
        img.to_rgba8()
    }
}

/// `rect` of `src` as a `size` x `size` image, `None` if the rect does not fit inside `src`.
fn crop_resized(src: &RgbaImage, rect: CropRect, size: u32, filter: FilterType) -> Option<RgbaImage> {
    let fits = rect.side > 0
        && rect.x.checked_add(rect.side).is_some_and(|r| r <= src.width())
        && rect.y.checked_add(rect.side).is_some_and(|b| b <= src.height());
    fits.then(|| {
        // Resample straight from a view of the source: no intermediate crop copy.
        let view = imageops::crop_imm(src, rect.x, rect.y, rect.side, rect.side);
        imageops::resize(&*view, size, size, filter)
    })
}

/// Longest working copy side budget: its shorter side is at most two previews wide, which is
/// plenty for a sharp `PREVIEW` render at the maximum zoom's shrink and cheap to resample.
const WORK_SHORT: u32 = PREVIEW * 2;

/// Downscaled copy of `src` (shorter side at most [`WORK_SHORT`]) used for the live preview;
/// `src` itself is kept for the final encode. Shares `src` when it is already small enough.
pub fn working_copy(src: &Arc<RgbaImage>) -> Arc<RgbaImage> {
    let short = src.width().min(src.height());
    if short <= WORK_SHORT {
        return src.clone();
    }
    let k = WORK_SHORT as f32 / short as f32;
    let nw = ((src.width() as f32 * k).round() as u32).max(1);
    let nh = ((src.height() as f32 * k).round() as u32).max(1);
    Arc::new(imageops::resize(&**src, nw, nh, FilterType::Triangle))
}

impl CropRect {
    /// This rect (in an image of size `from`) expressed in an image of size `to` (a scaled copy),
    /// rounded and kept inside `to`.
    pub fn map_to(self, from: (u32, u32), to: (u32, u32)) -> CropRect {
        let sx = to.0 as f32 / from.0.max(1) as f32;
        let sy = to.1 as f32 / from.1.max(1) as f32;
        let side = ((self.side as f32 * sx).round() as u32).clamp(1, to.0.min(to.1).max(1));
        let x = ((self.x as f32 * sx).round() as u32).min(to.0.saturating_sub(side));
        let y = ((self.y as f32 * sy).round() as u32).min(to.1.saturating_sub(side));
        CropRect { x, y, side }
    }
}

/// The editor preview: `rect` scaled to `PREVIEW`, with everything outside the inscribed
/// circle dimmed so the user sees what the round avatar will contain.
pub fn render_preview(src: &RgbaImage, rect: CropRect) -> Option<RgbaImage> {
    let mut img = crop_resized(src, rect, PREVIEW, FilterType::Triangle)?;
    let r = PREVIEW as f32 / 2.0;
    for (x, y, px) in img.enumerate_pixels_mut() {
        let dist = ((x as f32 + 0.5 - r).powi(2) + (y as f32 + 0.5 - r).powi(2)).sqrt();
        let outside = (dist - r + 0.5).clamp(0.0, 1.0);
        let keep = 1.0 - 0.65 * outside;
        for c in &mut px.0[..3] {
            *c = (*c as f32 * keep) as u8;
        }
    }
    Some(img)
}

/// Crops `rect` out of `src`, resizes to a fixed size and encodes as JPEG, stepping quality
/// down and finally shrinking dimensions if needed to stay under [`MAX_AVATAR_BYTES`].
/// Bounded: at most `2 * QUALITIES.len()` encode attempts, so this never loops
/// indefinitely; if even `FALLBACK` at the lowest quality does not fit (should not happen
/// in practice — a 192x192 JPEG at quality 40 is a few KB at most) or `rect` does not fit
/// inside `src`, this returns `None` rather than exceeding the cap.
pub fn encode_avatar_crop(src: &RgbaImage, rect: CropRect) -> Option<Vec<u8>> {
    for &size in &[TARGET, FALLBACK] {
        let resized = DynamicImage::ImageRgba8(crop_resized(src, rect, size, FilterType::Lanczos3)?).to_rgb8();
        for quality in QUALITIES {
            let mut buf = Vec::new();
            let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, quality);
            if enc.encode_image(&resized).is_ok() && buf.len() <= MAX_AVATAR_BYTES {
                return Some(buf);
            }
        }
    }
    None
}

/// `lumora_camera`/`CapturedFrame` BGRA8 (B, G, R, A byte order; see `CapturedFrame`'s doc)
/// -> a decoded RGBA image ready for the crop editor.
fn bgra_to_image(width: u32, height: u32, stride: u32, data: &[u8]) -> DynamicImage {
    let mut rgba = vec![0u8; (width as usize) * (height as usize) * 4];
    for row in 0..height as usize {
        let src = &data[row * stride as usize..row * stride as usize + width as usize * 4];
        let dst = &mut rgba[row * width as usize * 4..(row + 1) * width as usize * 4];
        for (s, d) in src.chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
            d[0] = s[2]; // R
            d[1] = s[1]; // G
            d[2] = s[0]; // B
            d[3] = 255;
        }
    }
    DynamicImage::ImageRgba8(image::RgbaImage::from_raw(width, height, rgba).expect("buffer sized exactly width*height*4"))
}

/// Live one-shot camera session for the "take a photo" modal. A fresh, independent session
/// via `lumora_camera::start` — NOT the persistent room camera (`CameraIo`); this is dropped
/// (stopping the capture thread and releasing the device) the instant the modal closes,
/// whether by capture, cancel, or close.
pub struct AvatarCamera {
    _session: lumora_camera::CameraSession,
    latest: Arc<Mutex<Option<CapturedFrame>>>,
}

impl AvatarCamera {
    /// Opens the default camera at a small preview resolution.
    pub fn start() -> Result<Self, String> {
        let latest: Arc<Mutex<Option<CapturedFrame>>> = Arc::default();
        let l = latest.clone();
        let session = lumora_camera::start(
            None,
            640,
            480,
            30,
            move |f: CapturedFrame| {
                *l.lock().unwrap() = Some(f);
            },
            |_err: String| {
                // Best-effort preview: a mid-stream failure just leaves `latest` stale;
                // the modal's "Çek" captures whatever frame it last had (or fails
                // gracefully with `None` if none ever arrived).
            },
        )
        .map_err(|e| format!("{e:#}"))?;
        Ok(Self { _session: session, latest })
    }

    /// Latest frame decoded to RGBA8, for an `iced::widget::image::Handle::from_rgba`
    /// preview. `None` until the first frame arrives.
    pub fn latest_rgba(&self) -> Option<(u32, u32, Vec<u8>)> {
        let frame = self.latest.lock().unwrap().clone()?;
        let img = bgra_to_image(frame.width, frame.height, frame.stride, &frame.data).to_rgba8();
        let (w, h) = img.dimensions();
        Some((w, h, img.into_raw()))
    }

    /// The current frame as the crop editor's source image. `None` if no frame has arrived yet.
    pub fn capture(&self) -> Option<RgbaImage> {
        let frame = self.latest.lock().unwrap().clone()?;
        Some(bgra_to_image(frame.width, frame.height, frame.stride, &frame.data).to_rgba8())
    }
}

/// "Galeriden seç": opens the native file picker filtered to common image types and
/// decodes the chosen file (downscaled by [`limit_source`]) for the crop editor. `None` if
/// the dialog was cancelled, the file could not be read, or it is not a decodable image.
pub async fn pick_from_gallery() -> Option<RgbaImage> {
    let file = rfd::AsyncFileDialog::new()
        .add_filter("Görsel", &["png", "jpg", "jpeg", "webp", "bmp"])
        .set_title("Profil fotoğrafı seç")
        .pick_file()
        .await?;
    let bytes = file.read().await;
    tokio::task::spawn_blocking(move || image::load_from_memory(&bytes).ok().map(limit_source))
        .await
        .ok()
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: u32, h: u32) -> RgbaImage {
        RgbaImage::from_pixel(w, h, image::Rgba([200, 100, 50, 255]))
    }

    fn full(src: &RgbaImage) -> CropRect {
        CropView::new(src.width(), src.height()).rect()
    }

    #[test]
    fn crops_to_square_and_fits_under_cap() {
        let src = solid(800, 450);
        let jpeg = encode_avatar_crop(&src, full(&src)).expect("should encode");
        assert!(jpeg.len() <= MAX_AVATAR_BYTES);
        let decoded = image::load_from_memory(&jpeg).unwrap();
        assert_eq!(decoded.width(), decoded.height());
        assert_eq!(decoded.width(), TARGET);
    }

    #[test]
    fn handles_tiny_images() {
        let src = solid(10, 10);
        let jpeg = encode_avatar_crop(&src, full(&src)).expect("should encode");
        assert!(jpeg.len() <= MAX_AVATAR_BYTES);
    }

    #[test]
    fn rejects_rects_outside_the_image() {
        let src = solid(100, 50);
        assert!(encode_avatar_crop(&src, CropRect { x: 0, y: 0, side: 0 }).is_none());
        assert!(encode_avatar_crop(&src, CropRect { x: 60, y: 0, side: 50 }).is_none());
        assert!(encode_avatar_crop(&src, CropRect { x: 0, y: 10, side: 50 }).is_none());
        assert!(encode_avatar_crop(&src, CropRect { x: u32::MAX, y: 0, side: 50 }).is_none());
    }

    #[test]
    fn encodes_exactly_the_selected_region() {
        // Left half red, right half blue; crop only the right (blue) square.
        let mut src = RgbaImage::from_pixel(200, 100, image::Rgba([255, 0, 0, 255]));
        for y in 0..100 {
            for x in 100..200 {
                src.put_pixel(x, y, image::Rgba([0, 0, 255, 255]));
            }
        }
        let jpeg = encode_avatar_crop(&src, CropRect { x: 100, y: 0, side: 100 }).unwrap();
        let px = image::load_from_memory(&jpeg).unwrap().to_rgb8();
        for (x, y) in [(5, 5), (128, 128), (250, 250)] {
            let p = px.get_pixel(x, y).0;
            assert!(p[2] > 200 && p[0] < 60, "pixel {x},{y} = {p:?}");
        }
    }

    #[test]
    fn view_starts_centered_with_shorter_side() {
        assert_eq!(CropView::new(800, 450).rect(), CropRect { x: 175, y: 0, side: 450 });
        assert_eq!(CropView::new(300, 300).rect(), CropRect { x: 0, y: 0, side: 300 });
    }

    #[test]
    fn zoom_is_clamped_and_shrinks_the_crop() {
        let mut v = CropView::new(800, 400);
        v.set_zoom(2.0);
        assert_eq!(v.rect(), CropRect { x: 300, y: 100, side: 200 });
        v.set_zoom(99.0);
        assert_eq!(v.zoom(), MAX_ZOOM);
        v.set_zoom(0.1);
        assert_eq!(v.zoom(), 1.0);
    }

    #[test]
    fn pan_moves_opposite_to_the_drag_and_clamps() {
        let mut v = CropView::new(800, 400);
        v.set_zoom(2.0); // crop side 200 -> 280 px preview, 200/280 source px per screen px
        let before = v.rect();
        v.pan(28.0, 0.0, 280.0); // drag right by 28 px -> crop window moves left by 20 source px
        assert_eq!(v.rect().x, before.x - 20);
        v.pan(1.0e6, 1.0e6, 280.0);
        assert_eq!(v.rect(), CropRect { x: 0, y: 0, side: 200 });
        v.pan(-1.0e6, -1.0e6, 280.0);
        assert_eq!(v.rect(), CropRect { x: 600, y: 200, side: 200 });
    }

    #[test]
    fn zooming_out_pulls_the_crop_back_inside() {
        let mut v = CropView::new(800, 400);
        v.set_zoom(4.0);
        v.pan(-1.0e6, -1.0e6, 280.0);
        v.set_zoom(1.0);
        let r = v.rect();
        assert!(r.x + r.side <= 800 && r.y + r.side <= 400);
        assert_eq!(r.side, 400);
    }

    #[test]
    fn rect_always_fits_for_odd_sizes() {
        for (w, h) in [(1, 1), (3, 1000), (1023, 769), (640, 480)] {
            for z in [1.0, 1.37, 2.9, MAX_ZOOM] {
                let mut v = CropView::new(w, h);
                v.set_zoom(z);
                for d in [-1.0e5, -13.0, 0.0, 77.0, 1.0e5] {
                    v.pan(d, -d, 280.0);
                    let r = v.rect();
                    assert!(r.side >= 1 && r.x + r.side <= w && r.y + r.side <= h, "{w}x{h} z{z} {r:?}");
                }
            }
        }
    }

    #[test]
    fn preview_dims_outside_the_circle_only() {
        let src = solid(100, 100);
        let img = render_preview(&src, full(&src)).unwrap();
        assert_eq!(img.dimensions(), (PREVIEW, PREVIEW));
        assert_eq!(img.get_pixel(PREVIEW / 2, PREVIEW / 2).0, [200, 100, 50, 255]);
        let corner = img.get_pixel(0, 0).0;
        assert!(corner[0] < 100 && corner[3] == 255);
    }

    #[test]
    fn working_copy_is_small_and_rect_mapping_stays_consistent() {
        let small = Arc::new(solid(300, 200));
        assert!(Arc::ptr_eq(&working_copy(&small), &small), "small sources are shared, not copied");
        let big = Arc::new(solid(1024, 768));
        let work = working_copy(&big);
        assert_eq!(work.height(), WORK_SHORT);
        assert_eq!(work.width(), (1024.0 * WORK_SHORT as f32 / 768.0).round() as u32);
        let from = (big.width(), big.height());
        let to = (work.width(), work.height());
        let mut v = CropView::new(from.0, from.1);
        for z in [1.0, 1.7, MAX_ZOOM] {
            v.set_zoom(z);
            for d in [-1.0e5, -40.0, 0.0, 90.0, 1.0e5] {
                v.pan(d, d / 2.0, 280.0);
                let r = v.rect();
                let m = r.map_to(from, to);
                assert!(m.side >= 1 && m.x + m.side <= to.0 && m.y + m.side <= to.1, "{r:?} -> {m:?}");
                let k = to.1 as f32 / from.1 as f32;
                assert!((m.side as f32 - r.side as f32 * k).abs() <= 1.0);
                assert!((m.x as f32 - r.x as f32 * k).abs() <= 1.5);
                assert!((m.y as f32 - r.y as f32 * k).abs() <= 1.5);
                assert!(render_preview(&work, m).is_some());
            }
        }
    }

    #[test]
    fn limit_source_caps_the_longest_side_and_keeps_aspect() {
        let big = limit_source(DynamicImage::ImageRgba8(solid(2048, 1024)));
        assert_eq!(big.dimensions(), (1024, 512));
        let small = limit_source(DynamicImage::ImageRgba8(solid(300, 200)));
        assert_eq!(small.dimensions(), (300, 200));
    }

    #[test]
    fn bgra_to_image_swaps_channels() {
        // One BGRA pixel: B=10, G=20, R=30, A=ignored.
        let img = bgra_to_image(1, 1, 4, &[10, 20, 30, 0]).to_rgba8();
        assert_eq!(img.get_pixel(0, 0).0, [30, 20, 10, 255]);
    }
}
