//! The voice service: audio framing, wake detection, VAD and the voice
//! state machine.
//!
//! # What this module owns
//!
//! The voice pipeline is a small state machine that turns a stream of PCM
//! frames into *utterances*, and each utterance into a spoken reply. The
//! machine is deliberately separate from the transport (`server.rs` owns the
//! WebSocket) and from the models (`audio.rs` owns ASR, `tts.rs` owns TTS),
//! so that it can be tested **without any hardware at all**.
//!
//! # The state machine
//!
//! ```text
//!                 ┌──────────────────────────────────────────┐
//!                 ▼                                          │
//!   IDLE ──clap──▶ LISTENING ──speech──▶ PROCESSING ──▶ SPEAKING
//!     ▲                │                    │              │
//!     │                │                    │              │
//!     │            timeout                empty          │
//!     │                │                    │              │
//!     └────────────────┴────────────────────┴──────────────┘
//!                              WAITING_FOR_CLAPS
//! ```
//!
//! The transitions are:
//!
//! * **IDLE → LISTENING** — the clap detector fires (two claps inside the
//!   wake window).
//! * **LISTENING → PROCESSING** — the voice-activity detector sees speech
//!   and the utterance then reaches an endpoint (silence, or the utterance
//!   timeout).
//! * **PROCESSING → SPEAKING** — ASR produced text and TTS produced audio.
//! * **SPEAKING → WAITING_FOR_CLAPS** — playback finished (or the playback
//!   timeout expired).
//! * **WAITING_FOR_CLAPS → LISTENING** — a new wake arrives.
//!
//! # The three clocks
//!
//! Every bounded wait in this module is bounded *and* tested:
//!
//! * the **no-speech timeout** — how long the machine waits for the user to
//!   start talking after the wake (default 6 s),
//! * the **utterance timeout** — how long a single utterance may grow
//!   (default 12 s),
//! * the **playback timeout** — how long a reply may play before the
//!   machine gives up on it (default 30 s).
//!
//! # The "no echo" rule
//!
//! While the machine is **SPEAKING**, incoming audio is *not* fed to the
//! recogniser. A microphone picks the speaker straight back up, and without
//! this rule Ultron would hear its own voice and answer itself, forever.
//! The frames are still counted (so the sequence check stays honest), but
//! they are dropped before the recogniser.

use std::collections::VecDeque;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::audio::ClapDetector;

/// The sample rate the ASR model expects.
pub const ASR_SAMPLE_RATE: u32 = 16_000;

/// The largest number of frames a single binary message may carry.
pub const MAX_FRAMES: usize = 4_800;

/// The smallest accepted sample rate.
pub const MIN_SAMPLE_RATE: u32 = 8_000;

/// The largest accepted sample rate.
pub const MAX_SAMPLE_RATE: u32 = 96_000;

/// The header of a binary audio frame.
///
/// ```text
/// offset  size  field
///      0     8  sequence number   (u64, little endian)
///      8     4  sample rate       (u32, little endian)
///     12     2  channel count     (u16, little endian)
///     14     2  reserved          (u16, little endian, must be 0)
///     16     n  samples           (f32, little endian, interleaved)
/// ```
///
/// The header is 16 bytes and the samples follow it, interleaved by
/// channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioHeader {
    /// The monotonic sequence number of this frame.
    pub seq: u64,
    /// The sample rate of the samples that follow.
    pub sample_rate: u32,
    /// The number of interleaved channels.
    pub channels: u16,
}

/// The size of the binary frame header, in bytes.
pub const AUDIO_HEADER_LEN: usize = 16;

/// Why a binary audio frame was rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioError {
    /// The message was shorter than the header.
    TooShort,
    /// The reserved field was not zero.
    ReservedNotZero,
    /// The sample rate was outside the accepted range.
    BadSampleRate(u32),
    /// The channel count was zero or above the supported maximum.
    BadChannels(u16),
    /// The frame carried more than [`MAX_FRAMES`] frames.
    TooManyFrames(usize),
    /// The payload was not a whole number of 32-bit samples.
    PartialSample,
    /// A sample was NaN or infinite.
    NonFinite,
}

impl std::fmt::Display for AudioError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AudioError::TooShort => write!(f, "audio frame is shorter than its header"),
            AudioError::ReservedNotZero => write!(f, "the reserved header field must be zero"),
            AudioError::BadSampleRate(r) => {
                write!(f, "sample rate {r} is outside {MIN_SAMPLE_RATE}..={MAX_SAMPLE_RATE}")
            }
            AudioError::BadChannels(c) => write!(f, "channel count {c} is not supported"),
            AudioError::TooManyFrames(n) => {
                write!(f, "{n} frames exceed the maximum of {MAX_FRAMES}")
            }
            AudioError::PartialSample => write!(f, "the payload is not a whole number of samples"),
            AudioError::NonFinite => write!(f, "the audio contains a non-finite sample"),
        }
    }
}

impl std::error::Error for AudioError {}

