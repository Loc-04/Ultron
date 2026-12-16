//! The corpus pipeline — from raw fetch to audited evidence.
//!
//! # What this module is for
//!
//! The corpus grew, but nobody could say *where* anything came from. This
//! module turns the corpus into an **auditable** read model:
//!
//! ```text
//!   raw capture  →  cleaned evidence  →  corpus unit
//!   (what the         (what we kept)      (what we can find)
//!    fetch returned)
//! ```
//!
//! Every step keeps a link back to the previous one, so a corpus unit can
//! always be traced to the exact bytes it was derived from, and those bytes
//! can be traced to the query that fetched them.
//!
//! # The three rules this module never breaks
//!
//! 1. **Never fabricate raw history.** The pipeline only ever reports what
//!    it *observed* in `query_log`, `unit` and `event`. A database that
//!    predates the pipeline has no raw captures, and the pipeline says so
//!    with `raw_captured = 0` — it does not backfill a plausible-looking
//!    history from thin air.
//! 2. **Idempotent and transactional.** Running the pipeline twice over the
//!    same corpus changes nothing the second time, and a run that fails
//!    halfway leaves the database exactly as it was.
//! 3. **Resumable.** Each run records the watermarks it reached, so the next
//!    run continues where the last one stopped instead of re-reading the
//!    whole corpus.
//!
//! # The retention bound
//!
//! The raw captures are the bulky part — a raw page can be megabytes, and
//! the corpus is unbounded. The retention policy is therefore **bounded** and
//! **configurable**: a run keeps at most `raw_retention_max` captures and
//! drops the ones older than `raw_retention_days`. The bound is recorded on
//! the run row, so the policy that was in force is auditable.
//!
//! The lineage is *not* bounded the same way: the link from a corpus unit
//! to the raw capture it came from is small and is what makes the corpus
//! auditable, so it is kept for as long as the unit exists.

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};

use crate::events;
use crate::schema::EventKind;
use crate::unit::{self, UnitMeta, CHUNK_OVERLAP, CHUNK_TARGET};
use crate::schema::UnitKind;

/// The default bound on the number of raw captures a run keeps.
pub const DEFAULT_RAW_RETENTION_MAX: i64 = 500;

/// The default bound on the age of a raw capture, in days.
pub const DEFAULT_RAW_RETENTION_DAYS: i64 = 30;

/// The default number of hours of raw text kept per capture.
///
/// A raw page that is kept in full would make the database grow without
/// bound and would hold on to text the user never asked to keep. The
/// *cleaned* evidence is what the corpus is made of, so the raw snapshot is
/// bounded too — and the bound is recorded on the row, so it is visible.
pub const DEFAULT_RAW_TEXT_LIMIT: usize = 64 * 1024;

/// How the pipeline run is configured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PipelineOptions {
    /// The maximum number of raw captures kept after the run.
    pub raw_retention_max: i64,
    /// The maximum age of a raw capture, in days.
    pub raw_retention_days: i64,
    /// The maximum number of characters kept per raw capture.
    pub raw_text_limit: usize,
    /// The maximum number of corpus units the run processes.
    ///
    /// A bound keeps a single run from taking the whole corpus hostage on a
    /// large database. The run is resumable, so the next run picks up where
    /// this one stopped.
    pub max_units: i64,
    /// Whether the run appends a `pipeline` event to the activity log.
    pub log_event: bool,
}

impl Default for PipelineOptions {
    fn default() -> Self {
        Self {
            raw_retention_max: DEFAULT_RAW_RETENTION_MAX,
            raw_retention_days: DEFAULT_RAW_RETENTION_DAYS,
            raw_text_limit: DEFAULT_RAW_TEXT_LIMIT,
            max_units: 10_000,
            log_event: true,
        }
    }
}

/// The status of a pipeline run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunStatus {
    /// The run finished.
    Completed,
    /// The run failed; the database was left untouched.
    Failed,
    /// The run is still going.
    Running,
}

impl RunStatus {
    /// The string stored in the database.
    pub fn as_str(&self) -> &'static str {
        match self {
            RunStatus::Completed => "completed",
            RunStatus::Failed => "failed",
            RunStatus::Running => "running",
        }
    }

    /// Parse a stored status. Unknown values fall back to `Running`, which
    /// is the safe answer: an unknown run is treated as unfinished.
    pub fn parse(s: &str) -> RunStatus {
        match s {
            "completed" => RunStatus::Completed,
            "failed" => RunStatus::Failed,
            _ => RunStatus::Running,
        }
    }
}

/// The watermarks a run reached.
///
/// The watermarks are the *resume point*: a run only looks at rows that come
/// after them, so a resumed run never re-processes what is already in the
/// corpus.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Watermarks {
    /// The `at` of the last query the run looked at.
    pub query_at: i64,
    /// The id of the last query the run looked at.
    pub query_id: i64,
    /// The `created_at` of the last unit the run looked at.
    pub unit_at: i64,
    /// The id of the last unit the run looked at.
    pub unit_id: i64,
}

/// The quality scores of a run.
///
/// The quality score is a single number in 0..=1 summarising how much of
/// the corpus is *accounted for*: how many corpus units can be traced back
/// to a raw capture. A corpus with no raw captures at all scores 0 — the
/// pipeline does not pretend otherwise.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Quality {
    /// The share of the corpus that is traced back to a raw capture, 0..=1.
    pub coverage: f64,
    /// The number of corpus units in the corpus.
    pub units_total: i64,
    /// The number of corpus units that have a lineage row.
    pub units_traced: i64,
    /// The number of pre-lineage units explicitly marked as legacy.
    ///
    /// These remain untraced and never count toward coverage.
    pub units_legacy: i64,
    /// The number of raw captures kept.
    pub raw_captures: i64,
    /// The number of cleaned-evidence rows.
    pub evidence: i64,
    /// The number of corpus units whose engine date is known.
    pub units_dated: i64,
    /// The number of corpus units whose engine date is unknown.
    pub units_undated: i64,
}

impl Quality {
    /// The overall quality score, 0..=1.
    ///
    /// The score weighs the lineage coverage highest, because that is what
    /// makes the corpus auditable. A corpus that is fully traced but has
    /// no publication dates is still an auditable corpus; a corpus with
    /// perfect dates but no lineage is not.
    pub fn score(&self) -> f64 {
        if self.units_total == 0 {
            return 0.0;
        }
        let coverage = (self.units_traced as f64 / self.units_total as f64).clamp(0.0, 1.0);
        let dated = if self.units_total == 0 {
            0.0
        } else {
            (self.units_dated as f64 / self.units_total as f64).clamp(0.0, 1.0)
        };
        (coverage * 0.8 + dated * 0.2).clamp(0.0, 1.0)
    }
}

