//! Profile-photo pipeline: center-crop -> resize -> JPEG-encode under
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

use image::{DynamicImage, GenericImageView, imageops::FilterType};
use lumora_proto::{CapturedFrame, MAX_AVATAR_BYTES};
use std::sync::{Arc, Mutex};

/// Target square size for a processed avatar.
const TARGET: u32 = 256;
/// Fallback size tried if `TARGET` cannot be encoded under the cap at any tried quality.
const FALLBACK: u32 = 192;
/// JPEG quality levels tried in order, highest first.
const QUALITIES: [u8; 3] = [80, 60, 40];

/// Center-crops `img` to a square (the shorter side), resizes to a fixed size and encodes
/// as JPEG, stepping quality down and finally shrinking dimensions if needed to stay under
/// [`MAX_AVATAR_BYTES`]. Bounded: at most `2 * QUALITIES.len()` encode attempts, so this
/// never loops indefinitely; if even `FALLBACK` at the lowest quality does not fit (should
/// not happen in practice — a 192x192 JPEG at quality 40 is a few KB at most) this gives up
/// and returns `None` rather than exceeding the cap.
pub fn process_to_jpeg(img: DynamicImage) -> Option<Vec<u8>> {
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    let side = w.min(h);
    let x = (w - side) / 2;
    let y = (h - side) / 2;
    let square = img.crop_imm(x, y, side, side);

    for &size in &[TARGET, FALLBACK] {
        let resized = square.resize_exact(size, size, FilterType::Lanczos3).to_rgb8();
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
/// -> a decoded RGBA image ready for [`process_to_jpeg`].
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

    /// Runs the current frame through [`process_to_jpeg`]. `None` if no frame has arrived
    /// yet or processing failed.
    pub fn capture(&self) -> Option<Vec<u8>> {
        let frame = self.latest.lock().unwrap().clone()?;
        process_to_jpeg(bgra_to_image(frame.width, frame.height, frame.stride, &frame.data))
    }
}

/// "Galeriden seç": opens the native file picker filtered to common image types, decodes
/// the chosen file and runs it through [`process_to_jpeg`]. `None` if the dialog was
/// cancelled, the file could not be read, or it is not a decodable image.
pub async fn pick_from_gallery() -> Option<Vec<u8>> {
    let file = rfd::AsyncFileDialog::new()
        .add_filter("Görsel", &["png", "jpg", "jpeg", "webp", "bmp"])
        .set_title("Profil fotoğrafı seç")
        .pick_file()
        .await?;
    let bytes = file.read().await;
    tokio::task::spawn_blocking(move || {
        let img = image::load_from_memory(&bytes).ok()?;
        process_to_jpeg(img)
    })
    .await
    .ok()
    .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: u32, h: u32) -> DynamicImage {
        DynamicImage::ImageRgb8(image::RgbImage::from_pixel(w, h, image::Rgb([200, 100, 50])))
    }

    #[test]
    fn crops_to_square_and_fits_under_cap() {
        let jpeg = process_to_jpeg(solid(800, 450)).expect("should encode");
        assert!(jpeg.len() <= MAX_AVATAR_BYTES);
        let decoded = image::load_from_memory(&jpeg).unwrap();
        assert_eq!(decoded.width(), decoded.height());
        assert_eq!(decoded.width(), TARGET);
    }

    #[test]
    fn handles_already_square_and_tiny_images() {
        let jpeg = process_to_jpeg(solid(10, 10)).expect("should encode");
        assert!(jpeg.len() <= MAX_AVATAR_BYTES);
    }

    #[test]
    fn rejects_zero_sized_images_without_panicking() {
        assert!(process_to_jpeg(DynamicImage::new_rgb8(0, 0)).is_none());
    }

    #[test]
    fn bgra_to_image_swaps_channels() {
        // One BGRA pixel: B=10, G=20, R=30, A=ignored.
        let img = bgra_to_image(1, 1, 4, &[10, 20, 30, 0]).to_rgba8();
        assert_eq!(img.get_pixel(0, 0).0, [30, 20, 10, 255]);
    }
}