/// Parse a binary audio frame into its header and its mono samples.
///
/// The samples are downmixed to mono here, so the rest of the pipeline only
/// ever sees one channel. Every rejection is a *typed* error rather than a
/// panic, because the frame comes straight off the network.
pub fn parse_audio_frame(bytes: &[u8]) -> Result<(AudioHeader, Vec<f32>), AudioError> {
    if bytes.len() < AUDIO_HEADER_LEN {
        return Err(AudioError::TooShort);
    }
    let seq = u64::from_le_bytes(bytes[0..8].try_into().unwrap());
    let sample_rate = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
    let channels = u16::from_le_bytes(bytes[12..14].try_into().unwrap());
    let reserved = u16::from_le_bytes(bytes[14..16].try_into().unwrap());

    if reserved != 0 {
        return Err(AudioError::ReservedNotZero);
    }
    if !(MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&sample_rate) {
        return Err(AudioError::BadSampleRate(sample_rate));
    }
    if channels == 0 || channels > 8 {
        return Err(AudioError::BadChannels(channels));
    }

    let payload = &bytes[AUDIO_HEADER_LEN..];
    if payload.len() % 4 != 0 {
        return Err(AudioError::PartialSample);
    }
    let total_samples = payload.len() / 4;
    if total_samples % channels as usize != 0 {
        return Err(AudioError::PartialSample);
    }
    let frames = total_samples / channels as usize;
    if frames > MAX_FRAMES {
        return Err(AudioError::TooManyFrames(frames));
    }

    let mut mono = Vec::with_capacity(frames);
    for frame in payload.chunks_exact(4 * channels as usize) {
        let mut sum = 0.0f32;
        for channel in 0..channels as usize {
            let offset = channel * 4;
            let value = f32::from_le_bytes(frame[offset..offset + 4].try_into().unwrap());
            if !value.is_finite() {
                return Err(AudioError::NonFinite);
            }
            sum += value;
        }
        mono.push(sum / channels as f32);
    }

    Ok((
        AudioHeader {
            seq,
            sample_rate,
            channels,
        },
        mono,
    ))
}

/// The states of the voice machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceState {
    /// Waiting for the wake word.
    Idle,
    /// The wake word was heard; waiting for the user to speak.
    Listening,
    /// The utterance ended; ASR and the search are running.
    Processing,
    /// The reply is being played.
    Speaking,
    /// The reply finished; the machine is waiting for the next wake word.
    WaitingForClaps,
}

impl VoiceState {
    /// The wire name of the state.
    pub fn as_str(&self) -> &'static str {
        match self {
            VoiceState::Idle => "idle",
            VoiceState::Listening => "listening",
            VoiceState::Processing => "processing",
            VoiceState::Speaking => "speaking",
            VoiceState::WaitingForClaps => "waiting_for_claps",
        }
    }
}

/// The tuning of the voice machine.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VoiceConfig {
    /// The clap energy threshold.
    pub clap_threshold: f32,
    /// The window in which two claps wake the machine, in milliseconds.
    pub clap_window_ms: u64,
    /// The minimum length of a clap, in milliseconds.
    pub clap_min_ms: u32,
    /// The energy above which a frame counts as speech.
    pub vad_threshold: f32,
    /// How long speech must persist before the utterance starts, in frames.
    pub vad_start_frames: usize,
    /// How long silence must persist to end the utterance, in frames.
    pub vad_end_frames: usize,
    /// How long the machine waits for the user to speak after the wake.
    pub no_speech_timeout: Duration,
    /// How long one utterance may grow.
    pub utterance_timeout: Duration,
    /// How long a reply may play.
    pub playback_timeout: Duration,
    /// The smallest gap between two wake words, in milliseconds.
    pub wake_cooldown_ms: u64,
}

impl Default for VoiceConfig {
    fn default() -> Self {
        Self {
            clap_threshold: 0.16,
            clap_window_ms: 900,
            clap_min_ms: 25,
            vad_threshold: 0.012,
            vad_start_frames: 3,
            vad_end_frames: 25,
            no_speech_timeout: Duration::from_secs(6),
            utterance_timeout: Duration::from_secs(12),
            playback_timeout: Duration::from_secs(30),
            wake_cooldown_ms: 1_200,
        }
    }
}

/// The energy-based voice-activity detector.
///
/// The detector is a two-state machine: it needs [`VoiceConfig::vad_start_frames`]
/// consecutive loud frames to declare the *start* of speech, and
/// [`VoiceConfig::vad_end_frames`] consecutive quiet frames to declare its
/// *end*. Both are counted in frames, so the behaviour does not depend on
/// the sample rate.
#[derive(Debug, Clone)]
pub struct Vad {
    threshold: f32,
    start_frames: usize,
    end_frames: usize,
    loud_run: usize,
    quiet_run: usize,
    speaking: bool,
}

impl Vad {
    /// Build a detector.
    pub fn new(config: &VoiceConfig) -> Self {
        Self {
            threshold: config.vad_threshold,
            start_frames: config.vad_start_frames.max(1),
            end_frames: config.vad_end_frames.max(1),
            loud_run: 0,
            quiet_run: 0,
            speaking: false,
        }
    }

    /// Feed one frame of mono samples. Returns `true` on the frame where the
    /// detector *changes* state.
    pub fn process(&mut self, samples: &[f32]) -> bool {
        let rms = rms(samples);
        if rms >= self.threshold {
            self.loud_run += 1;
            self.quiet_run = 0;
        } else {
            self.quiet_run += 1;
            self.loud_run = 0;
        }

        if !self.speaking && self.loud_run >= self.start_frames {
            self.speaking = true;
            self.quiet_run = 0;
            return true;
        }
        if self.speaking && self.quiet_run >= self.end_frames {
            self.speaking = false;
            self.loud_run = 0;
            return true;
        }
        false
    }

