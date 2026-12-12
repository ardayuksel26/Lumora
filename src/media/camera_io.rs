//! Real camera wiring: webcam → H.264 → net (`camera_outgoing`), local preview
//! (our own packets decoded into a sink), and net → per-peer decoders → sinks.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use lumora_proto::{CameraMeta, CapturedFrame, EncodedPacket, NetCommand, NetEvent, PeerId, VideoCodec, media_clock_us};
use tokio::sync::mpsc::{Receiver, Sender, UnboundedSender};

use super::real::Mailbox;
use crate::video::FrameSink;

const CAM_W: u32 = 640;
const CAM_H: u32 = 360;
const CAM_FPS: u32 = 30;

struct Running {
    session: Option<lumora_camera::CameraSession>,
    mailbox: Arc<Mailbox>,
    encoder: Option<std::thread::JoinHandle<()>>,
    preview: FrameSink,
}

pub struct CameraIo {
    commands: UnboundedSender<NetCommand>,
    outgoing: Sender<Arc<EncodedPacket>>,
    keyframes: Arc<Mutex<Receiver<()>>>,
    running: Option<Running>,
    /// Sinks of the peers whose cameras we watch (shared with the decode thread).
    watched: Arc<Mutex<HashMap<PeerId, FrameSink>>>,
    pending: Arc<Mutex<Vec<NetEvent>>>,
    /// "Aynalı": flip frames before encoding so others see the mirrored image. Read per frame,
    /// so changing it applies live while the camera is on.
    mirror: Arc<AtomicBool>,
}

impl CameraIo {
    pub fn new(
        commands: UnboundedSender<NetCommand>,
        outgoing: Sender<Arc<EncodedPacket>>,
        keyframes: Receiver<()>,
        incoming: Receiver<(PeerId, EncodedPacket)>,
        pending: Arc<Mutex<Vec<NetEvent>>>,
    ) -> Self {
        let watched: Arc<Mutex<HashMap<PeerId, FrameSink>>> = Arc::default();
        let w = watched.clone();
        let _ = std::thread::Builder::new().name("lumora-cam-decode".into()).spawn(move || decode_loop(incoming, w));
        Self { commands, outgoing, keyframes: Arc::new(Mutex::new(keyframes)), running: None, watched, pending, mirror: Arc::default() }
    }

    pub fn devices() -> Vec<super::CameraDevice> {
        lumora_camera::list_cameras().into_iter().map(|c| super::CameraDevice { id: c.id, name: c.name }).collect()
    }

    /// Whether others see my camera mirrored (applies to the running camera immediately).
    pub fn set_mirror(&self, on: bool) {
        self.mirror.store(on, Ordering::Relaxed);
    }

