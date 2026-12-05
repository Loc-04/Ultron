//! Microphone capture, clap detection and offline speech recognition.
//!
//! Three jobs live here:
//!
//! 1. **Clap detection** — Ultron's wake word. Two claps within a short
//!    window open / focus the application. The detector runs on the raw RMS
//!    energy envelope, so it works even while the app is hidden in the tray.
//!
//! 2. **Streaming ASR** — a Zipformer transducer from sherpa-onnx, running
//!    fully offline on the CPU, understanding English only.
//!
//! 3. **Audio sink** — playback of the synthesised reply.

use anyhow::{Context, Result};
#[cfg(feature = "desktop")]
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
#[cfg(feature = "desktop")]
use cpal::SampleFormat;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Events produced by the microphone thread.
#[derive(Debug, Clone)]
pub enum AudioEvent {
    /// Two claps were detected within the wake window.
    Clap,
    /// A final speech utterance was recognised.
    Speech(String),
    /// The microphone could not be opened.
    Error(String),
    /// The microphone stream ended.
    Closed,
}

/// Shared state between the UI thread and the audio thread.
#[derive(Default)]
pub struct AudioState {
    /// Set while the app is actively listening for a command.
    pub listening: Arc<AtomicBool>,
    /// Number of claps seen in the current wake window.
    pub clap_count: Arc<Mutex<u32>>,
    /// Instantaneous input level (0..1) for the UI meter.
    pub level: Arc<Mutex<f32>>,
    /// Partial recognition hypothesis.
    pub partial: Arc<Mutex<String>>,
}

impl AudioState {
    /// Create a fresh state bundle.
    pub fn new() -> Self {
        Self::default()
    }
}

/// Energy-based clap detector.
///
/// A clap is a short, loud transient: a burst of energy that rises far above
/// the ambient noise floor and decays quickly. We detect the *rise* relative
/// to a rolling noise floor and then require the burst to be brief.
#[derive(Debug)]
pub struct ClapDetector {
    /// Rolling estimate of the ambient noise floor.
    noise_floor: f32,
    /// Energy of the current burst.
    burst: f32,
    /// Number of samples the burst has lasted, in milliseconds.
    burst_ms: u32,
    /// Timestamp of the last accepted clap, in milliseconds.
    last_clap_ms: Option<u64>,
    /// Minimum gap between two claps.
    window_ms: u64,
    /// Minimum burst length.
    min_ms: u32,
    /// Energy threshold relative to the noise floor.
    threshold: f32,
    /// Milliseconds since the stream started.
    elapsed_ms: u64,
    /// Whether the previous clap is still inside the wake window.
    armed: bool,
    /// Whether the current burst has already been reported as a clap.
    reported: bool,
}

impl ClapDetector {
    /// Create a detector with the given tuning parameters.
    pub fn new(threshold: f32, window_ms: u64, min_ms: u32) -> Self {
        Self {
            noise_floor: 0.01,
            burst: 0.0,
            burst_ms: 0,
            last_clap_ms: None,
            window_ms,
            min_ms,
            threshold,
            elapsed_ms: 0,
            armed: false,
            reported: false,
        }
    }

