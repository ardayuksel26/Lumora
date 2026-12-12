//! Horizontal frame flip for the sender's camera ("Aynalı" mode): the person who turns the
//! camera on decides whether others see the mirrored image. Flipping happens before encoding,
//! so the protocol is untouched and receivers just display what arrives.
// Each backend (real / mock) only uses one of the two pixel-format helpers.
#![allow(dead_code)]

/// Flips every row of a packed plane in place. `bpp` = bytes per pixel (1 = luma,
/// 2 = NV12 interleaved UV pair, 4 = BGRA). Bytes past `width * bpp` in a row (stride
/// padding) are left alone; rows that do not fit in `data` are skipped.
pub fn flip_packed(data: &mut [u8], width: usize, height: usize, stride: usize, bpp: usize) {
    if width < 2 || bpp == 0 || stride < width * bpp {
        return;
    }
    for y in 0..height {
        let start = y * stride;
        let end = start + width * bpp;
        let Some(row) = data.get_mut(start..end) else { break };
        for i in 0..width / 2 {
            let j = width - 1 - i;
            for k in 0..bpp {
                row.swap(i * bpp + k, j * bpp + k);
            }
        }
    }
}

/// BGRA / RGBA frame (one plane, 4 bytes per pixel).
pub fn flip_bgra(data: &mut [u8], width: usize, height: usize, stride: usize) {
    flip_packed(data, width, height, stride, 4);
}

/// NV12: a luma plane plus a half-resolution interleaved UV plane. Chroma is flipped in
/// whole (U, V) pairs so the colours stay attached to the right pixels. For an odd width the
/// last chroma pair covers a single pixel, so chroma ends up off by one pixel (invisible).
pub fn flip_nv12(
    y: &mut [u8],
    y_stride: usize,
    uv: &mut [u8],
    uv_stride: usize,
    width: usize,
    height: usize,
) {
    flip_packed(y, width, height, y_stride, 1);
    flip_packed(uv, width.div_ceil(2), height.div_ceil(2), uv_stride, 2);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bgra_even_width_with_padding() {
        // 4 px wide, stride 20 (4 bytes padding), 2 rows.
        let mut d = vec![0u8; 40];
        for (i, b) in d.iter_mut().enumerate() {
            *b = i as u8;
        }
        let orig = d.clone();
        flip_bgra(&mut d, 4, 2, 20);
        for row in 0..2 {
            for x in 0..4 {
                let src = row * 20 + (3 - x) * 4;
                assert_eq!(d[row * 20 + x * 4..row * 20 + x * 4 + 4], orig[src..src + 4]);
            }
            assert_eq!(d[row * 20 + 16..row * 20 + 20], orig[row * 20 + 16..row * 20 + 20]); // padding
        }
    }

    #[test]
    fn bgra_odd_width_keeps_middle_pixel() {
        let mut d: Vec<u8> = (0..15).collect(); // 3 px, one row
        flip_bgra(&mut d, 3, 1, 12);
        assert_eq!(d, vec![8, 9, 10, 11, 4, 5, 6, 7, 0, 1, 2, 3, 12, 13, 14]);
    }

    #[test]
    fn flip_twice_is_identity() {
        let mut d: Vec<u8> = (0..=255).cycle().take(7 * 3 * 4).collect();
        let orig = d.clone();
        flip_bgra(&mut d, 7, 3, 28);
        assert_ne!(d, orig);
        flip_bgra(&mut d, 7, 3, 28);
        assert_eq!(d, orig);
    }

    #[test]
    fn nv12_even_width_flips_both_planes() {
        // 4x2: Y stride 6 (padding), UV plane 2 pairs x 1 row, stride 4 (padding).
        let mut y = vec![1, 2, 3, 4, 99, 99, 5, 6, 7, 8, 99, 99];
        let mut uv = vec![10, 11, 20, 21, 99, 99];
        flip_nv12(&mut y, 6, &mut uv, 6, 4, 2);
        assert_eq!(y, vec![4, 3, 2, 1, 99, 99, 8, 7, 6, 5, 99, 99]);
        assert_eq!(uv, vec![20, 21, 10, 11, 99, 99]); // pairs swapped, U stays before V
    }

    #[test]
    fn nv12_odd_width_every_plane() {
        // 3x2: Y 3 px/row, UV = ceil(3/2) = 2 pairs, ceil(2/2) = 1 row.
        let mut y = vec![1, 2, 3, 4, 5, 6];
        let mut uv = vec![10, 11, 20, 21];
        flip_nv12(&mut y, 3, &mut uv, 4, 3, 2);
        assert_eq!(y, vec![3, 2, 1, 6, 5, 4]);
        assert_eq!(uv, vec![20, 21, 10, 11]);
    }

    #[test]
    fn short_buffers_do_not_panic() {
        let mut d = vec![1u8, 2, 3, 4, 5, 6, 7, 8];
        flip_bgra(&mut d, 4, 3, 16); // too small for the claimed size
        assert_eq!(d, vec![1, 2, 3, 4, 5, 6, 7, 8]);
        flip_bgra(&mut d, 2, 1, 4); // stride < width * bpp
        assert_eq!(d, vec![1, 2, 3, 4, 5, 6, 7, 8]);
    }
}
