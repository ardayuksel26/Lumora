//! Executes remote-control requests on the streamer's machine.
//! Play/pause uses the global media key (works for browsers, Netflix, YouTube,
//! VLC, Spotify… without focusing anything). Seeking sends Left/Right arrows to
//! the shared window, which needs it in the foreground.

use lumora_proto::{CaptureTarget, RemoteAction};

#[cfg(windows)]
pub fn execute(action: RemoteAction, target: Option<CaptureTarget>) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY,
        VK_LEFT, VK_MEDIA_PLAY_PAUSE, VK_RIGHT,
    };
    use windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow;

    fn key(vk: VIRTUAL_KEY, up: bool) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) },
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }
    let vk = match action {
        RemoteAction::PlayPause => VK_MEDIA_PLAY_PAUSE,
        RemoteAction::SeekBack | RemoteAction::SeekForward => {
            let Some(CaptureTarget::Window(hwnd)) = target else {
                tracing::info!("seek ignored: not sharing a single window");
                return;
            };
            // SAFETY: plain Win32 call with a window handle we captured from.
            unsafe {
                let _ = SetForegroundWindow(HWND(hwnd as usize as *mut _));
            }
            if action == RemoteAction::SeekBack { VK_LEFT } else { VK_RIGHT }
        }
    };
    let inputs = [key(vk, false), key(vk, true)];
    // SAFETY: inputs is a valid array of INPUT structs.
    let sent = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
    tracing::info!("remote control {action:?}: sent {sent} inputs");
}

#[cfg(not(windows))]
pub fn execute(action: RemoteAction, _target: Option<CaptureTarget>) {
    tracing::info!("remote control {action:?} not supported on this platform yet");
}
