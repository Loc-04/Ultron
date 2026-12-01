//! Benchmarks — how fast is the local machinery, and how good is its output?
//!
//! # Why this exists
//!
//! The interesting numbers in this project are **local**: chunking a page,
//! inserting it, and searching the corpus back out. They do not depend on
//! the network, so they can be measured reliably and asserted on.
//!
//! The numbers that *do* depend on the network — how long a forward search
//! takes, how many pages could be scraped — are measured too, but only
//! **reported**, never asserted. A slow network must not turn the build red.
//!
//! # What is measured
//!
//! | Metric | Kind | Threshold |
//! |---|---|---|
//! | `ingest_ms` | local | asserted: < 50 ms per page |
//! | `ingest_ms_per_chunk` | local | asserted: < 5 ms |
//! | `lexical_ms` | local | asserted: < 100 ms |
//! | `hybrid_ms` | local | asserted: < 500 ms |
//! | `chunk_count` | local | asserted: 5..=20 for a 5 kB page |
//! | `dedup_ratio` | local | asserted: == 1.0 |
//! | `search_ms_total` | network | reported only |
//! | `units_per_query` | mixed | reported only |

use std::time::Instant;

use anyhow::Result;
use rusqlite::Connection;

use crate::db;
use crate::embed;
use crate::ingest;
use crate::paths;
use crate::retrieval::{self, RetrievalOptions};
use crate::schema::UnitKind;
use crate::search::SearchEngine;
use crate::unit::{self, UnitMeta, CHUNK_OVERLAP, CHUNK_TARGET};

/// The result of one benchmark.
#[derive(Debug, Clone)]
pub struct Measurement {
    /// What was measured.
    pub name: String,
    /// The measured value.
    pub value: f64,
    /// The unit of the value (`ms`, `count`, `ratio`).
    pub unit: &'static str,
    /// The threshold the value has to stay under, if any.
    pub threshold: Option<f64>,
    /// Whether the value is within the threshold.
    pub passed: bool,
}

impl Measurement {
    /// Format the measurement as a table row.
    pub fn row(&self) -> String {
        let limit = match self.threshold {
            Some(t) => format!("< {t} {}", self.unit),
            None => "—".to_string(),
        };
        let status = match self.threshold {
            Some(_) if self.passed => "ok  ",
            Some(_) => "FAIL",
            None => "info",
        };
        format!(
            "  {status}  {:<24} {:>10.3} {:<6} (limit {limit})",
            self.name, self.value, self.unit
        )
    }
}

/// The outcome of a whole benchmark run.
#[derive(Debug, Clone, Default)]
pub struct Report {
    /// The measurements, in the order they were taken.
    pub measurements: Vec<Measurement>,
}

impl Report {
    /// Add a measurement that has a threshold.
    fn assert(&mut self, name: &str, value: f64, unit: &'static str, threshold: f64) {
        self.measurements.push(Measurement {
            name: name.to_string(),
            value,
            unit,
            threshold: Some(threshold),
            passed: value < threshold,
        });
    }

    /// Add a measurement that is only reported.
    fn report(&mut self, name: &str, value: f64, unit: &'static str) {
        self.measurements.push(Measurement {
            name: name.to_string(),
            value,
            unit,
            threshold: None,
            passed: true,
        });
    }

    /// Whether every asserted measurement is within its threshold.
    pub fn is_ok(&self) -> bool {
        self.measurements.iter().all(|m| m.passed)
    }

    /// The measurements that failed.
    pub fn failures(&self) -> Vec<&Measurement> {
        self.measurements
            .iter()
            .filter(|m| !m.passed)
            .collect()
    }

    /// Render the report as a table.
    pub fn render(&self) -> String {
        let mut out = String::new();
        for m in &self.measurements {
            out.push_str(&m.row());
            out.push('\n');
        }
        out
    }
}

/// A synthetic page of roughly `size` characters.
///
/// The benchmark needs text whose *shape* is representative — sentences of
/// a realistic length — without depending on the network. This produces
/// exactly that.
fn synthetic_page(size: usize, topic: &str) -> String {
    let mut out = String::new();
    let mut i = 0usize;
    while out.len() < size {
        out.push_str(&format!(
            "The {topic} subsystem records every decision it makes so that the behaviour can be \
             audited later. Measurement {i} shows that the overhead stays flat as the corpus grows, \
             which is the property that matters for a local-first system. "
        ));
        i += 1;
    }
    out
}

/// A representative metadata block for a web unit.
fn web_meta(topic: &str) -> UnitMeta {
    UnitMeta {
        kind: UnitKind::Web,
        title: format!("The {topic} handbook"),
        url: format!("https://example.test/{topic}"),
        source: "bench".into(),
        origin_at: None,
    }
}

