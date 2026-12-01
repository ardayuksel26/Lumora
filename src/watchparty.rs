//! Pure logic of the watch-party extras (no UI): floating reactions, laser
//! pointers, the 3-2-1 countdown, toasts, send rate limiting and the camera
//! subscription diff. Everything takes explicit times so it is unit-testable.

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use lumora_proto::PeerId;

use crate::video::FrameSink;

/// The emoji of the reaction bar.
pub const REACTIONS: [&str; 8] = ["😂", "😮", "😍", "👏", "🔥", "😢", "💀", "🍿"];
/// How long a floating reaction lives.
pub const REACTION_LIFE: Duration = Duration::from_millis(2500);
/// How long a laser pointer stays visible.
pub const POINTER_LIFE: Duration = Duration::from_millis(1500);
/// How long a toast stays visible.
pub const TOAST_LIFE: Duration = Duration::from_millis(2800);
/// Slide-in time of the remote-control request prompt.
pub const PROMPT_SLIDE: Duration = Duration::from_millis(280);
/// Hard cap on simultaneously floating reactions (a flood must not stall the UI).
const MAX_REACTIONS: usize = 40;
/// Own reactions per second.
const MAX_SENDS_PER_SEC: usize = 5;

fn frac(age: Duration, life: Duration) -> f32 {
    (age.as_secs_f32() / life.as_secs_f32()).clamp(0.0, 1.0)
}

fn ease_out(t: f32) -> f32 {
    1.0 - (1.0 - t).powi(3)
}

// --- rate limit ---------------------------------------------------------------

/// Sliding-window limiter for our own reaction sends.
#[derive(Debug, Default)]
pub struct RateLimiter {
    stamps: VecDeque<Instant>,
}

impl RateLimiter {
    /// `true` (and records the send) when fewer than 5 sends happened in the last second.
    pub fn allow(&mut self, now: Instant) -> bool {
        while self.stamps.front().is_some_and(|t| now.saturating_duration_since(*t) >= Duration::from_secs(1)) {
            self.stamps.pop_front();
        }
        if self.stamps.len() >= MAX_SENDS_PER_SEC {
            return false;
        }
        self.stamps.push_back(now);
        true
    }
}

// --- reactions ------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Reaction {
    pub emoji: String,
    /// Sender's display name (small label under the emoji).
    pub name: String,
    /// Horizontal start position, 0..1 of the stage width.
    pub x: f32,
    /// Sideways drift, -1..1.
    pub drift: f32,
    pub born: Instant,
}

/// Where a reaction is at a given age.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReactionPose {
    /// How far it has risen, 0 (bottom) .. 1 (top of its path).
    pub rise: f32,
    /// Horizontal offset as a fraction of the stage width.
    pub dx: f32,
    pub alpha: f32,
}

/// Position / opacity of a reaction after `age`; `None` once it expired.
pub fn reaction_pose(age: Duration, drift: f32) -> Option<ReactionPose> {
    if age >= REACTION_LIFE {
        return None;
    }
    let t = frac(age, REACTION_LIFE);
    let fade_in = (t / 0.08).min(1.0);
    let fade_out = if t > 0.6 { 1.0 - (t - 0.6) / 0.4 } else { 1.0 };
    Some(ReactionPose {
        rise: ease_out(t),
        dx: drift * 0.05 * t + 0.012 * (t * 9.0 + drift * 3.0).sin(),
        alpha: (fade_in * fade_out).clamp(0.0, 1.0),
    })
}

#[derive(Debug, Default)]
pub struct Reactions {
    pub items: Vec<Reaction>,
}

impl Reactions {
    pub fn push(&mut self, r: Reaction) {
        if self.items.len() >= MAX_REACTIONS {
            self.items.remove(0);
        }
        self.items.push(r);
    }

