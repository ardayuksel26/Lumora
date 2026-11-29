//! Pure pixel-format conversions to BGRA8 (BT.601, limited range, as used by webcams).

#[inline(always)]
fn clamp(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

#[inline(always)]
fn put(dst: &mut [u8], y: i32, u: i32, v: i32) {
    let c = (y - 16) * 298 + 128;
    let d = u - 128;
    let e = v - 128;
    dst[0] = clamp((c + 516 * d) >> 8); // B
    dst[1] = clamp((c - 100 * d - 208 * e) >> 8); // G
    dst[2] = clamp((c + 409 * e) >> 8); // R
    dst[3] = 255;
}

/// YUY2 (Y0 U Y1 V) -> BGRA. `dst` is tightly packed (stride = width*4).
pub fn yuy2_to_bgra(src: &[u8], src_stride: usize, width: usize, height: usize, dst: &mut [u8]) {
    for y in 0..height {
        let s = &src[y * src_stride..y * src_stride + width * 2];
        let d = &mut dst[y * width * 4..(y + 1) * width * 4];
        for (sp, dp) in s.chunks_exact(4).zip(d.chunks_exact_mut(8)) {
            let (u, v) = (sp[1] as i32, sp[3] as i32);
            put(&mut dp[0..4], sp[0] as i32, u, v);
            put(&mut dp[4..8], sp[2] as i32, u, v);
        }
    }
}

/// NV12 (Y plane then interleaved UV plane) -> BGRA. `uv_offset` = byte offset of the UV plane.
pub fn nv12_to_bgra(
    src: &[u8],
    src_stride: usize,
    uv_offset: usize,
    width: usize,
    height: usize,
    dst: &mut [u8],
) {
    for y in 0..height {
        let yrow = &src[y * src_stride..y * src_stride + width];
        let uvstart = uv_offset + (y / 2) * src_stride;
        let uvrow = &src[uvstart..uvstart + width];
        let d = &mut dst[y * width * 4..(y + 1) * width * 4];
        for ((yp, uv), dp) in yrow
            .chunks_exact(2)
            .zip(uvrow.chunks_exact(2))
            .zip(d.chunks_exact_mut(8))
        {
            let (u, v) = (uv[0] as i32, uv[1] as i32);
            put(&mut dp[0..4], yp[0] as i32, u, v);
            put(&mut dp[4..8], yp[1] as i32, u, v);
        }
    }
}

/// RGB32 (BGRX in memory) -> BGRA. `flip` = source is bottom-up.
pub fn rgb32_to_bgra(src: &[u8], src_stride: usize, width: usize, height: usize, flip: bool, dst: &mut [u8]) {
    for y in 0..height {
        let sy = if flip { height - 1 - y } else { y };
        let s = &src[sy * src_stride..sy * src_stride + width * 4];
        let d = &mut dst[y * width * 4..(y + 1) * width * 4];
        d.copy_from_slice(s);
        for px in d.chunks_exact_mut(4) {
            px[3] = 255;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn px(dst: &[u8], i: usize) -> [u8; 4] {
        dst[i * 4..i * 4 + 4].try_into().unwrap()
    }
    fn near(a: [u8; 4], b: [u8; 4]) -> bool {
        a.iter().zip(b).all(|(x, y)| (*x as i32 - y as i32).abs() <= 2)
    }

    #[test]
    fn yuy2_known_colors() {
        // black, white, red (Y=81,U=90,V=240), blue (Y=41,U=240,V=110)
        let src = [16, 128, 16, 128, 235, 128, 235, 128, 81, 90, 81, 240, 41, 240, 41, 110];
        let mut dst = vec![0u8; 8 * 4];
        yuy2_to_bgra(&src, 16, 8, 1, &mut dst);
        assert!(near(px(&dst, 0), [0, 0, 0, 255]));
        assert!(near(px(&dst, 2), [255, 255, 255, 255]));
        // U=90,V=240 -> strongly red
        let r = px(&dst, 4);
        assert!(r[2] > 240 && r[0] < 40, "{r:?}");
        let b = px(&dst, 6);
        assert!(b[0] > 240 && b[2] < 40, "{b:?}");
    }

    #[test]
    fn nv12_known_colors() {
        // 2x2: white top row, black bottom row, neutral chroma
        let src = [235, 235, 16, 16, 128, 128];
        let mut dst = vec![0u8; 2 * 2 * 4];
        nv12_to_bgra(&src, 2, 4, 2, 2, &mut dst);
        assert!(near(px(&dst, 0), [255, 255, 255, 255]));
        assert!(near(px(&dst, 1), [255, 255, 255, 255]));
        assert!(near(px(&dst, 2), [0, 0, 0, 255]));
        assert!(near(px(&dst, 3), [0, 0, 0, 255]));
    }

    #[test]
    fn nv12_with_stride_padding() {
        // width 2, stride 4
        let src = [235, 235, 0, 0, 16, 16, 0, 0, 128, 128, 0, 0];
        let mut dst = vec![0u8; 2 * 2 * 4];
        nv12_to_bgra(&src, 4, 8, 2, 2, &mut dst);
        assert!(near(px(&dst, 0), [255, 255, 255, 255]));
        assert!(near(px(&dst, 3), [0, 0, 0, 255]));
    }

    #[test]
    fn rgb32_flip() {
        let src = [1, 2, 3, 0, 4, 5, 6, 0];
        let mut dst = vec![0u8; 8];
        rgb32_to_bgra(&src, 4, 1, 2, true, &mut dst);
        assert_eq!(dst, [4, 5, 6, 255, 1, 2, 3, 255]);
    }
}
