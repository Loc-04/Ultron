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
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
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
                let mono: Vec<f32> = to_mono_f64(data, channels)
                    .iter()
                    .map(|s| *s as f32 * i16::MAX as f32)
                    .collect();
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
                let mono: Vec<f32> = to_mono_f64_u16(data, channels)
                    .iter()
                    .map(|s| ((*s - 32768.0) / 32768.0) as f32)
                    .collect();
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

/// Downmix interleaved i16 samples to mono (kept in i16 domain).
pub fn to_mono_f64(data: &[i16], channels: usize) -> Vec<f64> {
    if channels <= 1 {
        return data.iter().map(|s| *s as f64).collect();
    }
    data.chunks(channels)
        .map(|frame| frame.iter().map(|s| *s as f64).sum::<f64>() / channels as f64)
        .collect()
}

/// Downmix interleaved u16 samples to mono (kept in u16 domain).
pub fn to_mono_f64_u16(data: &[u16], channels: usize) -> Vec<f64> {
    if channels <= 1 {
        return data.iter().map(|s| *s as f64).collect();
    }
    data.chunks(channels)
        .map(|frame| frame.iter().map(|s| *s as f64).sum::<f64>() / channels as f64)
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
        self.recognizer.reset(&self.stream);
        self.pending.clear();
        text
    }

    /// Discard the current hypothesis.
    pub fn reset(&mut self) {
        self.last_text.clear();
        self.pending.clear();
        self.recognizer.reset(&self.stream);
    }
}

/// Play a mono float buffer through the default output device.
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

    let stream = match supported.sample_format() {
        SampleFormat::F32 => device.build_output_stream(
            stream_config,
            move |data: &mut [f32], _: &cpal::OutputCallbackInfo| {
                let resampled = resampled_f32.clone();
                for (i, slot) in data.iter_mut().enumerate() {
                    let src = i / channels;
                    *slot = resampled.get(src).copied().unwrap_or(0.0);
                }
            },
            |err| eprintln!("output error: {err}"),
            None,
        )?,
        SampleFormat::I16 => device.build_output_stream(
            stream_config,
            move |data: &mut [i16], _: &cpal::OutputCallbackInfo| {
                let resampled = resampled_i16.clone();
                for (i, slot) in data.iter_mut().enumerate() {
                    let src = i / channels;
                    let v = resampled.get(src).copied().unwrap_or(0.0);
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
                for (i, slot) in data.iter_mut().enumerate() {
                    let src = i / channels;
                    let v = resampled.get(src).copied().unwrap_or(0.0);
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


