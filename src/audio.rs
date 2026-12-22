//! Microphone capture (cpal) on its own thread, plus the pure
//! sample-conversion/resampling helpers (unit-tested without audio
//! hardware).
//!
//! The capture callback does the minimum possible work: downmix to
//! mono, resample to 16 kHz, hand a `Vec<i16>` to the pipeline over a
//! bounded channel (dropping frames if the pipeline falls behind —
//! stale audio is worse than a gap). Recognition and execution happen
//! elsewhere, so audio can never be blocked by them.
//!
//! When the gate is closed (push-to-talk idle) the pipeline tells this
//! thread to *pause the cpal stream*, so idle CPU is effectively zero
//! and no samples are produced at all.
//!
//! Without the `audio-cpal` feature this module provides the resampler
//! and a no-op capture thread; live mode then refuses to start (see
//! main.rs) but text modes still work.

use crate::pipeline::{AudioCmd, PipelineMsg};
use std::sync::mpsc::{Receiver, SyncSender};

pub const TARGET_SAMPLE_RATE: u32 = 16_000;

/// Stateful linear-interpolation resampler (f32 mono in → i16 mono out).
/// Keeps fractional position across chunks so concatenated outputs
/// equal one big resample.
#[derive(Debug)]
pub struct Resampler {
    ratio: f64, // source samples per output sample
    buf: Vec<f32>,
    base: u64,     // absolute input index of buf[0]
    next_pos: f64, // absolute input position of next output sample
}

impl Resampler {
    pub fn new(src_rate: u32, dst_rate: u32) -> Self {
        let ratio = if dst_rate == 0 {
            1.0
        } else {
            src_rate as f64 / dst_rate as f64
        };
        Resampler {
            ratio,
            buf: Vec::new(),
            base: 0,
            next_pos: 0.0,
        }
    }

    fn last_index(&self) -> i64 {
        self.base as i64 + self.buf.len() as i64 - 1
    }

    fn sample_at(&self, abs_index: i64) -> f32 {
        let rel = (abs_index - self.base as i64).clamp(0, self.buf.len() as i64 - 1);
        self.buf[rel as usize]
    }

    /// Feed input samples; returns resampled output (may be empty).
    pub fn push(&mut self, input: &[f32]) -> Vec<i16> {
        self.buf.extend_from_slice(input);
        let mut out = Vec::new();
        // Emit while both interpolation neighbours are available.
        while (self.next_pos.floor() as i64) < self.last_index() {
            let i = self.next_pos.floor() as i64;
            let frac = (self.next_pos - i as f64) as f32;
            let a = self.sample_at(i);
            let b = self.sample_at(i + 1);
            out.push(f32_to_i16(a + (b - a) * frac));
            self.next_pos += self.ratio;
        }
        // Drop consumed prefix to bound memory.
        let drop_to = self.next_pos.floor() as i64 - self.base as i64;
        if drop_to > 8192 {
            let drop_to = drop_to as usize;
            self.buf.drain(..drop_to);
            self.base += drop_to as u64;
        }
        out
    }

    /// Emit any trailing samples using the last available sample held.
    pub fn flush(&mut self) -> Vec<i16> {
        let mut out = Vec::new();
        while (self.next_pos.floor() as i64) <= self.last_index() {
            let i = self.next_pos.floor() as i64;
            let frac = (self.next_pos - i as f64) as f32;
            let a = self.sample_at(i);
            let b = self.sample_at(i + 1);
            out.push(f32_to_i16(a + (b - a) * frac));
            self.next_pos += self.ratio;
        }
        out
    }
}

pub fn f32_to_i16(v: f32) -> i16 {
    let clamped = if v.is_nan() { 0.0 } else { v.clamp(-1.0, 1.0) };
    (clamped * 32767.0).round() as i16
}

pub fn i16_to_f32(v: i16) -> f32 {
    v as f32 / 32768.0
}

pub fn u16_to_f32(v: u16) -> f32 {
    (v as i32 - 32768) as f32 / 32768.0
}

/// Average interleaved channels down to mono.
pub fn downmix<T: Copy>(samples: &[T], channels: usize, to_f32: impl Fn(T) -> f32) -> Vec<f32> {
    if channels == 0 {
        return Vec::new();
    }
    let frames = samples.len() / channels;
    let mut out = Vec::with_capacity(frames);
    for f in 0..frames {
        let mut sum = 0.0f32;
        for c in 0..channels {
            sum += to_f32(samples[f * channels + c]);
        }
        out.push(sum / channels as f32);
    }
    out
}

// ---------------------------------------------------------------------
// Capture thread (cpal when the feature is on; no-op otherwise)
// ---------------------------------------------------------------------

#[cfg(feature = "audio-cpal")]
pub fn spawn_audio_thread(
    pipeline_tx: SyncSender<PipelineMsg>,
    cmd_rx: Receiver<AudioCmd>,
) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("audio-capture".to_string())
        .spawn(move || {
            if let Err(e) = run_capture(pipeline_tx, &cmd_rx) {
                eprintln!("[voice-control] audio capture stopped: {e}");
            }
        })
        .expect("spawn audio thread")
}