    /// Drops expired reactions.
    pub fn prune(&mut self, now: Instant) {
        self.items.retain(|r| now.saturating_duration_since(r.born) < REACTION_LIFE);
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// Cheap deterministic pseudo-random in 0..1 from a counter (no `rand` dependency).
pub fn jitter(seed: u64) -> f32 {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xD1B5_4A32_D192_ED03;
    x ^= x >> 29;
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 32;
    (x % 10_000) as f32 / 10_000.0
}

// --- pointers ---------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct PointerMark {
    pub from: PeerId,
    pub name: String,
    /// Avatar color index of the sender.
    pub color_idx: usize,
    /// Whose stream it points at.
    pub stream_of: PeerId,
    /// Normalized video coordinates.
    pub x: f32,
    pub y: f32,
    pub born: Instant,
}

/// Opacity and pulse phase (0..1, repeating) of a pointer after `age`.
pub fn pointer_pose(age: Duration) -> Option<(f32, f32)> {
    if age >= POINTER_LIFE {
        return None;
    }
    let t = frac(age, POINTER_LIFE);
    let alpha = if t > 0.55 { 1.0 - (t - 0.55) / 0.45 } else { 1.0 };
    let pulse = (age.as_secs_f32() / 0.6).fract();
    Some((alpha.clamp(0.0, 1.0), pulse))
}

#[derive(Debug, Default)]
pub struct Pointers {
    pub marks: Vec<PointerMark>,
}

impl Pointers {
    /// One pointer per sender: a new one replaces the old one.
    pub fn set(&mut self, mark: PointerMark) {
        self.marks.retain(|m| m.from != mark.from);
        self.marks.push(mark);
    }

    pub fn prune(&mut self, now: Instant) {
        self.marks.retain(|m| now.saturating_duration_since(m.born) < POINTER_LIFE);
    }

    pub fn is_empty(&self) -> bool {
        self.marks.is_empty()
    }
}

// --- countdown ----------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CountdownStep {
    Number(u8),
    /// The final "Başla!".
    Go,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CountdownFrame {
    pub step: CountdownStep,
    /// 0..1 progress inside the current second.
    pub phase: f32,
}

impl CountdownFrame {
    pub fn label(&self) -> String {
        match self.step {
            CountdownStep::Number(n) => n.to_string(),
            CountdownStep::Go => "Başla!".to_string(),
        }
    }

    /// Scale of the big text: pops in large and settles.
    pub fn scale(&self) -> f32 {
        1.0 + 0.45 * (1.0 - ease_out((self.phase / 0.35).min(1.0)))
    }

