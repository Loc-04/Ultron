//! Ingestion — turning raw text into corpus units with provenance.
//!
//! The ingestion path is the only way content enters the corpus, and it is
//! used by three different callers:
//!
//! * **forward search** — every page the metasearch engine fetched,
//! * **notes** — something the user typed,
//! * **memos** — something the user dictated.
//!
//! All three share the same contract:
//!
//! 1. the text is split into sentence-aligned, overlapping chunks,
//! 2. each chunk is inserted idempotently (keyed on its content hash),
//! 3. the chunks are linked back to the query that surfaced them.
//!
//! Step 3 is what makes the corpus feel like *your* memory: a reverse search
//! can answer "which query found this?" for every hit.

use anyhow::Result;
use rusqlite::Connection;

use crate::events;
use crate::schema::{EventKind, UnitKind};
use crate::unit::{self, UnitMeta, CHUNK_OVERLAP, CHUNK_TARGET};

/// What an ingestion run produced.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IngestReport {
    /// How many chunks were created.
    pub inserted: usize,
    /// How many chunks already existed.
    pub duplicates: usize,
    /// The ids of the chunks that now exist (created or pre-existing).
    pub unit_ids: Vec<i64>,
    /// How many chunks got an embedding written.
    ///
    /// Zero when the embedding model is not installed — which is the
    /// normal case on a fresh machine, and never a reason for the
    /// ingestion to fail.
    pub embedded: usize,
    /// Why the embeddings could not be written, if they could not be.
    ///
    /// This is a *report*, not an error: the lexical corpus is complete
    /// and usable even when the semantic channel is unavailable.
    pub embedding_error: Option<String>,
}

impl IngestReport {
    /// How many distinct units the run touched.
    pub fn total(&self) -> usize {
        self.unit_ids.len()
    }

    /// Whether the semantic channel covered the run.
    ///
    /// `false` means the units are stored but not embedded: the corpus
    /// still answers a lexical search, and a later backfill can cover it.
    pub fn is_embedded(&self) -> bool {
        self.embedding_error.is_none() && self.embedded > 0
    }
}

/// Ingest a piece of text as one or more corpus units.
///
/// `query_id` is the id of the `query_log` row that led to this content. It
/// is `None` for content the user created directly (a note typed by hand),
/// because no query surfaced it.
///
/// This is the **untraced** path: notes and memos have no raw capture to
/// point at, so no lineage row is written. Fetched pages use
/// [`ingest_text_traced`] instead.
pub fn ingest_text(
    conn: &Connection,
    meta: &UnitMeta,
    text: &str,
    query_id: Option<i64>,
) -> Result<IngestReport> {
    ingest_text_traced(conn, meta, text, query_id, None)
}

/// A raw capture that a page's chunks can be traced back to.
///
/// The raw capture is the evidence that the cleaned corpus was derived from
/// something that was really fetched, so the lineage row points at it. Both
/// halves are written by the ingestion itself, in the caller's transaction,
/// so a corpus unit can never exist without the bytes it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageLineage {
    /// The `raw_capture` row the page's text was stored as.
    pub raw_id: i64,
    /// The query that fetched the page, if one did.
    pub query_id: Option<i64>,
    /// The engine that returned the page (`bing`, `wikipedia`, …).
    pub engine: String,
}

/// Ingest a piece of text, recording the lineage of every chunk.
///
/// When `lineage` is given, each chunk gets an `evidence_lineage` row linking
/// the raw capture, the query and the corpus unit it became. That is what
/// makes `/api/dashboard` report a real coverage instead of zero: a unit is
/// either traced to bytes that exist, or it is counted as untraced.
pub fn ingest_text_traced(
    conn: &Connection,
    meta: &UnitMeta,
    text: &str,
    query_id: Option<i64>,
    lineage: Option<&PageLineage>,
) -> Result<IngestReport> {
    let chunks = unit::chunk_text(text, CHUNK_TARGET, CHUNK_OVERLAP);
    let mut report = IngestReport::default();

    for chunk in chunks {
        // The chunk title is the document title; the body is the chunk.
        let chunk_meta = UnitMeta {
            kind: meta.kind,
            title: meta.title.clone(),
            url: meta.url.clone(),
            source: meta.source.clone(),
            origin_at: meta.origin_at,
        };
        let (id, created) = unit::insert_or_get(conn, &chunk_meta, &chunk)?;
        if created {
            report.inserted += 1;
        } else {
            report.duplicates += 1;
        }
        report.unit_ids.push(id);

        // Provenance. The link is written even for a pre-existing chunk,
        // because the same page can legitimately be found by two queries.
        if let Some(qid) = query_id {
            link_query(conn, id, qid)?;
        }

        // The lineage is written for the same reason: the chunk may already
        // exist from an earlier fetch, and this fetch is still where *this*
        // copy came from.
        if let Some(lineage) = lineage {
            let evidence = crate::pipeline::CleanedEvidence {
                raw_id: lineage.raw_id,
                query_id: lineage.query_id,
                engine: lineage.engine.clone(),
                quality: crate::pipeline::score_quality(&chunk),
                text: chunk.clone(),
            };
            crate::pipeline::record_evidence(conn, &evidence, Some(id))?;
        }
    }

    Ok(report)
}

