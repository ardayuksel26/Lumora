//! Windows glue of the streamer HUD window: which monitor it floats on, its
//! exact placement, and `WDA_EXCLUDEFROMCAPTURE` so it never shows up in the
//! screen share. On other platforms everything degrades to no-ops.

use lumora_proto::CaptureTarget;

/// Title of the HUD window (also how external tools find it).
pub const HUD_TITLE: &str = "Lumora HUD";
/// Logical size of the HUD bar.
pub const HUD_SIZE: (f32, f32) = (980.0, 52.0);
/// Gap between the monitor's top edge and the HUD, in logical pixels.
const HUD_MARGIN_TOP: f32 = 10.0;

/// A monitor in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MonitorRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    /// DPI scale (1.0 = 96 dpi).
    pub scale: f32,
}

/// Logical size of the HUD on `mon` (shrinks on narrow monitors).
pub fn hud_size(mon: Option<MonitorRect>) -> (f32, f32) {
    match mon {
        Some(m) => {
            let logical_w = m.w as f32 / m.scale.max(0.5);
            (HUD_SIZE.0.min((logical_w - 32.0).max(480.0)), HUD_SIZE.1)
        }
        None => HUD_SIZE,
    }
}

/// Physical top-left of a HUD of logical `size`: centered at the top of `mon`.
pub fn hud_position(mon: MonitorRect, size: (f32, f32)) -> (i32, i32) {
    let w = (size.0 * mon.scale).round() as i32;
    let x = mon.x + (mon.w - w) / 2;
    let y = mon.y + (HUD_MARGIN_TOP * mon.scale).round() as i32;
    (x, y)
}

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;

    use ::windows::Win32::Foundation::HWND;
    use ::windows::Win32::Foundation::POINT;
    use ::windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint,
        MonitorFromWindow,
    };
    use ::windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    use ::windows::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetWindowLongPtrW, HWND_TOPMOST, SWP_FRAMECHANGED, SWP_NOACTIVATE, SetWindowDisplayAffinity,
        SetWindowLongPtrW, SetWindowPos, WDA_EXCLUDEFROMCAPTURE, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    };
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    use super::*;

    /// Monitor that contains the shared monitor / window (the primary one when the
    /// handle is not a real window / monitor, e.g. the mock backend's fake ids).
    pub fn monitor_of(target: CaptureTarget) -> Option<MonitorRect> {
        let hmon = match target {
            CaptureTarget::Monitor(id) => HMONITOR(id as usize as *mut c_void),
            CaptureTarget::Window(id) => unsafe {
                MonitorFromWindow(HWND(id as usize as *mut c_void), MONITOR_DEFAULTTONEAREST)
            },
        };
        rect_of(hmon).or_else(|| {
            // SAFETY: plain query.
            rect_of(unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) })
        })
    }

    fn rect_of(hmon: HMONITOR) -> Option<MonitorRect> {
        if hmon.0.is_null() {
            return None;
        }
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        // SAFETY: `info` is a valid, correctly sized MONITORINFO.
        if !unsafe { GetMonitorInfoW(hmon, &mut info) }.as_bool() {
            return None;
        }
        let r = info.rcMonitor;
        let (mut dpi_x, mut dpi_y) = (96u32, 96u32);
        // SAFETY: out pointers are valid for the call.
        let _ = unsafe { GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) };
        Some(MonitorRect { x: r.left, y: r.top, w: r.right - r.left, h: r.bottom - r.top, scale: dpi_x.max(48) as f32 / 96.0 })
    }

    /// Final setup of the freshly opened HUD window: invisible to screen capture,
    /// no taskbar button, never takes focus, exact position on `mon`.
    pub fn setup_hud<W: HasWindowHandle + ?Sized>(window: &W, mon: Option<MonitorRect>, size: (f32, f32)) {
        let Ok(handle) = window.window_handle() else { return };
        let RawWindowHandle::Win32(h) = handle.as_raw() else { return };
        let hwnd = HWND(h.hwnd.get() as *mut c_void);
        // SAFETY: `hwnd` is the live top-level window this call was scheduled for.
        unsafe {
            // DEV-ONLY escape hatch: an excluded window is black in PrintWindow screenshots.
            if std::env::var_os("LUMORA_HUD_CAPTURABLE").is_none()
                && let Err(e) = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE)
            {
                tracing::warn!("HUD could not be excluded from screen capture: {e}");
            }
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex | (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) as isize);
            let (x, y, w, hgt) = match mon {
                Some(m) => {
                    let (x, y) = hud_position(m, size);
                    (x, y, (size.0 * m.scale).round() as i32, (size.1 * m.scale).round() as i32)
                }
                None => (0, 0, size.0 as i32, size.1 as i32),
            };
            let flags = if mon.is_some() { SWP_NOACTIVATE | SWP_FRAMECHANGED } else { SWP_NOACTIVATE | SWP_FRAMECHANGED | ::windows::Win32::UI::WindowsAndMessaging::SWP_NOMOVE };
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, w, hgt, flags);
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;

    pub fn monitor_of(_: CaptureTarget) -> Option<MonitorRect> {
        None
    }

    pub fn setup_hud<W: ?Sized>(_: &W, _: Option<MonitorRect>, _: (f32, f32)) {}
}

pub use imp::{monitor_of, setup_hud};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hud_is_centered_at_the_top_of_the_monitor() {
        let m = MonitorRect { x: 1920, y: 0, w: 2560, h: 1440, scale: 1.0 };
        let (x, y) = hud_position(m, HUD_SIZE);
        assert_eq!(x, 1920 + (2560 - 980) / 2);
        assert_eq!(y, 10);
        // Scaled monitor: physical pixels.
        let m = MonitorRect { x: 0, y: 0, w: 1920, h: 1080, scale: 1.25 };
        let (x, y) = hud_position(m, HUD_SIZE);
        assert_eq!(x, (1920 - 1225) / 2);
        assert_eq!(y, 13);
    }

    #[test]
    fn hud_shrinks_on_narrow_monitors() {
        let narrow = MonitorRect { x: 0, y: 0, w: 800, h: 600, scale: 1.0 };
        assert_eq!(hud_size(Some(narrow)).0, 768.0);
        let tiny = MonitorRect { x: 0, y: 0, w: 400, h: 300, scale: 1.0 };
        assert_eq!(hud_size(Some(tiny)).0, 480.0);
        assert_eq!(hud_size(None), HUD_SIZE);
    }
}
