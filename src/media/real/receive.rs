//! Watching side: per-stream decode pipes, the packet router and A/V-synced presentation.

use super::*;

/// Starts the decoder and presenter threads of one watched stream. `None` if a thread
/// could not be spawned (the stream is then not watched at all).
fn spawn_pipe(peer: &PeerId, sink: FrameSink, audio: Arc<voice_io::Shared>) -> Option<Pipe> {
    static NEXT_PIPE: AtomicU64 = AtomicU64::new(1);
    let n = NEXT_PIPE.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = tokio::sync::mpsc::channel(PIPE_QUEUE);
    let presenter = Arc::new(Presenter::default());
    let counters: Arc<Counters> = Arc::default();
    let lost = Arc::new(AtomicBool::new(false));
    let clock = audio.stream_clock(peer);
    let p = presenter.clone();
    std::thread::Builder::new()
        .name(format!("lumora-present-{n}"))
        .spawn(move || present_loop(p, audio, clock, sink))
        .map_err(|e| tracing::error!("present thread: {e}"))
        .ok()?;
    let (p, c, l) = (presenter.clone(), counters.clone(), lost.clone());
    let spawned = std::thread::Builder::new().name(format!("lumora-decode-{n}")).spawn(move || decode_loop(rx, c, l, p));
    if let Err(e) = spawned {
        tracing::error!("decode thread: {e}");
        presenter.close();
        return None;
    }
    Some(Pipe { packets: tx, presenter, counters, lost })
}

impl Media {
    /// Starts receiving `peer`, decoding into `sink`. Other watched streams keep running;
    /// watching the same peer twice is a no-op.
    pub fn watch(&mut self, peer: PeerId, sink: FrameSink) {
        if self.watching.contains(&peer) {
            return;
        }
        let Some(pipe) = spawn_pipe(&peer, sink, self.voice.shared()) else { return };
        // The pipe must exist before the net layer starts delivering packets.
        self.pipes.lock().unwrap().insert(peer.clone(), pipe);
        self.voice.add_watching(&peer);
        let _ = self.commands.send(NetCommand::Watch { peer: peer.clone() });
        self.watching.push(peer);
    }

    /// Stops watching `peer` only; a no-op for a peer that is not watched.
    pub fn stop_watching(&mut self, peer: &PeerId) {
        let Some(i) = self.watching.iter().position(|p| p == peer) else { return };
        self.watching.remove(i);
        // Dropping the pipe closes its presenter and (with its sender) ends the decoder thread.
        self.pipes.lock().unwrap().remove(peer);
        self.voice.remove_watching(peer);
        let _ = self.commands.send(NetCommand::StopWatching { peer: peer.clone() });
    }

    /// Stops every watched stream (leaving the room).
    pub fn stop_all_watching(&mut self) {
        for peer in std::mem::take(&mut self.watching) {
            self.pipes.lock().unwrap().remove(&peer);
            self.voice.remove_watching(&peer);
            let _ = self.commands.send(NetCommand::StopWatching { peer });
        }
    }

    /// Live numbers of one watched stream (rates are computed between calls, so poll ~1x/s).
    pub fn stats_of(&self, peer: &PeerId) -> Option<StreamStats> {
        self.pipes.lock().unwrap().get(peer).map(|p| p.counters.snapshot())
    }

    /// Cheap; polled ~1x/s by the UI.
    pub fn stats(&self) -> MediaStats {
        let streaming = self
            .stream
            .as_ref()
            .filter(|s| !s.closed.load(Ordering::Relaxed))
            .map(|s| s.counters.snapshot());
        // `watching` = the most recently started watch; `stats_of` gives any other one.
        let watching = self.watching.last().and_then(|p| self.stats_of(p));
        MediaStats { streaming, watching }
    }
}

/// Router: hands each incoming packet to the decoder of its streamer. Never blocks: a
/// decoder that cannot keep up loses packets and resyncs at its next keyframe, without
/// holding back the other watched streams.
pub(super) fn route_loop(mut incoming: Receiver<(PeerId, EncodedPacket)>, pipes: Pipes) {
    while let Some((from, pkt)) = incoming.blocking_recv() {
        let pipes = pipes.lock().unwrap();
        let Some(pipe) = pipes.get(&from) else { continue };
        if pipe.packets.try_send(pkt).is_err() {
            pipe.lost.store(true, Ordering::Relaxed);
        }
    }
}

