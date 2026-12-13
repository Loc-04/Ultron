//! Ultron — a local-first personal intelligence system.
//!
//! Ultron searches the live web *and* everything it has ever found. Every
//! page it fetches is chunked, embedded and stored in a single SQLite file,
//! so the search corpus grows with use and every later search is better than
//! the first.
//!
//!  * **Forward** — live web search (Bing / Wikipedia / Mojeek / DuckDuckGo),
//!    no API key, no cloud.
//!  * **Reverse** — hybrid retrieval over the accumulated corpus
//!    (SQLite FTS5 / BM25 fused with local ONNX embeddings via RRF).
//!
//! Everything is local. There is no API key, no cloud dependency and no
//! generative model anywhere in the stack.

pub mod analysis;
pub mod api_contract;
#[cfg(feature = "desktop")]
pub mod app;
pub mod audio;
pub mod bench;
pub mod config;
pub mod db;
pub mod embed;
pub mod events;
pub mod ingest;
pub mod net;
pub mod paths;
pub mod retrieval;
pub mod runtime;
pub mod schema;
pub mod search;
pub mod seed;
#[cfg(feature = "desktop")]
pub mod theme;
pub mod tts;
#[cfg(feature = "desktop")]
pub mod ui;
pub mod pipeline;
pub mod server;
pub mod voice;
pub mod unit;
pub mod wiki;

#[cfg(feature = "desktop")]
pub use app::UltronApp;

/// Semantic version of the application.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
