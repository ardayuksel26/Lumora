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
mod capture;
mod enumerate;
mod session;
mod thumbs;

pub use enumerate::list_sources;
pub use session::{Session, start};
