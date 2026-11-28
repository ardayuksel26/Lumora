//! Windows backend: Windows.Graphics.Capture + D3D11 staging readback.

use crate::CaptureStatsInner;
use crate::util::{Pacer, THUMB_MAX_W, WindowFacts, downscale_bgra_to_rgba, is_shareable_window};
use ::windows::Foundation::TypedEventHandler;
use ::windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use ::windows::Graphics::DirectX::Direct3D11::{IDirect3DDevice, IDirect3DSurface};
use ::windows::Graphics::DirectX::DirectXPixelFormat;
use ::windows::Graphics::SizeInt32;
use ::windows::Win32::Foundation::{HMODULE, HWND, LPARAM, RECT};
use ::windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN};
use ::windows::Win32::Graphics::Direct3D11::*;
use ::windows::Win32::Graphics::Dwm::{
    DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
};
use ::windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use ::windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter, IDXGIAdapter1, IDXGIDevice, IDXGIFactory1};
use ::windows::Win32::Graphics::Gdi::*;
use ::windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use ::windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use ::windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use ::windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use ::windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
use ::windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use ::windows::Win32::UI::WindowsAndMessaging::*;
use ::windows::core::{BOOL, IInspectable, Interface, PCWSTR, PWSTR};
use anyhow::{Context, Result, anyhow, bail};
use lumora_proto::{CaptureSource, CaptureTarget, CapturedFrame, Thumbnail};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

type OnFrame = Box<dyn FnMut(CapturedFrame) + Send>;
type OnClosed = Box<dyn FnOnce() + Send>;

fn hwnd_from_u64(v: u64) -> HWND {
    HWND(v as usize as *mut c_void)
}

fn hmon_from_u64(v: u64) -> HMONITOR {
    HMONITOR(v as usize as *mut c_void)
}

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