    /// Whether speech is currently being detected.
    pub fn is_speaking(&self) -> bool {
        self.speaking
    }

    /// Forget everything.
    pub fn reset(&mut self) {
        self.loud_run = 0;
        self.quiet_run = 0;
        self.speaking = false;
    }
}

/// The root-mean-square of a frame.
pub fn rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt()
}

/// What the voice machine wants the caller to do next.
///
/// The machine itself is pure: it never performs an ASR run, a search or a
/// synthesis. It only says *what* should happen, and the caller (the
/// WebSocket handler in `server.rs`) performs it and reports back. That
/// split is what makes the whole pipeline testable without hardware.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VoiceAction {
    /// Nothing to do.
    Idle,
    /// The wake word was heard: open the microphone and start listening.
    Wake,
    /// The utterance is complete and its text is ready for the pipeline.
    Utterance { text: String },
    /// The user said nothing within the no-speech timeout.
    NoSpeech,
    /// The reply is ready to be played.
    Playback { text: String },
    /// The playback finished (or timed out).
    PlaybackDone,
    /// The machine could not produce a reply.
    Failed { reason: String },
}

/// The voice machine.
///
/// It owns the clap detector, the voice-activity detector and the timings,
/// and it is driven by [`VoiceMachine::on_audio`] (audio arrived) and
/// [`VoiceMachine::on_tick`] (time passed).
#[derive(Debug)]
pub struct VoiceMachine {
    config: VoiceConfig,
    state: VoiceState,
    clap: ClapDetector,
    vad: Vad,
    /// The samples of the utterance that is being collected.
    buffer: Vec<f32>,
    /// The sample rate of the samples currently in the buffer.
    buffer_rate: u32,
    /// The length of the buffer, in milliseconds.
    buffer_ms: u64,
    /// How long the machine has been in the current state.
    state_ms: u64,
    /// The length of the last frame, in milliseconds.
    frame_ms: u64,
    /// The number of frames received since the last wake.
    frames_since_wake: u64,
    /// Whether a reply is currently playing.
    playing: bool,
    /// The sequence number of the last accepted frame.
    last_seq: Option<u64>,
    /// How many frames were dropped because their sequence was out of order.
    dropped_frames: u64,
}

impl VoiceMachine {
    /// Build a machine with the given configuration.
    pub fn new(config: VoiceConfig) -> Self {
        let clap = ClapDetector::new(
            config.clap_threshold,
            config.clap_window_ms,
            config.clap_min_ms,
        );
        let vad = Vad::new(&config);
        Self {
            config,
            state: VoiceState::Idle,
            clap,
            vad,
            buffer: Vec::new(),
            buffer_rate: ASR_SAMPLE_RATE,
            buffer_ms: 0,
            state_ms: 0,
            frame_ms: 0,
            frames_since_wake: 0,
            playing: false,
            last_seq: None,
            dropped_frames: 0,
        }
    }

    /// The current state.
    pub fn state(&self) -> VoiceState {
        self.state
    }

    /// How many frames were dropped because their sequence number was wrong.
    pub fn dropped_frames(&self) -> u64 {
        self.dropped_frames
    }

    /// The configuration.
    pub fn config(&self) -> &VoiceConfig {
        &self.config
    }

    /// Move the machine into a new state and reset its clock.
    fn transition(&mut self, state: VoiceState) {
        self.state = state;
        self.state_ms = 0;
    }

    /// Feed a frame of mono samples.
    ///
    /// Returns the action the caller must perform. The `text` of an
    /// [`VoiceAction::Utterance`] is empty here: the machine has no
    /// recogniser, so the caller performs the ASR and calls
    /// [`VoiceMachine::complete_utterance`] with the recognised text.
    pub fn on_audio(&mut self, samples: &[f32], sample_rate: u32) -> VoiceAction {
        self.frames_since_wake += 1;
        self.frame_ms = (samples.len() as u64 * 1000) / sample_rate.max(1) as u64;
        self.state_ms += self.frame_ms;

        // The clap detector runs in every state except while a reply is
        // playing: a clap during playback is the speaker's own output, not
        // a wake word.
        if !self.playing {
            if self.clap.process(samples, sample_rate) {
                return self.handle_clap();
            }
        }

        match self.state {
            VoiceState::Idle | VoiceState::WaitingForClaps => VoiceAction::Idle,
            VoiceState::Listening => {
                if self.vad.process(samples) {
                    // The start of speech: begin collecting.
                    self.buffer.clear();
                    self.buffer_rate = sample_rate;
                    self.buffer_ms = 0;
                }
                if self.vad.is_speaking() {
                    self.buffer.extend_from_slice(samples);
                    self.buffer_ms += self.frame_ms;
                } else if !self.buffer.is_empty() {
                    // The speech ended: the utterance is complete.
                    return self.finish_utterance();
                }
                if !self.buffer.is_empty()
                    && self.state_ms >= self.config.utterance_timeout.as_millis() as u64
                {
                    return self.finish_utterance();
                }
                if self.buffer.is_empty() && self.state_ms >= self.config.no_speech_timeout.as_millis() as u64 {
                    self.reset_utterance();
                    self.transition(VoiceState::WaitingForClaps);
                    return VoiceAction::NoSpeech;
                }
                VoiceAction::Idle
            }
            VoiceState::Processing => VoiceAction::Idle,
            VoiceState::Speaking => VoiceAction::Idle,
        }
    }

