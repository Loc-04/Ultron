//! The Ultron application state and the glue between every subsystem.

use anyhow::Result;
use chrono::{DateTime, Local, Utc};use serde::{Deserialize, Serialize};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::analysis::{deep_research, NeedProfile, ResearchReport};
use crate::audio::{self, AudioEvent, AudioState};
use crate::config::Config;
use crate::db;
use crate::ingest;
use crate::paths;
use crate::search::{Answer, SearchEngine, SearchLog, SearchOptions, SearchResult};
use crate::theme::UltronPalette;
use crate::tts::Speaker;

/// The active tab in the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    /// The core console.
    Console,
    /// The deep-research module.
    Research,
    /// The need-analysis module.
    Analysis,
    /// The corpus: a reverse search over everything Ultron collected.
    Corpus,
    /// Settings.
    Settings,
}

/// Who produced a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    User,
    Ultron,
    System,
}

/// One message in the conversation.
#[derive(Debug, Clone)]
pub struct Message {
    pub role: Role,
    pub text: String,
    pub at: DateTime<Local>,
    pub citations: Vec<SearchResult>,
    pub elapsed_ms: u128,
}

/// The whole application.
pub struct UltronApp {
    /// Persistent configuration.
    pub config: Config,
    /// The current tab.
    pub tab: Tab,
    /// The conversation.
    pub messages: Vec<Message>,
    /// The search input.
    pub input: String,
    /// The research input.
    pub research_input: String,
    /// The note input of the analysis tab.
    pub note_input: String,
    /// The reverse-search input of the corpus tab.
    pub corpus_input: String,
    /// The hits of the last reverse search.
    pub corpus_hits: Vec<crate::retrieval::Hit>,
    /// The query that produced `corpus_hits`.
    pub corpus_query: String,
    /// How long the last reverse search took.
    pub corpus_elapsed_ms: Option<u128>,
    /// Whether the reverse search is in flight.
    pub corpus_busy: bool,
    /// The number of units in the corpus.
    pub corpus_units: i64,
    /// Whether the input changed since the last frame.
    pub input_changed: bool,
    /// Whether a search is in flight.
    pub busy: bool,
    /// Whether the microphone is capturing.
    pub listening: bool,
    /// Whether the app should be hidden.
    pub hidden: bool,
    /// Whether the app should quit.
    pub quit: bool,
    /// The last status line.
    pub status_message: Option<String>,
    /// The duration of the last search.
    pub last_elapsed_ms: Option<u128>,
    /// The animation phase used by the reactor core.
    pub animation_phase: f32,
    /// The need-analysis profile.
    pub profile: NeedProfile,
    /// The search activity log.
    pub search_log: SearchLog,
    /// The latest research report.
    pub report: Option<ResearchReport>,
    /// The search engine.
    pub engine: SearchEngine,
    /// The speech synthesiser (shared with the background playback thread).
    pub speaker: Option<Arc<Mutex<Speaker>>>,
    /// Receiver of error messages produced by the background speech thread.
    pub tts_status_rx: Option<Receiver<String>>,
    /// The speech recogniser (kept alive for the mic thread).
    pub recognizer: Option<Arc<Mutex<Option<audio::Recognizer>>>>,
    /// Shared audio state.
    pub audio_state: Arc<AudioState>,
    /// Receiver of audio-thread events.
    pub audio_rx: Option<Receiver<AudioEvent>>,
    /// Sender used to talk back to the audio thread.
    pub audio_tx: Option<Sender<AudioEvent>>,
    /// The microphone stream (must be kept alive).
    pub mic_stream: Option<cpal::Stream>,
    /// Whether the ASR model was loaded.
    pub asr_ready: bool,
    /// Whether the TTS model was loaded.
    pub tts_ready: bool,
    /// Whether the network search backend answered at least once.
    pub net_ready: bool,
    /// Whether a deep research was requested for the next submit.
    pub deep_requested: bool,
    /// The pending answer produced by the background task.
    pub pending_answer: Option<Answer>,
    /// The pending research report.
    pub pending_report: Option<ResearchReport>,
    /// Handle of the running console search.
    pub pending_handle: Option<std::thread::JoinHandle<(Option<Answer>, Option<ResearchReport>)>>,
    /// Handle of the running deep-research job.
    pub pending_report_handle: Option<std::thread::JoinHandle<Option<ResearchReport>>>,
    /// Frame counter used for the animation.
    frame: u64,
    /// When the app started.
    started: Instant,
}