/// Decoder of one watched stream; ends when its pipe is dropped.
fn decode_loop(
    mut packets: Receiver<EncodedPacket>,
    counters: Arc<Counters>,
    lost: Arc<AtomicBool>,
    presenter: Arc<Presenter>,
) {
    let mut decoder: Option<lumora_codec::Decoder> = None;
    let mut need_key = true;
    while let Some(pkt) = packets.blocking_recv() {
        if lost.swap(false, Ordering::Relaxed) {
            decoder = None;
            need_key = true;
        }
        if need_key && !pkt.keyframe {
            continue;
        }
        if decoder.is_none() {
            match lumora_codec::Decoder::new(pkt.codec) {
                Ok(d) => {
                    tracing::info!("decoder: {}", d.backend_name());
                    *counters.backend.lock().unwrap() = d.backend_name().to_string();
                    decoder = Some(d);
                }
                Err(e) => {
                    tracing::error!("decoder: {e:#}");
                    continue;
                }
            }
        }
        need_key = false;
        counters.bytes.fetch_add(pkt.data.len() as u64, Ordering::Relaxed);
        match decoder.as_mut().expect("decoder set above").decode(&pkt) {
            Ok(frames) => {
                for f in frames {
                    counters.frames.fetch_add(1, Ordering::Relaxed);
                    counters.width.store(f.width, Ordering::Relaxed);
                    counters.height.store(f.height, Ordering::Relaxed);
                    presenter.push(Arc::new(f));
                }
            }
            Err(e) => {
                // Corrupt/missing reference: wait for the next keyframe (the net
                // layer requests one when it detects loss).
                tracing::warn!("decode error, waiting for keyframe: {e:#}");
                decoder = None;
                need_key = true;
            }
        }
    }
}

/// Decoded frames waiting for their presentation time (A/V sync).
#[derive(Default)]
pub(super) struct Presenter {
    queue: Mutex<VecDeque<Arc<VideoFrame>>>,
    cv: Condvar,
    /// The stream is no longer watched: the presenter thread exits.
    closed: AtomicBool,
}

/// More queued frames than this means we are far behind: drop the oldest.
const PRESENT_QUEUE_MAX: usize = 24;
/// Video ahead of audio by more than this is treated as a clock jump, not waited for.
const MAX_SYNC_WAIT_US: u64 = 1_000_000;

impl Presenter {
    fn push(&self, frame: Arc<VideoFrame>) {
        let mut q = self.queue.lock().unwrap();
        q.push_back(frame);
        while q.len() > PRESENT_QUEUE_MAX {
            q.pop_front();
        }
        self.cv.notify_one();
    }

    pub(super) fn close(&self) {
        // Lock so the presenter cannot miss the wakeup between its check and its wait.
        let mut q = self.queue.lock().unwrap();
        q.clear();
        self.closed.store(true, Ordering::Relaxed);
        self.cv.notify_all();
    }
}

/// Shows each frame of one watched stream when that stream's audio (`clock`) reaches its
/// pts; without stream audio, frames are shown as soon as they are decoded.
fn present_loop(p: Arc<Presenter>, audio: Arc<voice_io::Shared>, clock: Arc<voice_io::StreamClock>, sink: FrameSink) {
    let mut q = p.queue.lock().unwrap();
    loop {
        if p.closed.load(Ordering::Relaxed) {
            return;
        }
        let Some(front) = q.front() else {
            q = p.cv.wait(q).unwrap();
            continue;
        };
        let wait_us = match audio.stream_audio_now(&clock) {
            Some(now) if front.pts_us > now && front.pts_us - now < MAX_SYNC_WAIT_US => front.pts_us - now,
            _ => 0,
        };
        if wait_us > 1_000 {
            q = p.cv.wait_timeout(q, Duration::from_micros(wait_us.min(20_000))).unwrap().0;
            continue;
        }
        let frame = q.pop_front().expect("front exists");
        drop(q);
        sink.push(frame);
        q = p.queue.lock().unwrap();
    }
}