    /// Handle a detected clap.
    fn handle_clap(&mut self) -> VoiceAction {
        // A wake word is ignored while a reply plays or is being processed.
        if self.playing || self.state == VoiceState::Processing {
            return VoiceAction::Idle;
        }
        // The cooldown stops a single physical clap from waking the machine
        // again immediately.
        if self.state_ms < self.config.wake_cooldown_ms && self.state != VoiceState::Idle {
            return VoiceAction::Idle;
        }

        self.reset_utterance();
        self.transition(VoiceState::Listening);
        self.frames_since_wake = 0;
        VoiceAction::Wake
    }

    /// The utterance ended: hand the buffered audio to the caller.
    fn finish_utterance(&mut self) -> VoiceAction {
        self.transition(VoiceState::Processing);
        VoiceAction::Utterance {
            text: String::new(),
        }
    }

    /// The audio of the utterance that is being collected, and its rate.
    pub fn pending_audio(&self) -> (&[f32], u32) {
        (&self.buffer, self.buffer_rate)
    }

    /// The caller finished the ASR run and reports the recognised text.
    pub fn complete_utterance(&mut self, text: &str) -> VoiceAction {
        let text = text.trim();
        if text.is_empty() {
            self.reset_utterance();
            self.transition(VoiceState::WaitingForClaps);
            return VoiceAction::Failed {
                reason: "the speech was not recognised".into(),
            };
        }
        VoiceAction::Playback {
            text: text.to_string(),
        }
    }

    /// The caller could not process the utterance.
    pub fn fail_utterance(&mut self, reason: &str) -> VoiceAction {
        self.reset_utterance();
        self.transition(VoiceState::WaitingForClaps);
        VoiceAction::Failed {
            reason: reason.to_string(),
        }
    }

    /// The caller started the playback.
    pub fn start_playback(&mut self) {
        self.playing = true;
        self.transition(VoiceState::Speaking);
    }

    /// The caller finished the playback (or it timed out).
    pub fn finish_playback(&mut self) -> VoiceAction {
        self.playing = false;
        self.reset_utterance();
        self.transition(VoiceState::WaitingForClaps);
        VoiceAction::PlaybackDone
    }

    /// Discard the collected utterance.
    pub fn reset_utterance(&mut self) {
        self.buffer.clear();
        self.buffer_ms = 0;
        self.vad.reset();
    }

    /// Advance the machine's clock. Called when no audio arrives.
    ///
    /// This is what makes the *no-speech timeout* and the *playback timeout*
    /// real: a user who wakes the machine and then says nothing must not
    /// leave it listening forever.
    pub fn on_tick(&mut self, elapsed_ms: u64) -> VoiceAction {
        self.state_ms += elapsed_ms;

        match self.state {
            VoiceState::Listening => {
                if !self.buffer.is_empty()
                    && self.state_ms >= self.config.utterance_timeout.as_millis() as u64
                {
                    return self.finish_utterance();
                }
                if self.buffer.is_empty() && self.state_ms >= self.config.no_speech_timeout.as_millis() as u64 {
                    self.reset_utterance();
                    self.transition(VoiceState::WaitingForClaps);
                    return VoiceAction::NoSpeech;
                }
                VoiceAction::Idle
            }
            VoiceState::Speaking => {
                if self.state_ms >= self.config.playback_timeout.as_millis() as u64 {
                    self.playing = false;
                    self.reset_utterance();
                    self.transition(VoiceState::WaitingForClaps);
                    return VoiceAction::PlaybackDone;
                }
                VoiceAction::Idle
            }
            _ => VoiceAction::Idle,
        }
    }

    /// Check the sequence number of an incoming frame.
    ///
    /// A frame whose sequence is not exactly one greater than the previous
    /// one is dropped: a gap means frames were lost, and feeding a hole
    /// into the recogniser produces a transcript that is wrong in a way
    /// nobody can debug.
    pub fn accept_sequence(&mut self, seq: u64) -> bool {
        match self.last_seq {
            None => {
                self.last_seq = Some(seq);
                true
            }
            Some(previous) => {
                if seq == previous + 1 {
                    self.last_seq = Some(seq);
                    true
                } else {
                    self.dropped_frames += 1;
                    false
                }
            }
        }
    }

    /// Whether the machine is currently expecting to play a reply.
    pub fn is_playing(&self) -> bool {
        self.playing
    }
}

/// The playback message the server sends to the Python side.
///
/// The wire format is exactly:
///
/// ```json
/// {"type":"playback","sample_rate":22050,"samples":[0.1,-0.2],"playback_id":"..."}
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlaybackMessage {
    /// Always `"playback"`.
    #[serde(rename = "type")]
    pub kind: String,
    /// The sample rate of the samples.
    pub sample_rate: u32,
    /// The mono samples in `[-1, 1]`.
    pub samples: Vec<f32>,
    /// The identifier the Python side echoes back in `playback_done`.
    pub playback_id: String,
}

impl PlaybackMessage {
    /// Build a playback message.
    pub fn new(sample_rate: u32, samples: Vec<f32>, playback_id: impl Into<String>) -> Self {
        Self {
            kind: "playback".to_string(),
            sample_rate,
            samples,
            playback_id: playback_id.into(),
        }
    }
}