/// Link a unit to the query that surfaced it.
pub fn link_query(conn: &Connection, unit_id: i64, query_id: i64) -> Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO unit_query(unit_id, query_id) VALUES (?1, ?2)",
        rusqlite::params![unit_id, query_id],
    )?;
    Ok(())
}

/// Write the embedding of a unit, if an embedder is available.
///
/// The function is **best effort by design**. A missing model, a broken
/// ONNX runtime or a failed inference must never fail the ingestion: the
/// lexical corpus is the product's foundation, and the semantic channel
/// is an enhancement on top of it (anti-goal A3 — a missing model
/// degrades the feature, it never crashes the app).
///
/// The failure is *reported* through the return value, so the caller can
/// show "the semantic channel is off" instead of silently pretending the
/// corpus is embedded.
pub fn embed_unit(
    conn: &Connection,
    unit_id: i64,
    embedder: Option<&mut crate::embed::Embedder>,
    report: &mut IngestReport,
) {
    let Some(embedder) = embedder else {
        return;
    };
    let body: String = match conn.query_row("SELECT body FROM unit WHERE id = ?1", [unit_id], |r| {
        r.get(0)
    }) {
        Ok(body) => body,
        Err(e) => {
            report.embedding_error.get_or_insert_with(|| format!("could not read the unit: {e}"));
            return;
        }
    };
    match embedder.embed(&body) {
        Ok(vector) => {
            if let Err(e) = crate::embed::store(conn, unit_id, embedder.model_name(), &vector) {
                report.embedding_error.get_or_insert_with(|| format!("could not store the embedding: {e}"));
            } else {
                report.embedded += 1;
            }
        }
        Err(e) => {
            report
                .embedding_error
                .get_or_insert_with(|| format!("the embedding model failed: {e}"));
        }
    }
}
pub fn log_query(
    conn: &Connection,
    text: &str,
    mode: &str,
    result_count: usize,
    elapsed_ms: u64,
) -> Result<i64> {
    let at = events::now_secs();
    conn.execute(
        "INSERT INTO query_log(text, at, mode, result_count, elapsed_ms)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        rusqlite::params![text, at, mode, result_count as i64, elapsed_ms as i64],
    )?;
    Ok(conn.last_insert_rowid())
}

/// Ingest a note the user typed.
pub fn ingest_note(conn: &Connection, title: &str, text: &str) -> Result<IngestReport> {
    let meta = UnitMeta {
        kind: UnitKind::Note,
        title: title.to_string(),
        url: String::new(),
        source: "user".into(),
        origin_at: None,
    };
    let report = ingest_text(conn, &meta, text, None)?;
    events::append(conn, EventKind::Note, title, serde_json::json!({ "units": report.total() }))?;
    Ok(report)
}

/// Ingest a voice memo the user dictated.
pub fn ingest_memo(conn: &Connection, text: &str) -> Result<IngestReport> {
    let title = first_line_summary(text);
    let meta = UnitMeta {
        kind: UnitKind::Memo,
        title,
        url: String::new(),
        source: "voice".into(),
        origin_at: None,
    };
    let report = ingest_text(conn, &meta, text, None)?;
    events::append(conn, EventKind::Memo, &meta.title, serde_json::json!({ "units": report.total() }))?;
    Ok(report)
}

