//! The database schema.
//!
//! One SQLite file holds every piece of machine-managed data: the corpus
//! (`unit`), the lexical index (`unit_fts`), the embeddings
//! (`unit_embedding`), the query history (`query_log`), the provenance bridge
//! (`unit_query`) and the append-only activity log (`event`).
//!
//! # Migration policy (anti-goal A2)
//!
//! * Migrations are keyed on `PRAGMA user_version` and are **additive only**.
//! * A migration never drops or rewrites a column that holds user data.
//! * If a future change cannot be expressed additively, the database is
//!   rebuilt from scratch — the corpus is a cache of the web, the notes and
//!   memos are the only irreplaceable content, and they are re-embeddable.
//! * There is never a migration wizard. The user copies one file to back the
//!   whole system up, and that file is always openable by the next version.

/// The schema version this build expects.
///
/// Bump this whenever [`migrations`] gains an entry.
pub const SCHEMA_VERSION: i64 = 4;

/// Every migration, in order. Index `n` is applied when `user_version` is
/// `n`, and brings it to `n + 1`.
pub fn migrations() -> Vec<&'static str> {
    vec![
        // ---- v0 -> v1: the initial corpus ---------------------------------
        r#"
        CREATE TABLE IF NOT EXISTS unit (
            id              INTEGER PRIMARY KEY AUTOINCREMENT,
            kind            TEXT    NOT NULL DEFAULT 'web',
            title           TEXT    NOT NULL DEFAULT '',
            url             TEXT    NOT NULL DEFAULT '',
            body            TEXT    NOT NULL DEFAULT '',
            source          TEXT    NOT NULL DEFAULT '',
            created_at      INTEGER NOT NULL,
            origin_at       INTEGER,
            content_hash    TEXT    NOT NULL,
            embedding_model TEXT,
            dim             INTEGER,
            UNIQUE (content_hash)
        );

        CREATE INDEX IF NOT EXISTS idx_unit_kind      ON unit(kind);
        CREATE INDEX IF NOT EXISTS idx_unit_created   ON unit(created_at);
        CREATE INDEX IF NOT EXISTS idx_unit_source    ON unit(source);
        CREATE INDEX IF NOT EXISTS idx_unit_hash      ON unit(content_hash);

        -- External-content FTS5 table: `unit` stays authoritative and the
        -- index can always be rebuilt from it.
        CREATE VIRTUAL TABLE IF NOT EXISTS unit_fts USING fts5(
            title,
            body,
            content='unit',
            content_rowid='id',
            tokenize='unicode61 remove_diacritics 2'
        );

        CREATE TABLE IF NOT EXISTS unit_embedding (
            unit_id  INTEGER NOT NULL REFERENCES unit(id) ON DELETE CASCADE,
            model    TEXT    NOT NULL,
            dim      INTEGER NOT NULL,
            vec      BLOB    NOT NULL,
            PRIMARY KEY (unit_id, model)
        );

        CREATE TABLE IF NOT EXISTS query_log (
            id           INTEGER PRIMARY KEY AUTOINCREMENT,
            text         TEXT    NOT NULL,
            at           INTEGER NOT NULL,
            mode         TEXT    NOT NULL DEFAULT 'web',
            result_count INTEGER NOT NULL DEFAULT 0,
            elapsed_ms   INTEGER NOT NULL DEFAULT 0
        );

        CREATE INDEX IF NOT EXISTS idx_query_log_at ON query_log(at);

        CREATE TABLE IF NOT EXISTS query_embedding (
            query_id INTEGER NOT NULL REFERENCES query_log(id) ON DELETE CASCADE,
            model    TEXT    NOT NULL,
            vec      BLOB    NOT NULL,
            PRIMARY KEY (query_id, model)
        );

        -- Provenance: which query surfaced which unit.
        CREATE TABLE IF NOT EXISTS unit_query (
            unit_id  INTEGER NOT NULL REFERENCES unit(id)    ON DELETE CASCADE,
            query_id INTEGER NOT NULL REFERENCES query_log(id) ON DELETE CASCADE,
            PRIMARY KEY (unit_id, query_id)
        );

        CREATE INDEX IF NOT EXISTS idx_unit_query_query ON unit_query(query_id);

        -- Append-only activity log. The dashboard reads only this table and
        -- query_log, so it can never claim data it did not observe.
        CREATE TABLE IF NOT EXISTS event (
            id      INTEGER PRIMARY KEY AUTOINCREMENT,
            ts      INTEGER NOT NULL,
            kind    TEXT    NOT NULL,
            subject TEXT    NOT NULL DEFAULT '',
            meta    TEXT    NOT NULL DEFAULT '{}'
        );

        CREATE INDEX IF NOT EXISTS idx_event_ts   ON event(ts);
        CREATE INDEX IF NOT EXISTS idx_event_kind ON event(kind);
        "#,
        // ---- v1 -> v2: keep the lexical index in sync ------------------------
        //
        // The FTS5 table is an *external content* table: it stores only the
        // index, not the text. That saves space, but it also means the index
        // does **not** follow the `unit` table on its own — SQLite only
        // updates it when the application tells it to.
        //
        // Without the triggers below, every unit that was ever inserted was
        // invisible to a reverse search until the index was rebuilt by
        // hand. The corpus was written but never searchable, which is why
        // the retrieval side of the product looked broken while every unit
        // count was correct.
        //
        // The triggers make the index follow the table: an insert, an
        // update or a delete is mirrored into the index automatically. A
        // rebuild afterwards repairs any index that was written before this
        // migration existed.
        r#"
        CREATE TRIGGER IF NOT EXISTS trg_unit_ai AFTER INSERT ON unit BEGIN
            INSERT INTO unit_fts(rowid, title, body) VALUES (new.id, new.title, new.body);
        END;

        CREATE TRIGGER IF NOT EXISTS trg_unit_ad AFTER DELETE ON unit BEGIN
            INSERT INTO unit_fts(unit_fts, rowid, title, body) VALUES ('delete', old.id, old.title, old.body);
        END;

        CREATE TRIGGER IF NOT EXISTS trg_unit_au AFTER UPDATE ON unit BEGIN
            INSERT INTO unit_fts(unit_fts, rowid, title, body) VALUES ('delete', old.id, old.title, old.body);
            INSERT INTO unit_fts(rowid, title, body) VALUES (new.id, new.title, new.body);
        END;
        "#,
        // ---- v2 -> v3: the pipeline's own tables ---------------------------
        //
        // Three new tables, all **additive** — nothing that already exists is
        // touched, dropped or rewritten.
        //
        // 1. `raw_capture` — a bounded, retained snapshot of what a fetch
        //    actually returned, *before* it was cleaned. It is the evidence
        //    that the cleaned corpus was derived from something real.
        // 2. `evidence_lineage` — the cleaned-evidence graph: which cleaned
        //    evidence came from which raw capture, and which corpus unit it
        //    became. This is what makes a pipeline row auditable.
        // 3. `pipeline_run` — one row per pipeline execution, carrying the
        //    quality scores and the watermarks that make the run resumable.
        //
        // The retention bound is *not* a schema constant: it is a column on
        // `pipeline_run` (`raw_retention_max`, `raw_retention_days`), so the
        // bound is configurable per run without another migration. The
        // defaults come from the pipeline module and are applied when the
        // row is written.
        r#"
        -- The raw, uncleaned snapshot of a fetch.
        --
        -- `fetched_at` is the *engine* timestamp when the page published the
        -- document; it is NULL when the engine did not say, and it must
        -- never be guessed. The ingestion timestamp lives in `captured_at`.
        CREATE TABLE IF NOT EXISTS raw_capture (
            id            INTEGER PRIMARY KEY AUTOINCREMENT,
            query_id      INTEGER REFERENCES query_log(id) ON DELETE SET NULL,
            url           TEXT    NOT NULL DEFAULT '',
            title         TEXT    NOT NULL DEFAULT '',
            engine        TEXT    NOT NULL DEFAULT '',
            raw_text      TEXT    NOT NULL DEFAULT '',
            content_hash  TEXT    NOT NULL,
            bytes         INTEGER NOT NULL DEFAULT 0,
            fetched_at    INTEGER,
            captured_at   INTEGER NOT NULL,
            UNIQUE (content_hash)
        );

        CREATE INDEX IF NOT EXISTS idx_raw_capture_captured ON raw_capture(captured_at);
        CREATE INDEX IF NOT EXISTS idx_raw_capture_query    ON raw_capture(query_id);

        -- The cleaned-evidence lineage: raw capture -> cleaned evidence ->
        -- corpus unit.
        CREATE TABLE IF NOT EXISTS evidence_lineage (
            id            INTEGER PRIMARY KEY AUTOINCREMENT,
            raw_id        INTEGER NOT NULL REFERENCES raw_capture(id) ON DELETE CASCADE,
            unit_id       INTEGER REFERENCES unit(id) ON DELETE SET NULL,
            query_id      INTEGER REFERENCES query_log(id) ON DELETE SET NULL,
            evidence_hash TEXT    NOT NULL,
            engine        TEXT    NOT NULL DEFAULT '',
            quality       REAL    NOT NULL DEFAULT 0,
            cleaned_at    INTEGER NOT NULL,
            UNIQUE (evidence_hash)
        );

        CREATE INDEX IF NOT EXISTS idx_evidence_raw     ON evidence_lineage(raw_id);
        CREATE INDEX IF NOT EXISTS idx_evidence_unit    ON evidence_lineage(unit_id);
        CREATE INDEX IF NOT EXISTS idx_evidence_cleaned ON evidence_lineage(cleaned_at);

        -- One row per pipeline execution.
        --
        -- The watermarks (`wm_*`) are what make the pipeline **resumable**:
        -- a run only looks at rows *after* the watermark of the last
        -- successful run, so re-running never re-processes what is already
        -- in the corpus.
        CREATE TABLE IF NOT EXISTS pipeline_run (
            id                  INTEGER PRIMARY KEY AUTOINCREMENT,
            started_at          INTEGER NOT NULL,
            finished_at         INTEGER,
            status              TEXT    NOT NULL DEFAULT 'running',
            units_seen          INTEGER NOT NULL DEFAULT 0,
            queries_seen        INTEGER NOT NULL DEFAULT 0,
            units_added         INTEGER NOT NULL DEFAULT 0,
            raw_captured        INTEGER NOT NULL DEFAULT 0,
            evidence_created    INTEGER NOT NULL DEFAULT 0,
            quality_score       REAL    NOT NULL DEFAULT 0,
            wm_query_at         INTEGER NOT NULL DEFAULT 0,
            wm_query_id         INTEGER NOT NULL DEFAULT 0,
            wm_unit_at          INTEGER NOT NULL DEFAULT 0,
            wm_unit_id          INTEGER NOT NULL DEFAULT 0,
            raw_retention_max   INTEGER NOT NULL DEFAULT 500,
            raw_retention_days  INTEGER NOT NULL DEFAULT 30,
            error               TEXT    NOT NULL DEFAULT ''
        );

        CREATE INDEX IF NOT EXISTS idx_pipeline_run_started ON pipeline_run(started_at);
        "#,
        // ---- v3 -> v4: explicitly account for pre-lineage corpus units ---
        //
        // Legacy rows are separate from evidence_lineage because they have
        // no verified raw capture. They improve observability, never traced
        // coverage, and carry a stable reason rather than fabricated source.
        r#"
        CREATE TABLE IF NOT EXISTS legacy_unit_status (
            unit_id      INTEGER PRIMARY KEY REFERENCES unit(id) ON DELETE CASCADE,
            reason       TEXT    NOT NULL DEFAULT 'pre_lineage_unverified',
            marked_at    INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_legacy_unit_status_marked ON legacy_unit_status(marked_at);
        INSERT OR IGNORE INTO legacy_unit_status (unit_id, reason, marked_at)
        SELECT u.id, 'pre_lineage_unverified', CAST(strftime('%s', 'now') AS INTEGER)
        FROM unit u
        WHERE NOT EXISTS (
            SELECT 1 FROM evidence_lineage e WHERE e.unit_id = u.id
        );
        "#,
    ]
}