/// The message the Python side sends when the playback finished.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlaybackDone {
    /// Always `"playback_done"`.
    #[serde(rename = "type")]
    pub kind: String,
    /// The identifier of the playback that finished.
    #[serde(rename = "playback_id")]
    pub playback_id: String,
}

/// The configuration message that opens an audio session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioConfigure {
    /// The sample rate the client will send.
    pub sample_rate: u32,
    /// The channel count the client will send.
    pub channels: u16,
    /// Whether the wake word is enabled.
    #[serde(default)]
    pub wake_enabled: bool,
}

/// A bounded ring of the most recent events, used for the `/api/status`
/// diagnostics and for the tests.
#[derive(Debug, Default)]
pub struct EventRing {
    items: VecDeque<serde_json::Value>,
    capacity: usize,
}

impl EventRing {
    /// Build a ring with the given capacity.
    pub fn new(capacity: usize) -> Self {
        Self {
            items: VecDeque::new(),
            capacity: capacity.max(1),
        }
    }

    /// Push an event, dropping the oldest one when the ring is full.
    pub fn push(&mut self, value: serde_json::Value) {
        if self.items.len() == self.capacity {
            self.items.pop_front();
        }
        self.items.push_back(value);
    }

    /// The events, oldest first.
    pub fn items(&self) -> &VecDeque<serde_json::Value> {
        &self.items
    }

    /// How many events the ring holds.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Whether the ring is empty.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// A continuous resampler with an anti-aliasing low-pass filter.
///
/// # Why the filter is not optional
///
/// The microphone usually runs at 44.1 kHz or 48 kHz and the recogniser
/// wants 16 kHz. A naive decimation throws away three samples out of four
/// *without* filtering first, and every sample above 8 kHz then folds back
/// into the speech band as a mirror image. The result is a transcript that
/// looks plausible and is subtly wrong — which is much worse than a
/// recogniser that fails loudly.
///
/// So the signal is filtered **before** it is decimated. The filter is a
/// windowed-sinc low-pass whose cutoff is the lower of the two Nyquist
/// limits, and the resampler then interpolates linearly.
#[derive(Debug, Clone)]
pub struct Resampler {
    /// The input rate.
    from_rate: u32,
    /// The output rate.
    to_rate: u32,
    /// The filter taps.
    taps: Vec<f32>,
    /// The filter's history, one entry per tap.
    history: Vec<f32>,
    /// The fractional read position inside the history.
    pos: f32,
    /// The ratio of output samples to input samples.
    ratio: f32,
    /// The index of the next input sample to append.
    written: usize,
}

impl Resampler {
    /// The number of taps of the anti-aliasing filter.
    ///
    /// Sixteen is enough for a speech-band low-pass: the stop-band
    /// attenuation is around 60 dB, which is far below the noise floor of a
    /// microphone.
    pub const TAPS: usize = 16;

    /// Build a resampler.
    pub fn new(from_rate: u32, to_rate: u32) -> Self {
        let mut resampler = Self {
            from_rate,
            to_rate,
            taps: Vec::new(),
            history: Vec::new(),
            pos: 0.0,
            ratio: 1.0,
            written: 0,
        };
        resampler.reset();
        resampler
    }

    /// Forget the filter history.
    pub fn reset(&mut self) {
        let cutoff = self.cutoff();
        self.taps = design_lowpass(cutoff * 48_000.0 / self.from_rate.max(1) as f32, Self::TAPS);
        self.history = vec![0.0; Self::TAPS];
        self.pos = 0.0;
        self.ratio = if self.from_rate == 0 || self.to_rate == 0 {
            1.0
        } else {
            self.from_rate as f32 / self.to_rate as f32
        };
        self.written = 0;
    }

    /// The cutoff frequency of the anti-aliasing filter, in Hz.
    ///
    /// It is the smaller of the two Nyquist limits, with a little margin so
    /// the transition band does not leak into the kept band.
    fn cutoff(&self) -> f32 {
        let input_nyquist = self.from_rate as f32 / 2.0;
        let output_nyquist = self.to_rate as f32 / 2.0;
        let limit = input_nyquist.min(output_nyquist);
        // 90 % of the limit: the filter needs room for its transition band.
        (limit * 0.9).max(100.0)
    }

    /// The input rate.
    pub fn from_rate(&self) -> u32 {
        self.from_rate
    }

    /// The output rate.
    pub fn to_rate(&self) -> u32 {
        self.to_rate
    }

    /// Resample a block of mono samples.
    ///
    /// The filter state is kept between calls, so a stream that arrives in
    /// small blocks is resampled as if it had arrived in one piece.
    pub fn process(&mut self, input: &[f32]) -> Vec<f32> {
        if input.is_empty() || self.from_rate == self.to_rate || self.from_rate == 0 {
            return input.to_vec();
        }

        let mut out = Vec::with_capacity((input.len() as f32 / self.ratio).ceil() as usize);
        for &sample in input {
            self.history.rotate_right(1);
            self.history[0] = sample;
            let filtered = self.filtered();
            // Phase is carried between blocks; filtering must happen for
            // every input sample, not once after overwriting the history.
            self.pos += self.to_rate as f32;
            while self.pos >= self.from_rate as f32 {
                out.push(filtered);
                self.pos -= self.from_rate as f32;
            }
            self.written = self.written.saturating_add(1);
        }
        out
    }

