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
}

impl IngestReport {
    /// How many distinct units the run touched.
    pub fn total(&self) -> usize {
        self.unit_ids.len()
    }
}

/// Ingest a piece of text as one or more corpus units.
///
/// `query_id` is the id of the `query_log` row that led to this content. It
/// is `None` for content the user created directly (a note typed by hand),
/// because no query surfaced it.
pub fn ingest_text(
    conn: &Connection,
    meta: &UnitMeta,
    text: &str,
    query_id: Option<i64>,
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

/// Record a query in the log and return its id.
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
pub fn ingest_pages(
    conn: &Connection,
    pages: &[(String, String, String)],
    source: &str,
    query_id: Option<i64>,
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
        let report = ingest_text(conn, &meta, body, query_id)?;
        total.inserted += report.inserted;
        total.duplicates += report.duplicates;
        total.unit_ids.extend(report.unit_ids);
    }
    if total.inserted > 0 {
        events::append(
            conn,
            EventKind::Capture,
            source,
            serde_json::json!({ "units": total.inserted, "duplicates": total.duplicates }),
        )?;
    }
    Ok(total)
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
