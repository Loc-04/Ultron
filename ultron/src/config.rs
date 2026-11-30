//! Persistent configuration for Ultron.
//!
//! Everything lives in a JSON file inside the per-user application data
//! directory so the app stays fully portable and needs no registry or any
//! API key.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The directory that contains the running executable.
///
/// Windows launches an application with the *current working directory* set to
/// wherever the user happened to double-click from (`Downloads\`, the desktop,
/// a File Explorer window …). Resolving models relative to the working
/// directory therefore breaks the moment the bundle is unpacked anywhere but
/// the folder the app was started from. The executable's own directory is the
/// only stable anchor, so it is resolved once and cached.
fn exe_dir() -> Option<&'static Path> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf))
    })
    .as_deref()
}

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
    ///
    /// Both buckets now resolve through [`crate::paths`], so the `--data-dir`
    /// flag and the `ULTRON_HOME` environment variable apply to them too.
    /// The distinction between "roaming" and "local" data is kept for
    /// readability, but on this product the data directory is a single folder
    /// that contains the database, the settings and the models.
    pub fn dir(&self) -> PathBuf {
        match self {
            AppPaths::Data => crate::paths::data_dir(),
            AppPaths::Local => crate::paths::data_dir(),
        }
    }
}

/// Speech-recognition configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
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
///
/// Unknown keys (for example the legacy `vi_model_dir`) are ignored, and a
/// missing key falls back to its default, so an older configuration file
/// still loads instead of resetting the whole app.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TtsConfig {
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
            en_model_dir: AppPaths::Local.dir().join("models").join("tts").join("en"),
            num_threads: 2,
            speed: 1.0,
            enabled: true,
            volume: 0.9,
        }
    }
}

/// Search engine configuration.
///
/// The engine is English-only, so there is no language setting any more.
/// Unknown keys (for example the legacy `language`) are ignored and a missing
/// key falls back to its default, so an older configuration file still loads
/// instead of resetting the whole app.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SearchConfig {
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
            max_results: 8,
            timeout_secs: 12,
            // The console tab is a fast lookup; deep research is opt-in via the
            // lightning button or the Research tab, so it must not slow every query.
            deep_research: false,
            deep_parallelism: 3,
            deep_rounds: 2,
        }
    }
}

/// Wake-word / hotkey behaviour.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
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
#[serde(default)]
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
///
/// Unknown keys are ignored and missing keys fall back to their default, so a
/// configuration file written by an older build still loads cleanly.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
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
        locate_model(&self.asr.model_dir, "asr", relative)
    }

    /// Locate a TTS model file.
    ///
    /// The TTS models live in a different folder than the ASR ones, so they
    /// need their own resolver; both share the same search order.
    pub fn resolve_tts_model(&self, relative: &str) -> Option<PathBuf> {
        locate_model(&self.tts.en_model_dir, "tts", relative)
    }
}

/// Search every plausible location for a model file.
///
/// The order is deliberate:
///
/// 1. the directory the user configured,
/// 2. `<data dir>\models\<kind>` — the installed-models location, which is
///    also where `ULTRON_HOME` and `--data-dir` point,
/// 3. `<exe dir>\models\<kind>` — the portable bundle, which is what a
///    downloaded and unpacked release actually uses,
/// 4. `<exe dir>\..\models\<kind>` — the repository layout, so the app also
///    works when started from `ultron/target/release/`.
///
/// The two candidates that used to be relative to the **current working
/// directory** are deliberately gone: on Windows the working directory is
/// whatever folder the user happened to start the app from, so resolving
/// data against it is unreliable.
pub fn locate_model(configured: &Path, kind: &str, relative: &str) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::with_capacity(4);
    candidates.push(configured.join(relative));
    candidates.push(crate::paths::models_dir().join(kind).join(relative));
    if let Some(dir) = exe_dir() {
        candidates.push(dir.join("models").join(kind).join(relative));
        candidates.push(dir.join("..").join("models").join(kind).join(relative));
    }
    candidates.into_iter().find(|p| p.exists())
}
