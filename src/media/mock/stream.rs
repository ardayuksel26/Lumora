//! MOCK-ONLY: capture sources, streaming, watching and stats.

use super::*;
use super::synth::{generate, gradient_thumbnail};

impl Media {
    /// Blocking; call from `spawn_blocking`. Includes thumbnails.
    pub fn list_sources() -> Vec<CaptureSource> {
        std::thread::sleep(Duration::from_millis(600)); // pretend enumeration takes time
        let mut out = Vec::new();
        for (i, (w, h)) in [(2560u32, 1440u32), (1920, 1080)].into_iter().enumerate() {
            out.push(CaptureSource {
                target: CaptureTarget::Monitor(i as u64 + 1),
                title: format!("Ekran {}", i + 1),
                app_name: String::new(),
                width: w,
                height: h,
                is_primary: i == 0,
                thumbnail: Some(gradient_thumbnail(i as u32 * 3, false)),
            });
        }
        let windows = [
            ("Netflix - Google Chrome", "chrome.exe"),
            ("Lumora - Visual Studio Code", "Code.exe"),
            ("Spotify Premium", "Spotify.exe"),
            ("movie_night_2160p.mkv - VLC media player", "vlc.exe"),
            ("#genel | Discord", "Discord.exe"),
        ];
        for (i, (title, app)) in windows.into_iter().enumerate() {
            out.push(CaptureSource {
                target: CaptureTarget::Window(100 + i as u64),
                title: title.into(),
                app_name: app.into(),
                width: 1600,
                height: 900,
                is_primary: false,
                thumbnail: Some(gradient_thumbnail(i as u32 * 2 + 1, true)),
            });
        }
        out
    }

    pub fn start_stream(&mut self, source: &CaptureSource, settings: StreamSettings) -> Result<(), String> {
        if self.streaming.is_some() {
            self.stop_stream();
        }
        let (w, h) = output_size(source.width, source.height, settings.max_height);
        if w == 0 {
            return Err("Geçersiz kaynak".into());
        }
        let meta = StreamMeta {
            title: source.title.clone(),
            width: w,
            height: h,
            fps: settings.fps,
            has_audio: settings.audio,
            remote_control: self.remote_control,
            pointer_allowed: self.pointer_allowed,
        };
        self.stream_meta = Some(meta.clone());
        self.input.set_stream(Some(CaptureTarget::Monitor(0)), true);
        self.stream_started = Some(Instant::now());
        self.requests_sent = 0;
        self.send(NetCommand::StartStream { info: meta });
        self.streaming = Some(StreamStats {
            backend: "mock".into(),
            width: w,
            height: h,
            fps: settings.fps as f32,
            bitrate_kbps: (w * h / 1000) * settings.fps / 12,
            latency_ms: None,
        });
        self.pending.push(NetEvent::ViewerCount(0));
        Ok(())
    }

    pub fn stop_stream(&mut self) {
        if self.streaming.take().is_some() {
            self.stream_meta = None;
            self.input.set_stream(None, false);
            self.stream_started = None;
            self.send(NetCommand::StopStream);
        }
    }

    /// Starts receiving `peer` into `sink`; other watched streams keep running.
    pub fn watch(&mut self, peer: PeerId, sink: FrameSink) {
        if self.watching.iter().any(|w| w.peer == peer) {
            return;
        }
        self.send(NetCommand::Watch { peer: peer.clone() });
        sink.clear();
        let stop = Arc::new(AtomicBool::new(false));
        let fps = Arc::new(AtomicU32::new(0));
        let (s, f) = (stop.clone(), fps.clone());
        let spawned = std::thread::Builder::new().name("lumora-mock-video".into()).spawn(move || generate(sink, s, f));
        if spawned.is_ok() {
            self.watching.push(Watch { peer: peer.clone(), stop, fps });
            self.pending.push(NetEvent::Watching { peer });
        }
    }

    /// Stops watching `peer` only.
    pub fn stop_watching(&mut self, peer: &PeerId) {
        if let Some(i) = self.watching.iter().position(|w| &w.peer == peer) {
            let w = self.watching.remove(i);
            self.send(NetCommand::StopWatching { peer: w.peer.clone() });
            self.pending.push(NetEvent::StoppedWatching { peer: w.peer.clone(), reason: None });
            drop(w); // signals the generator thread
        }
    }

    /// Stops every watched stream.
    pub fn stop_all_watching(&mut self) {
        let all: Vec<PeerId> = self.watching.iter().map(|w| w.peer.clone()).collect();
        for peer in all {
            self.stop_watching(&peer);
        }
    }

    fn watch_stats(w: &Watch) -> StreamStats {
        StreamStats {
            backend: "mock (test pattern)".into(),
            width: W as u32,
            height: H as u32,
            fps: w.fps.load(Ordering::Relaxed) as f32,
            bitrate_kbps: 8000,
            latency_ms: Some(0),
        }
    }

    /// Live numbers of one watched stream.
    pub fn stats_of(&self, peer: &PeerId) -> Option<StreamStats> {
        self.watching.iter().find(|w| &w.peer == peer).map(Self::watch_stats)
    }

    /// Cheap; polled ~1x/s by the UI. `watching` = the most recently started watch.
    pub fn stats(&self) -> MediaStats {
        MediaStats { streaming: self.streaming.clone(), watching: self.watching.last().map(Self::watch_stats) }
    }
}
