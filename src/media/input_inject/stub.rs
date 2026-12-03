//! Non-Windows stand-in of the platform backend.

use super::*;

/// Non-Windows: injection is not supported; everything is a no-op.
pub struct PlatformBackend;

impl Backend for PlatformBackend {
    fn target_rect(&mut self, _: CaptureTarget) -> Option<Rect> {
        None
    }
    fn virtual_screen(&mut self) -> Rect {
        Rect { left: 0, top: 0, width: 1, height: 1 }
    }
    fn mouse_abs(&mut self, _: i32, _: i32) {}
    fn mouse_button(&mut self, _: MouseButton, _: bool) {}
    fn wheel(&mut self, _: i32, _: i32) {}
    fn key(&mut self, _: u16, _: bool, _: bool) {}
    fn unicode(&mut self, _: u16) {}
    fn focus(&mut self, _: CaptureTarget) {}
    fn foreground_is_target(&mut self, _: CaptureTarget) -> bool {
        false
    }
}

/// Keeps the keyboard hook alive (none off Windows).
pub struct HookGuard;

pub fn start_hook() -> Option<HookGuard> {
    None
}

pub fn hook_esc_held() -> bool {
    false
}

pub fn async_esc_held() -> bool {
    false
}