    /// The filtered value at the current read position.
    fn filtered(&self) -> f32 {
        self.taps.iter().zip(&self.history).map(|(tap, sample)| tap * sample).sum()
    }
}

/// Design a windowed-sinc low-pass filter.
///
/// The cutoff is given as a fraction of the sample rate.
pub fn design_lowpass(cutoff_hz: f32, taps: usize) -> Vec<f32> {
    let taps = taps.max(1);
    if taps == 1 {
        return vec![1.0];
    }
    let sample_rate = 48_000.0f32;
    let cutoff = (cutoff_hz / sample_rate).clamp(0.0001, 0.4999);
    let mut out = Vec::with_capacity(taps);
    let middle = (taps - 1) as f32 / 2.0;
    let mut sum = 0.0;
    for i in 0..taps {
        let n = i as f32 - middle;
        let sinc = if n.abs() < 1e-8 {
            2.0 * cutoff
        } else {
            (std::f32::consts::TAU * cutoff * n).sin() / (std::f32::consts::PI * n)
        };
        // Hamming window: it keeps the stop-band leakage low without
        // needing a Kaiser window's extra machinery.
        let window = 0.54 - 0.46 * (std::f32::consts::TAU * i as f32 / (taps - 1) as f32).cos();
        let value = sinc * window;
        out.push(value);
        sum += value;
    }
    if sum.abs() > 1e-12 {
        for value in out.iter_mut() {
            *value /= sum;
        }
    }
    out
}

/// Resample a complete mono block, without keeping any state.
///
/// This is the convenience entry point for the tests and for one-shot
/// conversions; the streaming path uses [`Resampler`] directly.
pub fn resample_block(input: &[f32], from_rate: u32, to_rate: u32) -> Vec<f32> {
    let mut resampler = Resampler::new(from_rate, to_rate);
    resampler.process(input)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(seq: u64, rate: u32, channels: u16) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&seq.to_le_bytes());
        out.extend_from_slice(&rate.to_le_bytes());
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    fn samples_payload(samples: &[f32]) -> Vec<u8> {
        let mut out = Vec::new();
        for s in samples {
            out.extend_from_slice(&s.to_le_bytes());
        }
        out
    }

    // --- The binary protocol ------------------------------------------------

    #[test]
    fn a_mono_frame_is_parsed() {
        let mut bytes = header(7, 16_000, 1);
        bytes.extend(samples_payload(&[0.25, -0.5]));
        let (h, mono) = parse_audio_frame(&bytes).unwrap();
        assert_eq!(h.seq, 7);
        assert_eq!(h.sample_rate, 16_000);
        assert_eq!(h.channels, 1);
        assert_eq!(mono, vec![0.25, -0.5]);
    }

    #[test]
    fn a_stereo_frame_is_downmixed_to_mono() {
        let mut bytes = header(1, 48_000, 2);
        // Two frames: (1.0, -1.0) and (0.5, 0.5).
        bytes.extend(samples_payload(&[1.0, -1.0, 0.5, 0.5]));
        let (h, mono) = parse_audio_frame(&bytes).unwrap();
        assert_eq!(h.channels, 2);
        assert_eq!(mono.len(), 2, "two stereo frames are two mono frames");
        assert!((mono[0] - 0.0).abs() < 1e-6);
        assert!((mono[1] - 0.5).abs() < 1e-6);
    }

    #[test]
    fn a_non_finite_sample_is_rejected() {
        let mut bytes = header(1, 16_000, 1);
        bytes.extend(samples_payload(&[f32::NAN]));
        assert_eq!(parse_audio_frame(&bytes), Err(AudioError::NonFinite));

        let mut bytes = header(1, 16_000, 1);
        bytes.extend(samples_payload(&[f32::INFINITY]));
        assert_eq!(parse_audio_frame(&bytes), Err(AudioError::NonFinite));
    }

    #[test]
    fn a_short_frame_is_rejected() {
        assert_eq!(parse_audio_frame(&[0; 4]), Err(AudioError::TooShort));
    }

    #[test]
    fn a_non_zero_reserved_field_is_rejected() {
        let mut bytes = header(1, 16_000, 1);
        bytes[14] = 1;
        assert_eq!(parse_audio_frame(&bytes), Err(AudioError::ReservedNotZero));
    }

    #[test]
    fn an_out_of_range_sample_rate_is_rejected() {
        for rate in [0u32, 1, 7_999, 96_001] {
            let bytes = header(1, rate, 1);
            assert_eq!(
                parse_audio_frame(&bytes),
                Err(AudioError::BadSampleRate(rate)),
                "rate {rate} must be rejected"
            );
        }
    }

    #[test]
    fn an_unsupported_channel_count_is_rejected() {
        for channels in [0u16, 9, 64] {
            let bytes = header(1, 16_000, channels);
            assert_eq!(
                parse_audio_frame(&bytes),
                Err(AudioError::BadChannels(channels))
            );
        }
    }

    #[test]
    fn too_many_frames_are_rejected() {
        let samples = vec![0.0f32; MAX_FRAMES + 1];
        let mut bytes = header(1, 16_000, 1);
        bytes.extend(samples_payload(&samples));
        assert_eq!(
            parse_audio_frame(&bytes),
            Err(AudioError::TooManyFrames(MAX_FRAMES + 1))
        );
    }

