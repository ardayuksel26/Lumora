//! "Hold Esc to leave control mode" tracking.

use std::time::{Duration, Instant};

/// How long Esc must be held to leave control mode.
pub const ESC_HOLD: Duration = Duration::from_secs(5);

/// What releasing Esc means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EscRelease {
    /// Esc was not being tracked (nothing to do).
    None,
    /// Released before the hold time: forward a normal Esc tap to the remote machine.
    Tap,
    /// The hold already completed (or completes exactly now): forward nothing.
    Held,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum EscPhase {
    #[default]
    Idle,
    Down(Instant),
    /// The hold completed; stays until the key is released so auto-repeat is swallowed.
    Done,
}

/// "Hold Esc for 5 seconds to leave control mode". Esc is never forwarded on press: a short
/// tap is forwarded on release, a long hold exits. Times are passed in (unit-testable).
#[derive(Debug, Default)]
pub struct EscHold {
    phase: EscPhase,
}

impl EscHold {
    /// Esc went down. Returns `true` for a fresh press, `false` for OS auto-repeat.
    pub fn press(&mut self, now: Instant) -> bool {
        if self.phase == EscPhase::Idle {
            self.phase = EscPhase::Down(now);
            true
        } else {
            false
        }
    }

    /// Esc went up.
    pub fn release(&mut self, now: Instant) -> EscRelease {
        match std::mem::take(&mut self.phase) {
            EscPhase::Idle => EscRelease::None,
            EscPhase::Down(t) if now.saturating_duration_since(t) < ESC_HOLD => EscRelease::Tap,
            EscPhase::Down(_) | EscPhase::Done => EscRelease::Held,
        }
    }

    /// Timer tick; `true` exactly once when the hold time has just been reached.
    pub fn tick(&mut self, now: Instant) -> bool {
        match self.phase {
            EscPhase::Down(t) if now.saturating_duration_since(t) >= ESC_HOLD => {
                self.phase = EscPhase::Done;
                true
            }
            _ => false,
        }
    }

    /// Esc is down and the exit has not fired yet (a countdown is showing).
    pub fn holding(&self) -> bool {
        matches!(self.phase, EscPhase::Down(_))
    }

    /// Esc is physically down (counting or already fired): its repeats must be swallowed.
    pub fn is_down(&self) -> bool {
        self.phase != EscPhase::Idle
    }

    /// Whole seconds left (5, 4, ... 1) while counting down.
    pub fn remaining_secs(&self, now: Instant) -> Option<u32> {
        match self.phase {
            EscPhase::Down(t) => {
                let left = ESC_HOLD.saturating_sub(now.saturating_duration_since(t));
                Some(left.as_millis().div_ceil(1000).max(1) as u32)
            }
            _ => None,
        }
    }

    pub fn reset(&mut self) {
        self.phase = EscPhase::Idle;
    }

    /// Marks a hold in progress as finished (control mode was left): the still-held key's
    /// auto-repeats and its final release are swallowed. No-op while Idle.
    pub fn mark_done(&mut self) {
        if self.phase != EscPhase::Idle {
            self.phase = EscPhase::Done;
        }
    }
}
