//! Capture session handle and the capture thread loop.

use super::*;
use super::capture::{Capture, create_capture};

pub(super) enum Msg {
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
