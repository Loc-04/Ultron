//! The Ultron application state and the glue between every subsystem.

use anyhow::Result;
use chrono::{DateTime, Local, Utc};
use serde::{Deserialize, Serialize};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::analysis::{deep_research, NeedProfile, ResearchReport};
use crate::audio::{self, AudioEvent, AudioState};
use crate::config::Config;
use crate::search::{Answer, SearchEngine, SearchLog, SearchOptions, SearchResult};
use crate::theme::UltronPalette;
use crate::tts::{Speaker, Voice};

/// The active tab in the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    /// The core console.
    Console,
    /// The deep-research module.
    Research,
    /// The need-analysis module.
    Analysis,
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
    /// The speech synthesiser.
    pub speaker: Option<Speaker>,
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
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let config = Config::load();

        let options = SearchOptions {
            language: config.search.language.clone(),
            max_results: config.search.max_results,
            timeout: std::time::Duration::from_secs(config.search.timeout_secs),
            deep: config.search.deep_research,
            parallelism: config.search.deep_parallelism,
            rounds: config.search.deep_rounds,
        };
        let engine = SearchEngine::new(options).unwrap_or_else(|_| {
            SearchEngine::new(SearchOptions::default()).expect("could not create the search engine")
        });

        // --- speech synthesis -------------------------------------------------
        let vi_model = find_tts_model(&config, "vi", "vi_VN-vais1000-medium.onnx");
        let vi_tokens = find_tts_model(&config, "vi", "tokens.txt");
        let en_model = find_tts_model(&config, "en", "en_US-amy-low.onnx");
        let en_tokens = find_tts_model(&config, "en", "en_tokens.txt");
        let speaker = Speaker::new(
            vi_model.as_deref(),
            vi_tokens.as_deref(),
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
            speaker: if tts_ready { Some(speaker) } else { None },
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
            "Sẵn sàng. Tôi có thể tìm kiếm, nghiên cứu sâu và phân tích nhu cầu của ngài — \
             tất cả chạy nội bộ, không cần API key.",
        );
        if !app.tts_ready {
            app.status_message = Some(
                "Không tìm thấy model TTS. Đặt file .onnx của Piper vào thư mục models/tts."
                    .to_string(),
            );
        }
        if !app.asr_ready {
            app.status_message = Some(
                "Không tìm thấy model ASR. Đặt encoder/decoder/joiner/tokens.txt vào models/asr."
                    .to_string(),
            );
        }
        app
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
    pub fn tts_voices(&self) -> Vec<&'static str> {
        match &self.speaker {
            Some(s) => s
                .available_voices()
                .into_iter()
                .map(|v| match v {
                    Voice::Vietnamese => "Tiếng Việt",
                    Voice::English => "English",
                })
                .collect(),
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
        self.push_system("Đã xóa hội thoại.");
    }

    /// Reset the need-analysis profile.
    pub fn reset_profile(&mut self) {
        self.profile = NeedProfile::default();
        self.push_system("Đã xóa hồ sơ nhu cầu.");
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
        self.push_system(&format!("Đã ghi nhớ: {note}"));
    }

    /// Persist the configuration.
    pub fn save_config(&mut self) {
        match self.config.save() {
            Ok(()) => self.push_system("Đã lưu cài đặt."),
            Err(e) => self.status_message = Some(format!("Lưu cấu hình thất bại: {e}")),
        }
    }

    /// Submit the search box.
    pub fn submit(&mut self) {
        let query = self.input.trim().to_string();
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
        let language = self.config.search.language.clone();

        let handle = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("could not start the async runtime");
            runtime.block_on(async move {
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
            })
        });

        self.pending_handle = Some(handle);
        self.status_message = Some(format!("Đang truy vấn… ({language})"));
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
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(4)
                .enable_all()
                .build()
                .expect("could not start the async runtime");
            runtime.block_on(async move { deep_research(&engine, &options, &question).await.ok() })
        });
        self.pending_report_handle = Some(handle);
        self.status_message = Some("Đang nghiên cứu sâu…".to_string());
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
                self.status_message = Some("Đang nghe… hãy nói bằng tiếng Việt hoặc tiếng Anh.".into());
            }
            Err(e) => {
                self.status_message = Some(format!("Không mở được microphone: {e}"));
            }
        }
    }

    /// Stop capturing the microphone.
    pub fn stop_listening(&mut self) {
        self.mic_stream = None;
        self.listening = false;
        self.audio_state.listening.store(false, std::sync::atomic::Ordering::Relaxed);
    }

    /// Speak the greeting.
    pub fn test_voice(&mut self) {
        let text = crate::GREETING.to_string();
        self.speak(&text);
    }

    /// Speak a piece of text.
    pub fn speak(&mut self, text: &str) {
        if !self.config.tts.enabled {
            return;
        }
        let Some(speaker) = self.speaker.as_ref() else {
            self.status_message = Some("TTS chưa sẵn sàng.".into());
            return;
        };
        let text = text.to_string();
        match speaker.speak(&text) {
            Ok(speech) => {
                let samples = speech.samples;
                let rate = speech.sample_rate;
                std::thread::spawn(move || {
                    let _ = audio::play_samples(&samples, rate);
                });
            }
            Err(e) => {
                self.status_message = Some(format!("Không phát được giọng nói: {e}"));
            }
        }
    }

    /// Handle an audio event coming from the microphone thread.
    fn handle_audio_event(&mut self, event: AudioEvent) {
        match event {
            AudioEvent::Clap => {
                // Two claps → wake up / show the window.
                self.hidden = false;
                self.listening = true;
                self.push_system("Vỗ tay ×2 — Ultron đã thức giấc.");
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
        self.push_system("Đang chạy tự kiểm tra…");
        let tts_ready = self.tts_ready;
        let asr_ready = self.asr_ready;
        let voices = self.tts_voices().len();
        self.push_system(&format!(
            "Kết quả: TTS {} ({} giọng), ASR {}, engine sẵn sàng. Nhấn ⚡ ở ô chat để chạy truy vấn thật.",
            if tts_ready { "OK" } else { "thiếu model" },
            voices,
            if asr_ready { "OK" } else { "thiếu model" },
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
                "{} nguồn • {} ms • engine: {}",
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
                    "Báo cáo nghiên cứu sâu về “{}” đã hoàn tất: {} nguồn, {} truy vấn phụ, {} ms.",
                    report.question,
                    report.sources.len(),
                    report.sub_queries.len(),
                    report.elapsed_ms
                ),
                at: Local::now(),
                citations: report.sources.clone(),
                elapsed_ms: report.elapsed_ms,
            });
            self.status_message = Some("Nghiên cứu sâu hoàn tất.".into());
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
    }
}

