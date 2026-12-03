//! The only Windows-specific code. Written against `windows` 0.62.
use super::*;
use std::ffi::c_void;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, HMONITOR, MONITORINFO};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MOUSE_EVENT_FLAGS, MOUSEEVENTF_ABSOLUTE,
    MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN,
    MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
    MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT, SendInput, VIRTUAL_KEY, VK_ESCAPE,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GA_ROOTOWNER, GetAncestor, GetForegroundWindow, GetMessageW,
    GetSystemMetrics, GetWindowRect, HC_ACTION, IsIconic, IsWindow, KBDLLHOOKSTRUCT, LLKHF_INJECTED,
    LLKHF_LOWER_IL_INJECTED, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, SM_CXVIRTUALSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SetForegroundWindow, SetWindowsHookExW,
    TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN,
    WM_SYSKEYUP, WM_USER,
};

pub struct PlatformBackend;

fn hwnd(id: u64) -> HWND {
    HWND(id as usize as *mut c_void)
}

fn send(inputs: &[INPUT]) {
    // SAFETY: `inputs` is a valid slice of fully initialised INPUT structs.
    let sent = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
    if sent as usize != inputs.len() {
        tracing::debug!("SendInput injected {sent}/{} events (blocked by UIPI?)", inputs.len());
    }
}

fn mouse(dx: i32, dy: i32, data: i32, flags: MOUSE_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT { dx, dy, mouseData: data as u32, dwFlags: flags, time: 0, dwExtraInfo: 0 },
        },
    }
}

fn keyboard(vk: u16, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 },
        },
    }
}

fn rect_of(r: RECT) -> Option<Rect> {
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    (w > 0 && h > 0).then_some(Rect { left: r.left, top: r.top, width: w, height: h })
}

impl Backend for PlatformBackend {
    fn target_rect(&mut self, target: CaptureTarget) -> Option<Rect> {
        match target {
            CaptureTarget::Monitor(id) => {
                let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
                // SAFETY: `mi` is a valid MONITORINFO with cbSize set.
                let ok = unsafe { GetMonitorInfoW(HMONITOR(id as usize as *mut c_void), &mut mi) };
                if ok.as_bool() { rect_of(mi.rcMonitor) } else { None }
            }
            CaptureTarget::Window(id) => {
                let h = hwnd(id);
                // SAFETY: plain Win32 queries on a window handle (invalid handles just fail).
                unsafe {
                    if !IsWindow(Some(h)).as_bool() || IsIconic(h).as_bool() {
                        return None;
                    }
                    // The captured frame is the visible window frame (DWM extended bounds,
                    // title bar included), not just the client area.
                    let mut r = RECT::default();
                    if DwmGetWindowAttribute(
                        h,
                        DWMWA_EXTENDED_FRAME_BOUNDS,
                        &mut r as *mut RECT as *mut c_void,
                        std::mem::size_of::<RECT>() as u32,
                    )
                    .is_err()
                        && GetWindowRect(h, &mut r).is_err()
                    {
                        return None;
                    }
                    rect_of(r)
                }
            }
        }
    }

    fn virtual_screen(&mut self) -> Rect {
        // SAFETY: GetSystemMetrics has no preconditions.
        let (l, t, w, h) = unsafe {
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN),
                GetSystemMetrics(SM_CYVIRTUALSCREEN),
            )
        };
        Rect { left: l, top: t, width: w.max(1), height: h.max(1) }
    }

    fn mouse_abs(&mut self, ax: i32, ay: i32) {
        send(&[mouse(ax, ay, 0, MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK | MOUSEEVENTF_MOVE)]);
    }

    fn mouse_button(&mut self, button: MouseButton, down: bool) {
        let flags = match (button, down) {
            (MouseButton::Left, true) => MOUSEEVENTF_LEFTDOWN,
            (MouseButton::Left, false) => MOUSEEVENTF_LEFTUP,
            (MouseButton::Right, true) => MOUSEEVENTF_RIGHTDOWN,
            (MouseButton::Right, false) => MOUSEEVENTF_RIGHTUP,
            (MouseButton::Middle, true) => MOUSEEVENTF_MIDDLEDOWN,
            (MouseButton::Middle, false) => MOUSEEVENTF_MIDDLEUP,
        };
        send(&[mouse(0, 0, 0, flags)]);
    }

    fn wheel(&mut self, dx: i32, dy: i32) {
        if dy != 0 {
            send(&[mouse(0, 0, dy, MOUSEEVENTF_WHEEL)]);
        }
        if dx != 0 {
            send(&[mouse(0, 0, dx, MOUSEEVENTF_HWHEEL)]);
        }
    }

    fn key(&mut self, vk: u16, down: bool, extended: bool) {
        let mut flags = KEYBD_EVENT_FLAGS(0);
        if extended {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        if !down {
            flags |= KEYEVENTF_KEYUP;
        }
        send(&[keyboard(vk, 0, flags)]);
    }

    fn unicode(&mut self, unit: u16) {
        send(&[
            keyboard(0, unit, KEYEVENTF_UNICODE),
            keyboard(0, unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP),
        ]);
    }

    fn focus(&mut self, target: CaptureTarget) {
        let CaptureTarget::Window(id) = target else { return };
        let h = hwnd(id);
        // SAFETY: plain Win32 calls with a window handle we captured from.
        unsafe {
            // A window the streamer minimized stays minimized: never restore it.
            if GetForegroundWindow() == h || IsIconic(h).as_bool() {
                return;
            }
            let _ = SetForegroundWindow(h);
        }
    }

    fn foreground_is_target(&mut self, target: CaptureTarget) -> bool {
        let CaptureTarget::Window(id) = target else { return true };
        let h = hwnd(id);
        // SAFETY: plain Win32 queries (invalid handles just yield null / false).
        unsafe {
            let fg = GetForegroundWindow();
            if fg.0.is_null() {
                return false;
            }
            if fg == h {
                return true;
            }
            // A dialog / popup owned by the shared window counts as the shared window.
            let (root_h, root_fg) = (GetAncestor(h, GA_ROOTOWNER), GetAncestor(fg, GA_ROOTOWNER));
            !root_h.0.is_null() && root_h == root_fg
        }
    }
}