impl UltronApp {
    /// Build the application, loading models from disk.
    pub fn new(_cc: &eframe::CreationContext<'_>) -> Self {
        let config = Config::load();

        let options = SearchOptions {
            max_results: config.search.max_results,
            timeout: std::time::Duration::from_secs(config.search.timeout_secs),
            deep: config.search.deep_research,
            parallelism: config.search.deep_parallelism,
            rounds: config.search.deep_rounds,
        };
        let mut engine = SearchEngine::new(options).unwrap_or_else(|_| {
            SearchEngine::new(SearchOptions::default())
                .unwrap_or_else(|e| panic!("could not create the search engine: {e}"))
        });

        // --- speech synthesis -------------------------------------------------
        let en_model = find_tts_model(&config, "en_US-amy-low.onnx");
        let en_tokens = find_tts_model(&config, "en_tokens.txt");
        let speaker = Speaker::new(
            en_model.as_deref(),
            en_tokens.as_deref(),
            config.tts.speed,
            config.tts.num_threads,
        );
        let tts_ready = speaker.is_available();

        // --- speech recognition ----------------------------------------------
        let asr_ready = RecognizerHolder::create(&config)
            .ok()
            .map(|r| Arc::new(Mutex::new(Some(r))));

        let audio_state = std::sync::Arc::new(AudioState::new());
        let (tx, rx) = std::sync::mpsc::channel();

        let mut app = Self {
            config,
            tab: Tab::Console,
            messages: Vec::new(),
            input: String::new(),
            research_input: String::new(),
            note_input: String::new(),
            corpus_input: String::new(),
            corpus_hits: Vec::new(),
            corpus_query: String::new(),
            corpus_elapsed_ms: None,
            corpus_busy: false,
            corpus_units: 0,
            input_changed: false,
            busy: false,
            listening: false,
            hidden: false,
            quit: false,
            status_message: None,
            last_elapsed_ms: None,
            animation_phase: 0.0,
            profile: NeedProfile::default(),
            search_log: SearchLog::default(),
            report: None,
            engine,
            speaker: if tts_ready {
                Some(Arc::new(Mutex::new(speaker)))
            } else {
                None
            },
            tts_status_rx: None,
            recognizer: asr_ready.clone(),
            audio_state: audio_state.clone(),
            audio_rx: Some(rx),
            audio_tx: Some(tx),
            mic_stream: None,
            asr_ready: asr_ready.is_some(),
            tts_ready,
            net_ready: false,
            deep_requested: false,
            pending_answer: None,
            pending_report: None,
            pending_handle: None,
            pending_report_handle: None,
            frame: 0,
            started: Instant::now(),
        };

        app.push_system(
            "Ready. I can search, run deep research and analyse your needs — \
             everything runs locally, no API key required.",
        );
        if !app.tts_ready {
            app.status_message = Some(
                "TTS model not found. Place the Piper .onnx files in the models/tts folder."
                    .to_string(),
            );
        }
        if !app.asr_ready {
            app.status_message = Some(
                "ASR model not found. Place encoder/decoder/joiner/tokens.txt in the models/asr folder."
                    .to_string(),
            );
        }
        // Keep the engine in sync with the freshly loaded configuration.
        app.apply_config();
        // Restore the need-analysis profile from the previous session. A
        // missing file is the normal case on a fresh install and is not an
        // error; a broken file is reported but must not stop the app.
        if let Err(e) = app.load_profile() {
            app.status_message = Some(format!("Could not load the saved profile: {e}"));
        }
        app
    }

