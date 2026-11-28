//! Streaming interleaved f32 resampler (thin wrapper around `rubato`).

use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{
    Async, FixedAsync, Fft, FixedSync, Resampler, SincInterpolationParameters, WindowFunction,
};

/// Push arbitrary-sized interleaved chunks in, get resampled interleaved samples out.
/// Allocation-free after the first few calls.
pub struct StreamResampler {
    inner: Option<Box<dyn Resampler<f32>>>, // None = passthrough
    channels: usize,
    chunk_in: usize,
    pending: Vec<f32>,
    out_chunk: Vec<f32>,
}

impl StreamResampler {
    pub fn new(in_rate: u32, out_rate: u32, channels: usize) -> anyhow::Result<Self> {
        if in_rate == out_rate {
            return Ok(Self { inner: None, channels, chunk_in: 0, pending: Vec::new(), out_chunk: Vec::new() });
        }
        let chunk_in = ((in_rate / 100) as usize).max(1);
        let inner: Box<dyn Resampler<f32>> =
            match Fft::<f32>::new(in_rate as usize, out_rate as usize, chunk_in, channels, FixedSync::Input) {
                Ok(r) => Box::new(r),
                Err(_) => {
                    let params = SincInterpolationParameters::new(128, WindowFunction::BlackmanHarris2);
                    Box::new(Async::<f32>::new_sinc(
                        out_rate as f64 / in_rate as f64,
                        1.1,
                        &params,
                        chunk_in,
                        channels,
                        FixedAsync::Input,
                    )?)
                }
            };
        let out_max = inner.output_frames_max() * channels;
        Ok(Self {
            inner: Some(inner),
            channels,
            chunk_in,
            pending: Vec::with_capacity((chunk_in * 4) * channels),
            out_chunk: vec![0.0; out_max],
        })
    }

    /// Feed `input` (interleaved) and append the produced samples to `out`.
    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        let Some(rs) = self.inner.as_mut() else {
            out.extend_from_slice(input);
            return;
        };
        self.pending.extend_from_slice(input);
        let need = self.chunk_in * self.channels;
        let mut consumed = 0;
        while self.pending.len() - consumed >= need {
            let nin = rs.input_frames_next();
            let src = &self.pending[consumed..consumed + nin * self.channels];
            let Ok(inp) = InterleavedSlice::new(src, self.channels, nin) else { break };
            let max_out = rs.output_frames_max();
            let Ok(mut outp) = InterleavedSlice::new_mut(&mut self.out_chunk[..], self.channels, max_out) else { break };
            match rs.process_into_buffer(&inp, &mut outp, None) {
                Ok((_, nout)) => out.extend_from_slice(&self.out_chunk[..nout * self.channels]),
                Err(e) => {
                    tracing::warn!("resampler error: {e}");
                    break;
                }
            }
            consumed += nin * self.channels;
        }
        self.pending.drain(..consumed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passthrough_is_identity() {
        let mut r = StreamResampler::new(48000, 48000, 2).unwrap();
        let mut out = Vec::new();
        r.process(&[1.0, 2.0, 3.0, 4.0], &mut out);
        assert_eq!(out, vec![1.0, 2.0, 3.0, 4.0]);
    }

    #[test]
    fn output_length_matches_ratio() {
        for (inr, ch) in [(44100u32, 1usize), (44100, 2), (16000, 1), (96000, 2)] {
            let mut r = StreamResampler::new(inr, 48000, ch).unwrap();
            let mut out = Vec::new();
            let secs = 2;
            let total = inr as usize * secs;
            let block = 333; // odd block size on purpose
            let mut fed = 0;
            while fed < total {
                let n = block.min(total - fed);
                r.process(&vec![0.1f32; n * ch], &mut out);
                fed += n;
            }
            let frames = out.len() / ch;
            let expect = 48000 * secs;
            assert!(
                (frames as i64 - expect as i64).abs() < 2 * (inr as i64 / 100) + 64,
                "rate {inr}: got {frames}, expected ~{expect}"
            );
        }
    }

    #[test]
    fn sine_survives_upsampling() {
        let mut r = StreamResampler::new(44100, 48000, 1).unwrap();
        let input: Vec<f32> = (0..44100)
            .map(|i| (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / 44100.0).sin() * 0.5)
            .collect();
        let mut out = Vec::new();
        r.process(&input, &mut out);
        let tail = &out[out.len() / 2..];
        let rms = (tail.iter().map(|x| x * x).sum::<f32>() / tail.len() as f32).sqrt();
        assert!((rms - 0.3535).abs() < 0.02, "rms {rms}");
    }
}