fn thumb_monitor(rect: RECT) -> Option<Thumbnail> {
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

fn thumb_window(id: u64, w: u32, h: u32) -> Option<Thumbnail> {
    let dib = Dib::new(w as i32, h as i32)?;
    let ok = unsafe { PrintWindow(hwnd_from_u64(id), dib.dc, PRINT_WINDOW_FLAGS(2)).as_bool() }; // PW_RENDERFULLCONTENT
    if !ok {
        return None;
    }
    thumb_from_dib(&dib)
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

// ---------------------------------------------------------------------------
// Capture
// ---------------------------------------------------------------------------

enum Msg {
    Frame,
    Closed,
    Stop,
}

pub struct Session {
    tx: Sender<Msg>,
    handle: Option<JoinHandle<()>>,
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.tx.send(Msg::Stop);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

pub fn start(
    target: CaptureTarget,
    max_fps: u32,
    on_frame: OnFrame,
    on_closed: OnClosed,
    stats: Arc<CaptureStatsInner>,
) -> Result<Session> {
    let (tx, rx) = mpsc::channel::<Msg>();
    let (ready_tx, ready_rx) = mpsc::sync_channel::<std::result::Result<(), String>>(1);
    let tx2 = tx.clone();
    let handle = std::thread::Builder::new()
        .name("lumora-capture".into())
        .spawn(move || capture_thread(target, max_fps, on_frame, on_closed, stats, tx2, rx, ready_tx))
        .context("capture thread başlatılamadı")?;
    match ready_rx.recv() {
        Ok(Ok(())) => Ok(Session { tx, handle: Some(handle) }),
        Ok(Err(e)) => {
            let _ = handle.join();
            Err(anyhow!(e))
        }
        Err(_) => {
            let _ = handle.join();
            bail!("capture thread beklenmedik şekilde sonlandı")
        }
    }
}

/// Finds the DXGI adapter whose output is the given monitor.
fn adapter_for_monitor(hmon: HMONITOR) -> Option<IDXGIAdapter1> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let mut ai = 0;
        while let Ok(adapter) = factory.EnumAdapters1(ai) {
            ai += 1;
            let mut oi = 0;
            while let Ok(output) = adapter.EnumOutputs(oi) {
                oi += 1;
                if let Ok(desc) = output.GetDesc()
                    && desc.Monitor == hmon {
                        return Some(adapter);
                    }
            }
        }
        None
    }
}

struct Capture {
    ctx: ID3D11DeviceContext,
    device: ID3D11Device,
    winrt_device: IDirect3DDevice,
    item: GraphicsCaptureItem,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    pool_size: SizeInt32,
    frame_token: i64,
    closed_token: i64,
    staging: Option<Staging>,
}

struct Staging {
    tex: ID3D11Texture2D,
    w: u32,
    h: u32,
}

fn create_capture(
    target: CaptureTarget,
    tx: Sender<Msg>,
    pending: Arc<AtomicBool>,
) -> Result<Capture> {
    unsafe {
        if !GraphicsCaptureSession::IsSupported().unwrap_or(false) {
            bail!("Windows.Graphics.Capture bu sistemde desteklenmiyor");
        }
        let interop = ::windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        let item: GraphicsCaptureItem = match target {
            CaptureTarget::Window(id) => interop
                .CreateForWindow(hwnd_from_u64(id))
                .context("pencere yakalama öğesi oluşturulamadı")?,
            CaptureTarget::Monitor(id) => interop
                .CreateForMonitor(hmon_from_u64(id))
                .context("monitör yakalama öğesi oluşturulamadı")?,
        };
        let size = item.Size()?;

        let mut device: Option<ID3D11Device> = None;
        let mut ctx: Option<ID3D11DeviceContext> = None;
        // On hybrid-GPU laptops, capture on the adapter that drives the monitor
        // (avoids cross-adapter copies); fall back to the default adapter.
        let hmon = match target {
            CaptureTarget::Monitor(id) => hmon_from_u64(id),
            CaptureTarget::Window(id) => MonitorFromWindow(hwnd_from_u64(id), MONITOR_DEFAULTTONEAREST),
        };
        let adapter: Option<IDXGIAdapter> = adapter_for_monitor(hmon).and_then(|a| a.cast().ok());
        D3D11CreateDevice(
            adapter.as_ref(),
            if adapter.is_some() { D3D_DRIVER_TYPE_UNKNOWN } else { D3D_DRIVER_TYPE_HARDWARE },
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut ctx),
        )
        .context("D3D11 aygıtı oluşturulamadı")?;
        let device = device.ok_or_else(|| anyhow!("D3D11 aygıtı yok"))?;
        let ctx = ctx.ok_or_else(|| anyhow!("D3D11 bağlamı yok"))?;
        if let Ok(mt) = device.cast::<ID3D11Multithread>() {
            let _ = mt.SetMultithreadProtected(true);
        }
        let dxgi: IDXGIDevice = device.cast()?;
        let inspectable = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)?;
        let winrt_device: IDirect3DDevice = inspectable.cast()?;

        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &winrt_device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            3,
            size,
        )?;
        let tx_frame = tx.clone();
        let frame_token = pool.FrameArrived(&TypedEventHandler::new(move |_, _| {
            if !pending.swap(true, Ordering::AcqRel) {
                let _ = tx_frame.send(Msg::Frame);
            }
            Ok(())
        }))?;
        let closed_token = item.Closed(&TypedEventHandler::<GraphicsCaptureItem, IInspectable>::new(
            move |_, _| {
                let _ = tx.send(Msg::Closed);
                Ok(())
            },
        ))?;
        let session = pool.CreateCaptureSession(&item)?;
        let _ = session.SetIsCursorCaptureEnabled(true);
        let _ = session.SetIsBorderRequired(false); // Win11+; ignored elsewhere
        session.StartCapture()?;
        Ok(Capture {
            ctx,
            device,
            winrt_device,
            item,
            pool,
            session,
            pool_size: size,
            frame_token,
            closed_token,
            staging: None,
        })
    }
}