    /// Opacity: fades during the last fifth of each second.
    pub fn alpha(&self) -> f32 {
        if self.phase > 0.8 { (1.0 - (self.phase - 0.8) / 0.2).clamp(0.0, 1.0) } else { 1.0 }
    }
}

/// What the countdown shows `elapsed` after its start: `seconds`..1, then "Başla!"
/// for one more second, then `None`.
pub fn countdown_frame(elapsed: Duration, seconds: u8) -> Option<CountdownFrame> {
    let whole = elapsed.as_secs();
    let phase = elapsed.subsec_nanos() as f32 / 1e9;
    let seconds = u64::from(seconds.clamp(1, 10));
    if whole < seconds {
        Some(CountdownFrame { step: CountdownStep::Number((seconds - whole) as u8), phase })
    } else if whole == seconds {
        Some(CountdownFrame { step: CountdownStep::Go, phase })
    } else {
        None
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Countdown {
    pub start: Instant,
    pub seconds: u8,
}

impl Countdown {
    pub fn frame(&self, now: Instant) -> Option<CountdownFrame> {
        countdown_frame(now.saturating_duration_since(self.start), self.seconds)
    }
}

// --- toasts ------------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct Toasts {
    pub items: Vec<(String, Instant)>,
}

impl Toasts {
    pub fn push(&mut self, text: String, now: Instant) {
        if self.items.len() >= 3 {
            self.items.remove(0);
        }
        self.items.push((text, now));
    }

    pub fn prune(&mut self, now: Instant) {
        self.items.retain(|(_, t)| now.saturating_duration_since(*t) < TOAST_LIFE);
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

// --- camera subscriptions -------------------------------------------------------------------

/// Cameras worth receiving: peers whose camera is on AND whose tile is visible.
/// Sorted for a stable result.
pub fn wanted_cameras(visible: &[PeerId], available: &HashSet<PeerId>) -> Vec<PeerId> {
    let mut v: Vec<PeerId> = visible.iter().filter(|p| available.contains(*p)).cloned().collect();
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v.dedup();
    v
}

/// What to (un)subscribe so that exactly `wanted` cameras are received.
pub fn camera_diff(wanted: &[PeerId], subscribed: &HashSet<PeerId>) -> (Vec<PeerId>, Vec<PeerId>) {
    let want: HashSet<&PeerId> = wanted.iter().collect();
    let to_watch = wanted.iter().filter(|p| !subscribed.contains(*p)).cloned().collect();
    let mut to_stop: Vec<PeerId> = subscribed.iter().filter(|p| !want.contains(*p)).cloned().collect();
    to_stop.sort_by(|a, b| a.0.cmp(&b.0));
    (to_watch, to_stop)
}


// --- room state bundles ----------------------------------------------------------------------

/// All transient watch-party state of a room.
#[derive(Debug, Default)]
pub struct Party {
    pub reactions: Reactions,
    pub limiter: RateLimiter,
    /// Counter feeding [`jitter`] so every reaction floats differently.
    pub seq: u64,
    /// The control bar's reaction popover is open.
    pub reactions_open: bool,
    pub pointers: Pointers,
    /// "İşaretçi" toggle: a plain click sends a laser pointer.
    pub pointer_mode: bool,
    pub alt_down: bool,
    /// Cursor over the watched video, in normalized video coordinates.
    pub cursor: Option<(f32, f32)>,
    pub countdown: Option<Countdown>,
    pub toasts: Toasts,
    /// Streamer side: "Kumanda" mode, open requests, granted viewers.
    pub host: crate::remote_access::HostAccess,
    /// Viewer side: my access to the streams I watch.
    pub viewer: crate::remote_access::ViewerAccess,
    /// Streamer: laser pointers are switched off for my stream.
    pub pointer_off: bool,
    /// When the current remote-control request prompt appeared (slide-in).
    pub prompt_since: Option<Instant>,
    /// Whose request the prompt shows (to restart the animation on change).
    pub prompt_id: Option<PeerId>,
    /// Commands produced while handling events (the app sends them).
    pub outbox: Vec<lumora_proto::NetCommand>,
    /// Presented camera frames per second (all camera tiles together).
    pub cam_fps: crate::video::FpsMeter,
    /// Streamer side: "Tam kontrol" (mouse + keyboard) requests and grants.
    pub host_full: crate::remote_access::HostFull,
    /// Viewer side: my full-control access per streamer.
    pub viewer_full: crate::remote_access::ViewerAccess,
    /// Viewer side: "Kontrol modu" (input forwarding) of the watched stream.
    pub control: crate::remote_input::ControlState,
    /// When the full-control prompt appeared (slide-in), and whose request it shows.
    pub full_prompt_since: Option<Instant>,
    pub full_prompt_id: Option<PeerId>,
}

impl Party {
    /// Something animates, so the UI needs its ~30 Hz tick.
    pub fn animating(&self) -> bool {
        !self.reactions.is_empty()
            || !self.pointers.is_empty()
            || self.countdown.is_some()
            || !self.toasts.is_empty()
            || self.prompt_since.is_some_and(|t| t.elapsed() < PROMPT_SLIDE)
            || self.full_prompt_since.is_some_and(|t| t.elapsed() < PROMPT_SLIDE)
    }

    /// Drops everything that expired by `now`.
    pub fn prune(&mut self, now: Instant) {
        self.reactions.prune(now);
        self.pointers.prune(now);
        self.toasts.prune(now);
        if self.countdown.is_some_and(|c| c.frame(now).is_none()) {
            self.countdown = None;
        }
    }
}

/// Camera state of a room: my own preview and the received cameras.
#[derive(Debug, Default)]
pub struct Cameras {
    /// My camera is on.
    pub on: bool,
    /// Self-preview sink (shown mirrored).
    pub local: Option<FrameSink>,
    /// Sinks of the cameras we are subscribed to.
    pub sinks: HashMap<PeerId, FrameSink>,
    /// Peers that announced a camera.
    pub available: HashSet<PeerId>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    fn pid(s: &str) -> PeerId {
        PeerId(s.into())
    }

    #[test]
    fn reaction_rises_fades_and_expires() {
        let start = reaction_pose(ms(0), 0.0).unwrap();
        assert!(start.rise < 0.01 && start.alpha < 0.05, "starts hidden at the bottom: {start:?}");
        let mid = reaction_pose(ms(1000), 0.0).unwrap();
        assert!(mid.alpha > 0.99 && mid.rise > 0.5, "{mid:?}");
        let late = reaction_pose(ms(2300), 0.0).unwrap();
        assert!(late.alpha < 0.3, "{late:?}");
        assert!(late.rise > mid.rise);
        assert!(reaction_pose(REACTION_LIFE, 0.0).is_none());
        assert!(reaction_pose(ms(9999), 0.5).is_none());
    }

    #[test]
    fn reaction_alpha_never_increases_after_fade_starts() {
        let mut prev = 1.0;
        for t in (1500..2500).step_by(50) {
            let a = reaction_pose(ms(t), 0.3).unwrap().alpha;
            assert!(a <= prev + 1e-6);
            prev = a;
        }
    }

    #[test]
    fn reactions_prune_and_cap() {
        let t0 = Instant::now();
        let mut r = Reactions::default();
        let mk = |born| Reaction { emoji: "🔥".into(), name: "Deniz".into(), x: 0.5, drift: 0.0, born };
        r.push(mk(t0));
        r.push(mk(t0 + ms(2000)));
        r.prune(t0 + ms(2600));
        assert_eq!(r.items.len(), 1);
        r.prune(t0 + ms(5000));
        assert!(r.is_empty());
        for _ in 0..100 {
            r.push(mk(t0));
        }
        assert_eq!(r.items.len(), MAX_REACTIONS);
    }

    #[test]
    fn rate_limiter_allows_five_per_second() {
        let t0 = Instant::now();
        let mut rl = RateLimiter::default();
        let allowed = (0..10).filter(|i| rl.allow(t0 + ms(i * 10))).count();
        assert_eq!(allowed, 5);
        // After the window passes, sends work again.
        assert!(rl.allow(t0 + ms(1100)));
        // The oldest ones expired one by one.
        let more = (0..10).filter(|i| rl.allow(t0 + ms(1100 + i))).count();
        assert_eq!(more, 4);
    }

    #[test]
    fn jitter_is_in_range_and_varies() {
        let v: Vec<f32> = (0..50).map(jitter).collect();
        assert!(v.iter().all(|x| (0.0..1.0).contains(x)));
        assert!(v.windows(2).any(|w| (w[0] - w[1]).abs() > 0.05));
    }

    #[test]
    fn pointer_fades_after_one_and_a_half_seconds() {
        let (a0, _) = pointer_pose(ms(0)).unwrap();
        assert_eq!(a0, 1.0);
        let (a1, _) = pointer_pose(ms(1400)).unwrap();
        assert!(a1 < 0.3, "{a1}");
        assert!(pointer_pose(ms(1500)).is_none());
        let (_, p) = pointer_pose(ms(900)).unwrap();
        assert!((0.0..1.0).contains(&p));
    }

    #[test]
    fn one_pointer_per_sender() {
        let t0 = Instant::now();
        let mk = |from: &str, x| PointerMark {
            from: pid(from),
            name: from.into(),
            color_idx: 0,
            stream_of: pid("s"),
            x,
            y: 0.5,
            born: t0,
        };
        let mut p = Pointers::default();
        p.set(mk("a", 0.1));
        p.set(mk("b", 0.2));
        p.set(mk("a", 0.9));
        assert_eq!(p.marks.len(), 2);
        assert_eq!(p.marks.iter().find(|m| m.from == pid("a")).unwrap().x, 0.9);
        p.prune(t0 + ms(1600));
        assert!(p.is_empty());
    }

    #[test]
    fn countdown_runs_3_2_1_go_then_ends() {
        let step = |t| countdown_frame(ms(t), 3).map(|f| f.step);
        assert_eq!(step(0), Some(CountdownStep::Number(3)));
        assert_eq!(step(999), Some(CountdownStep::Number(3)));
        assert_eq!(step(1000), Some(CountdownStep::Number(2)));
        assert_eq!(step(2500), Some(CountdownStep::Number(1)));
        assert_eq!(step(3000), Some(CountdownStep::Go));
        assert_eq!(step(3999), Some(CountdownStep::Go));
        assert_eq!(step(4000), None);
        assert_eq!(countdown_frame(ms(0), 3).unwrap().label(), "3");
        assert_eq!(countdown_frame(ms(3100), 3).unwrap().label(), "Başla!");
    }

    #[test]
    fn countdown_text_pops_in_and_fades_out() {
        let f = |t| countdown_frame(ms(t), 3).unwrap();
        assert!(f(0).scale() > 1.4);
        assert!((f(600).scale() - 1.0).abs() < 0.01);
        assert_eq!(f(500).alpha(), 1.0);
        assert!(f(990).alpha() < 0.1);
        let c = Countdown { start: Instant::now(), seconds: 3 };
        assert!(c.frame(c.start + ms(100)).is_some());
        assert!(c.frame(c.start + ms(4100)).is_none());
    }

    #[test]
    fn toasts_expire_and_cap() {
        let t0 = Instant::now();
        let mut t = Toasts::default();
        for i in 0..5 {
            t.push(format!("{i}"), t0);
        }
        assert_eq!(t.items.len(), 3);
        t.prune(t0 + ms(3000));
        assert!(t.is_empty());
    }

    #[test]
    fn camera_subscriptions_follow_visible_tiles() {
        let available: HashSet<PeerId> = [pid("a"), pid("b"), pid("c")].into();
        let mut subscribed: HashSet<PeerId> = HashSet::new();

        // Grid: everyone with a camera is visible.
        let visible = vec![pid("a"), pid("b"), pid("d")]; // "d" has no camera, "c" is not visible
        let wanted = wanted_cameras(&visible, &available);
        assert_eq!(wanted, vec![pid("a"), pid("b")]);
        let (watch, stop) = camera_diff(&wanted, &subscribed);
        assert_eq!((watch.len(), stop.len()), (2, 0));
        subscribed.extend(watch);

        // Nothing changed: no churn.
        let (watch, stop) = camera_diff(&wanted, &subscribed);
        assert!(watch.is_empty() && stop.is_empty());

        // "b" scrolls out of view, "c" comes in.
        let wanted = wanted_cameras(&[pid("a"), pid("c")], &available);
        let (watch, stop) = camera_diff(&wanted, &subscribed);
        assert_eq!((watch, stop), (vec![pid("c")], vec![pid("b")]));

        // Fullscreen hides every tile: unsubscribe all.
        let (watch, stop) = camera_diff(&wanted_cameras(&[], &available), &subscribed);
        assert!(watch.is_empty());
        assert_eq!(stop, vec![pid("a"), pid("b")]);
    }
}