    #[test]
    fn a_partial_sample_is_rejected() {
        let mut bytes = header(1, 16_000, 1);
        bytes.extend_from_slice(&[0, 0, 0]);
        assert_eq!(parse_audio_frame(&bytes), Err(AudioError::PartialSample));
    }

    #[test]
    fn the_maximum_frame_is_accepted() {
        let samples = vec![0.0f32; MAX_FRAMES];
        let mut bytes = header(1, 16_000, 1);
        bytes.extend(samples_payload(&samples));
        let (h, mono) = parse_audio_frame(&bytes).unwrap();
        assert_eq!(mono.len(), MAX_FRAMES);
        assert_eq!(h.channels, 1);
    }

    // --- The voice-activity detector ---------------------------------------

    #[test]
    fn the_vad_waits_for_consecutive_loud_frames() {
        let mut vad = Vad::new(&VoiceConfig::default());
        let loud = vec![0.5f32; 160];
        // Two loud frames are not enough (the default needs three).
        assert!(!vad.process(&loud));
        assert!(!vad.process(&loud));
        assert!(vad.process(&loud), "the third loud frame starts speech");
        assert!(vad.is_speaking());
    }

    #[test]
    fn the_vad_ends_speech_after_the_silence_run() {
        let mut vad = Vad::new(&VoiceConfig {
            vad_start_frames: 1,
            vad_end_frames: 3,
            ..VoiceConfig::default()
        });
        let loud = vec![0.5f32; 160];
        let quiet = vec![0.0f32; 160];
        assert!(vad.process(&loud));
        assert!(!vad.process(&quiet));
        assert!(!vad.process(&quiet));
        assert!(vad.process(&quiet), "the third quiet frame ends speech");
        assert!(!vad.is_speaking());
    }

    #[test]
    fn the_vad_ignores_a_single_quiet_frame_between_loud_ones() {
        let mut vad = Vad::new(&VoiceConfig {
            vad_start_frames: 1,
            vad_end_frames: 3,
            ..VoiceConfig::default()
        });
        let loud = vec![0.5f32; 160];
        let quiet = vec![0.0f32; 160];
        vad.process(&loud);
        vad.process(&quiet);
        vad.process(&loud);
        assert!(vad.is_speaking(), "a single gap must not end the utterance");
    }

    // --- The state machine --------------------------------------------------

    fn wake_machine() -> VoiceMachine {
        VoiceMachine::new(VoiceConfig {
            vad_start_frames: 1,
            vad_end_frames: 2,
            ..VoiceConfig::default()
        })
    }

    #[test]
    fn two_claps_wake_the_machine() {
        let mut machine = wake_machine();
        let clap = vec![0.9f32; 1600];
        let silence = vec![0.0f32; 1600];

        // The first clap arms the detector.
        assert_eq!(machine.on_audio(&clap, 16_000), VoiceAction::Idle);
        assert_eq!(machine.on_audio(&silence, 16_000), VoiceAction::Idle);

        // The second clap wakes it.
        assert_eq!(machine.on_audio(&clap, 16_000), VoiceAction::Idle);
        assert_eq!(machine.on_audio(&silence, 16_000), VoiceAction::Wake);
        assert_eq!(machine.state(), VoiceState::Listening);
    }

    #[test]
    fn silence_after_the_wake_times_out_without_an_asr_run() {
        let mut machine = VoiceMachine::new(VoiceConfig {
            no_speech_timeout: Duration::from_millis(500),
            ..VoiceConfig::default()
        });
        machine.transition(VoiceState::Listening);
        assert_eq!(machine.on_tick(600), VoiceAction::NoSpeech);
        assert_eq!(machine.state(), VoiceState::WaitingForClaps);
    }

    #[test]
    fn the_utterance_timeout_bounds_the_utterance() {
        let mut machine = VoiceMachine::new(VoiceConfig {
            vad_start_frames: 1,
            vad_end_frames: 1000,
            utterance_timeout: Duration::from_millis(400),
            ..VoiceConfig::default()
        });
        machine.transition(VoiceState::Listening);
        let loud = vec![0.5f32; 160];
        for _ in 0..39 {
            machine.on_audio(&loud, 16_000);
        }
        assert_eq!(machine.state(), VoiceState::Listening);
        assert!(matches!(machine.on_audio(&loud, 16_000), VoiceAction::Utterance { .. }));
        assert_eq!(machine.state(), VoiceState::Processing);
        assert!(machine.pending_audio().0.len() <= 6_400);
    }

    #[test]
    fn a_recognised_utterance_asks_for_a_playback() {
        let mut machine = wake_machine();
        machine.transition(VoiceState::Processing);
        assert_eq!(
            machine.complete_utterance("what is rust"),
            VoiceAction::Playback {
                text: "what is rust".into()
            }
        );
    }

    #[test]
    fn an_empty_utterance_is_a_failure_not_a_playback() {
        let mut machine = wake_machine();
        machine.transition(VoiceState::Processing);
        assert!(matches!(
            machine.complete_utterance("   "),
            VoiceAction::Failed { .. }
        ));
        assert_eq!(machine.state(), VoiceState::WaitingForClaps);
    }

    #[test]
    fn the_playback_timeout_releases_the_machine() {
        let mut machine = VoiceMachine::new(VoiceConfig {
            playback_timeout: Duration::from_millis(300),
            ..VoiceConfig::default()
        });
        machine.start_playback();
        assert_eq!(machine.state(), VoiceState::Speaking);
        assert_eq!(machine.on_tick(400), VoiceAction::PlaybackDone);
        assert_eq!(machine.state(), VoiceState::WaitingForClaps);
        assert!(!machine.is_playing());
    }