/// The kind of a corpus unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitKind {
    /// A chunk extracted from a web page.
    Web,
    /// A note the user typed.
    Note,
    /// A voice memo the user dictated.
    Memo,
}

impl UnitKind {
    /// The string stored in the database.
    pub fn as_str(&self) -> &'static str {
        match self {
            UnitKind::Web => "web",
            UnitKind::Note => "note",
            UnitKind::Memo => "memo",
        }
    }

    /// Parse a stored kind. Unknown values fall back to `Web`, because that
    /// was the original and by far the most common kind.
    pub fn parse(s: &str) -> UnitKind {
        match s {
            "note" => UnitKind::Note,
            "memo" => UnitKind::Memo,
            _ => UnitKind::Web,
        }
    }
}

/// The kind of an event in the activity log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventKind {
    /// A forward (live web) search was executed.
    Search,
    /// A reverse (corpus) search was executed.
    Recall,
    /// A page was captured into the corpus.
    Capture,
    /// A note was written.
    Note,
    /// A voice memo was recorded.
    Memo,
    /// The corpus was (re)indexed.
    Index,
    /// The user read / opened a result.
    Read,
    /// A pipeline run finished (or failed).
    Pipeline,
}

impl EventKind {
    /// The string stored in the database.
    pub fn as_str(&self) -> &'static str {
        match self {
            EventKind::Search => "search",
            EventKind::Recall => "recall",
            EventKind::Capture => "capture",
            EventKind::Note => "note",
            EventKind::Memo => "memo",
            EventKind::Index => "index",
            EventKind::Read => "read",
            EventKind::Pipeline => "pipeline",
        }
    }

    /// Parse a stored event kind. Unknown values fall back to `Search`.
    pub fn parse_kind(s: &str) -> EventKind {
        match s {
            "recall" => EventKind::Recall,
            "capture" => EventKind::Capture,
            "note" => EventKind::Note,
            "memo" => EventKind::Memo,
            "index" => EventKind::Index,
            "read" => EventKind::Read,
            "pipeline" => EventKind::Pipeline,
            _ => EventKind::Search,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_version_matches_the_migration_count() {
        assert_eq!(
            SCHEMA_VERSION,
            migrations().len() as i64,
            "SCHEMA_VERSION must equal the number of migrations"
        );
    }

    #[test]
    fn unit_kind_round_trips() {
        for kind in [UnitKind::Web, UnitKind::Note, UnitKind::Memo] {
            assert_eq!(UnitKind::parse(kind.as_str()), kind);
        }
    }

    #[test]
    fn unit_kind_falls_back_to_web_for_unknown_values() {
        assert_eq!(UnitKind::parse("nonsense"), UnitKind::Web);
        assert_eq!(UnitKind::parse(""), UnitKind::Web);
    }

    #[test]
    fn every_migration_mentions_the_tables_the_schema_needs() {
        let all = migrations().join("\n");
        for table in [
            "unit",
            "unit_fts",
            "unit_embedding",
            "query_log",
            "query_embedding",
            "unit_query",
            "event",
        ] {
            assert!(
                all.contains(table),
                "the migrations never create the `{table}` table"
            );
        }
    }

    #[test]
    fn the_pipeline_tables_are_created_by_a_migration() {
        let all = migrations().join("\n");
        for table in ["raw_capture", "evidence_lineage", "pipeline_run"] {
            assert!(
                all.contains(table),
                "the migrations never create the `{table}` table"
            );
        }
    }

    #[test]
    fn the_migration_is_additive_only() {
        // Anti-goal A2: a migration may add tables and columns, but it must
        // never drop or rewrite a column that holds user data.
        let all = migrations().join("\n").to_lowercase();
        for forbidden in [
            "drop table",
            "drop column",
            "alter table",
            "delete from",
        ] {
            assert!(
                !all.contains(forbidden),
                "the migrations contain a destructive statement: `{forbidden}`"
            );
        }
    }

    #[test]
    fn the_raw_capture_is_keyed_on_its_content_hash() {
        // The idempotency key of a raw capture: the same bytes fetched twice
        // must not become two rows.
        let all = migrations().join("\n");
        assert!(all.contains("UNIQUE (content_hash)"));
    }
}
