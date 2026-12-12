//! Monitor / window enumeration and the `list_sources` entry point.

use super::*;
use super::thumbs::{thumb_monitor, thumb_window};

// ---------------------------------------------------------------------------
// Enumeration
// ---------------------------------------------------------------------------

struct MonitorRaw {
    id: u64,
    rect: RECT,
    primary: bool,
    /// Current physical mode size.
    width: u32,
    height: u32,
}

struct WindowRaw {
    id: u64,
    title: String,
    app_name: String,
    width: u32,
    height: u32,
    iconic: bool,
    /// Full window rect size (what PrintWindow draws).
    full_w: u32,
    full_h: u32,
}

fn ensure_dpi_aware() {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| unsafe {
        // Fails harmlessly if the host already set an awareness mode.
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    });
}

unsafe extern "system" fn monitor_proc(
    hmon: HMONITOR,
    _hdc: HDC,
    _rc: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    unsafe {
        let list = &mut *(lparam.0 as *mut Vec<MonitorRaw>);
        let mut mi = MONITORINFOEXW::default();
        mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if !GetMonitorInfoW(hmon, &mut mi as *mut MONITORINFOEXW as *mut MONITORINFO).as_bool() {
            return true.into();
        }
        let rect = mi.monitorInfo.rcMonitor;
        let mut width = (rect.right - rect.left).max(0) as u32;
        let mut height = (rect.bottom - rect.top).max(0) as u32;
        let mut dm = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
        if EnumDisplaySettingsW(PCWSTR(mi.szDevice.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm).as_bool()
            && dm.dmPelsWidth > 0
            && dm.dmPelsHeight > 0
        {
            width = dm.dmPelsWidth;
            height = dm.dmPelsHeight;
        }
        list.push(MonitorRaw {
            id: hmon.0 as usize as u64,
            rect,
            primary: mi.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
            width,
            height,
        });
        true.into()
    }
}

fn enum_monitors() -> Vec<MonitorRaw> {
    let mut list: Vec<MonitorRaw> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(monitor_proc), LPARAM(&mut list as *mut _ as isize));
    }
    // Primary first, otherwise keep OS order.
    list.sort_by_key(|m| !m.primary);
    list
}

fn process_exe_name(pid: u32) -> String {
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let r = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = ::windows::Win32::Foundation::CloseHandle(h);
        if r.is_err() {
            return String::new();
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        path.rsplit('\\').next().unwrap_or("").to_string()
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    unsafe {
        let list = &mut *(lparam.0 as *mut Vec<WindowRaw>);
        let visible = IsWindowVisible(hwnd).as_bool();
        if !visible {
            return true.into();
        }
        let mut tbuf = [0u16; 512];
        let n = GetWindowTextW(hwnd, &mut tbuf).max(0) as usize;
        let title = String::from_utf16_lossy(&tbuf[..n]);
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut c_void,
            std::mem::size_of::<u32>() as u32,
        );
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));

        let iconic = IsIconic(hwnd).as_bool();
        let mut full = RECT::default();
        let _ = GetWindowRect(hwnd, &mut full);
        let (mut fw, mut fh) = ((full.right - full.left).max(0) as u32, (full.bottom - full.top).max(0) as u32);
        let (mut w, mut h) = (fw, fh);
        if iconic {
            let mut wp = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
            if GetWindowPlacement(hwnd, &mut wp).is_ok() {
                let r = wp.rcNormalPosition;
                w = (r.right - r.left).max(0) as u32;
                h = (r.bottom - r.top).max(0) as u32;
            }
            fw = 0;
            fh = 0;
        } else {
            let mut eb = RECT::default();
            if DwmGetWindowAttribute(
                hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                &mut eb as *mut RECT as *mut c_void,
                std::mem::size_of::<RECT>() as u32,
            )
            .is_ok()
            {
                let (ew, eh) = ((eb.right - eb.left).max(0) as u32, (eb.bottom - eb.top).max(0) as u32);
                if ew > 0 && eh > 0 {
                    w = ew;
                    h = eh;
                }
            }
        }
        let facts = WindowFacts {
            visible,
            has_title: !title.is_empty() && title != "Program Manager",
            tool_window: ex & WS_EX_TOOLWINDOW.0 != 0,
            cloaked: cloaked != 0,
            own_process: pid == GetCurrentProcessId(),
            width: w,
            height: h,
        };
        if is_shareable_window(&facts) {
            list.push(WindowRaw {
                id: hwnd.0 as usize as u64,
                title,
                app_name: process_exe_name(pid),
                width: w,
                height: h,
                iconic,
                full_w: fw,
                full_h: fh,
            });
        }
        true.into()
    }
}

fn enum_windows() -> Vec<WindowRaw> {
    let mut list: Vec<WindowRaw> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(window_proc), LPARAM(&mut list as *mut _ as isize));
    }
    list
}

pub fn list_sources(thumbnails: bool) -> Result<Vec<CaptureSource>> {
    ensure_dpi_aware();
    let monitors = enum_monitors();
    let windows = enum_windows();

    let mut out: Vec<CaptureSource> = Vec::with_capacity(monitors.len() + windows.len());
    for (i, m) in monitors.iter().enumerate() {
        out.push(CaptureSource {
            target: CaptureTarget::Monitor(m.id),
            title: format!("Ekran {}", i + 1),
            app_name: String::new(),
            width: m.width,
            height: m.height,
            is_primary: m.primary,
            thumbnail: None,
        });
    }
    for w in &windows {
        out.push(CaptureSource {
            target: CaptureTarget::Window(w.id),
            title: w.title.clone(),
            app_name: w.app_name.clone(),
            width: w.width,
            height: w.height,
            is_primary: false,
            thumbnail: None,
        });
    }

    if thumbnails {
        // Jobs: (index in `out`, kind). Run on a few threads; GDI is per-DC safe.
        enum Job {
            Monitor(RECT),
            Window(u64, u32, u32),
        }
        let mut jobs: Vec<(usize, Job)> = Vec::new();
        for (i, m) in monitors.iter().enumerate() {
            jobs.push((i, Job::Monitor(m.rect)));
        }
        for (i, w) in windows.iter().enumerate() {
            if !w.iconic && w.full_w > 0 && w.full_h > 0 {
                jobs.push((monitors.len() + i, Job::Window(w.id, w.full_w, w.full_h)));
            }
        }
        let next = std::sync::atomic::AtomicUsize::new(0);
        let results = std::sync::Mutex::new(Vec::<(usize, Thumbnail)>::new());
        let workers = jobs.len().clamp(1, 6);
        std::thread::scope(|s| {
            for _ in 0..workers {
                s.spawn(|| {
                    loop {
                        let k = next.fetch_add(1, Ordering::Relaxed);
                        let Some((idx, job)) = jobs.get(k) else { break };
                        let t = match job {
                            Job::Monitor(r) => thumb_monitor(*r),
                            Job::Window(id, w, h) => thumb_window(*id, *w, *h),
                        };
                        if let Some(t) = t {
                            results.lock().unwrap().push((*idx, t));
                        }
                    }
                });
            }
        });
        for (idx, t) in results.into_inner().unwrap() {
            out[idx].thumbnail = Some(t);
        }
    }
    Ok(out)
}