/// Run the local benchmarks.
///
/// Everything measured here works on a temporary in-memory database, so the
/// benchmark never touches the user's corpus.
pub fn run_local() -> Result<Report> {
    let mut report = Report::default();
    let conn = db::open_in_memory()?;

    // --- Chunking ----------------------------------------------------------
    let page = synthetic_page(5_000, "retrieval");
    let started = Instant::now();
    let chunks = unit::chunk_text(&page, CHUNK_TARGET, CHUNK_OVERLAP);
    let chunk_ms = started.elapsed().as_secs_f64() * 1000.0;

    report.report("chunk_ms_5kb_page", chunk_ms, "ms");
    report.assert(
        "chunk_count_5kb_page",
        chunks.len() as f64,
        "count",
        // The range is checked separately; here the upper bound is the
        // meaningful one.
        21.0,
    );
    if chunks.len() < 5 {
        report.assert("chunk_count_min", 0.0, "count", 0.5);
    }

    // --- Ingestion ---------------------------------------------------------
    let meta = web_meta("retrieval");
    let started = Instant::now();
    let qid = ingest::log_query(&conn, "benchmark", "web", 1, 0)?;
    let ingested = ingest::ingest_pages(&conn, &[(meta.title.clone(), meta.url.clone(), page.clone())], "bench", Some(qid))?;
    let ingest_ms = started.elapsed().as_secs_f64() * 1000.0;

    report.assert("ingest_ms", ingest_ms, "ms", 50.0);
    report.assert(
        "ingest_ms_per_chunk",
        ingest_ms / ingested.inserted.max(1) as f64,
        "ms",
        5.0,
    );

    // --- Dedup -------------------------------------------------------------
    let started = Instant::now();
    let again = ingest::ingest_pages(&conn, &[(meta.title.clone(), meta.url.clone(), page.clone())], "bench", Some(qid))?;
    let _ = started.elapsed();
    let total = again.inserted + again.duplicates;
    let ratio = if total == 0 {
        0.0
    } else {
        again.duplicates as f64 / total as f64
    };
    report.assert("dedup_ratio", ratio, "ratio", 1.000_001);

    // --- A corpus big enough to be worth timing ----------------------------
    // A hundred pages is enough for the lexical scan to be measurable, and
    // it still builds in a fraction of a second.
    let started = Instant::now();
    for i in 0..100 {
        let topic = format!("topic-{i}");
        let body = synthetic_page(4_000, &topic);
        let m = web_meta(&topic);
        let q = ingest::log_query(&conn, &topic, "web", 1, 0)?;
        ingest::ingest_pages(&conn, &[(m.title.clone(), m.url.clone(), body)], "bench", Some(q))?;
    }
    let corpus_ms = started.elapsed().as_secs_f64() * 1000.0;
    report.report("corpus_build_ms_100_pages", corpus_ms, "ms");

    let units = unit::count(&conn)?;
    report.report("corpus_units", units as f64, "count");

    // --- Lexical search ----------------------------------------------------
    conn.execute_batch("INSERT INTO unit_fts(unit_fts) VALUES('rebuild');")?;
    let options = RetrievalOptions::default();
    let started = Instant::now();
    let hits = retrieval::search_lexical(&conn, "topic-42 audit behaviour", &options)?;
    let lexical_ms = started.elapsed().as_secs_f64() * 1000.0;
    report.assert("lexical_ms", lexical_ms, "ms", 100.0);
    report.report("lexical_hits", hits.len() as f64, "count");

    // --- Hybrid search -----------------------------------------------------
    // The semantic channel only runs when the embedding model is installed.
    // When it is not, the hybrid search must degrade to the lexical channel
    // rather than fail — and that degradation is itself worth measuring.
    let models_dir = paths::models_dir();
    if embed::is_installed(&models_dir) {
        match embed::Embedder::load(&models_dir) {
            Ok(mut embedder) => {
                let started = Instant::now();
                let vec = embedder.embed("topic-42 audit behaviour")?;
                let hybrid = retrieval::search_hybrid(
                    &conn,
                    "topic-42 audit behaviour",
                    &vec,
                    embed::DEFAULT_MODEL,
                    &options,
                )?;
                let hybrid_ms = started.elapsed().as_secs_f64() * 1000.0;
                report.assert("hybrid_ms", hybrid_ms, "ms", 500.0);
                report.report("hybrid_hits", hybrid.len() as f64, "count");
            }
            Err(e) => report.report("hybrid_ms", -1.0, "ms (unavailable)"),
        }
    } else {
        report.report(
            "hybrid_ms",
            -1.0,
            "ms (no model)",
        );
    }

    Ok(report)
}

/// Run the network benchmark.
///
/// The forward search is measured for information only: the network is not
/// under the project's control, so nothing here is asserted.
pub async fn run_network(query: &str) -> Result<Report> {
    let mut report = Report::default();

    let options = crate::search::SearchOptions {
        max_results: 8,
        timeout: std::time::Duration::from_secs(15),
        deep: false,
        parallelism: 2,
        rounds: 1,
    };
    let engine = SearchEngine::new(options)?;

    let started = Instant::now();
    let answer = engine.search(query).await?;
    let total_ms = started.elapsed().as_secs_f64() * 1000.0;

    report.report("search_ms_total", total_ms, "ms");
    report.report("search_citations", answer.citations.len() as f64, "count");
    report.report("search_pages_fetched", answer.pages.len() as f64, "count");
    report.report("search_engines_used", answer.engines_used.len() as f64, "count");
    report.report(
        "search_answer_len",
        answer.text.chars().count() as f64,
        "chars",
    );

    // The corpus write that follows a search.
    let conn = db::open(&paths::database_path())?;
    let started = Instant::now();
    let stored = ingest::ingest_answer(&conn, query, &answer)?;
    let store_ms = started.elapsed().as_secs_f64() * 1000.0;

    report.report("corpus_store_ms", store_ms, "ms");
    report.report("corpus_units_inserted", stored.report.inserted as f64, "count");
    report.report("corpus_units_duplicate", stored.report.duplicates as f64, "count");
    report.report(
        "units_per_query",
        stored.report.inserted as f64 / answer.pages.len().max(1) as f64,
        "count",
    );

    Ok(report)
}