    /// Feed one frame of mono samples. Returns `true` on the frame where a
    /// clap is accepted.
    pub fn process(&mut self, samples: &[f32], sample_rate: u32) -> bool {
        if samples.is_empty() {
            return false;
        }
        let rms = (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt();
        let frame_ms = (samples.len() as u64 * 1000) / sample_rate.max(1) as u64;
        self.elapsed_ms += frame_ms;

        // Track the noise floor with a slow exponential decay.
        if rms < self.noise_floor {
            self.noise_floor = self.noise_floor * 0.98 + rms * 0.02;
        } else {
            self.noise_floor = self.noise_floor * 0.999 + rms * 0.001;
        }

        // Absolute threshold OR strong relative burst.
        let absolute_hit = rms > self.threshold;
        let relative_hit = rms > self.noise_floor * 6.0 + 0.02 && rms > 0.05;

        if absolute_hit || relative_hit {
            // A new burst starts whenever the previous one has been evaluated.
            if self.burst_ms == 0 {
                self.reported = false;
            }
            self.burst = self.burst.max(rms);
            self.burst_ms += frame_ms as u32;
        } else {
            // The burst ended — evaluate it.
            if self.burst_ms >= self.min_ms && !self.reported {
                if self.armed {
                    // Second clap inside the window → wake up.
                    self.armed = false;
                    self.reported = true;
                    self.burst = 0.0;
                    self.burst_ms = 0;
                    self.last_clap_ms = None;
                    return true;
                } else {
                    // First clap → arm the wake window.
                    self.armed = true;
                    self.reported = true;
                    self.last_clap_ms = Some(self.elapsed_ms);
                }
            }
            self.burst = 0.0;
            self.burst_ms = 0;
        }

        // Expire the armed window.
        if let Some(last) = self.last_clap_ms {
            if self.elapsed_ms.saturating_sub(last) > self.window_ms {
                self.armed = false;
                self.last_clap_ms = None;
            }
        }
        false
    }

    /// Reset the detector state.
    pub fn reset(&mut self) {
        self.burst = 0.0;
        self.burst_ms = 0;
        self.armed = false;
        self.reported = false;
        self.last_clap_ms = None;
    }
}

/// Read the default capture device's configuration.
#[cfg(feature = "desktop")]
pub fn default_input_config() -> Result<(cpal::Device, cpal::SupportedStreamConfig)> {
    let host = cpal::default_host();
    let device = host
        .default_input_device()
        .context("no default input device found")?;
    let config = device.default_input_config()?;
    Ok((device, config))
}

/// Start the microphone.
///
/// The returned stream must be kept alive, otherwise the device is released.
#[cfg(feature = "desktop")]
pub fn start_capture(
    state: Arc<AudioState>,
    detector_config: (f32, u64, u32),
    tx: std::sync::mpsc::Sender<AudioEvent>,
) -> Result<cpal::Stream> {
    let host = cpal::default_host();
    let device = host
        .default_input_device()
        .context("no default input device found")?;
    let supported = device.default_input_config()?;
    let sample_format = supported.sample_format();
    let sample_rate = supported.sample_rate();
    let channels = supported.channels().max(1) as usize;
    let stream_config: cpal::StreamConfig = supported.config();

    let mut detector = ClapDetector::new(
        detector_config.0,
        detector_config.1,
        detector_config.2,
    );

    let level = state.level.clone();
    let clap_count = state.clap_count.clone();

    let err_tx = tx.clone();
    let err_fn = move |err| {
        let _ = err_tx.send(AudioEvent::Error(format!("audio: {err}")));
    };

    let stream = match sample_format {
        SampleFormat::F32 => device.build_input_stream(
            stream_config,
            move |data: &[f32], _: &cpal::InputCallbackInfo| {
                let mono = to_mono_f32(data, channels);
                let rms = (mono.iter().map(|s| s * s).sum::<f32>() / mono.len().max(1) as f32).sqrt();
                if let Ok(mut l) = level.lock() {
                    *l = rms.min(1.0);
                }
                if detector.process(&mono, sample_rate) {
                    if let Ok(mut c) = clap_count.lock() {
                        *c = 2;
                    }
                    let _ = tx.send(AudioEvent::Clap);
                }
            },
            err_fn,
            None,
        )?,
        SampleFormat::I16 => device.build_input_stream(
            stream_config,
            move |data: &[i16], _: &cpal::InputCallbackInfo| {
                let mono = to_mono_i16(data, channels);
                let rms = (mono.iter().map(|s| s * s).sum::<f32>() / mono.len().max(1) as f32).sqrt();
                if let Ok(mut l) = level.lock() {
                    *l = rms.min(1.0);
                }
                if detector.process(&mono, sample_rate) {
                    if let Ok(mut c) = clap_count.lock() {
                        *c = 2;
                    }
                    let _ = tx.send(AudioEvent::Clap);
                }
            },
            err_fn,
            None,
        )?,
        SampleFormat::U16 => device.build_input_stream(
            stream_config,
            move |data: &[u16], _: &cpal::InputCallbackInfo| {
                let mono = to_mono_u16(data, channels);
                let rms = (mono.iter().map(|s| s * s).sum::<f32>() / mono.len().max(1) as f32).sqrt();
                if let Ok(mut l) = level.lock() {
                    *l = rms.min(1.0);
                }
                if detector.process(&mono, sample_rate) {
                    if let Ok(mut c) = clap_count.lock() {
                        *c = 2;
                    }
                    let _ = tx.send(AudioEvent::Clap);
                }
            },
            err_fn,
            None,
        )?,
        other => anyhow::bail!("unsupported sample format: {other:?}"),
    };
    stream.play()?;
    Ok(stream)
}

/// Downmix interleaved f32 samples to mono.
pub fn to_mono_f32(data: &[f32], channels: usize) -> Vec<f32> {
    if channels <= 1 {
        return data.to_vec();
    }
    data.chunks(channels)
        .map(|frame| frame.iter().copied().sum::<f32>() / channels as f32)
        .collect()
}

/// The scale factor that maps a full-scale 16-bit sample onto `[-1, 1]`.
///
/// `32768` (not `32767`) is the divisor: the positive half of the range is
/// one sample wider than the negative half, and dividing by `i16::MAX`
/// would push `+32767` to `1.00003` and clip the result.
pub const I16_SCALE: f32 = 1.0 / 32768.0;

/// Downmix interleaved i16 samples to mono and normalise them to `[-1, 1]`.
///
/// # Why the normalisation happens *after* the downmix
///
/// The channels are averaged first, in the integer domain, and the result is
/// scaled exactly once. Scaling before averaging would multiply every
/// channel by `32767` and then divide by the channel count, which is
/// equivalent — but scaling *after* averaging with the wrong divisor (for
/// example `i16::MAX` multiplied instead of divided) produced samples with a
/// magnitude of roughly `1e9`, which saturated the clap detector and the
/// level meter.
pub fn to_mono_i16(data: &[i16], channels: usize) -> Vec<f32> {
    if channels <= 1 {
        return data.iter().map(|s| *s as f32 * I16_SCALE).collect();
    }
    data.chunks(channels)
        .map(|frame| {
            let sum: f32 = frame.iter().map(|s| *s as f32).sum();
            sum / channels as f32 * I16_SCALE
        })
        .collect()
}

/// Downmix interleaved u16 samples to mono and normalise them to `[-1, 1]`.
///
/// Unsigned 16-bit PCM is centred on `32768`, so the sample is shifted before
/// it is scaled.
pub fn to_mono_u16(data: &[u16], channels: usize) -> Vec<f32> {
    const OFFSET: f32 = 32768.0;
    const SCALE: f32 = 1.0 / 32768.0;
    if channels <= 1 {
        return data
            .iter()
            .map(|s| (*s as f32 - OFFSET) * SCALE)
            .collect();
    }
    data.chunks(channels)
        .map(|frame| {
            let sum: f32 = frame.iter().map(|s| *s as f32).sum();
            (sum / channels as f32 - OFFSET) * SCALE
        })
        .collect()
}

/// The offline speech recogniser (Zipformer transducer).
pub struct Recognizer {
    recognizer: sherpa_onnx::OnlineRecognizer,
    stream: sherpa_onnx::OnlineStream,
    sample_rate: u32,
    pending: VecDeque<f32>,
    last_text: String,
    /// Path to the BPE vocabulary file, kept alive for the recogniser's
    /// lifetime so the model can be (re)loaded if the stream is reset.
    bpe_vocab: std::path::PathBuf,
}

impl Recognizer {
    /// Build a recogniser from the model files.
    ///
    /// `bpe_vocab` points at the `bpe.model` file of a BPE-based Zipformer
    /// (English). When the file is missing the recogniser falls back to a
    /// plain cjkchar-style model instead of failing.
    pub fn new(
        encoder: &std::path::Path,
        decoder: &std::path::Path,
        joiner: &std::path::Path,
        tokens: &std::path::Path,
        bpe_vocab: &std::path::Path,
        num_threads: i32,
    ) -> Result<Self> {
        for (label, path) in [
            ("encoder", encoder),
            ("decoder", decoder),
            ("joiner", joiner),
            ("tokens", tokens),
        ] {
            if !path.exists() {
                anyhow::bail!(
                    "ASR {label} file not found: {} — run `scripts/fetch-models.ps1` to download the models",
                    path.display()
                );
            }
        }

        let mut config = sherpa_onnx::OnlineRecognizerConfig::default();
        config.model_config.transducer.encoder = Some(encoder.to_string_lossy().to_string());
        config.model_config.transducer.decoder = Some(decoder.to_string_lossy().to_string());
        config.model_config.transducer.joiner = Some(joiner.to_string_lossy().to_string());
        config.model_config.tokens = Some(tokens.to_string_lossy().to_string());
        config.model_config.provider = Some("cpu".into());
        config.model_config.num_threads = num_threads;
        config.model_config.debug = false;

        // A BPE-based Zipformer needs the sentencepiece vocabulary; a model
        // without one is a cjkchar model and must not receive these options.
        if bpe_vocab.exists() {
            config.model_config.modeling_unit = Some("bpe".into());
            config.model_config.bpe_vocab = Some(bpe_vocab.to_string_lossy().to_string());
        }

        config.enable_endpoint = true;
        config.decoding_method = Some("greedy_search".into());
        config.rule1_min_trailing_silence = 2.4;
        config.rule2_min_trailing_silence = 2.0;
        config.rule3_min_utterance_length = 20.0;

        let recognizer = sherpa_onnx::OnlineRecognizer::create(&config)
            .context("failed to create the ASR recogniser (are the model files present?)")?;
        let stream = recognizer.create_stream();
        Ok(Self {
            recognizer,
            stream,
            sample_rate: 16000,
            pending: VecDeque::new(),
            last_text: String::new(),
            bpe_vocab: bpe_vocab.to_path_buf(),
        })
    }