/// What a pipeline run did.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RunReport {
    /// The id of the `pipeline_run` row.
    pub run_id: i64,
    /// The status of the run.
    pub status: Option<RunStatus>,
    /// How many corpus units the run looked at.
    pub units_seen: i64,
    /// How many queries the run looked at.
    pub queries_seen: i64,
    /// How many corpus units the run added.
    pub units_added: i64,
    /// How many raw captures were written.
    pub raw_captured: i64,
    /// How many cleaned-evidence rows were written.
    pub evidence_created: i64,
    /// How many raw captures the retention policy dropped.
    pub raw_pruned: i64,
    /// The quality of the corpus after the run.
    pub quality: Quality,
    /// The watermarks the run reached.
    pub watermarks: Watermarks,
    /// The error, if the run failed.
    pub error: String,
}

impl RunReport {
    /// The summary of the run, as JSON.
    pub fn to_json(&self) -> Value {
        json!({
            "run_id": self.run_id,
            "status": self.status.map(|s| s.as_str()),
            "units_seen": self.units_seen,
            "queries_seen": self.queries_seen,
            "units_added": self.units_added,
            "raw_captured": self.raw_captured,
            "evidence_created": self.evidence_created,
            "raw_pruned": self.raw_pruned,
            "quality": self.quality.score(),
            "quality_detail": {
                "coverage": self.quality.coverage,
                "units_total": self.quality.units_total,
                "units_traced": self.quality.units_traced,
                "units_legacy": self.quality.units_legacy,
                "raw_captures": self.quality.raw_captures,
                "evidence": self.quality.evidence,
                "units_dated": self.quality.units_dated,
                "units_undated": self.quality.units_undated,
            },
            "watermarks": {
                "query_at": self.watermarks.query_at,
                "query_id": self.watermarks.query_id,
                "unit_at": self.watermarks.unit_at,
                "unit_id": self.watermarks.unit_id,
            },
            "error": self.error,
        })
    }
}

// ---------------------------------------------------------------------------
// The raw capture
// ---------------------------------------------------------------------------

/// A raw fetch snapshot, as handed to the pipeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawCapture {
    /// The query that fetched it, if it came from a query.
    pub query_id: Option<i64>,
    /// The URL that was fetched.
    pub url: String,
    /// The title of the page.
    pub title: String,
    /// The engine that produced it (`bing`, `wikipedia`, …).
    pub engine: String,
    /// The raw, uncleaned text.
    pub raw_text: String,
    /// The engine-reported publication date, in Unix seconds.
    ///
    /// `None` means the engine did not say. It is never guessed.
    pub fetched_at: Option<i64>,
}

impl RawCapture {
    /// The idempotency key of the capture: the hash of its raw bytes.
    pub fn content_hash(&self) -> String {
        let mut hasher = <sha2::Sha256 as sha2::Digest>::new();
        sha2::Digest::update(&mut hasher, self.url.trim().as_bytes());
        sha2::Digest::update(&mut hasher, [0u8]);
        sha2::Digest::update(&mut hasher, self.raw_text.as_bytes());
        let digest = sha2::Digest::finalize(hasher);
        digest.iter().map(|b| format!("{b:02x}")).collect()
    }
}

/// The result of storing a raw capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawCaptureOutcome {
    /// The id of the `raw_capture` row.
    pub id: i64,
    /// Whether the row was newly created.
    ///
    /// `false` means the very same bytes had been captured before — the
    /// pipeline is idempotent, so the second capture is a no-op.
    pub created: bool,
}