    /// Push the current search configuration into the search engine.
    ///
    /// The engine is created once at startup, so any change made in the
    /// settings tab has to be pushed into it explicitly.
    pub fn apply_config(&mut self) {
        let options = SearchOptions {
            max_results: self.config.search.max_results,
            timeout: std::time::Duration::from_secs(self.config.search.timeout_secs),
            deep: self.config.search.deep_research,
            parallelism: self.config.search.deep_parallelism,
            rounds: self.config.search.deep_rounds,
        };
        self.engine.set_options(options);
    }

    /// The current palette.
    pub fn palette(&self) -> UltronPalette {
        UltronPalette::from_config(
            self.config.theme.accent_hue,
            self.config.theme.glow_intensity,
            self.config.theme.light_theme,
        )
    }

    /// The available TTS voices.
    pub fn tts_voices(&self) -> Vec<String> {
        match &self.speaker {
            Some(_) => vec!["English".to_string()],
            None => Vec::new(),
        }
    }

    /// Total number of citations collected so far.
    pub fn total_citations(&self) -> usize {
        self.messages
            .iter()
            .map(|m| m.citations.len())
            .sum::<usize>()
    }

    /// Push a system message.
    pub fn push_system(&mut self, text: &str) {
        self.messages.push(Message {
            role: Role::System,
            text: text.to_string(),
            at: Local::now(),
            citations: Vec::new(),
            elapsed_ms: 0,
        });
    }

    /// Clear the conversation.
    pub fn clear_conversation(&mut self) {
        self.messages.clear();
        self.push_system("Conversation cleared.");
    }

    /// Reset the need-analysis profile.
    pub fn reset_profile(&mut self) {
        self.profile = NeedProfile::default();
        self.push_system("Need profile cleared.");
    }

    /// Add a pinned note to the profile.
    pub fn add_note(&mut self) {
        let note = self.note_input.trim().to_string();
        if note.is_empty() {
            return;
        }
        self.profile.notes.push(note.clone());
        self.config.user_notes.push(note.clone());
        self.note_input.clear();
        self.push_system(&format!("Noted: {note}"));
    }

    /// Persist the configuration.
    pub fn save_config(&mut self) {
        // The engine caches its options, so push the new settings into it.
        self.apply_config();
        match self.config.save() {
            Ok(()) => self.push_system("Settings saved."),
            Err(e) => self.status_message = Some(format!("Failed to save configuration: {e}")),
        }
        // The profile travels with the settings: both describe the state of
        // the app that the user wants to come back to.
        if let Err(e) = self.save_profile() {
            self.status_message = Some(format!("Failed to save the need profile: {e}"));
        }
    }

    /// Run a reverse search over the corpus.
    ///
    /// This is the *other* direction: instead of asking the web, Ultron asks
    /// itself what it already knows. The hits carry the query that
    /// originally surfaced them, which is the provenance the whole
    /// `unit_query` bridge exists for.
    pub fn reverse_search(&mut self) {
        let query = self.corpus_input.trim().to_string();
        if query.is_empty() {
            return;
        }
        self.corpus_busy = true;

        let started = std::time::Instant::now();
        let options = crate::retrieval::RetrievalOptions {
            limit: 30,
            ..Default::default()
        };

        let mut hits = Vec::new();
        if let Ok(conn) = db::open(&paths::database_path()) {
            // The semantic channel is only available when the embedding
            // model is installed. Without it the lexical channel still
            // answers, which is the point of a local-first system.
            let models_dir = paths::models_dir();
            let hybrid = if crate::embed::is_installed(&models_dir) {
                crate::embed::Embedder::load(&models_dir)
                    .ok()
                    .and_then(|mut e| e.embed(&query).ok())
                    .map(|vector| {
                        crate::retrieval::search_hybrid(
                            &conn,
                            &query,
                            &vector,
                            crate::embed::DEFAULT_MODEL,
                            &options,
                        )
                    })
                    .and_then(|r| r.ok())
            } else {
                None
            };

            hits = match hybrid {
                Some(result) => result,
                None => crate::retrieval::search_lexical(&conn, &query, &options).unwrap_or_default(),
            };
        }

        self.corpus_elapsed_ms = Some(started.elapsed().as_millis());
        self.corpus_hits = hits;
        self.corpus_query = query;
        self.corpus_busy = false;
    }