    /// The sample rate the model expects.
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// The BPE vocabulary used by the model, if any.
    pub fn bpe_vocab(&self) -> &std::path::Path {
        &self.bpe_vocab
    }

    /// Feed microphone samples and return the current partial hypothesis.
    pub fn accept(&mut self, samples: &[f32]) -> String {
        self.pending.extend(samples.iter().copied());
        let chunk = 3200usize; // 200 ms at 16 kHz
        while self.pending.len() >= chunk {
            let data: Vec<f32> = self.pending.drain(..chunk).collect();
            self.stream.accept_waveform(self.sample_rate as i32, &data);
            while self.recognizer.is_ready(&self.stream) {
                self.recognizer.decode(&self.stream);
                if let Some(result) = self.recognizer.get_result(&self.stream) {
                    if !result.text.is_empty() {
                        self.last_text = result.text.clone();
                    }
                }
            }
        }
        self.last_text.clone()
    }

    /// Finish the current utterance and return the recognised sentence.
    ///
    /// # Why a fresh stream is created
    ///
    /// `input_finished()` marks the stream as closed for input. Resuming the
    /// *same* stream afterwards leaves it in a half-finished state: the
    /// recogniser no longer produces results for the new utterance, so the
    /// second session in a row returns silence (or the text of the previous
    /// session). A new stream — created from the same recogniser, so the
    /// model is not reloaded — is the supported way to start a new session.
    pub fn finalize(&mut self) -> String {
        // Capture sessions need not end on the 200 ms chunk boundary.
        // Feed the remaining samples before signalling the end of input.
        if !self.pending.is_empty() {
            let remaining: Vec<f32> = self.pending.drain(..).collect();
            self.stream.accept_waveform(self.sample_rate as i32, &remaining);
        }
        let tail = vec![0.0f32; (self.sample_rate as usize) / 2];
        self.stream.accept_waveform(self.sample_rate as i32, &tail);
        self.stream.input_finished();
        while self.recognizer.is_ready(&self.stream) {
            self.recognizer.decode(&self.stream);
            if let Some(result) = self.recognizer.get_result(&self.stream) {
                if !result.text.is_empty() {
                    self.last_text = result.text.clone();
                }
            }
        }
        let text = self.last_text.trim().to_string();
        self.last_text.clear();
        self.pending.clear();
        // Start the next session on a fresh stream: the current one has been
        // sealed with `input_finished()` and can no longer take input.
        self.stream = self.recognizer.create_stream();
        text
    }

