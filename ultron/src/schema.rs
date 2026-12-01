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
pub const SCHEMA_VERSION: i64 = 2;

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
}