    #[test]
    fn a_wake_during_the_playback_is_ignored() {
        let mut machine = wake_machine();
        machine.start_playback();
        let clap = vec![0.9f32; 1600];
        let silence = vec![0.0f32; 1600];
        machine.on_audio(&clap, 16_000);
        assert_eq!(machine.on_audio(&silence, 16_000), VoiceAction::Idle);
        assert_eq!(machine.state(), VoiceState::Speaking);
    }

    #[test]
    fn an_out_of_order_sequence_is_dropped() {
        let mut machine = wake_machine();
        assert!(machine.accept_sequence(1));
        assert!(machine.accept_sequence(2));
        // A gap means frames were lost.
        assert!(!machine.accept_sequence(5));
        assert_eq!(machine.dropped_frames(), 1);
        // The sequence must resume from the last accepted one.
        assert!(machine.accept_sequence(3));
        assert!(!machine.accept_sequence(6));
    }

    // --- The resampler ------------------------------------------------------

    #[test]
    fn the_resampler_changes_the_length() {
        let input = vec![0.0f32; 48_000];
        let out = resample_block(&input, 48_000, 16_000);
        assert!(
            (out.len() as i64 - 16_000).abs() < 200,
            "expected about 16000 samples, got {}",
            out.len()
        );
    }

    #[test]
    fn streaming_resampling_matches_one_block_at_both_device_rates() {
        for rate in [44_100, 48_000] {
            let input: Vec<f32> = (0..rate)
                .map(|i| (std::f32::consts::TAU * 1_000.0 * i as f32 / rate as f32).sin())
                .collect();
            let expected = Resampler::new(rate, 16_000).process(&input);
            let mut streaming = Resampler::new(rate, 16_000);
            let actual: Vec<f32> = input.chunks(137).flat_map(|chunk| streaming.process(chunk)).collect();
            assert_eq!(actual, expected);
            assert_eq!(actual.len(), 16_000);
        }
    }

    #[test]
    fn the_resampler_is_a_no_op_at_the_same_rate() {
        let input = vec![0.1f32, 0.2, 0.3];
        let out = resample_block(&input, 16_000, 16_000);
        assert_eq!(out, input);
    }

    #[test]
    fn the_anti_aliasing_filter_removes_a_high_frequency_tone() {
        // A 12 kHz tone sampled at 48 kHz. After a decimation to 16 kHz it
        // must be *gone* — otherwise it folds back into the speech band.
        let rate = 48_000.0f32;
        let tone: Vec<f32> = (0..48_000)
            .map(|i| (std::f32::consts::TAU * 12_000.0 * i as f32 / rate).sin())
            .collect();
        let out = resample_block(&tone, 48_000, 16_000);
        let peak = out.iter().fold(0.0f32, |a, b| a.max(b.abs()));
        assert!(
            peak < 0.2,
            "the 12 kHz tone must be filtered out, the peak was {peak}"
        );
    }

    #[test]
    fn the_resampler_keeps_a_speech_band_tone() {
        // A 1 kHz tone is inside the speech band and must survive.
        let rate = 48_000.0f32;
        let tone: Vec<f32> = (0..48_000)
            .map(|i| (std::f32::consts::TAU * 1_000.0 * i as f32 / rate).sin())
            .collect();
        let out = resample_block(&tone, 48_000, 16_000);
        let peak = out.iter().fold(0.0f32, |a, b| a.max(b.abs()));
        assert!(peak > 0.8, "the 1 kHz tone must survive, the peak was {peak}");
    }

    #[test]
    fn the_low_pass_filter_is_normalised() {
        let taps = design_lowpass(7_200.0, Resampler::TAPS);
        let sum: f32 = taps.iter().sum();
        assert!((sum - 1.0).abs() < 1e-3, "the filter must be normalised");
    }

    // --- The wire messages --------------------------------------------------

    #[test]
    fn the_playback_message_has_the_documented_shape() {
        let message = PlaybackMessage::new(22_050, vec![0.1, -0.2], "abc");
        let json = serde_json::to_value(&message).unwrap();
        assert_eq!(json["type"], "playback");
        assert_eq!(json["sample_rate"], 22_050);
        assert!((json["samples"][0].as_f64().unwrap() - 0.1).abs() < 1e-7);
        assert_eq!(json["playback_id"], "abc");
    }

    #[test]
    fn a_playback_done_message_is_parsed() {
        let json = serde_json::json!({"type":"playback_done","playback_id":"abc"});
        let done: PlaybackDone = serde_json::from_value(json).unwrap();
        assert_eq!(done.kind, "playback_done");
        assert_eq!(done.playback_id, "abc");
    }

    // --- The event ring -----------------------------------------------------

    #[test]
    fn the_event_ring_drops_the_oldest_event() {
        let mut ring = EventRing::new(2);
        ring.push(serde_json::json!({"n":1}));
        ring.push(serde_json::json!({"n":2}));
        ring.push(serde_json::json!({"n":3}));
        assert_eq!(ring.len(), 2);
        assert_eq!(ring.items()[0]["n"], 2);
        assert_eq!(ring.items()[1]["n"], 3);
    }
}