    pub fn start(&mut self, device: Option<String>) -> Result<(), String> {
        self.stop();
        let mailbox = Arc::new(Mailbox::default());
        let preview = FrameSink::new();
        let failed = Arc::new(AtomicBool::new(false));

        let encoder = {
            let (mailbox, outgoing, keyframes, preview) =
                (mailbox.clone(), self.outgoing.clone(), self.keyframes.clone(), preview.clone());
            let mirror = self.mirror.clone();
            let (pending, commands, failed) = (self.pending.clone(), self.commands.clone(), failed.clone());
            std::thread::Builder::new()
                .name("lumora-cam-encode".into())
                .spawn(move || {
                    if let Err(e) = encode_loop(mailbox, outgoing, keyframes, preview, mirror) {
                        tracing::error!("camera encoder: {e:#}");
                        if !failed.swap(true, Ordering::Relaxed) {
                            let _ = commands.send(NetCommand::StopCamera);
                            pending.lock().unwrap().push(NetEvent::Error(format!("Kamera durdu: {e}")));
                        }
                    }
                })
                .map_err(|e| e.to_string())?
        };

        let on_frame = {
            let mailbox = mailbox.clone();
            move |mut f: CapturedFrame| {
                f.timestamp_us = media_clock_us();
                mailbox.put(f);
            }
        };
        let on_error = {
            let (pending, commands, mailbox) = (self.pending.clone(), self.commands.clone(), mailbox.clone());
            move |e: String| {
                mailbox.close();
                if !failed.swap(true, Ordering::Relaxed) {
                    let _ = commands.send(NetCommand::StopCamera);
                    pending.lock().unwrap().push(NetEvent::Error(e));
                }
            }
        };
        // DEV/TEST: `LUMORA_FAKE_CAMERA=1` feeds a synthetic moving pattern
        // instead of a webcam (for machines whose camera is blocked).
        if std::env::var_os("LUMORA_FAKE_CAMERA").is_some() {
            drop(on_error);
            spawn_fake_camera(mailbox.clone(), on_frame);
            let _ = self.commands.send(NetCommand::StartCamera { meta: CameraMeta { width: CAM_W, height: CAM_H, fps: CAM_FPS } });
            self.running = Some(Running { session: None, mailbox, encoder: Some(encoder), preview });
            return Ok(());
        }
        let session = match lumora_camera::start(device.as_deref(), CAM_W, CAM_H, CAM_FPS, on_frame, on_error) {
            Ok(s) => s,
            Err(e) => {
                mailbox.close();
                let _ = encoder.join();
                return Err(format!("{e:#}"));
            }
        };
        let (w, h) = session.resolution();
        let (w, h) = super::output_size(w, h, CAM_H);
        let _ = self.commands.send(NetCommand::StartCamera { meta: CameraMeta { width: w, height: h, fps: CAM_FPS } });
        self.running = Some(Running { session: Some(session), mailbox, encoder: Some(encoder), preview });
        Ok(())
    }

    pub fn stop(&mut self) {
        let Some(mut r) = self.running.take() else { return };
        let _ = self.commands.send(NetCommand::StopCamera);
        r.mailbox.close();
        // Stopping a stalled camera can block until its next sample: never on the UI thread.
        let session = r.session.take();
        let encoder = r.encoder.take();
        let _ = std::thread::Builder::new().name("lumora-cam-stop".into()).spawn(move || {
            drop(session);
            if let Some(t) = encoder {
                let _ = t.join();
            }
        });
    }

    pub fn local_preview(&self) -> Option<FrameSink> {
        self.running.as_ref().map(|r| r.preview.clone())
    }

    pub fn watch(&mut self, peer: PeerId) -> FrameSink {
        let sink = self.watched.lock().unwrap().entry(peer.clone()).or_default().clone();
        let _ = self.commands.send(NetCommand::WatchCamera { peer });
        sink
    }

    pub fn unwatch(&mut self, peer: &PeerId) {
        if self.watched.lock().unwrap().remove(peer).is_some() {
            let _ = self.commands.send(NetCommand::StopWatchingCamera { peer: peer.clone() });
        }
    }
}

