//! Ultron — Personal AI Assistant
//!
//! A fully self-contained desktop assistant:
//!  * offline Vietnamese + English speech recognition (sherpa-onnx Zipformer)
//!  * offline neural TTS (Piper VITS via sherpa-onnx)
//!  * an independent metasearch engine (no API key, no external AI agent)
//!  * a "deep research" pipeline that fans out across many queries
//!  * a local need-analysis / memory engine
//!
//! The GUI is themed after Ultron, the Marvel sentient robot: a dark
//! mechanical shell, glowing crimson "omnipotence" accents, etched metal
//! plating and a holographic reactor core.

pub mod analysis;
pub mod app;
pub mod audio;
pub mod config;
pub mod net;
pub mod search;
pub mod theme;
pub mod tts;
pub mod ui;

pub use app::UltronApp;

/// The canonical greeting Ultron speaks when it first wakes up.
pub const GREETING: &str = "Hello sir, my pleasure to serve, what shall we do now";

/// Semantic version of the assistant.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
