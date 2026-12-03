//! Wire format of input events, validation and the pure rate limiters / move coalescer.

use super::*;

use iroh::PublicKey;
use lumora_proto::{InputEvent, InputKey, MAX_INPUT_TEXT_CHARS, MouseButton};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, time::{Duration, Instant}};

// ---------------------------------------------------------------------------
// Wire format + validation (pure)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum WireInput {
    MouseMove { x: f32, y: f32 },
    /// 0 left, 1 right, 2 middle.
    MouseButton { button: u8, down: bool },
    Wheel { dx: f32, dy: f32 },
    Key { code: u8, down: bool },
    Text { text: String },
    /// Keep-alive of the controller; never injected.
    Heartbeat,
}

/// A key-up / button-up: must never be dropped or rate limited (a lost release = stuck key).
pub fn is_release(ev: &InputEvent) -> bool {
    matches!(ev, InputEvent::Key { down: false, .. } | InputEvent::MouseButton { down: false, .. })
}

/// Converts a local event to its wire form (`None` for the local-only `ReleaseAll`).
pub fn to_wire(ev: &InputEvent) -> Option<WireInput> {
    Some(match ev {
        InputEvent::MouseMove { x, y } => WireInput::MouseMove { x: *x, y: *y },
        InputEvent::MouseButton { button, down } => WireInput::MouseButton {
            button: match button {
                MouseButton::Left => 0,
                MouseButton::Right => 1,
                MouseButton::Middle => 2,
            },
            down: *down,
        },
        InputEvent::Wheel { dx, dy } => WireInput::Wheel { dx: *dx, dy: *dy },
        InputEvent::Key { key, down } => WireInput::Key { code: key.code(), down: *down },
        InputEvent::Text { text } => WireInput::Text { text: text.clone() },
        InputEvent::Heartbeat => WireInput::Heartbeat,
        InputEvent::ReleaseAll => return None,
    })
}

/// Validates a received event: finite coordinates are clamped to 0..1, wheel values are
/// clamped, unknown keys / buttons are rejected, text is stripped of control characters and
/// limited to [`MAX_INPUT_TEXT_CHARS`] chars (longer text is rejected as a whole).
pub fn sanitize(w: WireInput) -> Option<InputEvent> {
    Some(match w {
        WireInput::MouseMove { x, y } => {
            if !x.is_finite() || !y.is_finite() {
                return None;
            }
            InputEvent::MouseMove { x: x.clamp(0.0, 1.0), y: y.clamp(0.0, 1.0) }
        }
        WireInput::MouseButton { button, down } => InputEvent::MouseButton {
            button: match button {
                0 => MouseButton::Left,
                1 => MouseButton::Right,
                2 => MouseButton::Middle,
                _ => return None,
            },
            down,
        },
        WireInput::Wheel { dx, dy } => {
            if !dx.is_finite() || !dy.is_finite() {
                return None;
            }
            InputEvent::Wheel { dx: dx.clamp(-MAX_WHEEL, MAX_WHEEL), dy: dy.clamp(-MAX_WHEEL, MAX_WHEEL) }
        }
        WireInput::Key { code, down } => InputEvent::Key { key: InputKey::from_code(code)?, down },
        WireInput::Text { text } => {
            if text.chars().count() > MAX_INPUT_TEXT_CHARS {
                return None;
            }
            let text: String = text.chars().filter(|c| !c.is_control()).collect();
            if text.is_empty() {
                return None;
            }
            InputEvent::Text { text }
        }
        WireInput::Heartbeat => InputEvent::Heartbeat,
    })
}

/// `u16 LE length | postcard payload`; `None` for events that must not be sent.
pub fn encode_frame(ev: &InputEvent) -> Option<Vec<u8>> {
    let payload = postcard::to_allocvec(&to_wire(ev)?).ok()?;
    if payload.is_empty() || payload.len() > MAX_FRAME {
        return None;
    }
    let mut v = Vec::with_capacity(2 + payload.len());
    v.extend_from_slice(&(payload.len() as u16).to_le_bytes());
    v.extend_from_slice(&payload);
    Some(v)
}

/// Decodes and validates one frame payload.
pub fn decode_payload(payload: &[u8]) -> Option<InputEvent> {
    if payload.len() > MAX_FRAME {
        return None;
    }
    sanitize(postcard::from_bytes::<WireInput>(payload).ok()?)
}

/// Fixed-window rate limiter (`max` events per second).
pub struct RateLimiter {
    start: Instant,
    count: u32,
    max: u32,
}

impl RateLimiter {
    pub fn new(max: u32) -> Self {
        Self { start: Instant::now(), count: 0, max }
    }

    pub fn allow_at(&mut self, now: Instant) -> bool {
        if now.duration_since(self.start) >= Duration::from_secs(1) {
            self.start = now;
            self.count = 0;
        }
        self.count += 1;
        self.count <= self.max
    }
}

/// Request limiter for the gossip `RequestFullControl` (one per 5 s per sender).
#[derive(Default)]
pub struct RequestLimiter {
    last: HashMap<PublicKey, Instant>,
}

impl RequestLimiter {
    pub fn allow(&mut self, from: PublicKey) -> bool {
        let now = Instant::now();
        self.last.retain(|_, t| now.duration_since(*t) < Duration::from_secs(30));
        match self.last.get(&from) {
            Some(t) if now.duration_since(*t) < Duration::from_secs(5) => false,
            _ => {
                self.last.insert(from, now);
                true
            }
        }
    }
}

/// Coalesces mouse moves to at most one per [`MOVE_INTERVAL`] (sender side). Any other event
/// flushes the pending move first so ordering is preserved.
#[derive(Default)]
pub struct MoveCoalescer {
    pending: Option<InputEvent>,
    last_sent_move: Option<Instant>,
}

impl MoveCoalescer {
    /// Returns the events to send now, in order.
    pub fn push(&mut self, ev: InputEvent, now: Instant) -> Vec<InputEvent> {
        if matches!(ev, InputEvent::MouseMove { .. }) {
            let due = self.last_sent_move.is_none_or(|t| now.duration_since(t) >= MOVE_INTERVAL);
            if due && self.pending.is_none() {
                self.last_sent_move = Some(now);
                return vec![ev];
            }
            self.pending = Some(ev);
            return vec![];
        }
        let mut out = Vec::with_capacity(2);
        if let Some(m) = self.pending.take() {
            self.last_sent_move = Some(now);
            out.push(m);
        }
        out.push(ev);
        out
    }

    /// Time until the pending move may be sent (`None` when nothing is pending).
    pub fn wait(&self, now: Instant) -> Option<Duration> {
        self.pending.as_ref()?;
        Some(
            self.last_sent_move
                .map_or(Duration::ZERO, |t| MOVE_INTERVAL.saturating_sub(now.duration_since(t))),
        )
    }

    /// Takes the pending move if it may be sent now.
    pub fn flush(&mut self, now: Instant) -> Option<InputEvent> {
        if self.wait(now)? > Duration::ZERO {
            return None;
        }
        self.last_sent_move = Some(now);
        self.pending.take()
    }
}
