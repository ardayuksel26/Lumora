//! Windows glue of the streamer HUD and camera panel windows: which monitor it floats on, its
//! exact placement, and `WDA_EXCLUDEFROMCAPTURE` so it never shows up in the
//! screen share. On other platforms everything degrades to no-ops.

use lumora_proto::CaptureTarget;

/// Title of the HUD window (also how external tools find it).
pub const HUD_TITLE: &str = "Lumora HUD";
/// Logical size of the HUD bar.
pub const HUD_SIZE: (f32, f32) = (980.0, 52.0);
/// Gap between the monitor's top edge and the HUD, in logical pixels.
const HUD_MARGIN_TOP: f32 = 10.0;

/// Title of the floating camera panel window.
pub const CAMS_TITLE: &str = "Lumora Kameralar";
/// Logical width of the camera panel.
pub const CAMS_WIDTH: f32 = 240.0;
/// Logical size of one camera tile in the panel (16:9).
pub const CAMS_TILE: (f32, f32) = (220.0, 124.0);
/// Gap between tiles and panel padding / header, in logical pixels.
const CAMS_GAP: f32 = 8.0;
const CAMS_PAD: f32 = 10.0;
const CAMS_HEADER: f32 = 30.0;
/// Gap between the monitor's right edge and the panel.
const CAMS_MARGIN_RIGHT: f32 = 12.0;
/// Top / bottom space kept free (HUD above, taskbar below).
const CAMS_RESERVE_V: f32 = 80.0;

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

/// Logical size of the camera panel for `n` cameras on `mon`: grows with `n`, capped to the
/// monitor height (the tile list scrolls beyond that).
pub fn cams_size(n: usize, mon: Option<MonitorRect>) -> (f32, f32) {
    let n = n.max(1) as f32;
    let want = CAMS_PAD * 2.0 + CAMS_HEADER + CAMS_GAP + n * CAMS_TILE.1 + (n - 1.0) * CAMS_GAP;
    let cap = match mon {
        Some(m) => (m.h as f32 / m.scale.max(0.5) - 2.0 * CAMS_RESERVE_V).max(CAMS_TILE.1 + 2.0 * CAMS_PAD + CAMS_HEADER + CAMS_GAP),
        None => f32::INFINITY,
    };
    (CAMS_WIDTH, want.min(cap))
}

/// Physical top-left of a camera panel of logical `size`: right edge of `mon`, vertically centered.
pub fn cams_position(mon: MonitorRect, size: (f32, f32)) -> (i32, i32) {
    let w = (size.0 * mon.scale).round() as i32;
    let h = (size.1 * mon.scale).round() as i32;
    let x = mon.x + mon.w - w - (CAMS_MARGIN_RIGHT * mon.scale).round() as i32;
    let y = mon.y + (mon.h - h) / 2;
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
        setup_overlay(window, mon, size, mon.map(|m| hud_position(m, size)));
    }

    /// Same setup for the camera panel window. `keep_position`: it was opened where the user
    /// dragged it before, so only its size is fixed up.
    pub fn setup_cams<W: HasWindowHandle + ?Sized>(
        window: &W,
        mon: Option<MonitorRect>,
        size: (f32, f32),
        keep_position: bool,
    ) {
        let pos = if keep_position { None } else { mon.map(|m| cams_position(m, size)) };
        setup_overlay(window, mon, size, pos);
    }

    /// Shared overlay-window setup; `pos` is the physical top-left (`None` = keep the position).
    fn setup_overlay<W: HasWindowHandle + ?Sized>(
        window: &W,
        mon: Option<MonitorRect>,
        size: (f32, f32),
        pos: Option<(i32, i32)>,
    ) {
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
            let scale = mon.map_or(1.0, |m| m.scale);
            let (w, hgt) = ((size.0 * scale).round() as i32, (size.1 * scale).round() as i32);
            let (x, y) = pos.unwrap_or((0, 0));
            let flags = if pos.is_some() { SWP_NOACTIVATE | SWP_FRAMECHANGED } else { SWP_NOACTIVATE | SWP_FRAMECHANGED | ::windows::Win32::UI::WindowsAndMessaging::SWP_NOMOVE };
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

    pub fn setup_cams<W: ?Sized>(_: &W, _: Option<MonitorRect>, _: (f32, f32), _: bool) {}
}

pub use imp::{monitor_of, setup_cams, setup_hud};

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

    #[test]
    fn cams_panel_sits_at_the_right_edge_and_grows_with_cameras() {
        let m = MonitorRect { x: 0, y: 0, w: 1920, h: 1080, scale: 1.0 };
        let one = cams_size(1, Some(m));
        let two = cams_size(2, Some(m));
        assert_eq!(one.0, CAMS_WIDTH);
        assert_eq!(two.1 - one.1, CAMS_TILE.1 + 8.0);
        let (x, y) = cams_position(m, one);
        assert_eq!(x, 1920 - 240 - 12);
        assert_eq!(y, (1080 - one.1 as i32) / 2);
        // Second monitor + DPI scale: physical pixels, stays inside the monitor.
        let m = MonitorRect { x: 1920, y: 0, w: 2560, h: 1440, scale: 1.5 };
        let (x, y) = cams_position(m, one);
        assert_eq!(x, 1920 + 2560 - 360 - 18);
        assert!(y > 0 && y + (one.1 * 1.5) as i32 <= 1440);
    }

    #[test]
    fn cams_height_is_capped_to_the_monitor() {
        let m = MonitorRect { x: 0, y: 0, w: 1920, h: 1080, scale: 1.0 };
        assert_eq!(cams_size(20, Some(m)).1, 1080.0 - 160.0);
        assert!(cams_size(0, Some(m)).1 > 0.0);
        let uncapped = cams_size(3, None);
        assert_eq!(uncapped.1, 20.0 + 30.0 + 8.0 + 3.0 * 124.0 + 2.0 * 8.0);
    }
}
