//! Persistent configuration for Ultron.
//!
//! Everything lives in a JSON file inside the per-user application data
//! directory so the app stays fully portable and needs no registry or any
//! API key.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Where the application keeps its state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppPaths {
    /// `%APPDATA%\Ultron` (or the XDG equivalent on Unix).
    Data,
    /// `%LOCALAPPDATA%\Ultron` — used for large model blobs.
    Local,
}

impl AppPaths {
    /// Resolve the directory for the given bucket, creating it if needed.
    pub fn dir(&self) -> PathBuf {
        let base = match self {
            AppPaths::Data => dirs::data_dir(),
            AppPaths::Local => dirs::data_local_dir(),
        }
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Ultron");
        let _ = std::fs::create_dir_all(&base);
        base
    }
}

/// Speech-recognition configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AsrConfig {
    /// Directory holding encoder/decoder/joiner/tokens for the Zipformer model.
    pub model_dir: PathBuf,
    /// Number of ONNX Runtime threads.
    pub num_threads: i32,
    /// Whether the microphone capture loop is enabled.
    pub enabled: bool,
}

impl Default for AsrConfig {
    fn default() -> Self {
        Self {
            model_dir: AppPaths::Local.dir().join("models").join("asr"),
            num_threads: 2,
            enabled: true,
        }
    }
}

/// Text-to-speech configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TtsConfig {
    /// Directory of the Vietnamese Piper VITS model.
    pub vi_model_dir: PathBuf,
    /// Directory of the English Piper VITS model.
    pub en_model_dir: PathBuf,
    /// Number of ONNX Runtime threads for synthesis.
    pub num_threads: i32,
    /// Speaking rate multiplier (1.0 == normal).
    pub speed: f32,
    /// Whether Ultron speaks its answers out loud.
    pub enabled: bool,
    /// Voice volume 0.0..=1.0.
    pub volume: f32,
}

impl Default for TtsConfig {
    fn default() -> Self {
        Self {
            vi_model_dir: AppPaths::Local.dir().join("models").join("tts").join("vi"),
            en_model_dir: AppPaths::Local.dir().join("models").join("tts").join("en"),
            num_threads: 2,
            speed: 1.0,
            enabled: true,
            volume: 0.9,
        }
    }
}

/// Search engine configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchConfig {
    /// Preferred language for the search engines (e.g. "vi", "en").
    pub language: String,
    /// Maximum number of results kept per query.
    pub max_results: usize,
    /// Timeout applied to a single HTTP request.
    pub timeout_secs: u64,
    /// Whether deep-research mode is enabled.
    pub deep_research: bool,
    /// Number of parallel sub-queries used by the deep research pipeline.
    pub deep_parallelism: usize,
    /// Number of search rounds used by the deep research pipeline.
    pub deep_rounds: usize,
}

impl Default for SearchConfig {
    fn default() -> Self {
        Self {
            language: "vi".to_string(),
            max_results: 8,
            timeout_secs: 12,
            // The console tab is a fast lookup; deep research is opt-in via the
            // ⚡ button or the Research tab, so it must not slow every query.
            deep_research: false,
            deep_parallelism: 3,
            deep_rounds: 2,
        }
    }
}

/// Wake-word / hotkey behaviour.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WakeConfig {
    /// Detecting two consecutive claps opens/focuses the window.
    pub clap_to_wake: bool,
    /// Energy threshold (RMS of the 32 ms window) for a clap.
    pub clap_threshold: f32,
    /// Minimum gap between two claps, in milliseconds.
    pub clap_window_ms: u64,
    /// Minimum clap duration, in milliseconds.
    pub clap_min_ms: u32,
    /// When true the app starts hidden in the system tray.
    pub start_minimized: bool,
    /// When true the app keeps listening for claps after the window is closed.
    pub background_listening: bool,
}

impl Default for WakeConfig {
    fn default() -> Self {
        Self {
            clap_to_wake: true,
            clap_threshold: 0.16,
            clap_window_ms: 900,
            clap_min_ms: 25,
            start_minimized: false,
            background_listening: true,
        }
    }
}

/// Visual theme configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThemeConfig {
    /// Base hue of Ultron's mechanical plating, in degrees.
    pub accent_hue: f32,
    /// Intensity of the crimson "reactor" glow.
    pub glow_intensity: f32,
    /// Whether the animated reactor core is drawn.
    pub animated_core: bool,
    /// Whether scan-line / CRT overlay is enabled.
    pub scanlines: bool,
    /// Grid density of the holographic backdrop.
    pub grid_density: f32,
    /// Corner radius of panels.
    pub panel_radius: f32,
    /// Whether the app uses a light theme instead of the dark default.
    pub light_theme: bool,
}

impl Default for ThemeConfig {
    fn default() -> Self {
        Self {
            accent_hue: 0.0,
            glow_intensity: 0.65,
            animated_core: true,
            scanlines: true,
            grid_density: 40.0,
            panel_radius: 6.0,
            light_theme: false,
        }
    }
}

/// The complete Ultron configuration.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Config {
    pub asr: AsrConfig,
    pub tts: TtsConfig,
    pub search: SearchConfig,
    pub wake: WakeConfig,
    pub theme: ThemeConfig,
    /// Free-form user notes that feed the need-analysis engine.
    pub user_notes: Vec<String>,
    /// Names of the topics Ultron has learnt the user cares about.
    pub interests: Vec<String>,
}

impl Config {
    /// Path of the configuration file.
    pub fn path() -> PathBuf {
        AppPaths::Data.dir().join("config.json")
    }

    /// Load the configuration, falling back to defaults when unavailable.
    pub fn load() -> Self {
        let path = Self::path();
        match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_default(),
            Err(_) => Self::default(),
        }
    }

    /// Persist the configuration to disk.
    pub fn save(&self) -> std::io::Result<()> {
        let path = Self::path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, serde_json::to_string_pretty(self)?)
    }

    /// Locate a model file, checking the configured directory first and then
    /// the repository `models/` folder (useful during development).
    pub fn resolve_model(&self, relative: &str) -> Option<PathBuf> {
        let candidates = [
            self.asr.model_dir.join(relative),
            AppPaths::Local
                .dir()
                .join("models")
                .join("asr")
                .join(relative),
            Path::new("models").join("asr").join(relative),
            Path::new("..")
                .join("models")
                .join("asr")
                .join(relative),
        ];
        candidates.into_iter().find(|p| p.exists())
    }
}