    /// Refresh the number of units in the corpus.
    pub fn refresh_corpus_stats(&mut self) {
        self.corpus_units = db::open(&paths::database_path())
            .ok()
            .and_then(|conn| crate::unit::count(&conn).ok())
            .unwrap_or(0);
    }

    /// Submit the search box.
    pub fn submit(&mut self) {        let query = self.input.trim().to_string();
        if query.is_empty() || self.busy {
            return;
        }
        self.input.clear();
        self.messages.push(Message {
            role: Role::User,
            text: query.clone(),
            at: Local::now(),
            citations: Vec::new(),
            elapsed_ms: 0,
        });
        self.profile.observe(&query, self.deep_requested);

        let deep = self.deep_requested || self.config.search.deep_research;
        self.deep_requested = false;
        self.busy = true;
        self.last_elapsed_ms = None;

        let engine = self.engine.clone();
        let options = self.engine.options();

        // The query is needed twice: once inside the async block, and once
        // more when the answer is stored in the corpus. The corpus write
        // happens *outside* the async runtime because `rusqlite` is a
        // blocking API and must not occupy a tokio worker thread.
        let ingest_query = query.clone();

        let handle = std::thread::spawn(move || {
            let (answer, report) = shared_runtime().block_on(async move {
                if deep {
                    match deep_research(&engine, &options, &query).await {
                        Ok(report) => (None, Some(report)),
                        Err(_) => {
                            let answer = engine.search(&query).await.ok();
                            (answer, None)
                        }
                    }
                } else {
                    let answer = engine.search(&query).await.ok();
                    (answer, None)
                }
            });

            // Store the search in the corpus. A failure here must never
            // lose the answer the user is waiting for, so the error is
            // swallowed deliberately.
            if let Some(answer) = answer.as_ref() {
                if let Ok(conn) = db::open(&paths::database_path()) {
                    let _ = ingest::ingest_answer(&conn, &ingest_query, answer);
                }
            }

            (answer, report)
        });

        self.pending_handle = Some(handle);
        self.status_message = Some("Searching… (en)".to_string());
    }
    /// Start a deep-research run.
    pub fn start_research(&mut self) {
        let mut question = self.research_input.trim().to_string();
        if question.is_empty() {
            self.research_input = self.input.trim().to_string();
            question = self.research_input.trim().to_string();
        }
        if question.is_empty() || self.busy {
            return;
        }
        self.research_input.clear();
        self.messages.push(Message {
            role: Role::User,
            text: format!("[DEEP RESEARCH] {question}"),
            at: Local::now(),
            citations: Vec::new(),
            elapsed_ms: 0,
        });
        self.profile.observe(&question, true);
        self.busy = true;
        self.tab = Tab::Research;

        let engine = self.engine.clone();
        let mut options = self.engine.options();
        options.deep = true;
        options.rounds = self.config.search.deep_rounds.max(1);
        options.parallelism = self.config.search.deep_parallelism.max(1);

        let handle = std::thread::spawn(move || {
            shared_runtime().block_on(async move {
                deep_research(&engine, &options, &question).await.ok()
            })
        });
        self.pending_report_handle = Some(handle);
        self.status_message = Some("Deep research in progress…".to_string());
    }

    /// Toggle the microphone.
    pub fn toggle_listening(&mut self) {
        if self.listening {
            self.stop_listening();
        } else {
            self.start_listening();
        }
    }