    /// Discard the current hypothesis.
    pub fn reset(&mut self) {
        self.last_text.clear();
        self.pending.clear();
        self.recognizer.reset(&self.stream);
    }
}

/// A persistent read cursor over the playback buffer.
///
/// # Why this exists
///
/// The output callback is invoked many times over the lifetime of a stream,
/// and each invocation must continue where the previous one stopped. The
/// original implementation indexed the buffer from `0` on every callback,
/// so the device heard the first few milliseconds of the clip over and over
/// again instead of the whole clip — a stutter that also made the playback
/// duration wrong.
///
/// The cursor is deliberately a plain, dependency-free value: it carries no
/// handle to the audio device, so it can be exercised in a unit test without
/// any hardware.
#[derive(Debug, Clone)]
pub struct PlaybackCursor {
    /// Index of the next source sample to read.
    position: usize,
    /// Number of source samples consumed per output frame.
    ///
    /// The buffer is already resampled to the device rate, so one output
    /// frame consumes exactly one source sample per channel.
    step: usize,
    source_len: Option<usize>,
}

impl PlaybackCursor {
    /// Create a cursor that consumes `step` source samples per output frame.
    pub fn new(step: usize) -> Self {
        Self {
            position: 0,
            step: step.max(1),
            source_len: None,
        }
    }

