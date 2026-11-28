use crate::{FRAME_SAMPLES, FRAME_US};
use anyhow::{Context, Result};
use lumora_proto::{AUDIO_SAMPLE_RATE, AudioKind, AudioPacket};
use opus::{Application, Bitrate, Channels, Encoder, Signal};

/// Opus packet encoder producing 20 ms [`AudioPacket`]s with sender pts.
pub struct AudioEncoder {
    kind: AudioKind,
    enc: Encoder,
    channels: usize,
    /// Pending interleaved samples (< one frame after each push).
    buf: Vec<f32>,
    out: Vec<u8>,
    next_seq: u32,
    /// pts (us) of the first buffered / next sample, `None` before first push.
    pts_us: Option<f64>,
}

impl AudioEncoder {
    /// Voice: mono, 20 ms frames, ~32 kbps VBR, VOIP, in-band FEC (5% expected
    /// loss), DTX (silent frames are not emitted at all).
    pub fn voice() -> Result<Self> {
        let mut enc = Encoder::new(AUDIO_SAMPLE_RATE, Channels::Mono, Application::Voip)
            .context("create voice opus encoder")?;
        enc.set_bitrate(Bitrate::Bits(32_000))?;
        enc.set_vbr(true)?;
        enc.set_signal(Signal::Voice)?;
        enc.set_inband_fec(true)?;
        enc.set_packet_loss_perc(5)?;
        enc.set_dtx(true)?;
        enc.set_complexity(8)?;
        Ok(Self::new(AudioKind::Voice, enc, 1))
    }

    /// Stream: stereo, 20 ms frames, ~128 kbps VBR, AUDIO application, FEC on.
    pub fn stream() -> Result<Self> {
        let mut enc = Encoder::new(AUDIO_SAMPLE_RATE, Channels::Stereo, Application::Audio)
            .context("create stream opus encoder")?;
        enc.set_bitrate(Bitrate::Bits(128_000))?;
        enc.set_vbr(true)?;
        enc.set_signal(Signal::Music)?;
        enc.set_inband_fec(true)?;
        enc.set_packet_loss_perc(5)?;
        enc.set_complexity(7)?;
        Ok(Self::new(AudioKind::Stream, enc, 2))
    }

    fn new(kind: AudioKind, enc: Encoder, channels: usize) -> Self {
        Self {
            kind,
            enc,
            channels,
            buf: Vec::with_capacity(FRAME_SAMPLES * channels * 2),
            out: vec![0; 4000],
            next_seq: 0,
            pts_us: None,
        }
    }

    /// Push interleaved PCM (mono for voice, stereo for stream) whose first
    /// sample was captured at `timestamp_us` (`media_clock_us`). Returns the
    /// finished packets.
    ///
    /// Timestamps only steer pts slowly (1/32 per call) while they stay within
    /// one frame of the sample-counted time; a larger discontinuity pads and
    /// flushes the partial frame and restarts pts at `timestamp_us`.
    ///
    /// Voice DTX: frames Opus classifies as silence (<= 2 bytes) are *not*
    /// returned and consume no `seq`; the receiver sees a pts jump with
    /// contiguous seq.
    pub fn push(&mut self, pcm: &[f32], timestamp_us: u64) -> Vec<AudioPacket> {
        let mut packets = Vec::new();
        let ts = timestamp_us as f64;
        let buffered_us = self.buf.len() / self.channels * 1_000_000 / AUDIO_SAMPLE_RATE as usize;
        match self.pts_us {
            None => self.pts_us = Some(ts),
            Some(start) => {
                let expected = start + buffered_us as f64;
                let err = ts - expected;
                if err.abs() > FRAME_US as f64 {
                    self.flush_into(&mut packets);
                    self.pts_us = Some(ts);
                } else {
                    self.pts_us = Some(start + err / 32.0);
                }
            }
        }
        self.buf.extend_from_slice(pcm);
        let frame_len = FRAME_SAMPLES * self.channels;
        let mut consumed = 0;
        while self.buf.len() - consumed >= frame_len {
            self.encode_frame(consumed, &mut packets);
            consumed += frame_len;
        }
        self.buf.drain(..consumed);
        packets
    }

    /// Pad the partial frame (if any) with silence and encode it.
    fn flush_into(&mut self, packets: &mut Vec<AudioPacket>) {
        if self.buf.is_empty() {
            return;
        }
        self.buf.resize(FRAME_SAMPLES * self.channels, 0.0);
        self.encode_frame(0, packets);
        self.buf.clear();
    }

    fn encode_frame(&mut self, offset: usize, packets: &mut Vec<AudioPacket>) {
        let frame_len = FRAME_SAMPLES * self.channels;
        let pts = self.pts_us.unwrap_or(0.0);
        self.pts_us = Some(pts + FRAME_US as f64);
        let input = &self.buf[offset..offset + frame_len];
        // On error the frame is dropped and the receiver conceals it.
        if let Ok(n) = self.enc.encode_float(input, &mut self.out) {
            if self.kind == AudioKind::Voice && n <= 2 {
                return; // DTX
            }
            packets.push(AudioPacket {
                kind: self.kind,
                seq: self.next_seq,
                pts_us: pts.max(0.0) as u64,
                data: self.out[..n].to_vec(),
            });
            self.next_seq = self.next_seq.wrapping_add(1);
        }
    }
}