    /// Start capturing the microphone.
    pub fn start_listening(&mut self) {
        if self.mic_stream.is_some() {
            return;
        }
        let state = self.audio_state.clone();
        let config = self.config.wake.clone();
        let tx = match self.audio_tx.clone() {
            Some(t) => t,
            None => return,
        };
        match audio::start_capture(
            state,
            (config.clap_threshold, config.clap_window_ms, config.clap_min_ms),
            tx,
        ) {
            Ok(stream) => {
                self.mic_stream = Some(stream);
                self.listening = true;
                self.audio_state.listening.store(true, std::sync::atomic::Ordering::Relaxed);
                self.status_message = Some("Listening… speak in English.".into());
            }
            Err(e) => {
                self.status_message = Some(format!("Could not open the microphone: {e}"));
            }
        }
    }

    /// Stop capturing the microphone.
    pub fn stop_listening(&mut self) {
        self.mic_stream = None;
        self.listening = false;
        self.audio_state.listening.store(false, std::sync::atomic::Ordering::Relaxed);
    }

    /// Speak a short test phrase.
    pub fn test_voice(&mut self) {
        let text = "Ultron voice check. Local text to speech is working.".to_string();
        self.speak(&text);
    }

    /// Speak a piece of text.
    ///
    /// Synthesis is expensive (roughly half a second to two seconds), so both
    /// the synthesis and the playback happen on a background thread to keep
    /// the UI responsive.
    pub fn speak(&mut self, text: &str) {
        if !self.config.tts.enabled {
            return;
        }
        let Some(speaker) = self.speaker.clone() else {
            self.status_message = Some("TTS is not ready.".into());
            return;
        };
        let text = text.to_string();
        let (status_tx, status_rx) = std::sync::mpsc::channel::<String>();
        self.tts_status_rx = Some(status_rx);
        std::thread::spawn(move || {
            let outcome = {
                let guard = speaker.lock();
                match guard {
                    Ok(s) => s.speak(&text).map_err(|e| e.to_string()),
                    Err(_) => Err("the speech synthesiser is poisoned".to_string()),
                }
            };
            match outcome {
                Ok(speech) => {
                    let samples = speech.samples;
                    let rate = speech.sample_rate;
                    let _ = audio::play_samples(&samples, rate);
                }
                Err(e) => {
                    let _ = status_tx.send(format!("Could not play the synthesised speech: {e}"));
                }
            }
        });
    }

    /// Handle an audio event coming from the microphone thread.
    fn handle_audio_event(&mut self, event: AudioEvent) {
        match event {
            AudioEvent::Clap => {
                // Two claps → wake up / show the window.
                self.hidden = false;
                self.listening = true;
                self.push_system("Two claps — Ultron is awake.");
            }
            AudioEvent::Speech(text) => {
                self.input = text.clone();
                self.submit();
            }
            AudioEvent::Error(message) => {
                self.status_message = Some(message);
            }
            AudioEvent::Closed => {
                self.listening = false;
            }
        }
    }

    /// Request the window to be closed (the app keeps running in the tray).
    pub fn request_close(&mut self) {
        self.hidden = true;
        self.stop_listening();
        if self.config.wake.background_listening {
            self.start_listening();
        }
    }

    /// Minimize to the tray.
    pub fn minimize(&mut self) {
        self.request_close();
    }

    /// Run the built-in self test.
    pub fn run_self_test(&mut self) {
        self.tab = Tab::Console;
        self.push_system("Running the self test…");
        let tts_ready = self.tts_ready;
        let asr_ready = self.asr_ready;
        let voices = self.tts_voices().len();
        self.push_system(&format!(
            "Result: TTS {} ({} voice), ASR {}, engine ready. Press ⚡ in the chat box to run a real query.",
            if tts_ready { "OK" } else { "model missing" },
            voices,
            if asr_ready { "OK" } else { "model missing" },
        ));
    }

    /// Per-frame update.
    pub fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.frame = self.frame.wrapping_add(1);
        self.animation_phase = (self.frame as f32) * 0.016;