/// A short title for a memo: its first line, truncated.
fn first_line_summary(text: &str) -> String {
    let first = text.lines().next().unwrap_or("").trim();
    crate::search::truncate(first, 60)
}

/// Ingest the pages a forward search returned.
///
/// `pages` is a list of `(title, url, body)`. Each page is chunked and stored
/// with provenance pointing at `query_id`.
///
/// # The semantic channel
///
/// This function stores the pages **lexically**. When the embedding model
/// is installed, use [`ingest_pages_with_embeddings`] instead: it writes
/// the embeddings of the new chunks as it goes, so the corpus is searchable
/// by meaning from the moment it is written.
///
/// The lexical ingestion never depends on the embedding model. A machine
/// without the model still gets a complete, usable corpus — the semantic
/// channel is simply off, and [`crate::embed::backfill_embeddings`] can
/// cover the corpus later.
pub fn ingest_pages(
    conn: &Connection,
    pages: &[(String, String, String)],
    source: &str,
    query_id: Option<i64>,
) -> Result<IngestReport> {
    ingest_pages_with_embeddings(conn, pages, source, query_id, None)
}

/// Ingest the pages a forward search returned, embedding them on the way.
///
/// `embedder` is `None` when the embedding model is not installed. The
/// ingestion then behaves exactly like [`ingest_pages`] — the pages are
/// stored, the report says nothing was embedded, and **nothing fails**.
///
/// When an embedder *is* given, every chunk that the ingestion touched —
/// the new ones *and* the ones that already existed — gets its embedding
/// written. The already-existing ones need it too: a page that was
/// ingested before the model was installed is invisible to the semantic
/// channel until it is covered.
pub fn ingest_pages_with_embeddings(
    conn: &Connection,
    pages: &[(String, String, String)],
    source: &str,
    query_id: Option<i64>,
    mut embedder: Option<&mut crate::embed::Embedder>,
) -> Result<IngestReport> {
    let mut total = IngestReport::default();
    for (title, url, body) in pages {
        let meta = UnitMeta {
            kind: UnitKind::Web,
            title: title.clone(),
            url: url.clone(),
            source: source.to_string(),
            origin_at: None,
        };

        // The fetched bytes are stored *before* the chunks, so every unit
        // this page produces can be traced to something that really came
        // back from the network. A store failure here is a database fault,
        // not a missing optimisation: it fails the ingestion instead of
        // leaving untraceable units behind.
        //
        // The snapshot is bounded (`DEFAULT_RAW_TEXT_LIMIT`), and the bound
        // is recorded on the row (`bytes`), so a truncated snapshot is
        // visible rather than silent.
        let lineage = if body.trim().is_empty() {
            None
        } else {
            let capture = crate::pipeline::RawCapture {
                query_id,
                url: url.clone(),
                title: title.clone(),
                engine: source.to_string(),
                raw_text: body.clone(),
                fetched_at: meta.origin_at,
            };
            let outcome = crate::pipeline::capture_raw(
                conn,
                &capture,
                crate::pipeline::DEFAULT_RAW_TEXT_LIMIT,
            )?;
            Some(PageLineage {
                raw_id: outcome.id,
                query_id,
                engine: source.to_string(),
            })
        };

        let report = ingest_text_traced(conn, &meta, body, query_id, lineage.as_ref())?;
        total.inserted += report.inserted;
        total.duplicates += report.duplicates;
        total.unit_ids.extend(report.unit_ids.clone());

        // The embeddings are written after the chunk, so the body is
        // already in the database.
        if embedder.is_some() {
            for unit_id in &report.unit_ids {
                embed_unit(conn, *unit_id, embedder.as_deref_mut(), &mut total);
            }
        }
        if let Some(error) = &report.embedding_error {
            total.embedding_error.get_or_insert_with(|| error.clone());
        }
    }
    if total.inserted > 0 {
        events::append(
            conn,
            EventKind::Capture,
            source,
            serde_json::json!({
                "units": total.inserted,
                "duplicates": total.duplicates,
                "embedded": total.embedded,
            }),
        )?;
    }
    Ok(total)
}

/// The outcome of storing one forward search in the corpus.
#[derive(Debug, Clone, Default)]
pub struct SearchIngest {
    /// The id of the `query_log` row, if the query was logged.
    pub query_id: Option<i64>,
    /// What the ingestion produced.
    pub report: IngestReport,
    /// The number of pages that were handed to the ingestion.
    pub pages: usize,
}

