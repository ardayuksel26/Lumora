//! GDI thumbnails of monitors and windows.

use super::*;

/// Top-down 32bpp DIB section with a memory DC.
struct Dib {
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut c_void,
    w: i32,
    h: i32,
}

impl Dib {
    fn new(w: i32, h: i32) -> Option<Dib> {
        if w <= 0 || h <= 0 {
            return None;
        }
        unsafe {
            let screen = GetDC(None);
            let dc = CreateCompatibleDC(Some(screen));
            ReleaseDC(None, screen);
            if dc.is_invalid() {
                return None;
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let Ok(bmp) = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
                let _ = DeleteDC(dc);
                return None;
            };
            if bits.is_null() {
                let _ = DeleteObject(bmp.into());
                let _ = DeleteDC(dc);
                return None;
            }
            let old = SelectObject(dc, bmp.into());
            Some(Dib { dc, bmp, old, bits, w, h })
        }
    }

    fn bytes(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.bits as *const u8, (self.w * self.h * 4) as usize) }
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bmp.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

fn thumb_from_dib(d: &Dib) -> Option<Thumbnail> {
    downscale_bgra_to_rgba(d.bytes(), d.w as u32, d.h as u32, d.w as usize * 4, THUMB_MAX_W)
}

pub(super) fn thumb_monitor(rect: RECT) -> Option<Thumbnail> {
    let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
    let dib = Dib::new(w, h)?;
    unsafe {
        let screen = GetDC(None);
        let r = BitBlt(dib.dc, 0, 0, w, h, Some(screen), rect.left, rect.top, SRCCOPY | CAPTUREBLT);
        ReleaseDC(None, screen);
        r.ok()?;
    }
    thumb_from_dib(&dib)
}

pub(super) fn thumb_window(id: u64, w: u32, h: u32) -> Option<Thumbnail> {
    let dib = Dib::new(w as i32, h as i32)?;
    let ok = unsafe { PrintWindow(hwnd_from_u64(id), dib.dc, PRINT_WINDOW_FLAGS(2)).as_bool() }; // PW_RENDERFULLCONTENT
    if !ok {
        return None;
    }
    thumb_from_dib(&dib)
}