        // Drain the audio events.
        let events: Vec<AudioEvent> = self
            .audio_rx
            .as_ref()
            .map(|rx| rx.try_iter().collect())
            .unwrap_or_default();
        for event in events {
            self.handle_audio_event(event);
        }

        // Drain the errors reported by the background speech thread.
        let tts_errors: Vec<String> = self
            .tts_status_rx
            .as_ref()
            .map(|rx| rx.try_iter().collect())
            .unwrap_or_default();
        for message in tts_errors {
            self.status_message = Some(message);
        }

        // Collect a finished search.
        if let Some(handle) = self.pending_handle.take() {
            if handle.is_finished() {
                let result = handle.join().unwrap_or((None, None));
                self.pending_answer = result.0;
                self.pending_report = result.1;
            } else {
                self.pending_handle = Some(handle);
            }
        }
        if let Some(handle) = self.pending_report_handle.take() {
            if handle.is_finished() {
                self.pending_report = handle.join().unwrap_or(None);
            } else {
                self.pending_report_handle = Some(handle);
            }
        }

        if let Some(answer) = self.pending_answer.take() {
            self.busy = false;
            self.net_ready = true;
            self.last_elapsed_ms = Some(answer.elapsed_ms);
            self.search_log.push(&answer.sub_queries.first().cloned().unwrap_or_default(), "bing", answer.citations.len(), answer.elapsed_ms);
            let spoken = answer.text.clone();
            self.messages.push(Message {
                role: Role::Ultron,
                text: answer.text.clone(),
                at: Local::now(),
                citations: answer.citations.clone(),
                elapsed_ms: answer.elapsed_ms,
            });
            self.status_message = Some(format!(
                "{} sources • {} ms • engines: {}",
                answer.citations.len(),
                answer.elapsed_ms,
                answer.engines_used.join(", ")
            ));
            if self.config.tts.enabled {
                self.speak(&spoken);
            }
        }

        if let Some(report) = self.pending_report.take() {
            self.busy = false;
            self.net_ready = true;
            self.last_elapsed_ms = Some(report.elapsed_ms);
            self.report = Some(report.clone());
            self.messages.push(Message {
                role: Role::Ultron,
                text: format!(
                    "Deep research report on “{}” completed: {} sources, {} sub-queries, {} ms.",
                    report.question,
                    report.sources.len(),
                    report.sub_queries.len(),
                    report.elapsed_ms
                ),
                at: Local::now(),
                citations: report.sources.clone(),
                elapsed_ms: report.elapsed_ms,
            });
            self.status_message = Some("Deep research complete.".into());
        }

        // Draw the interface.
        crate::ui::draw(ctx, self);

        if self.hidden {
            ctx.request_repaint_after(std::time::Duration::from_millis(120));
        } else {
            ctx.request_repaint_after(std::time::Duration::from_millis(16));
        }
    }

    /// On exit.
    pub fn on_exit(&mut self) {
        let _ = self.config.save();
        // The profile is part of the session state, so it is written on the
        // way out as well. A failure here must not stop the shutdown.
        let _ = self.save_profile();
    }
}

/// Implement the eframe application trait.
impl eframe::App for UltronApp {
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        UltronApp::update(self, ctx, frame);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        let _ = self.config.save();
        let _ = self.save_profile();
    }
}

/// Locate a TTS model file.
///
/// The candidates are probed in this order: the configured English model
/// directory, the per-user application folder, the repository `models/tts`
/// folder and finally the parent `models/tts` folder.
fn find_tts_model(config: &Config, file: &str) -> Option<std::path::PathBuf> {
    config.resolve_tts_model(file)
}

/// The shared asynchronous runtime used by every background search job.
///
/// Creating a multi-threaded runtime for every query is expensive, so a
/// single instance is created lazily and reused for the whole process.
fn shared_runtime() -> &'static tokio::runtime::Runtime {
    static RUNTIME: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .expect("could not start the async runtime")
    })
}

/// Loads the ASR model from disk.
struct RecognizerHolder;