    /// The index of the next source sample.
    pub fn position(&self) -> usize {
        self.position
    }

    /// Whether the end of the buffer has been reached.
    pub fn finished(&self) -> bool {
        self.source_len.is_some_and(|len| self.position >= len)
    }

    /// Read the next `frames` source samples, returning `None` once the
    /// buffer is exhausted.
    ///
    /// The final slice can be shorter than `frames`; the device callback
    /// uses `next_frame_padded` when it needs a fixed-size buffer.
    pub fn next_frame<'a>(&mut self, source: &'a [f32], frames: usize) -> Option<&'a [f32]> {
        self.source_len = Some(source.len());
        if frames == 0 || self.position >= source.len() {
            return None;
        }
        let end = self.position.saturating_add(frames).min(source.len());
        let frame = &source[self.position..end];
        self.position = end;
        Some(frame)
    }

    /// Read the next `frames` source samples, padding with silence when the
    /// buffer runs out.
    ///
    /// This is what the output callback uses: the device keeps asking for
    /// frames at a fixed rate, so the tail of the clip has to be padded
    /// instead of the stream simply stopping.
    pub fn next_frame_padded(&mut self, source: &[f32], frames: usize) -> Vec<f32> {
        self.source_len = Some(source.len());
        let mut out = Vec::with_capacity(frames);
        if source.is_empty() {
            out.resize(frames, 0.0);
            return out;
        }
        for _ in 0..frames {
            let v = source.get(self.position).copied().unwrap_or(0.0);
            out.push(v);
            self.position += 1;
        }
        out
    }

    /// Rewind the cursor to the beginning of the buffer.
    pub fn reset(&mut self) {
        self.position = 0;
        self.source_len = None;
    }
}