impl Drop for CameraIo {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Cameras are small (≤ 640×360): software decode starts instantly and keeps
/// the GPU's decoder sessions for the screen share (hardware init can take seconds).
fn camera_decoder() -> Option<lumora_codec::Decoder> {
    lumora_codec::Decoder::with_backend(lumora_codec::DecBackend::Software).ok()
}

fn spawn_fake_camera(mailbox: Arc<Mailbox>, mut on_frame: impl FnMut(CapturedFrame) + Send + 'static) {
    let _ = std::thread::Builder::new().name("lumora-fake-cam".into()).spawn(move || {
        let (w, h) = (CAM_W as usize, CAM_H as usize);
        let mut n = 0usize;
        while !mailbox.is_closed() {
            let mut data = vec![0u8; w * h * 4];
            for y in 0..h {
                for x in 0..w {
                    let i = (y * w + x) * 4;
                    data[i] = ((x + n * 4) % 256) as u8;
                    data[i + 1] = ((y + n * 2) % 256) as u8;
                    data[i + 2] = 160;
                    data[i + 3] = 255;
                }
            }
            on_frame(CapturedFrame { width: w as u32, height: h as u32, stride: (w * 4) as u32, data, timestamp_us: 0 });
            n += 1;
            std::thread::sleep(std::time::Duration::from_millis(33));
        }
    });
}

fn encode_loop(
    mailbox: Arc<Mailbox>,
    outgoing: Sender<Arc<EncodedPacket>>,
    keyframes: Arc<Mutex<Receiver<()>>>,
    preview: FrameSink,
    mirror: Arc<AtomicBool>,
) -> anyhow::Result<()> {
    let mut keyframes = keyframes.lock().unwrap();
    while keyframes.try_recv().is_ok() {}
    let mut encoder: Option<lumora_codec::Encoder> = None;
    let mut preview_dec: Option<lumora_codec::Decoder> = None;
    while let Some(mut frame) = mailbox.take() {
        if mirror.load(Ordering::Relaxed) {
            // BGRA, flipped row by row before scaling/encoding; the preview (decoded from the
            // encoded packets) therefore shows the flipped image and the UI un-mirrors it.
            super::flip::flip_bgra(&mut frame.data, frame.width as usize, frame.height as usize, frame.stride as usize);
        }
        if encoder.is_none() {
            let (w, h) = super::output_size(frame.width, frame.height, CAM_H);
            let cfg = lumora_codec::EncoderConfig {
                codec: VideoCodec::H264,
                width: w,
                height: h,
                fps: CAM_FPS,
                bitrate_kbps: lumora_codec::recommended_bitrate_kbps(w, h, CAM_FPS).max(500),
            };
            // Cameras are small (≤ 640×360): software encode is plenty fast and keeps
            // the GPU's hardware encoder sessions free for the screen share (and vice
            // versa) — a hardware camera encoder would otherwise contend with the
            // stream's for the same scarce NVENC/AMF/QSV sessions.
            let enc = lumora_codec::Encoder::with_backend(cfg, lumora_codec::EncoderBackend::Software)?;
            tracing::info!("camera encoder: {} {w}x{h}", enc.backend_name());
            encoder = Some(enc);
            preview_dec = camera_decoder();
        }
        let mut force = false;
        while keyframes.try_recv().is_ok() {
            force = true;
        }
        for pkt in encoder.as_mut().expect("set above").encode(&frame, force)? {
            // Local preview = exactly what others see.
            if let Some(d) = preview_dec.as_mut() {
                match d.decode(&pkt) {
                    Ok(frames) => frames.into_iter().for_each(|f| preview.push(Arc::new(f))),
                    Err(_) => preview_dec = camera_decoder(),
                }
            }
            let _ = outgoing.try_send(Arc::new(pkt));
        }
    }
    Ok(())
}

fn decode_loop(mut incoming: Receiver<(PeerId, EncodedPacket)>, watched: Arc<Mutex<HashMap<PeerId, FrameSink>>>) {
    // Per peer: decoder + "waiting for a keyframe".
    let mut decoders: HashMap<PeerId, (Option<lumora_codec::Decoder>, bool)> = HashMap::new();
    while let Some((peer, pkt)) = incoming.blocking_recv() {
        let Some(sink) = watched.lock().unwrap().get(&peer).cloned() else {
            decoders.remove(&peer);
            continue;
        };
        let (dec, need_key) = decoders.entry(peer).or_insert((None, true));
        if *need_key && !pkt.keyframe {
            continue;
        }
        if dec.is_none() {
            *dec = camera_decoder();
        }
        let Some(d) = dec.as_mut() else { continue };
        *need_key = false;
        match d.decode(&pkt) {
            Ok(frames) => frames.into_iter().for_each(|f| sink.push(Arc::new(f))),
            Err(e) => {
                tracing::warn!("camera decode: {e:#}");
                *dec = None;
                *need_key = true;
            }
        }
    }
}