impl SearchIngest {
    /// Whether anything at all was stored.
    pub fn is_empty(&self) -> bool {
        self.pages == 0
    }
}

/// Store the result of a forward search in the corpus.
///
/// This is the **single entry point** through which the live web enters the
/// corpus. Both the graphical interface and the command line call it, so the
/// corpus grows identically no matter how Ultron is driven.
///
/// The order matters:
///
/// 1. the query is written to `query_log` first, because
/// 2. the pages are chunked into units and linked to that query in
///    `unit_query`, which is what lets a reverse hit answer *"which query
///    found this?"*.
///
/// The pages are stored **lexically**. Use [`ingest_search_with_embeddings`]
/// to also write the embeddings.
pub fn ingest_search(
    conn: &Connection,
    query: &str,
    pages: &[(String, String, String)],
    source: &str,
    result_count: usize,
    elapsed_ms: u64,
) -> Result<SearchIngest> {
    ingest_search_with_embeddings(
        conn,
        query,
        pages,
        source,
        result_count,
        elapsed_ms,
        None,
    )
}

/// Store the result of a forward search in the corpus, embedding it.
///
/// `embedder` is `None` when the embedding model is not installed. The
/// ingestion then behaves exactly like [`ingest_search`]: the pages are
/// stored, the report says nothing was embedded, and **nothing fails**.
///
/// A missing model is a *configuration*, not an error. The corpus is
/// complete and lexically searchable either way, and
/// [`crate::embed::backfill_embeddings`] can cover it later.
pub fn ingest_search_with_embeddings(
    conn: &Connection,
    query: &str,
    pages: &[(String, String, String)],
    source: &str,
    result_count: usize,
    elapsed_ms: u64,
    embedder: Option<&mut crate::embed::Embedder>,
) -> Result<SearchIngest> {
    // The query is logged even when nothing was found: "what did the user
    // look for and what came back" is exactly the kind of thing the
    // dashboard reports.
    let query_id = log_query(conn, query, "web", result_count, elapsed_ms)?;
    events::append(
        conn,
        EventKind::Search,
        query,
        serde_json::json!({
            "results": result_count,
            "elapsed_ms": elapsed_ms,
            "engines": source,
        }),
    )?;

    let report = ingest_pages_with_embeddings(conn, pages, source, Some(query_id), embedder)?;
    Ok(SearchIngest {
        query_id: Some(query_id),
        report,
        pages: pages.len(),
    })
}

/// Store a finished search answer in the corpus.
///
/// This is the bridge between the *live web* and the *corpus*: the answer
/// knows which pages were read, and the corpus turns those pages into
/// retrievable units with provenance.
pub fn ingest_answer(
    conn: &Connection,
    query: &str,
    answer: &crate::search::Answer,
) -> Result<SearchIngest> {
    let pages: Vec<(String, String, String)> = answer
        .pages
        .iter()
        .map(|p| (p.title.clone(), p.url.clone(), p.text.clone()))
        .collect();

    // The engine that produced the result is the origin of the corpus unit.
    // Several engines may have contributed, so they are joined.
    let source = if answer.engines_used.is_empty() {
        "web".to_string()
    } else {
        answer.engines_used.join("+")
    };

    ingest_search(
        conn,
        query,
        &pages,
        &source,
        answer.citations.len(),
        answer.elapsed_ms as u64,
    )
}