/// Play a mono float buffer through the default output device.
#[cfg(feature = "desktop")]
pub fn play_samples(samples: &[f32], sample_rate: u32) -> Result<()> {
    if samples.is_empty() {
        return Ok(());
    }
    let host = cpal::default_host();
    let device = host.default_output_device().context("no output device")?;
    let supported = device.default_output_config()?;
    let out_rate = supported.sample_rate();
    let channels = supported.channels().max(1) as usize;
    let stream_config: cpal::StreamConfig = supported.config();

    // Linear resample to the device rate.
    let resampled = std::sync::Arc::new(resample(samples, sample_rate, out_rate));
    let resampled_f32 = resampled.clone();
    let resampled_i16 = resampled.clone();
    let resampled_u16 = resampled.clone();

    // One cursor is shared by every callback invocation, so the playback
    // position survives across callbacks. It is behind a mutex because the
    // callback runs on the audio thread while the stream is set up here.
    let cursor = std::sync::Arc::new(std::sync::Mutex::new(PlaybackCursor::new(1)));
    let cursor_f32 = cursor.clone();
    let cursor_i16 = cursor.clone();
    let cursor_u16 = cursor.clone();

    let stream = match supported.sample_format() {
        SampleFormat::F32 => device.build_output_stream(
            stream_config,
            move |data: &mut [f32], _: &cpal::OutputCallbackInfo| {
                let resampled = resampled_f32.clone();
                let Ok(mut cursor) = cursor_f32.lock() else {
                    return;
                };
                let frames = data.len() / channels.max(1);
                let chunk = cursor.next_frame_padded(&resampled, frames);
                for (i, slot) in data.iter_mut().enumerate() {
                    let src = i / channels.max(1);
                    *slot = chunk.get(src).copied().unwrap_or(0.0);
                }
            },
            |err| eprintln!("output error: {err}"),
            None,
        )?,
        SampleFormat::I16 => device.build_output_stream(
            stream_config,
            move |data: &mut [i16], _: &cpal::OutputCallbackInfo| {
                let resampled = resampled_i16.clone();
                let Ok(mut cursor) = cursor_i16.lock() else {
                    return;
                };
                let frames = data.len() / channels.max(1);
                let chunk = cursor.next_frame_padded(&resampled, frames);
                for (i, slot) in data.iter_mut().enumerate() {
                    let src = i / channels.max(1);
                    let v = chunk.get(src).copied().unwrap_or(0.0);
                    *slot = (v * i16::MAX as f32) as i16;
                }
            },
            |err| eprintln!("output error: {err}"),
            None,
        )?,
        SampleFormat::U16 => device.build_output_stream(
            stream_config,
            move |data: &mut [u16], _: &cpal::OutputCallbackInfo| {
                let resampled = resampled_u16.clone();
                let Ok(mut cursor) = cursor_u16.lock() else {
                    return;
                };
                let frames = data.len() / channels.max(1);
                let chunk = cursor.next_frame_padded(&resampled, frames);
                for (i, slot) in data.iter_mut().enumerate() {
                    let src = i / channels.max(1);
                    let v = chunk.get(src).copied().unwrap_or(0.0);
                    *slot = ((v * 0.5 + 0.5) * u16::MAX as f32) as u16;
                }
            },
            |err| eprintln!("output error: {err}"),
            None,
        )?,
        other => anyhow::bail!("unsupported output format: {other:?}"),
    };
    stream.play()?;
    // Playback happens on the audio thread; give it time to finish.
    let duration = resampled.len() as f64 / out_rate as f64;
    std::thread::sleep(std::time::Duration::from_secs_f64(duration + 0.15));
    Ok(())
}