#[cfg(feature = "audio-cpal")]
fn run_capture(
    pipeline_tx: SyncSender<PipelineMsg>,
    cmd_rx: &Receiver<AudioCmd>,
) -> Result<(), String> {
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

    trait ToF32: Copy {
        fn to_f32(self) -> f32;
    }
    impl ToF32 for f32 {
        fn to_f32(self) -> f32 {
            self
        }
    }
    impl ToF32 for i16 {
        fn to_f32(self) -> f32 {
            i16_to_f32(self)
        }
    }
    impl ToF32 for u16 {
        fn to_f32(self) -> f32 {
            u16_to_f32(self)
        }
    }

    fn make_stream<T>(
        device: &cpal::Device,
        config: &cpal::StreamConfig,
        tx: SyncSender<PipelineMsg>,
        channels: usize,
        src_rate: u32,
    ) -> Result<cpal::Stream, String>
    where
        T: cpal::SizedSample + ToF32 + Send + 'static,
    {
        let mut resampler = Resampler::new(src_rate, TARGET_SAMPLE_RATE);
        device
            .build_input_stream(
                config,
                move |data: &[T], _| {
                    let mono = downmix(data, channels.max(1), |s| s.to_f32());
                    let samples = resampler.push(&mono);
                    if !samples.is_empty() {
                        // Bounded channel: drop rather than block audio.
                        let _ = tx.try_send(PipelineMsg::Audio(samples));
                    }
                },
                |err| eprintln!("[voice-control] audio stream error: {err}"),
                None,
            )
            .map_err(|e| format!("could not build input stream: {e}"))
    }

    let host = cpal::default_host();
    let device = host
        .default_input_device()
        .ok_or_else(|| "no default input device (microphone) found".to_string())?;
    let supported = device
        .default_input_config()
        .map_err(|e| format!("no default input config: {e}"))?;
    let config: cpal::StreamConfig = supported.config();
    let channels = config.channels as usize;
    let src_rate = config.sample_rate.0;
    eprintln!(
        "[voice-control] microphone: {} Hz, {} channel(s), format {:?}",
        src_rate,
        channels,
        supported.sample_format()
    );

    let tx = pipeline_tx;
    let stream = match supported.sample_format() {
        cpal::SampleFormat::F32 => make_stream::<f32>(&device, &config, tx, channels, src_rate)?,
        cpal::SampleFormat::I16 => make_stream::<i16>(&device, &config, tx, channels, src_rate)?,
        cpal::SampleFormat::U16 => make_stream::<u16>(&device, &config, tx, channels, src_rate)?,
        other => return Err(format!("unsupported sample format {other:?}")),
    };

    // Start paused; the pipeline sends Play when the gate opens.
    let _ = stream.pause();
    for cmd in cmd_rx.iter() {
        match cmd {
            AudioCmd::Play => {
                let _ = stream.play();
            }
            AudioCmd::Pause => {
                let _ = stream.pause();
            }
            AudioCmd::Shutdown => break,
        }
    }
    Ok(())
}

#[cfg(not(feature = "audio-cpal"))]
pub fn spawn_audio_thread(
    _pipeline_tx: SyncSender<PipelineMsg>,
    cmd_rx: Receiver<AudioCmd>,
) -> std::thread::JoinHandle<()> {
    // Drain commands until Shutdown so the pipeline never blocks.
    std::thread::Builder::new()
        .name("audio-capture-stub".to_string())
        .spawn(move || {
            for cmd in cmd_rx.iter() {
                if matches!(cmd, AudioCmd::Shutdown) {
                    break;
                }
            }
        })
        .expect("spawn audio stub thread")
}

/// Whether this binary was compiled with real microphone capture.
pub fn audio_compiled_in() -> bool {
    cfg!(feature = "audio-cpal")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resampler_identity_at_same_rate() {
        let mut r = Resampler::new(16_000, 16_000);
        let input: Vec<f32> = (0..16).map(|i| i as f32 / 16.0).collect();
        let mut out = r.push(&input);
        out.extend(r.flush());
        assert_eq!(out.len(), 16);
        assert_eq!(out[0], 0);
        assert_eq!(out[8], f32_to_i16(0.5));
    }

    #[test]
    fn resampler_downsamples_48k_to_16k() {
        let mut r = Resampler::new(48_000, 16_000);
        let input: Vec<f32> = (0..480).map(|i| (i as f32) / 480.0).collect();
        let mut out = r.push(&input);
        out.extend(r.flush());
        // ~160 samples expected (480/3), allow boundary effects.
        assert!(out.len() >= 158 && out.len() <= 161, "len={}", out.len());
        assert_eq!(out[0], 0);
        assert!(out[100] > out[10]);
    }

    #[test]
    fn resampler_chunked_equals_single() {
        let input: Vec<f32> = (0..480)
            .map(|i| ((i * 7) % 13) as f32 / 13.0 - 0.5)
            .collect();
        let mut a = Resampler::new(48_000, 16_000);
        let mut out_a = a.push(&input);
        out_a.extend(a.flush());
        let mut b = Resampler::new(48_000, 16_000);
        let mut out_b = Vec::new();
        for chunk in input.chunks(37) {
            out_b.extend(b.push(chunk));
        }
        out_b.extend(b.flush());
        assert_eq!(out_a, out_b);
    }

    #[test]
    fn conversions_and_downmix() {
        assert_eq!(f32_to_i16(0.0), 0);
        assert_eq!(f32_to_i16(1.0), 32767);
        assert_eq!(f32_to_i16(-1.0), -32767);
        assert_eq!(f32_to_i16(2.0), 32767);
        assert_eq!(f32_to_i16(f32::NAN), 0);
        assert_eq!(u16_to_f32(32768), 0.0);
        assert_eq!(i16_to_f32(0), 0.0);
        let stereo = [1.0f32, -1.0, 0.5, 0.5];
        assert_eq!(downmix(&stereo, 2, |s| s), vec![0.0, 0.5]);
        assert!(downmix(&stereo, 0, |s| s).is_empty());
    }
}