/// Implement the eframe application trait.
impl eframe::App for UltronApp {
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        UltronApp::update(self, ctx, frame);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        let _ = self.config.save();
    }
}

/// Locate a TTS model file.
fn find_tts_model(config: &Config, lang: &str, file: &str) -> Option<std::path::PathBuf> {
    let dir = match lang {
        "vi" => &config.tts.vi_model_dir,
        _ => &config.tts.en_model_dir,
    };
    let candidates = [
        dir.join(file),
        crate::config::AppPaths::Local
            .dir()
            .join("models")
            .join("tts")
            .join(file),
        std::path::Path::new("models").join("tts").join(file),
        std::path::Path::new("..").join("models").join("tts").join(file),
    ];
    candidates.into_iter().find(|p| p.exists())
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
        audio::Recognizer::new(
            &encoder,
            &decoder,
            &joiner,
            &tokens,
            config.asr.num_threads,
        )
    }
}

/// Serialised profile storage.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredProfile {
    pub profile: NeedProfile,
}

impl UltronApp {
    /// Persist the need-analysis profile next to the config.
    pub fn save_profile(&self) -> Result<()> {
        let path = crate::config::AppPaths::Data.dir().join("profile.json");
        std::fs::write(path, serde_json::to_string_pretty(&self.profile)?)?;
        Ok(())
    }

    /// Load a previously saved profile.
    pub fn load_profile(&mut self) {
        let path = crate::config::AppPaths::Data.dir().join("profile.json");
        if let Ok(text) = std::fs::read_to_string(path) {
            if let Ok(stored) = serde_json::from_str::<StoredProfile>(&text) {
                self.profile = stored.profile;
            }
        }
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

/// Small timing helper used by the status bar.
pub fn elapsed_since(start: Instant) -> u128 {
    start.elapsed().as_millis()
}