impl RecognizerHolder {
    fn create(config: &Config) -> Result<audio::Recognizer> {
        let encoder = config
            .resolve_model("encoder.onnx")
            .ok_or_else(|| anyhow::anyhow!("encoder.onnx not found"))?;
        let decoder = config
            .resolve_model("decoder.onnx")
            .ok_or_else(|| anyhow::anyhow!("decoder.onnx not found"))?;
        let joiner = config
            .resolve_model("joiner.onnx")
            .ok_or_else(|| anyhow::anyhow!("joiner.onnx not found"))?;
        let tokens = config
            .resolve_model("tokens.txt")
            .ok_or_else(|| anyhow::anyhow!("tokens.txt not found"))?;
        // The BPE vocabulary is optional: a model without one simply falls
        // back to a plain cjkchar-style recogniser.
        let bpe = config.resolve_model("bpe.model").unwrap_or_else(|| tokens.clone());
        audio::Recognizer::new(
            &encoder,
            &decoder,
            &joiner,
            &tokens,
            &bpe,
            config.asr.num_threads,
        )
    }
}

/// Serialised profile storage.
///
/// The on-disk format is a wrapper object with a single `profile` key, so
/// that the file can grow (a `version`, a `saved_at` stamp, …) without
/// breaking older builds. The bare profile is still accepted when reading,
/// because an earlier build wrote the profile unwrapped.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredProfile {
    /// The need-analysis profile.
    pub profile: NeedProfile,
}

/// The file name of the persisted profile.
const PROFILE_FILE: &str = "profile.json";

impl UltronApp {
    /// The path of the persisted profile.
    pub fn profile_path() -> std::path::PathBuf {
        crate::paths::data_dir().join(PROFILE_FILE)
    }

    /// Persist the need-analysis profile next to the config.
    ///
    /// The write is atomic: the JSON is written to a temporary file in the
    /// same directory and then renamed over the target. A crash halfway
    /// through the write therefore leaves the previous profile intact
    /// instead of a truncated file that cannot be parsed any more.
    pub fn save_profile(&self) -> Result<()> {
        let path = Self::profile_path();
        let stored = StoredProfile {
            profile: self.profile.clone(),
        };
        let json = serde_json::to_string_pretty(&stored)?;
        write_atomically(&path, json.as_bytes())?;
        Ok(())
    }

    /// Load a previously saved profile.
    ///
    /// Both the wrapped (`{"profile": …}`) and the legacy unwrapped format
    /// are accepted. A file that cannot be parsed is left alone — the
    /// in-memory profile keeps whatever it had — and the reason is reported
    /// through the status line rather than silently swallowed.
    pub fn load_profile(&mut self) -> Result<()> {
        let path = Self::profile_path();
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            // No profile on disk yet is the normal case, not an error.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(anyhow::anyhow!("could not read the profile: {e}")),
        };
        let profile = parse_profile(&text)?;
        self.profile = profile;
        Ok(())
    }

    /// The UTC timestamp of the last activity (used by the diagnostics).
    pub fn last_activity(&self) -> Option<DateTime<Utc>> {
        self.messages.last().map(|m| m.at.into())
    }

    /// Time since the app was created.
    pub fn uptime(&self) -> std::time::Duration {
        self.started.elapsed()
    }
}

/// Parse a persisted profile, accepting both the wrapped and the legacy
/// unwrapped format.
fn parse_profile(text: &str) -> Result<NeedProfile> {
    match serde_json::from_str::<StoredProfile>(text) {
        Ok(stored) => Ok(stored.profile),
        Err(wrapped_err) => match serde_json::from_str::<NeedProfile>(text) {
            Ok(profile) => Ok(profile),
            // Report the error of the format that was *expected*, because
            // that is the one the writer produces.
            Err(_) => Err(anyhow::anyhow!("could not parse the profile: {wrapped_err}")),
        },
    }
}