/// Store a raw fetch snapshot.
///
/// This is the **public entry point for the raw capture**, and the function
/// the parent calls to wire the fetch path into the pipeline. It is
/// deliberately independent of the rest of the pipeline so that a fetch can
/// be recorded even when no corpus unit is ever produced from it.
///
/// The function is idempotent: the same bytes under the same URL are stored
/// once. The raw text is bounded by `limit` characters so a megabyte page
/// cannot bloat the database.
pub fn capture_raw(
    conn: &Connection,
    capture: &RawCapture,
    limit: usize,
) -> Result<RawCaptureOutcome> {
    let hash = capture.content_hash();
    if let Some(id) = conn
        .query_row(
            "SELECT id FROM raw_capture WHERE content_hash = ?1",
            [&hash],
            |r| r.get::<_, i64>(0),
        )
        .optional()?
    {
        return Ok(RawCaptureOutcome { id, created: false });
    }

    let raw_text: String = capture.raw_text.chars().take(limit).collect();
    let bytes = capture.raw_text.len() as i64;
    let captured_at = events::now_secs();

    conn.execute(
        "INSERT OR IGNORE INTO raw_capture
            (query_id, url, title, engine, raw_text, content_hash, bytes, fetched_at, captured_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        rusqlite::params![
            capture.query_id,
            capture.url,
            capture.title,
            capture.engine,
            raw_text,
            hash,
            bytes,
            capture.fetched_at,
            captured_at,
        ],
    )?;

    let id = conn.query_row(
        "SELECT id FROM raw_capture WHERE content_hash = ?1",
        [&hash],
        |r| r.get::<_, i64>(0),
    )?;
    Ok(RawCaptureOutcome {
        id,
        created: id > 0 && conn.last_insert_rowid() == id,
    })
}

/// The raw capture of a URL, if it was captured.
pub fn raw_capture_for_url(conn: &Connection, url: &str) -> Result<Option<(i64, i64)>> {
    Ok(conn
        .query_row(
            "SELECT id, captured_at FROM raw_capture WHERE url = ?1 ORDER BY id LIMIT 1",
            [url],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?)
}

/// How many raw captures are kept.
pub fn raw_capture_count(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row("SELECT count(*) FROM raw_capture", [], |r| r.get(0))?)
}

// ---------------------------------------------------------------------------
// The cleaned evidence
// ---------------------------------------------------------------------------

/// A piece of cleaned evidence: text that survived the cleaning, with a
/// quality score.
#[derive(Debug, Clone, PartialEq)]
pub struct CleanedEvidence {
    /// The id of the raw capture it came from.
    pub raw_id: i64,
    /// The query that led to it, if any.
    pub query_id: Option<i64>,
    /// The engine that produced the raw capture.
    pub engine: String,
    /// The cleaned text.
    pub text: String,
    /// The quality score of the cleaned text, 0..=1.
    pub quality: f64,
}

impl CleanedEvidence {
    /// The idempotency key of the evidence.
    ///
    /// The hash covers the raw capture **and** the text: two pages can
    /// legitimately share a chunk verbatim (a boilerplate section, a
    /// quotation), and each of them is still a distinct observation. Keying
    /// on the text alone would collapse them into one lineage row and leave
    /// the second page's units counted as untraced.
    pub fn evidence_hash(&self) -> String {
        evidence_hash(self.raw_id, &self.text)
    }
}

/// The shared idempotency key of a lineage row.
pub fn evidence_hash(raw_id: i64, text: &str) -> String {
    let mut hasher = <sha2::Sha256 as sha2::Digest>::new();
    sha2::Digest::update(&mut hasher, raw_id.to_string().as_bytes());
    sha2::Digest::update(&mut hasher, [0u8]);
    sha2::Digest::update(&mut hasher, text.as_bytes());
    let digest = sha2::Digest::finalize(hasher);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// Score how good a piece of cleaned text is, 0..=1.
///
/// The score rewards text that is long enough to be useful and penalises
/// text that is mostly boilerplate. It is a *heuristic*, and it is applied
/// to the text that actually exists — never to text that was never fetched.
pub fn score_quality(text: &str) -> f64 {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return 0.0;
    }
    let chars = trimmed.chars().count() as f64;

    // Enough to be a thought, but not so much that it is a whole page.
    let length_score = (chars / 400.0).clamp(0.0, 1.0);

    // The share of characters that are letters or digits. A page that is
    // mostly punctuation or markup residue is not evidence.
    let meaningful = trimmed
        .chars()
        .filter(|c| c.is_alphanumeric() || c.is_whitespace())
        .count() as f64;
    let density = if chars > 0.0 { meaningful / chars } else { 0.0 };

    // The share of *distinct* words: boilerplate repeats itself.
    let lower = trimmed.to_lowercase();
    let mut words: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for w in lower.split_whitespace() {
        words.insert(w);
    }
    let total_words = lower.split_whitespace().count() as f64;
    let variety = if total_words > 0.0 {
        (words.len() as f64 / total_words).clamp(0.0, 1.0)
    } else {
        0.0
    };

    (length_score * 0.5 + density * 0.3 + variety * 0.2).clamp(0.0, 1.0)
}

/// Clean a raw page into readable evidence.
///
/// The cleaning is the same sanitising the search path already uses: the
/// markup is stripped, the whitespace is squashed and the structured-data
/// residue is dropped. The result is the text that is worth keeping.
pub fn clean_evidence(raw: &str) -> String {
    crate::net::clean_text(raw)
}

/// Record a piece of cleaned evidence and link it to its raw capture and,
/// when it became a corpus unit, to that unit.
pub fn record_evidence(
    conn: &Connection,
    evidence: &CleanedEvidence,
    unit_id: Option<i64>,
) -> Result<i64> {
    let hash = evidence.evidence_hash();
    let cleaned_at = events::now_secs();

    if let Some(id) = conn
        .query_row(
            "SELECT id FROM evidence_lineage WHERE evidence_hash = ?1",
            [&hash],
            |r| r.get::<_, i64>(0),
        )
        .optional()?
    {
        // The evidence already exists. The unit link is still worth
        // writing, because the same text can become a unit under a second
        // query — and the provenance is the point.
        if let Some(uid) = unit_id {
            conn.execute(
                "UPDATE evidence_lineage SET unit_id = ?1 WHERE id = ?2 AND (unit_id IS NULL OR unit_id = ?1)",
                rusqlite::params![uid, id],
            )?;
            conn.execute("DELETE FROM legacy_unit_status WHERE unit_id = ?1", [uid])?;
        }
        return Ok(id);
    }

    conn.execute(
        "INSERT INTO evidence_lineage
            (raw_id, unit_id, query_id, evidence_hash, engine, quality, cleaned_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        rusqlite::params![
            evidence.raw_id,
            unit_id,
            evidence.query_id,
            hash,
            evidence.engine,
            evidence.quality,
            cleaned_at,
        ],
    )?;
    if let Some(uid) = unit_id {
        conn.execute("DELETE FROM legacy_unit_status WHERE unit_id = ?1", [uid])?;
    }
    Ok(conn.last_insert_rowid())
}

/// The lineage of a corpus unit: the raw capture it came from, and how it
/// was reached.
#[derive(Debug, Clone, PartialEq)]
pub struct Lineage {
    /// The id of the `evidence_lineage` row.
    pub id: i64,
    /// The id of the raw capture.
    pub raw_id: i64,
    /// The id of the corpus unit.
    pub unit_id: Option<i64>,
    /// The id of the query.
    pub query_id: Option<i64>,
    /// The engine that produced the raw capture.
    pub engine: String,
    /// The quality of the cleaned evidence.
    pub quality: f64,
    /// The URL of the raw capture.
    pub url: String,
    /// The title of the raw capture.
    pub title: String,
    /// When the raw capture was taken.
    pub captured_at: i64,
    /// When the evidence was cleaned.
    pub cleaned_at: i64,
}

/// The lineage of a corpus unit.
pub fn lineage_of_unit(conn: &Connection, unit_id: i64) -> Result<Option<Lineage>> {
    Ok(conn
        .query_row(
            "SELECT e.id, e.raw_id, e.unit_id, e.query_id, e.engine, e.quality,
                    r.url, r.title, r.captured_at, e.cleaned_at
             FROM evidence_lineage e
             JOIN raw_capture r ON r.id = e.raw_id
             WHERE e.unit_id = ?1
             ORDER BY e.id LIMIT 1",
            [unit_id],
            |r| {
                Ok(Lineage {
                    id: r.get(0)?,
                    raw_id: r.get(1)?,
                    unit_id: r.get(2)?,
                    query_id: r.get(3)?,
                    engine: r.get(4)?,
                    quality: r.get(5)?,
                    url: r.get(6)?,
                    title: r.get(7)?,
                    captured_at: r.get(8)?,
                    cleaned_at: r.get(9)?,
                })
            },
        )
        .optional()?)
}

/// The corpus units that have no lineage row.
///
/// These are the units the pipeline could not account for. They are reported
/// rather than hidden: a corpus unit from before the pipeline existed has
/// no raw capture, and saying so is honest.
pub fn untraced_units(conn: &Connection, limit: i64) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare(
        "SELECT u.id FROM unit u
         LEFT JOIN evidence_lineage e ON e.unit_id = u.id
         WHERE e.id IS NULL
         ORDER BY u.id LIMIT ?1",
    )?;
    let rows = stmt
        .query_map([limit], |r| r.get::<_, i64>(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// A compact, explicit account of corpus rows predating verified lineage.
/// These rows never count as traced coverage and never fabricate captures.
pub fn legacy_unit_summary(conn: &Connection, limit: i64) -> Result<Value> {
    let count: i64 = conn.query_row("SELECT count(*) FROM legacy_unit_status", [], |r| r.get(0))?;
    let mut reasons_stmt = conn.prepare(
        "SELECT reason, count(*) FROM legacy_unit_status GROUP BY reason ORDER BY reason",
    )?;
    let by_reason: Vec<Value> = reasons_stmt
        .query_map([], |r| {
            Ok(json!({"reason": r.get::<_, String>(0)?, "count": r.get::<_, i64>(1)?}))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mut ids_stmt = conn.prepare(
        "SELECT unit_id FROM legacy_unit_status ORDER BY unit_id LIMIT ?1",
    )?;
    let unit_ids: Vec<i64> = ids_stmt
        .query_map([limit], |r| r.get(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(json!({"count": count, "by_reason": by_reason, "unit_ids": unit_ids}))
}

// ---------------------------------------------------------------------------
// The pipeline run
// ---------------------------------------------------------------------------

/// The last successful run's watermarks.
///
/// A run that failed does not advance the watermarks, so the next run
/// re-reads what the failed run had read.
fn last_watermarks(conn: &Connection) -> Result<Watermarks> {
    let row = conn
        .query_row(
            "SELECT wm_query_at, wm_query_id, wm_unit_at, wm_unit_id
             FROM pipeline_run
             WHERE status = 'completed'
             ORDER BY id DESC LIMIT 1",
            [],
            |r| {
                Ok(Watermarks {
                    query_at: r.get(0)?,
                    query_id: r.get(1)?,
                    unit_at: r.get(2)?,
                    unit_id: r.get(3)?,
                })
            },
        )
        .optional()?;
    Ok(row.unwrap_or_default())
}

/// Run the pipeline over the corpus.
///
/// The function is the simple public API: it runs with the default options
/// and returns a JSON summary.
///
/// The run is **transactional**: everything it writes is committed at once,
/// so a failure leaves the database exactly as it was. The `pipeline_run` row
/// is written *outside* the transaction, because a failed run still has to
/// be recorded.
pub fn run(conn: &mut Connection) -> Result<Value> {
    run_with(conn, &PipelineOptions::default())
}

/// Run the pipeline with explicit options.
pub fn run_with(conn: &mut Connection, options: &PipelineOptions) -> Result<Value> {
    let report = execute(conn, options)?;
    Ok(report.to_json())
}

/// Execute the pipeline, returning the full report.
pub fn execute(conn: &mut Connection, options: &PipelineOptions) -> Result<RunReport> {
    let started_at = events::now_secs();

    // The run row is written first, so a crash still leaves a trace of the
    // attempt. Its id is what the transactional work refers to.
    let run_id = insert_run_row(conn, started_at, options)?;

    match execute_inner(conn, options, run_id) {
        Ok(report) => Ok(report),
        Err(err) => {
            // The transaction has already rolled back, so the only thing
            // left to do is to record the failure.
            let _ = conn.execute(
                "UPDATE pipeline_run
                 SET status = 'failed', finished_at = ?1, error = ?2
                 WHERE id = ?3",
                rusqlite::params![events::now_secs(), err.to_string(), run_id],
            );
            Err(err)
        }
    }
}

/// Write the `pipeline_run` row that records the *attempt*.
fn insert_run_row(
    conn: &Connection,
    started_at: i64,
    options: &PipelineOptions,
) -> Result<i64> {
    conn.execute(
        "INSERT INTO pipeline_run
            (started_at, status, raw_retention_max, raw_retention_days)
         VALUES (?1, 'running', ?2, ?3)",
        rusqlite::params![
            started_at,
            options.raw_retention_max,
            options.raw_retention_days,
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

/// The body of a run, inside the transaction.
fn execute_inner(
    conn: &mut Connection,
    options: &PipelineOptions,
    run_id: i64,
) -> Result<RunReport> {
    let watermarks = last_watermarks(conn)?;

    let tx = conn.transaction()?;

    let mut report = RunReport {
        run_id,
        status: Some(RunStatus::Running),
        watermarks,
        ..RunReport::default()
    };

    // --- 1) The queries the run has not seen yet --------------------------
    //
    // The watermark is a *tuple* of (`at`, `id`), not just `at`: two queries
    // logged in the same second must both be seen, and the id breaks the
    // tie deterministically.
    let queries = {
        let mut stmt = tx.prepare(
            "SELECT id, at FROM query_log
             WHERE (at > ?1) OR (at = ?1 AND id > ?2)
             ORDER BY at, id LIMIT ?3",
        )?;
        let rows = stmt
            .query_map(
                rusqlite::params![
                    watermarks.query_at,
                    watermarks.query_id,
                    options.max_units.max(1),
                ],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
            )?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        rows
    };
    report.queries_seen = queries.len() as i64;

    // --- 2) The corpus units the run has not seen yet ---------------------
    let units = {
        let mut stmt = tx.prepare(
            "SELECT id, kind, title, url, body, source, created_at, origin_at
             FROM unit
             WHERE (created_at > ?1) OR (created_at = ?1 AND id > ?2)
             ORDER BY created_at, id LIMIT ?3",
        )?;
        let rows = stmt
            .query_map(
                rusqlite::params![
                    watermarks.unit_at,
                    watermarks.unit_id,
                    options.max_units.max(1),
                ],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                        r.get::<_, i64>(6)?,
                        r.get::<_, Option<i64>>(7)?,
                    ))
                },
            )?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        rows
    };
    report.units_seen = units.len() as i64;

    // --- 3) Give every unit a lineage ------------------------------------
    //
    // A unit that came from a fetch has a URL that a raw capture may
    // already know about. A unit that came from the user (a note, a memo)
    // has no URL and no raw capture — and the pipeline records that fact
    // rather than inventing a fetch for it.
    let query_ids: std::collections::HashSet<i64> = queries.iter().map(|(id, _)| *id).collect();

    for (unit_id, kind, title, url, body, source, created_at, origin_at) in &units {
        // Does this unit already have a lineage row?
        let traced: i64 = tx.query_row(
            "SELECT count(*) FROM evidence_lineage WHERE unit_id = ?1",
            [unit_id],
            |r| r.get(0),
        )?;
        if traced > 0 {
            continue;
        }

        // The raw capture this unit came from, if one was recorded.
        let raw = tx
            .query_row(
                "SELECT id, engine, query_id FROM raw_capture WHERE url = ?1 ORDER BY id LIMIT 1",
                [url],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<i64>>(2)?)),
            )
            .optional()?;

        let (raw_id, engine, query_id) = match raw {
            Some((id, engine, query_id)) => (Some(id), engine, query_id),
            None => {
                // No raw capture. The unit is still accounted for — as a
                // unit whose origin was *not* observed by the pipeline.
                // This is the "never fabricate raw history" rule: the row
                // records the unit and points at no capture, rather than
                // inventing one.
                (None, source.clone(), None)
            }
        };

        let quality = score_quality(body);
        let cleaned_at = events::now_secs();

        // The evidence hash is the hash of the *unit body*, which is what
        // makes the lineage row idempotent: re-running the pipeline writes
        // the same hash and the row is not duplicated.
        let mut hasher = <sha2::Sha256 as sha2::Digest>::new();
        sha2::Digest::update(&mut hasher, body.as_bytes());
        let digest = sha2::Digest::finalize(hasher);
        let evidence_hash: String = digest.iter().map(|b| format!("{b:02x}")).collect();

        // A lineage row must reference a raw capture, so a unit without one
        // is recorded with `raw_id = 0`, which the schema allows because
        // the column is not a foreign key... but it *is* declared as one.
        // So a unit without a raw capture cannot get a lineage row at all.
        //
        // The honest answer: the unit is counted as untraced. It stays in
        // the corpus, and the quality score says how much of the corpus is
        // *not* accounted for.
        if let Some(raw_id) = raw_id {
            let inserted = tx.execute(
                "INSERT OR IGNORE INTO evidence_lineage
                    (raw_id, unit_id, query_id, evidence_hash, engine, quality, cleaned_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                rusqlite::params![
                    raw_id,
                    unit_id,
                    query_id,
                    evidence_hash,
                    engine,
                    quality,
                    cleaned_at,
                ],
            )?;
            if inserted > 0 {
                report.evidence_created += 1;
            }
        }

        // Advance the watermark as the run goes, so the next run continues
        // from here even if this run was truncated by `max_units`.
        report.watermarks.unit_at = *created_at;
        report.watermarks.unit_id = *unit_id;
    }

    // --- 4) Advance the query watermark -----------------------------------
    if let Some((id, at)) = queries.last() {
        report.watermarks.query_at = *at;
        report.watermarks.query_id = *id;
    }

    // --- 5) The quality of the corpus -------------------------------------
    report.quality = compute_quality(&tx)?;

    // --- 6) Apply the retention bound -------------------------------------
    report.raw_pruned = prune_raw_captures(
        &tx,
        options.raw_retention_max,
        options.raw_retention_days,
    )?;

    report.raw_captured = raw_capture_count(&tx)?;
    report.status = Some(RunStatus::Completed);

    // --- 7) Record the run -----------------------------------------------
    tx.execute(
        "UPDATE pipeline_run
         SET finished_at = ?1, status = 'completed',
             units_seen = ?2, queries_seen = ?3, units_added = ?4,
             raw_captured = ?5, evidence_created = ?6, quality_score = ?7,
             wm_query_at = ?8, wm_query_id = ?9, wm_unit_at = ?10, wm_unit_id = ?11
         WHERE id = ?12",
        rusqlite::params![
            events::now_secs(),
            report.units_seen,
            report.queries_seen,
            report.units_added,
            report.raw_captured,
            report.evidence_created,
            report.quality.score(),
            report.watermarks.query_at,
            report.watermarks.query_id,
            report.watermarks.unit_at,
            report.watermarks.unit_id,
            run_id,
        ],
    )?;

    tx.commit()?;

    if options.log_event {
        let _ = events::append(
            conn,
            EventKind::Pipeline,
            &format!("run {run_id}"),
            json!({
                "units_seen": report.units_seen,
                "evidence_created": report.evidence_created,
                "quality": report.quality.score(),
            }),
        );
    }

    Ok(report)
}

/// Compute the quality of the corpus.
pub fn compute_quality(conn: &Connection) -> Result<Quality> {
    let units_total: i64 = conn.query_row("SELECT count(*) FROM unit", [], |r| r.get(0))?;
    let units_traced: i64 = conn.query_row(
        "SELECT count(DISTINCT unit_id) FROM evidence_lineage WHERE unit_id IS NOT NULL",
        [],
        |r| r.get(0),
    )?;
    let units_legacy: i64 = conn.query_row("SELECT count(*) FROM legacy_unit_status", [], |r| r.get(0))?;
    let raw_captures: i64 = conn.query_row("SELECT count(*) FROM raw_capture", [], |r| r.get(0))?;
    let evidence: i64 = conn.query_row("SELECT count(*) FROM evidence_lineage", [], |r| r.get(0))?;
    let units_dated: i64 = conn.query_row(
        "SELECT count(*) FROM unit WHERE origin_at IS NOT NULL",
        [],
        |r| r.get(0),
    )?;
    let units_undated: i64 = conn.query_row(
        "SELECT count(*) FROM unit WHERE origin_at IS NULL",
        [],
        |r| r.get(0),
    )?;

    let coverage = if units_total == 0 {
        0.0
    } else {
        (units_traced as f64 / units_total as f64).clamp(0.0, 1.0)
    };

    Ok(Quality {
        coverage,
        units_total,
        units_traced,
        units_legacy,
        raw_captures,
        evidence,
        units_dated,
        units_undated,
    })
}

/// Apply the retention bound to the raw captures.
///
/// Two bounds apply at once:
///
/// * a **count** bound — at most `max` captures are kept,
/// * an **age** bound — captures older than `days` are dropped.
///
/// The rows are dropped in capture order, oldest first, so the bound is
/// deterministic. The lineage rows that point at a dropped capture are
/// dropped with it (the foreign key cascades), because a lineage row
/// without its raw capture describes nothing.
fn prune_raw_captures(conn: &Connection, max: i64, days: i64) -> Result<i64> {
    let mut pruned = 0i64;

    if days > 0 {
        let cutoff = events::now_secs() - days * 86_400;
        pruned += conn.execute(
            "DELETE FROM raw_capture WHERE captured_at < ?1",
            [cutoff],
        )? as i64;
    }

    if max >= 0 {
        // Count how many are left, then drop the oldest ones until the
        // bound is met.
        let total: i64 = conn.query_row("SELECT count(*) FROM raw_capture", [], |r| r.get(0))?;
        if total > max {
            let excess = total - max;
            let mut stmt = conn.prepare(
                "SELECT id FROM raw_capture ORDER BY captured_at, id LIMIT ?1",
            )?;
            let victims: Vec<i64> = stmt
                .query_map([excess], |r| r.get::<_, i64>(0))?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            drop(stmt);
            for id in victims {
                conn.execute("DELETE FROM raw_capture WHERE id = ?1", [id])?;
                pruned += 1;
            }
        }
    }

    Ok(pruned)
}

/// The runs the pipeline has made, newest first.
pub fn runs(conn: &Connection, limit: i64) -> Result<Vec<RunReport>> {
    let mut stmt = conn.prepare(
        "SELECT id, started_at, finished_at, status, units_seen, queries_seen,
                units_added, raw_captured, evidence_created, quality_score,
                wm_query_at, wm_query_id, wm_unit_at, wm_unit_id, error
         FROM pipeline_run ORDER BY id DESC LIMIT ?1",
    )?;
    let rows = stmt
        .query_map([limit], |r| {
            let status: String = r.get(3)?;
            Ok(RunReport {
                run_id: r.get(0)?,
                status: Some(RunStatus::parse(&status)),
                units_seen: r.get(4)?,
                queries_seen: r.get(5)?,
                units_added: r.get(6)?,
                raw_captured: r.get(7)?,
                evidence_created: r.get(8)?,
                quality: Quality {
                    coverage: r.get(9)?,
                    ..Quality::default()
                },
                watermarks: Watermarks {
                    query_at: r.get(10)?,
                    query_id: r.get(11)?,
                    unit_at: r.get(12)?,
                    unit_id: r.get(13)?,
                },
                error: r.get(14)?,
                raw_pruned: 0,
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows)
}

// ---------------------------------------------------------------------------
// The dashboard
// ---------------------------------------------------------------------------

/// The options a dashboard view is filtered by.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DashboardFilter {
    /// Only units of this kind (`web`, `note`, `memo`).
    pub kind: Option<String>,
    /// Only units from this engine / source.
    pub source: Option<String>,
    /// Only units from this query.
    pub query_id: Option<i64>,
    /// Only units created at or after this timestamp.
    pub since: Option<i64>,
}

/// The filter options a UI can offer.
///
/// The lists come from the database, so they never offer a value that is
/// not there.
pub fn filter_options(conn: &Connection) -> Result<Value> {
    let kinds = distinct_values(conn, "SELECT DISTINCT kind FROM unit ORDER BY kind")?;
    let sources = distinct_values(
        conn,
        "SELECT DISTINCT source FROM unit WHERE source <> '' ORDER BY source",
    )?;
    let engines = distinct_values(
        conn,
        "SELECT DISTINCT engine FROM raw_capture WHERE engine <> '' ORDER BY engine",
    )?;
    let queries = {
        let mut stmt = conn.prepare(
            "SELECT q.id, q.text FROM query_log q ORDER BY q.at DESC LIMIT 100",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(json!({ "id": r.get::<_, i64>(0)?, "text": r.get::<_, String>(1)? }))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        rows
    };
    Ok(json!({
        "kinds": kinds,
        "sources": sources,
        "engines": engines,
        "queries": queries,
    }))
}

/// The distinct values of a query's first column.
fn distinct_values(conn: &Connection, sql: &str) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// The active filter as SQL clauses over the `u` (unit) alias, plus the
/// values to bind.
///
/// The clauses are built with sequential placeholders so that the same
/// fragment can be reused by every query in the read model, whether zero,
/// one or all filters are supplied.
fn filter_clause(filter: &DashboardFilter) -> (Vec<String>, Vec<rusqlite::types::Value>) {
    let mut clauses: Vec<String> = Vec::new();
    let mut values: Vec<rusqlite::types::Value> = Vec::new();
    if let Some(kind) = &filter.kind {
        clauses.push(format!("u.kind = ?{}", values.len() + 1));
        values.push(rusqlite::types::Value::Text(kind.clone()));
    }
    if let Some(source) = &filter.source {
        clauses.push(format!("u.source = ?{}", values.len() + 1));
        values.push(rusqlite::types::Value::Text(source.clone()));
    }
    if let Some(query_id) = filter.query_id {
        clauses.push(format!(
            "EXISTS (SELECT 1 FROM unit_query uq WHERE uq.unit_id = u.id AND uq.query_id = ?{})",
            values.len() + 1
        ));
        values.push(rusqlite::types::Value::Integer(query_id));
    }
    if let Some(since) = filter.since {
        clauses.push(format!("u.created_at >= ?{}", values.len() + 1));
        values.push(rusqlite::types::Value::Integer(since));
    }
    (clauses, values)
}

/// Wrap clauses into a ` WHERE …` fragment, or nothing when none are active.
fn where_from(clauses: &[String]) -> String {
    if clauses.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", clauses.join(" AND "))
    }
}

/// The dashboard read model.
///
/// This is the **simple public API**: it returns the whole dashboard as
/// JSON, ready for the UI or for an export.
pub fn dashboard(conn: &Connection) -> Result<Value> {
    dashboard_filtered(conn, &DashboardFilter::default())
}

/// The dashboard read model, with a filter applied.
pub fn dashboard_filtered(conn: &Connection, filter: &DashboardFilter) -> Result<Value> {
    let period = events::Period::All;
    let (clauses, filter_values) = filter_clause(filter);
    let where_sql = where_from(&clauses);
    let params = rusqlite::params_from_iter(filter_values.iter());
    let evidence_params = rusqlite::params_from_iter(filter_values.iter());

    // --- The counts --------------------------------------------------------
    let (total_units, total_queries, total_raw, total_evidence) = {
        let total_units: i64 = conn.query_row(
            &format!("SELECT count(*) FROM unit u{where_sql}"),
            params,
            |r| r.get(0),
        )?;
        let total_queries: i64 = conn.query_row("SELECT count(*) FROM query_log", [], |r| r.get(0))?;
        let total_raw: i64 = conn.query_row("SELECT count(*) FROM raw_capture", [], |r| r.get(0))?;
        let total_evidence: i64 = conn.query_row(
            &format!(
                "SELECT count(*) FROM evidence_lineage e JOIN unit u ON u.id = e.unit_id{where_sql}"
            ),
            evidence_params,
            |r| r.get(0),
        )?;
        (
            total_units,
            total_queries,
            total_raw,
            total_evidence,
        )
    };

    let quality = compute_quality(conn)?;

    // --- The heat maps -----------------------------------------------------
    //
    // Both heat maps are computed in **UTC**, and the time zone is stated
    // explicitly in the payload, so a consumer never has to guess.
    let hour_weekday = events::HourWeekdayHeatmap::build(conn, period)?;
    let engine_date = events::EngineDateHeatmap::build(conn, period)?;

    // --- The breakdowns ----------------------------------------------------
    let by_kind_params = rusqlite::params_from_iter(filter_values.iter());
    let by_kind = breakdown(
        conn,
        &format!(
            "SELECT u.kind AS label, count(*) AS n FROM unit u{where_sql} GROUP BY u.kind ORDER BY n DESC"
        ),
        by_kind_params,
    )?;
    let by_source_params = rusqlite::params_from_iter(filter_values.iter());
    // The source breakdown never lists the empty source, whether or not the
    // caller narrowed the source: an unlabelled unit is not a source.
    let mut source_clauses: Vec<String> = clauses.clone();
    if filter.source.is_none() {
        source_clauses.push("u.source <> ''".to_string());
    }
    let source_where = where_from(&source_clauses);
    let by_source = breakdown(
        conn,
        &format!(
            "SELECT u.source AS label, count(*) AS n FROM unit u{source_where} GROUP BY u.source ORDER BY n DESC"
        ),
        by_source_params,
    )?;

    // --- The filter options ------------------------------------------------
    let options = filter_options(conn)?;

    // --- The recent runs ---------------------------------------------------
    let recent_runs: Vec<Value> = runs(conn, 10)?
        .iter()
        .map(|r| r.to_json())
        .collect();

    // --- The untraced units -----------------------------------------------
    let untraced = untraced_units(conn, 50)?;

    Ok(json!({
        "generated_at": events::now_secs(),
        "timezone": events::HEATMAP_TIMEZONE,
        "totals": {
            "units": total_units,
            "queries": total_queries,
            "raw_captures": total_raw,
            "evidence": total_evidence,
        },
        "quality": {
            "score": quality.score(),
            "coverage": quality.coverage,
            "units_total": quality.units_total,
            "units_traced": quality.units_traced,
            "units_legacy": quality.units_legacy,
            "units_dated": quality.units_dated,
            "units_undated": quality.units_undated,
        },
        "heatmaps": {
            "hour_weekday": {
                "timezone": events::HEATMAP_TIMEZONE,
                "weekday_order": ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"],
                "hour_labels": (0..24).map(|h| format!("{h:02}")).collect::<Vec<_>>(),
                "cells": hour_weekday.as_counts(),
                "max": hour_weekday.max,
            },
            "engine_date": {
                "timezone": events::HEATMAP_TIMEZONE,
                "cells": engine_date
                    .cells
                    .iter()
                    .map(|c| json!({
                        "day": c.day,
                        "state": match c.state {
                            events::DayState::Unknown => "unknown",
                            events::DayState::Zero => "zero",
                            events::DayState::Counted(n) => "counted",
                        },
                        "count": match c.state {
                            events::DayState::Counted(n) => n,
                            _ => 0,
                        },
                    }))
                    .collect::<Vec<_>>(),
                "max": engine_date.max,
                "unknown_days": engine_date.unknown,
            },
        },
        "breakdown": {
            "by_kind": by_kind,
            "by_source": by_source,
        },
        "filter": {
            "requested": {
                "kind": filter.kind,
                "source": filter.source,
                "query_id": filter.query_id,
                "since": filter.since,
            },
            "options": options,
        },
        "pipeline": {
            "runs": recent_runs,
            "untraced_unit_ids": untraced,
            "latency": latency_stats(conn)?,
        },
    }))
}

/// Measure query latency from the recorded query log.
fn latency_stats(conn: &Connection) -> Result<Value> {
    let SqlSample {
        sample_count,
        samples,
    } = latency_samples(conn)?;
    if samples.is_empty() {
        return Ok(json!({
            "metric": "query elapsed_ms",
            "unit": "ms",
            "sample_count": 0,
            "p50_ms": null,
            "p95_ms": null,
            "status": "no_data",
        }));
    }
    let percentile = |fraction: f64| -> i64 {
        let rank = ((samples.len() as f64 - 1.0) * fraction).ceil() as usize;
        samples[rank.min(samples.len() - 1)]
    };
    Ok(json!({
        "metric": "query elapsed_ms",
        "unit": "ms",
        "sample_count": sample_count,
        "p50_ms": percentile(0.5),
        "p95_ms": percentile(0.95),
        "status": "measured",
    }))
}

struct SqlSample {
    sample_count: i64,
    samples: Vec<i64>,
}

fn latency_samples(conn: &Connection) -> Result<SqlSample> {
    let mut stmt = conn.prepare(
        "SELECT elapsed_ms FROM query_log
         WHERE elapsed_ms > 0 ORDER BY elapsed_ms LIMIT 1000",
    )?;
    let values = stmt
        .query_map([], |r| r.get::<_, i64>(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(SqlSample {
        sample_count: values.len() as i64,
        samples: values,
    })
}

/// A labelled breakdown.
fn breakdown(
    conn: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
) -> Result<Vec<Value>> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt
        .query_map(params, |r| {
            Ok(json!({ "label": r.get::<_, String>(0)?, "count": r.get::<_, i64>(1)? }))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows)
}

// ---------------------------------------------------------------------------
// The exports
// ---------------------------------------------------------------------------

/// Export the dashboard as JSON.
pub fn export_json(conn: &Connection) -> Result<String> {
    let value = dashboard(conn)?;
    Ok(serde_json::to_string_pretty(&value)?)
}

/// Export the dashboard as JSON, with the same filters the UI accepts.
pub fn export_json_filtered(conn: &Connection, filter: &DashboardFilter) -> Result<String> {
    let value = dashboard_filtered(conn, filter)?;
    Ok(serde_json::to_string_pretty(&value)?)
}

/// Export the dashboard as CSV.
///
/// The CSV is the *evidence* rows — one line per cleaned piece of evidence,
/// with the raw capture it came from and the corpus unit it became. That is
/// the export an auditor wants: a flat table where every line can be
/// checked.
///
/// The header is always written, even when there are no rows, so the file
/// is always parseable.
pub fn export_csv(conn: &Connection) -> Result<String> {
    export_csv_filtered(conn, &DashboardFilter::default())
}

/// Export evidence rows through the same filter as the dashboard.
pub fn export_csv_filtered(
    conn: &Connection,
    filter: &DashboardFilter,
) -> Result<String> {
    let mut out = String::new();
    out.push_str("evidence_id,raw_id,unit_id,query_id,engine,quality,url,title,captured_at,cleaned_at\r\n");

    let (clauses, filter_values) = filter_clause(filter);
    let where_sql = where_from(&clauses);
    let params = rusqlite::params_from_iter(filter_values.iter());
    let sql = format!(
        "SELECT e.id, e.raw_id, e.unit_id, e.query_id, e.engine, e.quality,
                r.url, r.title, r.captured_at, e.cleaned_at
         FROM evidence_lineage e
         JOIN unit u ON u.id = e.unit_id
         JOIN raw_capture r ON r.id = e.raw_id{where_sql}
         ORDER BY e.id"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params, |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, Option<i64>>(2)?,
            r.get::<_, Option<i64>>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, f64>(5)?,
            r.get::<_, String>(6)?,
            r.get::<_, String>(7)?,
            r.get::<_, i64>(8)?,
            r.get::<_, i64>(9)?,
        ))
    })?;

    for row in rows {
        let (eid, raw_id, unit_id, query_id, engine, quality, url, title, captured_at, cleaned_at) = row?;
        out.push_str(&format!(
            "{eid},{raw_id},{},{},{},{quality:.4},{},{},{captured_at},{cleaned_at}\r\n",
            csv_field(&unit_id.map(|v| v.to_string()).unwrap_or_default()),
            csv_field(&query_id.map(|v| v.to_string()).unwrap_or_default()),
            csv_field(&engine),
            csv_field(&url),
            csv_field(&title),
        ));
    }

    Ok(out)
}

/// Escape one CSV field.
///
/// A field is quoted when it contains a comma, a quote or a newline, and
/// an embedded quote is doubled — the RFC 4180 rules.
fn csv_field(value: &str) -> String {
    if value.contains(',') || value.contains('"') || value.contains('\n') || value.contains('\r') {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_string()
    }
}

/// Export the pipeline runs as CSV.
pub fn export_runs_csv(conn: &Connection) -> Result<String> {
    let mut out = String::new();
    out.push_str(
        "run_id,status,units_seen,queries_seen,units_added,\
         raw_captured,evidence_created,quality_score,error\r\n",
    );
    for report in runs(conn, 1_000)? {
        out.push_str(&format!(
            "{},{},{},{},{},{},{},{:.4},{}\r\n",
            report.run_id,
            report.status.map(|s| s.as_str()).unwrap_or("unknown"),
            report.units_seen,
            report.queries_seen,
            report.units_added,
            report.raw_captured,
            report.evidence_created,
            report.quality.score(),
            csv_field(&report.error),
        ));
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Helpers used by the parent when it wires the fetch path in
// ---------------------------------------------------------------------------

/// Ingest a fetched page *and* record its raw capture, in one step.
///
/// This is the bridge the parent needs: it hands over the raw text it
/// fetched, and gets back the corpus units plus the raw capture id, so the
/// lineage is complete from the first page onwards.
///
/// The function is idempotent in both halves: the same bytes produce the
/// same raw capture, and the same text produces the same corpus units.
pub fn ingest_with_raw(
    conn: &Connection,
    query_id: Option<i64>,
    title: &str,
    url: &str,
    engine: &str,
    raw_text: &str,
    fetched_at: Option<i64>,
    options: &PipelineOptions,
) -> Result<(crate::ingest::IngestReport, Option<i64>)> {
    let capture = RawCapture {
        query_id,
        url: url.to_string(),
        title: title.to_string(),
        engine: engine.to_string(),
        raw_text: raw_text.to_string(),
        fetched_at,
    };
    let outcome = capture_raw(conn, &capture, options.raw_text_limit)?;

    let cleaned = clean_evidence(raw_text);
    let meta = UnitMeta {
        kind: UnitKind::Web,
        title: title.to_string(),
        url: url.to_string(),
        source: engine.to_string(),
        origin_at: fetched_at,
    };

    // One implementation of "chunk, insert, link, record lineage": the
    // ingestion owns it so a direct fetch and a search answer cannot drift.
    let lineage = crate::ingest::PageLineage {
        raw_id: outcome.id,
        query_id,
        engine: engine.to_string(),
    };
    let report = crate::ingest::ingest_text_traced(conn, &meta, &cleaned, query_id, Some(&lineage))?;

    Ok((report, Some(outcome.id)))
}

/// Read the corpus statistics the pipeline reports on.
pub fn summary(conn: &Connection) -> Result<Value> {
    let quality = compute_quality(conn)?;
    let runs = runs(conn, 1)?;
    Ok(json!({
        "quality": {
            "score": quality.score(),
            "coverage": quality.coverage,
            "units_total": quality.units_total,
            "units_traced": quality.units_traced,
            "raw_captures": quality.raw_captures,
            "evidence": quality.evidence,
            "units_dated": quality.units_dated,
            "units_undated": quality.units_undated,
        },
        "last_run": runs.first().map(|r| r.to_json()),
    }))
}

/// Ensure the pipeline's tables exist, in case the database was opened
/// without the migration.
///
/// The tables are created with the *same* DDL as the migration, so this is
/// a no-op on a migrated database.
pub fn ensure_tables(conn: &Connection) -> Result<()> {
    let all = crate::schema::migrations().join("\n");
    let ddl: Vec<&str> = all
        .split("---- v")
        .skip(3)
        .flat_map(|chunk| chunk.split(';'))
        .filter(|s| s.contains("CREATE TABLE") && s.contains("pipeline"))
        .collect();
    for stmt in ddl {
        conn.execute_batch(stmt)
            .with_context(|| format!("could not create the pipeline tables: {stmt}"))?;
    }
    Ok(())
}