// --- physical-keyboard hook (panic: Esc held for 5 s) -------------------------------

/// Physical Esc state seen by the hook (the hook never swallows Esc).
static CHORD: Mutex<PhysChord> = Mutex::new(PhysChord::new());
/// Same, for the `GetAsyncKeyState` fallback.
static ASYNC_ESC: Mutex<PhysChord> = Mutex::new(PhysChord::new());

/// `WH_KEYBOARD_LL` callback. Runs on the hook thread inside `GetMessageW`, must be quick
/// and must never panic. Events carrying `LLKHF_INJECTED` / `LLKHF_LOWER_IL_INJECTED`
/// (everything made by `SendInput`, ours included) are ignored by [`PhysChord::feed`]; the event is always passed on.
unsafe extern "system" fn ll_keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && lparam.0 != 0 {
        // SAFETY: for HC_ACTION `lparam` points to a valid KBDLLHOOKSTRUCT for this call.
        let info = unsafe { *(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let injected = info.flags.0 & (LLKHF_INJECTED.0 | LLKHF_LOWER_IL_INJECTED.0) != 0;
        let msg = wparam.0 as u32;
        let down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
        let up = msg == WM_KEYUP || msg == WM_SYSKEYUP;
        if down || up {
            lock(&CHORD).feed(info.vkCode, down, injected, Instant::now());
        }
    }
    // SAFETY: forwards the unchanged hook arguments.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// Owns the hook thread; dropping it removes the hook (`WM_QUIT` ends the thread's
/// message loop, which then calls `UnhookWindowsHookEx`).
pub struct HookGuard {
    thread_id: u32,
}

impl Drop for HookGuard {
    fn drop(&mut self) {
        // SAFETY: posts WM_QUIT to the hook thread (a failure just means it already ended).
        unsafe {
            let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
        }
    }
}

/// Installs the low-level keyboard hook on a dedicated message-loop thread.
pub fn start_hook() -> Option<HookGuard> {
    lock(&CHORD).reset();
    lock(&ASYNC_ESC).reset();
    let (tx, rx) = std::sync::mpsc::channel::<Option<u32>>();
    let spawned = std::thread::Builder::new().name("lumora-kbd-hook".into()).spawn(move || {
        // SAFETY: the hook proc is a valid `extern "system"` fn; the module handle may be
        // null for a low-level hook; the thread owns its message loop and unhooks on exit.
        unsafe {
            let hook = match SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_keyboard_proc), None, 0) {
                Ok(h) => h,
                Err(e) => {
                    tracing::warn!("keyboard hook: {e}");
                    let _ = tx.send(None);
                    return;
                }
            };
            // Make sure the thread has a message queue before anybody posts WM_QUIT to it.
            let mut msg = MSG::default();
            let _ = PeekMessageW(&mut msg, None, WM_USER, WM_USER, PM_NOREMOVE);
            let _ = tx.send(Some(GetCurrentThreadId()));
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            let _ = UnhookWindowsHookEx(hook);
        }
    });
    if spawned.is_err() {
        return None;
    }
    rx.recv_timeout(Duration::from_secs(2)).ok().flatten().map(|thread_id| HookGuard { thread_id })
}

/// True while the PHYSICAL Esc has been held for [`PANIC_HOLD`] (level; the watcher
/// turns it into one edge per hold).
pub fn hook_esc_held() -> bool {
    // SAFETY: GetAsyncKeyState has no preconditions; the high bit = currently down.
    let down = unsafe { GetAsyncKeyState(VK_ESCAPE.0 as i32) < 0 };
    let mut c = lock(&CHORD);
    if !down {
        // The hook may have missed the key-up: the system says Esc is up, so drop the timer.
        c.reset();
        return false;
    }
    c.held_long(Instant::now())
}

/// Fallback when the hook cannot be installed: Esc down according to the system for
/// [`PANIC_HOLD`] (cannot tell physical from injected keys, so weaker).
pub fn async_esc_held() -> bool {
    // SAFETY: GetAsyncKeyState has no preconditions; the high bit = currently down.
    let down = unsafe { GetAsyncKeyState(VK_ESCAPE.0 as i32) < 0 };
    let now = Instant::now();
    let mut c = lock(&ASYNC_ESC);
    c.feed(0x1B, down, false, now);
    c.held_long(now)
}