/// Store a finished search answer in the corpus, embedding it on the way.
///
/// This is the same as [`ingest_answer`], except that the chunks are
/// embedded as they are written — but only when the embedding model is
/// actually installed.
///
/// The model is loaded from the models directory. If it is not installed,
/// or if it fails to load, the function falls back to the plain lexical
/// ingestion and reports the reason in
/// [`IngestReport::embedding_error`]. **The ingestion never fails because
/// of the embedding model**: the corpus is the product, the semantic
/// channel is an enhancement.
pub fn ingest_answer_with_embeddings(
    conn: &Connection,
    query: &str,
    answer: &crate::search::Answer,
    models_dir: &std::path::Path,
) -> Result<SearchIngest> {
    let pages: Vec<(String, String, String)> = answer
        .pages
        .iter()
        .map(|p| (p.title.clone(), p.url.clone(), p.text.clone()))
        .collect();

    let source = if answer.engines_used.is_empty() {
        "web".to_string()
    } else {
        answer.engines_used.join("+")
    };

    // The model is optional. A machine without it still gets a complete
    // corpus; the report says the semantic channel is off.
    let mut embedder = match crate::embed::Embedder::load(models_dir) {
        Ok(embedder) => Some(embedder),
        Err(e) => {
            let stored = ingest_search(
                conn,
                query,
                &pages,
                &source,
                answer.citations.len(),
                answer.elapsed_ms as u64,
            )?;
            let mut stored = stored;
            stored.report.embedding_error = Some(e.to_string());
            return Ok(stored);
        }
    };

    let mut stored = ingest_search_with_embeddings(
        conn,
        query,
        &pages,
        &source,
        answer.citations.len(),
        answer.elapsed_ms as u64,
        embedder.as_mut(),
    )?;

    // The query itself is embedded too, so that a later query can be
    // compared against the queries that found this material.
    if let (Some(query_id), Some(embedder)) = (stored.query_id, embedder.as_mut()) {
        if let Ok(vector) = embedder.embed(query) {
            let _ = crate::embed::store_query(conn, query_id, embedder.model_name(), &vector);
        }
    }

    Ok(stored)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;

    fn text(n: usize) -> String {
        (0..n)
            .map(|i| format!("This is sentence number {i} in the ingested body of text."))
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn ingesting_creates_units() {
        let conn = db::open_in_memory().unwrap();
        let meta = UnitMeta {
            kind: UnitKind::Web,
            title: "Doc".into(),
            url: "https://example.test".into(),
            source: "bing".into(),
            origin_at: None,
        };
        let report = ingest_text(&conn, &meta, &text(60), None).unwrap();
        assert!(report.inserted > 1, "a long body must be chunked");
        assert_eq!(report.duplicates, 0);
        assert_eq!(report.total(), report.inserted);
        assert_eq!(unit::count(&conn).unwrap(), report.inserted as i64);
    }

    #[test]
    fn ingesting_the_same_text_twice_is_idempotent() {
        let conn = db::open_in_memory().unwrap();
        let meta = UnitMeta {
            kind: UnitKind::Web,
            title: "Doc".into(),
            url: "https://example.test".into(),
            source: "bing".into(),
            origin_at: None,
        };
        let first = ingest_text(&conn, &meta, &text(60), None).unwrap();
        let second = ingest_text(&conn, &meta, &text(60), None).unwrap();
        assert_eq!(second.inserted, 0, "nothing new must be created");
        assert_eq!(second.duplicates, first.inserted);
        assert_eq!(unit::count(&conn).unwrap(), first.inserted as i64);
    }

    #[test]
    fn provenance_links_the_unit_to_the_query() {
        let conn = db::open_in_memory().unwrap();
        let qid = log_query(&conn, "rust borrow checker", "web", 3, 120).unwrap();
        let meta = UnitMeta {
            kind: UnitKind::Web,
            title: "Doc".into(),
            url: "https://example.test".into(),
            source: "bing".into(),
            origin_at: None,
        };
        let report = ingest_text(&conn, &meta, &text(30), Some(qid)).unwrap();
        let linked: i64 = conn
            .query_row("SELECT count(*) FROM unit_query WHERE query_id = ?1", [qid], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(linked, report.inserted as i64);
    }

    #[test]
    fn the_same_content_found_by_two_queries_gets_two_links() {
        let conn = db::open_in_memory().unwrap();
        let q1 = log_query(&conn, "query one", "web", 1, 10).unwrap();
        let q2 = log_query(&conn, "query two", "web", 1, 10).unwrap();
        let meta = UnitMeta {
            kind: UnitKind::Web,
            title: "Doc".into(),
            url: "https://example.test".into(),
            source: "bing".into(),
            origin_at: None,
        };
        // A short body: exactly one chunk, so the assertion below is about
        // the *provenance*, not about chunking.
        let body = "A single short sentence that becomes exactly one chunk.";
        ingest_text(&conn, &meta, body, Some(q1)).unwrap();
        ingest_text(&conn, &meta, body, Some(q2)).unwrap();

        let units: i64 = conn.query_row("SELECT count(*) FROM unit", [], |r| r.get(0)).unwrap();
        let links: i64 = conn
            .query_row("SELECT count(*) FROM unit_query", [], |r| r.get(0))
            .unwrap();
        assert_eq!(units, 1, "the content must exist once");
        assert_eq!(
            links, 2,
            "one unit linked to two queries is two provenance links"
        );

        // Every unit is linked to both queries.
        let both: i64 = conn
            .query_row(
                "SELECT count(*) FROM unit_query
                 WHERE query_id IN (?1, ?2)
                   AND unit_id IN (SELECT unit_id FROM unit)",
                rusqlite::params![q1, q2],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(both, 2, "the unit must be linked to both queries");
    }

    #[test]
    fn notes_and_memos_are_stored_with_their_kind() {
        let conn = db::open_in_memory().unwrap();
        ingest_note(&conn, "Shopping", "buy milk and bread").unwrap();
        ingest_memo(&conn, "remember to call the dentist tomorrow").unwrap();

        let kinds: Vec<String> = conn
            .prepare("SELECT kind FROM unit ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap();
        assert!(kinds.contains(&"note".to_string()));
        assert!(kinds.contains(&"memo".to_string()));

        let events: i64 = conn
            .query_row(
                "SELECT count(*) FROM event WHERE kind IN ('note','memo')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(events, 2, "a note and a memo must each log an event");
    }

    #[test]
    fn a_memo_title_uses_its_first_line() {
        let conn = db::open_in_memory().unwrap();
        ingest_memo(&conn, "call the dentist\nand the plumber").unwrap();
        let title: String = conn
            .query_row("SELECT title FROM unit LIMIT 1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(title, "call the dentist");
    }

    #[test]
    fn pages_are_ingested_with_provenance() {
        let conn = db::open_in_memory().unwrap();
        let qid = log_query(&conn, "rust", "web", 2, 50).unwrap();
        let pages = vec![
            ("Rust".to_string(), "https://rust-lang.org".to_string(), text(20)),
            ("C".to_string(), "https://example.test/c".to_string(), text(20)),
        ];
        let report = ingest_pages(&conn, &pages, "bing", Some(qid)).unwrap();
        assert!(report.inserted >= 2);
        let linked: i64 = conn
            .query_row("SELECT count(*) FROM unit_query WHERE query_id = ?1", [qid], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(linked, report.inserted as i64);
    }
}

// ---------------------------------------------------------------------------
// The tests below cover the *pipeline* — the path a real forward search takes
// from the live web into the corpus. They are deliberately written against
// the public functions rather than against the internals, because the bug
// this file guards against was never in the chunking: it was that nothing
// called the chunking at all.
// ---------------------------------------------------------------------------

#[cfg(test)]
mod pipeline_tests {
    use super::*;
    use crate::db;
    use crate::retrieval::{search_lexical, RetrievalOptions};
    use crate::schema::UnitKind;

    /// A page body long enough to be chunked into several units.
    fn long_body(topic: &str) -> String {
        (0..40)
            .map(|i| {
                format!(
                    "The {topic} approach improves throughput by reducing context switching overhead. \
                     Measurement {i} confirms the result on modern hardware."
                )
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn pages_for(topic: &str) -> Vec<(String, String, String)> {
        vec![(
            format!("The {topic} handbook"),
            format!("https://example.test/{topic}"),
            long_body(topic),
        )]
    }

    #[test]
    fn a_forward_search_is_stored_in_the_corpus() {
        let conn = db::open_in_memory().unwrap();
        let pages = pages_for("sqlite");

        let stored = ingest_search(&conn, "sqlite fts5", &pages, "bing", 3, 120).unwrap();

        assert_eq!(stored.pages, 1);
        assert!(stored.report.inserted > 1, "a long page must be chunked");
        assert_eq!(stored.report.duplicates, 0);

        // The units exist.
        let units: i64 = conn
            .query_row("SELECT count(*) FROM unit", [], |r| r.get(0))
            .unwrap();
        assert_eq!(units, stored.report.inserted as i64);

        // The query was logged, with the right text and result count.
        let (text, count): (String, i64) = conn
            .query_row(
                "SELECT text, result_count FROM query_log WHERE id = ?1",
                [stored.query_id.unwrap()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(text, "sqlite fts5");
        assert_eq!(count, 3);

        // Every unit is linked to that query: this is the provenance.
        let linked: i64 = conn
            .query_row(
                "SELECT count(*) FROM unit_query WHERE query_id = ?1",
                [stored.query_id.unwrap()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(linked, stored.report.inserted as i64);

        // The event log records both the search and the capture.
        let events: Vec<String> = conn
            .prepare("SELECT kind FROM event ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap();
        assert!(events.contains(&"search".to_string()));
        assert!(events.contains(&"capture".to_string()));
    }

    #[test]
    fn running_the_same_search_twice_stores_nothing_new() {
        let conn = db::open_in_memory().unwrap();
        let pages = pages_for("quantum");

        let first = ingest_search(&conn, "quantum computing", &pages, "bing", 1, 80).unwrap();
        let second = ingest_search(&conn, "quantum computing", &pages, "bing", 1, 80).unwrap();

        assert!(first.report.inserted > 0);
        assert_eq!(
            second.report.inserted, 0,
            "the second run must not create new units"
        );
        assert_eq!(second.report.duplicates, first.report.inserted);

        let units: i64 = conn
            .query_row("SELECT count(*) FROM unit", [], |r| r.get(0))
            .unwrap();
        assert_eq!(units, first.report.inserted as i64);

        // But the second query is still logged, so the provenance grows.
        let queries: i64 = conn
            .query_row("SELECT count(*) FROM query_log", [], |r| r.get(0))
            .unwrap();
        assert_eq!(queries, 2);
    }

    #[test]
    fn a_query_that_found_nothing_is_still_logged() {
        let conn = db::open_in_memory().unwrap();
        let stored = ingest_search(&conn, "obscure topic", &[], "bing", 0, 15).unwrap();

        assert!(stored.is_empty());
        assert!(stored.query_id.is_some());

        let (text, count): (String, i64) = conn
            .query_row(
                "SELECT text, result_count FROM query_log WHERE id = ?1",
                [stored.query_id.unwrap()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(text, "obscure topic");
        assert_eq!(count, 0);
    }

    #[test]
    fn a_stored_page_can_be_found_again_by_a_reverse_search() {
        let conn = db::open_in_memory().unwrap();
        let pages = pages_for("pod eviction");
        ingest_search(&conn, "kubernetes pod eviction", &pages, "bing", 1, 90).unwrap();

        // The FTS index is external-content, so it has to be rebuilt for the
        // newly inserted rows to become visible. The application does this
        // when it opens the database.
        conn.execute_batch("INSERT INTO unit_fts(unit_fts) VALUES('rebuild');")
            .unwrap();

        let hits = search_lexical(&conn, "pod eviction", &RetrievalOptions::default()).unwrap();
        assert!(!hits.is_empty(), "the stored page must be retrievable");

        // And the hit knows which query found it.
        let origin = hits[0].origin_query.as_deref();
        assert_eq!(origin, Some("kubernetes pod eviction"));
    }

    #[test]
    fn an_empty_corpus_returns_no_hits_instead_of_erroring() {
        let conn = db::open_in_memory().unwrap();
        let hits = search_lexical(&conn, "anything", &RetrievalOptions::default()).unwrap();
        assert!(hits.is_empty());
    }

    #[test]
    fn notes_and_memos_are_both_findable_by_their_kind() {
        let conn = db::open_in_memory().unwrap();
        ingest_note(&conn, "Grocery", "buy milk and bread and eggs").unwrap();
        ingest_memo(&conn, "Remember to call the dentist tomorrow morning").unwrap();
        conn.execute_batch("INSERT INTO unit_fts(unit_fts) VALUES('rebuild');")
            .unwrap();

        let options = RetrievalOptions {
            kind_filter: Some(UnitKind::Note.as_str().to_string()),
            ..RetrievalOptions::default()
        };
        let notes = search_lexical(&conn, "milk bread", &options).unwrap();
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].kind, "note");

        let options = RetrievalOptions {
            kind_filter: Some(UnitKind::Memo.as_str().to_string()),
            ..RetrievalOptions::default()
        };
        let memos = search_lexical(&conn, "dentist", &options).unwrap();
        assert_eq!(memos.len(), 1);
        assert_eq!(memos[0].kind, "memo");
    }
}