/// Write `bytes` to `path` atomically.
///
/// The temporary file is created next to the target so that the rename stays
/// on the same filesystem, which is what makes it atomic.
fn write_atomically(path: &std::path::Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;

    let parent = path.parent().unwrap_or_else(|| std::path::Path::new("."));
    std::fs::create_dir_all(parent)?;

    let tmp = parent.join(format!(
        "{PROFILE_FILE}.tmp-{}",
        std::process::id()
    ));
    {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// Small timing helper used by the status bar.
pub fn elapsed_since(start: Instant) -> u128 {
    start.elapsed().as_millis()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A profile with a couple of observed requests.
    fn sample_profile() -> NeedProfile {
        let mut profile = NeedProfile::default();
        profile.observe("how do I train a local language model", false);
        profile.observe("compare rust and python for audio work", true);
        profile.notes.push("prefers offline tools".to_string());
        profile
    }

    #[test]
    fn the_saved_profile_uses_the_stored_profile_shape() {
        // The regression test for the shape mismatch: the writer used to
        // emit the bare profile while the reader expected the wrapper, so
        // every save was silently discarded on the next start.
        let profile = sample_profile();
        let stored = StoredProfile {
            profile: profile.clone(),
        };
        let json = serde_json::to_string(&stored).unwrap();

        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert!(
            value.get("profile").is_some(),
            "the saved profile must be wrapped in a `profile` key: {json}"
        );

        let parsed = parse_profile(&json).unwrap();
        assert_eq!(parsed.requests.len(), profile.requests.len());
        assert_eq!(parsed.total, profile.total);
        assert_eq!(parsed.notes, profile.notes);
        assert_eq!(parsed.intents.len(), profile.intents.len());
    }

    #[test]
    fn a_profile_written_by_the_writer_can_be_read_back() {
        let profile = sample_profile();
        let json = serde_json::to_string(&StoredProfile {
            profile: profile.clone(),
        })
        .unwrap();
        let parsed = parse_profile(&json).unwrap();
        assert_eq!(parsed.requests.len(), 2);
        assert_eq!(parsed.notes, vec!["prefers offline tools".to_string()]);
        assert_eq!(parsed.requests[0].text, "how do I train a local language model");
        assert!(parsed.requests[1].deep);
    }

    #[test]
    fn the_legacy_unwrapped_profile_is_still_readable() {
        // An earlier build wrote the bare profile. It must not be lost.
        let profile = sample_profile();
        let json = serde_json::to_string(&profile).unwrap();
        let parsed = parse_profile(&json).unwrap();
        assert_eq!(parsed.requests.len(), 2);
        assert_eq!(parsed.notes, profile.notes);
    }

    #[test]
    fn a_broken_profile_is_reported_instead_of_being_ignored() {
        let err = parse_profile("{ this is not json").unwrap_err();
        assert!(
            err.to_string().contains("could not parse the profile"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn the_atomic_write_leaves_no_temporary_file_behind() {
        let dir = std::env::temp_dir().join(format!("ultron-profile-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(PROFILE_FILE);

        write_atomically(&path, b"{\"hello\": 1}").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{\"hello\": 1}");

        // Overwriting must also work and must not leave a stale temp file.
        write_atomically(&path, b"{\"hello\": 2}").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{\"hello\": 2}");

        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|name| name.contains(".tmp-"))
            .collect();
        assert!(leftovers.is_empty(), "temporary files left behind: {leftovers:?}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_atomic_write_creates_the_missing_directory() {
        let dir = std::env::temp_dir().join(format!("ultron-profile-mk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("nested").join(PROFILE_FILE);

        write_atomically(&path, b"{}").unwrap();
        assert!(path.exists(), "the file must have been created");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_profile_path_points_into_the_data_directory() {
        let path = UltronApp::profile_path();
        assert_eq!(path.file_name().and_then(|n| n.to_str()), Some(PROFILE_FILE));
        assert_eq!(
            path.parent(),
            Some(crate::paths::data_dir().as_path()),
            "the profile must live next to the config and the database"
        );
    }
}