impl Capture {
    fn ensure_staging(&mut self, w: u32, h: u32) -> Result<()> {
        if matches!(&self.staging, Some(s) if s.w == w && s.h == h) {
            return Ok(());
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: ::windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut tex: Option<ID3D11Texture2D> = None;
        unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut tex))? };
        self.staging = Some(Staging { tex: tex.ok_or_else(|| anyhow!("staging texture yok"))?, w, h });
        Ok(())
    }

    /// Copies the frame into the staging texture (GPU side) and reads it back.
    fn grab(&mut self, frame: &Direct3D11CaptureFrame, ts_us: u64) -> Result<Option<CapturedFrame>> {
        let content = frame.ContentSize()?;
        if content.Width <= 0 || content.Height <= 0 {
            return Ok(None);
        }
        if content.Width != self.pool_size.Width || content.Height != self.pool_size.Height {
            self.pool.Recreate(
                &self.winrt_device,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                3,
                content,
            )?;
            self.pool_size = content;
        }
        let surface: IDirect3DSurface = frame.Surface()?;
        let access: IDirect3DDxgiInterfaceAccess = surface.cast()?;
        let tex: ID3D11Texture2D = unsafe { access.GetInterface()? };
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { tex.GetDesc(&mut desc) };
        let w = (content.Width as u32).min(desc.Width);
        let h = (content.Height as u32).min(desc.Height);
        if w == 0 || h == 0 {
            return Ok(None);
        }
        self.ensure_staging(w, h)?;
        let st = self.staging.as_ref().expect("staging");
        let bx = D3D11_BOX { left: 0, top: 0, front: 0, right: w, bottom: h, back: 1 };
        unsafe { self.ctx.CopySubresourceRegion(&st.tex, 0, 0, 0, 0, &tex, 0, Some(&bx)) };
        self.read_staging(ts_us)
    }

    fn read_staging(&self, ts_us: u64) -> Result<Option<CapturedFrame>> {
        let Some(st) = self.staging.as_ref() else { return Ok(None) };
        let row = st.w as usize * 4;
        let mut data: Vec<u8> = Vec::with_capacity(row * st.h as usize);
        unsafe {
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.ctx.Map(&st.tex, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let pitch = mapped.RowPitch as usize;
            let base = mapped.pData as *const u8;
            if pitch == row {
                data.extend_from_slice(std::slice::from_raw_parts(base, row * st.h as usize));
            } else {
                for y in 0..st.h as usize {
                    data.extend_from_slice(std::slice::from_raw_parts(base.add(y * pitch), row));
                }
            }
            self.ctx.Unmap(&st.tex, 0);
        }
        Ok(Some(CapturedFrame { width: st.w, height: st.h, stride: row as u32, data, timestamp_us: ts_us }))
    }

    fn shutdown(self) {
        let _ = self.pool.RemoveFrameArrived(self.frame_token);
        let _ = self.item.RemoveClosed(self.closed_token);
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

fn epoch() -> Instant {
    static START: OnceLock<Instant> = OnceLock::new();
    *START.get_or_init(Instant::now)
}

#[allow(clippy::too_many_arguments)]
fn capture_thread(
    target: CaptureTarget,
    max_fps: u32,
    mut on_frame: OnFrame,
    on_closed: OnClosed,
    stats: Arc<CaptureStatsInner>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    ready: mpsc::SyncSender<std::result::Result<(), String>>,
) {
    let _ = epoch();
    let com_ok = unsafe { RoInitialize(RO_INIT_MULTITHREADED).is_ok() };
    let pending = Arc::new(AtomicBool::new(false));
    let mut cap = match create_capture(target, tx, pending.clone()) {
        Ok(c) => {
            let _ = ready.send(Ok(()));
            c
        }
        Err(e) => {
            let _ = ready.send(Err(format!("{e:#}")));
            if com_ok {
                unsafe { RoUninitialize() };
            }
            return;
        }
    };

    let mut pacer = Pacer::new(max_fps, Instant::now());
    let mut held: Option<Direct3D11CaptureFrame> = None;
    let mut closed = false;
    let mut next_alive_check = Instant::now() + Duration::from_millis(500);

    let mut deliver = |cap: &mut Capture, frame: Option<&Direct3D11CaptureFrame>, pacer: &mut Pacer| {
        let t0 = Instant::now();
        let ts = t0.duration_since(epoch()).as_micros() as u64;
        let res = match frame {
            Some(f) => cap.grab(f, ts),
            None => cap.read_staging(ts),
        };
        match res {
            Ok(Some(cf)) => {
                let us = t0.elapsed().as_micros() as u64;
                stats.frames.fetch_add(1, Ordering::Relaxed);
                stats.readback_us_total.fetch_add(us, Ordering::Relaxed);
                stats.readback_us_max.fetch_max(us, Ordering::Relaxed);
                pacer.delivered(Instant::now());
                on_frame(cf);
            }
            Ok(None) => {}
            Err(_) => {
                // Transient failure (device busy, resize race): skip this frame.
            }
        }
    };

    while !closed {
        let now = Instant::now();
        let mut deadline = if held.is_some() { pacer.next_due() } else { pacer.idle_deadline() };
        if matches!(target, CaptureTarget::Window(_)) {
            deadline = deadline.min(next_alive_check);
        }
        let wait = deadline.saturating_duration_since(now);
        match rx.recv_timeout(wait) {
            Ok(Msg::Stop) | Err(RecvTimeoutError::Disconnected) => break,
            Ok(Msg::Closed) => {
                closed = true;
                break;
            }
            Ok(Msg::Frame) => {
                pending.store(false, Ordering::Release);
                // Keep only the newest frame; older ones return to the pool.
                while let Ok(f) = cap.pool.TryGetNextFrame() {
                    held = Some(f);
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
        let now = Instant::now();
        if let CaptureTarget::Window(id) = target
            && now >= next_alive_check {
                next_alive_check = now + Duration::from_millis(500);
                if !unsafe { IsWindow(Some(hwnd_from_u64(id))).as_bool() } {
                    closed = true;
                    break;
                }
            }
        if held.is_some() && pacer.should_deliver(now) {
            let f = held.take().expect("held");
            deliver(&mut cap, Some(&f), &mut pacer);
        } else if held.is_none() && now >= pacer.idle_deadline() {
            deliver(&mut cap, None, &mut pacer);
        }
    }

    drop(held);
    cap.shutdown();
    if com_ok {
        unsafe { RoUninitialize() };
    }
    if closed {
        on_closed();
    }
}
