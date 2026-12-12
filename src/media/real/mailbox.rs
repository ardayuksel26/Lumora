//! Single-slot frame handoff between the capture and encoder threads.

use super::*;

/// Single-slot frame handoff: the newest frame replaces an unconsumed one.
#[derive(Default)]
pub(in crate::media) struct Mailbox {
    slot: Mutex<(Option<CapturedFrame>, bool)>,
    cv: Condvar,
}

impl Mailbox {
    pub(in crate::media) fn put(&self, frame: CapturedFrame) {
        self.slot.lock().unwrap().0 = Some(frame);
        self.cv.notify_one();
    }
    pub(in crate::media) fn close(&self) {
        self.slot.lock().unwrap().1 = true;
        self.cv.notify_one();
    }
    /// Blocks until a frame arrives; `None` once closed.
    pub(in crate::media) fn is_closed(&self) -> bool {
        self.slot.lock().unwrap().1
    }
    pub(in crate::media) fn take(&self) -> Option<CapturedFrame> {
        let mut g = self.slot.lock().unwrap();
        loop {
            if g.1 {
                return None;
            }
            if let Some(f) = g.0.take() {
                return Some(f);
            }
            g = self.cv.wait(g).unwrap();
        }
    }
}
