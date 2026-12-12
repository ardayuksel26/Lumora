//! Synthetic content: the 1080p60 test pattern feed and capture-source thumbnails.

use super::*;

/// BT.709 limited-range RGB (0..255) -> (Y, Cb, Cr).
pub(super) fn rgb_to_yuv(r: u8, g: u8, b: u8) -> (u8, u8, u8) {
    let (r, g, b) = (r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0);
    let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    let cb = (b - y) / 1.8556;
    let cr = (r - y) / 1.5748;
    let q = |v: f32| v.round().clamp(0.0, 255.0) as u8;
    (q(16.0 + 219.0 * y), q(128.0 + 224.0 * cb), q(128.0 + 224.0 * cr))
}

const BARS: [(u8, u8, u8); 8] = [
    (255, 255, 255),
    (255, 255, 0),
    (0, 255, 255),
    (0, 255, 0),
    (255, 0, 255),
    (255, 0, 0),
    (0, 0, 255),
    (0, 0, 0),
];
const BAR_ROWS: usize = 648;
const RAMP_ROWS: usize = 756;
const BIT: usize = 56;

/// Static part of the test pattern: color bars, gray ramp, black footer.
fn base_planes() -> (Vec<u8>, Vec<u8>) {
    let mut y = vec![16u8; Y_STRIDE * H];
    let mut uv = vec![128u8; UV_STRIDE * (H / 2)];
    for row in 0..H {
        for x in 0..W {
            y[row * Y_STRIDE + x] = if row < BAR_ROWS {
                rgb_to_yuv(BARS[x * 8 / W].0, BARS[x * 8 / W].1, BARS[x * 8 / W].2).0
            } else if row < RAMP_ROWS {
                (16 + x * 219 / (W - 1)) as u8
            } else {
                16
            };
        }
    }
    for row in 0..BAR_ROWS / 2 {
        for cx in 0..W / 2 {
            let (r, g, b) = BARS[cx * 2 * 8 / W];
            let (_, cb, cr) = rgb_to_yuv(r, g, b);
            uv[row * UV_STRIDE + cx * 2] = cb;
            uv[row * UV_STRIDE + cx * 2 + 1] = cr;
        }
    }
    (y, uv)
}

/// Draws the per-frame parts: a sliding white bar and the frame counter as 16 binary cells.
fn draw_dynamic(y: &mut [u8], n: u64) {
    let x0 = (n as usize * 16) % W;
    for row in 780..900 {
        for dx in 0..64 {
            y[row * Y_STRIDE + (x0 + dx) % W] = 235;
        }
    }
    for bit in 0..16 {
        let v = if (n >> (15 - bit)) & 1 == 1 { 235 } else { 16 };
        let x0 = 40 + bit * (BIT + 8);
        for row in 960..960 + BIT {
            // Light frame around each cell so "0" cells stay visible.
            for x in x0..x0 + BIT {
                let edge = !(962..960 + BIT - 2).contains(&row) || !(x0 + 2..x0 + BIT - 2).contains(&x);
                y[row * Y_STRIDE + x] = if edge { 120 } else { v };
            }
        }
    }
}

/// 60 fps frame producer with drift-free pacing.
pub(super) fn generate(sink: FrameSink, stop: Arc<AtomicBool>, fps_out: Arc<AtomicU32>) {
    let (base_y, base_uv) = base_planes();
    let period = Duration::from_nanos(1_000_000_000 / 60);
    let start = Instant::now();
    let mut n: u64 = 0;
    let (mut window_start, mut window_frames) = (Instant::now(), 0u32);
    while !stop.load(Ordering::Relaxed) {
        let deadline = start + period * n as u32;
        loop {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let left = deadline - now;
            if left > Duration::from_micros(2500) {
                std::thread::sleep(left - Duration::from_micros(2000));
            } else {
                std::thread::yield_now();
            }
        }
        let mut y = base_y.clone();
        draw_dynamic(&mut y, n);
        sink.push(Arc::new(VideoFrame {
            width: W as u32,
            height: H as u32,
            y,
            y_stride: Y_STRIDE as u32,
            uv: base_uv.clone(),
            uv_stride: UV_STRIDE as u32,
            pts_us: n * 1_000_000 / 60,
        }));
        n += 1;
        window_frames += 1;
        if window_start.elapsed() >= Duration::from_secs(1) {
            fps_out.store(window_frames, Ordering::Relaxed);
            window_frames = 0;
            window_start = Instant::now();
        }
    }
}

/// 320x180 RGBA gradient; `window` adds a fake title bar so it reads as a window.
pub(super) fn gradient_thumbnail(seed: u32, window: bool) -> Thumbnail {
    let (w, h) = (320u32, 180u32);
    let hue = (seed * 53 % 360) as f32;
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let t = (x + y) as f32 / (w + h) as f32;
            let (r, g, b) = hsv(hue + t * 60.0, 0.65, 0.35 + 0.55 * (1.0 - t));
            let bar = window && y < 14;
            let (r, g, b) = if bar { (30, 30, 38) } else { (r, g, b) };
            rgba.extend_from_slice(&[r, g, b, 255]);
        }
    }
    Thumbnail { width: w, height: h, rgba }
}

pub(super) fn hsv(h: f32, s: f32, v: f32) -> (u8, u8, u8) {
    let h = h.rem_euclid(360.0) / 60.0;
    let c = v * s;
    let x = c * (1.0 - (h % 2.0 - 1.0).abs());
    let (r, g, b) = match h as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = v - c;
    let q = |f: f32| ((f + m) * 255.0).round() as u8;
    (q(r), q(g), q(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yuv_known_values() {
        assert_eq!(rgb_to_yuv(0, 0, 0), (16, 128, 128));
        assert_eq!(rgb_to_yuv(255, 255, 255), (235, 128, 128));
        let (y, cb, cr) = rgb_to_yuv(255, 0, 0);
        assert!((y as i32 - 63).abs() <= 1 && (cb as i32 - 102).abs() <= 1 && cr == 240, "{y} {cb} {cr}");
    }

    #[test]
    fn planes_have_expected_size() {
        let (y, uv) = base_planes();
        assert_eq!(y.len(), Y_STRIDE * H);
        assert_eq!(uv.len(), UV_STRIDE * H / 2);
    }

    #[test]
    fn counter_bits_follow_frame_number() {
        let (mut y, _) = base_planes();
        draw_dynamic(&mut y, 0b1000_0000_0000_0001);
        let cell = |bit: usize| y[(960 + BIT / 2) * Y_STRIDE + 40 + bit * (BIT + 8) + BIT / 2];
        assert_eq!(cell(0), 235);
        assert_eq!(cell(1), 16);
        assert_eq!(cell(15), 235);
    }

    #[test]
    fn sources_have_thumbnails() {
        // Skip the artificial delay by building directly.
        let t = gradient_thumbnail(1, true);
        assert_eq!(t.rgba.len(), (t.width * t.height * 4) as usize);
    }
}