/// Linear resampling helper.
pub fn resample(input: &[f32], from_rate: u32, to_rate: u32) -> Vec<f32> {
    if input.is_empty() || from_rate == to_rate || from_rate == 0 {
        return input.to_vec();
    }
    let ratio = from_rate as f64 / to_rate as f64;
    let out_len = (input.len() as f64 / ratio) as usize;
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let pos = i as f64 * ratio;
        let idx = pos as usize;
        let frac = (pos - idx as f64) as f32;
        let a = input.get(idx).copied().unwrap_or(0.0);
        let b = input.get(idx + 1).copied().unwrap_or(a);
        out.push(a + (b - a) * frac);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // --- i16 / u16 normalisation ------------------------------------------

    #[test]
    fn i16_samples_are_normalised_into_the_unit_range() {
        let mono = to_mono_i16(&[0, 32767, -32768, 16384], 1);
        assert_eq!(mono.len(), 4);
        assert!(mono[0].abs() < 1e-6, "silence must stay silence");
        assert!(
            mono[1] > 0.999 && mono[1] <= 1.0,
            "full scale positive must be ~1.0, got {}",
            mono[1]
        );
        assert!(
            (mono[2] + 1.0).abs() < 1e-6,
            "full scale negative must be -1.0, got {}",
            mono[2]
        );
        assert!((mono[3] - 0.5).abs() < 1e-6, "half scale must be 0.5");
    }

    #[test]
    fn i16_normalisation_never_leaves_the_unit_range() {
        // This is the regression test for the original bug: the samples were
        // multiplied by `i16::MAX` instead of divided by 32768, which put
        // the values at roughly 1e9 and saturated the clap detector.
        let data: Vec<i16> = (0..512)
            .map(|i| if i % 2 == 0 { i16::MAX } else { i16::MIN })
            .collect();
        for channels in [1usize, 2, 4] {
            let mono = to_mono_i16(&data, channels);
            assert!(!mono.is_empty());
            for sample in mono {
                assert!(
                    sample >= -1.0 && sample <= 1.0,
                    "sample {sample} escaped [-1, 1] with {channels} channel(s)"
                );
            }
        }
    }

    #[test]
    fn i16_downmix_averages_the_channels() {
        // Stereo: left 10000, right 30000 -> average 20000 -> 20000/32768.
        let mono = to_mono_i16(&[10000, 30000], 2);
        assert_eq!(mono.len(), 1);
        let expected = 20000.0 / 32768.0;
        assert!(
            (mono[0] - expected).abs() < 1e-6,
            "expected {expected}, got {}",
            mono[0]
        );
    }

    #[test]
    fn u16_samples_are_normalised_around_the_midpoint() {
        let mono = to_mono_u16(&[32768, 65535, 0, 49152], 1);
        assert!(mono[0].abs() < 1e-6, "the midpoint must be silence");
        assert!(mono[1] > 0.999, "full scale must be ~1.0, got {}", mono[1]);
        assert!((mono[2] + 1.0).abs() < 1e-6, "zero must be -1.0");
        assert!((mono[3] - 0.5).abs() < 1e-6, "half scale must be 0.5");
    }

    #[test]
    fn u16_normalisation_never_leaves_the_unit_range() {
        let data: Vec<u16> = (0..256).map(|i| if i % 2 == 0 { u16::MAX } else { 0 }).collect();
        for channels in [1usize, 2] {
            for sample in to_mono_u16(&data, channels) {
                assert!(
                    sample >= -1.0 && sample <= 1.0,
                    "sample {sample} escaped [-1, 1] with {channels} channel(s)"
                );
            }
        }
    }

    #[test]
    fn u16_downmix_averages_the_channels() {
        let mono = to_mono_u16(&[16384, 49152], 2);
        let expected = (32768.0 - 32768.0) / 32768.0;
        assert!((mono[0] - expected).abs() < 1e-6, "got {}", mono[0]);
    }

    #[test]
    fn the_i16_and_u16_scales_agree_on_the_same_signal() {
        // A positive full-scale sample must land on the same value in both
        // representations.
        let from_i16 = to_mono_i16(&[32767], 1)[0];
        let from_u16 = to_mono_u16(&[65535], 1)[0];
        assert!(
            (from_i16 - from_u16).abs() < 1e-6,
            "{from_i16} vs {from_u16}"
        );
    }

    // --- playback cursor ---------------------------------------------------

    #[test]
    fn the_playback_cursor_advances_across_callbacks() {
        // The regression test for the "stutter" bug: every callback used to
        // read the buffer from index 0, so the device heard the same few
        // milliseconds again and again.
        let source: Vec<f32> = (0..10).map(|i| i as f32).collect();
        let mut cursor = PlaybackCursor::new(1);

        let first = cursor.next_frame(&source, 4).unwrap();
        assert_eq!(first, &[0.0, 1.0, 2.0, 3.0]);
        assert_eq!(cursor.position(), 4);
        assert!(!cursor.finished());

        let second = cursor.next_frame(&source, 4).unwrap();
        assert_eq!(second, &[4.0, 5.0, 6.0, 7.0]);
        assert_eq!(cursor.position(), 8);

        let third = cursor.next_frame(&source, 4).unwrap();
        assert_eq!(third, &[8.0, 9.0]);
        assert_eq!(cursor.position(), 10);
    }

    #[test]
    fn the_playback_cursor_stops_at_the_end_of_the_buffer() {
        let source = vec![1.0, 2.0];
        let mut cursor = PlaybackCursor::new(1);
        assert!(cursor.next_frame(&source, 2).is_some());
        assert!(cursor.next_frame(&source, 2).is_none());
        assert!(cursor.finished());
    }

    #[test]
    fn the_playback_cursor_pads_the_tail_with_silence() {
        let source = vec![1.0, 2.0, 3.0];
        let mut cursor = PlaybackCursor::new(1);
        let frame = cursor.next_frame_padded(&source, 5);
        assert_eq!(frame, vec![1.0, 2.0, 3.0, 0.0, 0.0]);
        // A second call keeps producing silence and stays past the end.
        let frame = cursor.next_frame_padded(&source, 2);
        assert_eq!(frame, vec![0.0, 0.0]);
    }

    #[test]
    fn the_playback_cursor_can_be_rewound() {
        let source = vec![1.0, 2.0, 3.0];
        let mut cursor = PlaybackCursor::new(1);
        cursor.next_frame(&source, 3).unwrap();
        assert_eq!(cursor.position(), 3);
        cursor.reset();
        assert_eq!(cursor.position(), 0);
        assert!(!cursor.finished());
        assert_eq!(cursor.next_frame(&source, 3).unwrap(), &[1.0, 2.0, 3.0]);
    }

    #[test]
    fn the_playback_cursor_never_gets_stuck_on_an_empty_buffer() {
        let mut cursor = PlaybackCursor::new(1);
        assert!(cursor.next_frame(&[], 4).is_none());
        assert_eq!(cursor.next_frame_padded(&[], 4), vec![0.0, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn the_playback_cursor_step_is_at_least_one() {
        let mut cursor = PlaybackCursor::new(0);
        let source = vec![1.0, 2.0];
        // A zero step must not make the cursor loop forever on one sample.
        assert_eq!(cursor.next_frame(&source, 2).unwrap(), &[1.0, 2.0]);
    }

    // --- clap detector -----------------------------------------------------

    #[test]
    fn a_normalised_clap_raises_the_detector() {
        // Two loud transients separated by silence inside the wake window.
        // The detector evaluates a burst when it *ends*, so the pattern is
        // silence -> burst -> silence (first clap, arms the window) ->
        // burst -> silence (second clap, wakes up).
        let mut detector = ClapDetector::new(0.2, 2000, 10);
        let rate = 16_000;
        let frame = 160; // 10 ms

        let loud = vec![0.9f32; frame];
        let quiet = vec![0.0f32; frame];

        assert!(!detector.process(&quiet, rate), "silence is not a clap");
        assert!(!detector.process(&loud, rate), "the burst is still open");
        assert!(
            !detector.process(&quiet, rate),
            "the first clap only arms the window"
        );
        assert!(!detector.process(&loud, rate), "the burst is still open");
        assert!(
            detector.process(&quiet, rate),
            "the second clap inside the window must wake up"
        );
    }

    #[test]
    fn a_single_clap_does_not_wake_the_detector() {
        let mut detector = ClapDetector::new(0.2, 2000, 10);
        let rate = 16_000;
        let loud = vec![0.9f32; 160];
        let quiet = vec![0.0f32; 160];
        detector.process(&quiet, rate);
        detector.process(&loud, rate);
        assert!(
            !detector.process(&quiet, rate),
            "one clap may not trigger the wake word"
        );
        // The window expires, so a later clap is only the first one again.
        for _ in 0..300 {
            detector.process(&quiet, rate);
        }
        detector.process(&loud, rate);
        assert!(
            !detector.process(&quiet, rate),
            "the window must have expired"
        );
    }

    #[test]
    fn an_unnormalised_signal_does_not_change_the_arithmetic() {
        // A sanity check on the scale the detector works in: the RMS of a
        // full-scale normalised signal must be ~1.0 and never ~1e9.
        let mono = to_mono_i16(&[i16::MAX; 256], 1);
        let rms = (mono.iter().map(|s| s * s).sum::<f32>() / mono.len() as f32).sqrt();
        assert!(rms <= 1.0, "the RMS must stay bounded, got {rms}");
        assert!(rms > 0.99, "a full-scale signal must be loud, got {rms}");
    }

    // --- resampling --------------------------------------------------------

    #[test]
    fn resampling_to_the_same_rate_is_a_copy() {
        let input = vec![0.1, 0.2, 0.3];
        assert_eq!(resample(&input, 16000, 16000), input);
    }

    #[test]
    fn resampling_halves_the_length() {
        let input: Vec<f32> = (0..100).map(|i| i as f32).collect();
        let out = resample(&input, 16000, 8000);
        assert_eq!(out.len(), 50);
    }
}


