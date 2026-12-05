//! The database connection and its migrations.
//!
//! # Ownership
//!
//! There is exactly **one** connection to `ultron.db`, owned by the
//! application and guarded by a mutex. SQLite in WAL mode allows many
//! concurrent readers, but a single writer avoids `SQLITE_BUSY` storms and
//! keeps the write order deterministic.
//!
//! # Pragmas
//!
//! * `journal_mode = WAL` — the reader/writer split means the UI never blocks
//!   on a write.
//! * `foreign_keys = ON` — the provenance links must actually be enforced.
//! * `busy_timeout = 5000` — wait instead of failing when another process
//!   (the `--stats` CLI, say) holds a read lock.
//! * `synchronous = NORMAL` — the safe setting for WAL: durable across
//!   application crashes, and only at risk from an OS-level power loss.

use anyhow::{Context, Result};
use rusqlite::Connection;
use std::path::Path;

use crate::schema::{migrations, SCHEMA_VERSION};

/// Open (or create) the database at `path` and bring it up to date.
pub fn open(path: &Path) -> Result<Connection> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("could not create the data directory {}", parent.display()))?;
    }
    let conn = Connection::open(path)
        .with_context(|| format!("could not open the database {}", path.display()))?;
    configure(&conn)?;
    migrate(&conn)?;
    Ok(conn)
}

/// Open an in-memory database with the same schema. Used by the tests.
pub fn open_in_memory() -> Result<Connection> {
    let conn = Connection::open_in_memory()?;
    configure(&conn)?;
    migrate(&conn)?;
    Ok(conn)
}

/// Apply the pragmas that define how the database behaves.
pub fn configure(conn: &Connection) -> Result<()> {
    // `journal_mode` returns the resulting mode, so it must be queried
    // rather than just executed.
    let mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
    if !mode.eq_ignore_ascii_case("wal") && !mode.eq_ignore_ascii_case("memory") {
        anyhow::bail!("could not enable WAL journalling (got `{mode}`)");
    }
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;
         PRAGMA synchronous = NORMAL;",
    )?;
    Ok(())
}

/// Bring the database up to [`SCHEMA_VERSION`].
///
/// The function is idempotent: running it against an up-to-date database
/// does nothing.
pub fn migrate(conn: &Connection) -> Result<()> {
    let current: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if current > SCHEMA_VERSION {
        anyhow::bail!(
            "this database was written by a newer version of Ultron \
             (schema v{current}, this build understands v{SCHEMA_VERSION})"
        );
    }
    if current == SCHEMA_VERSION {
        return Ok(());
    }

    let tx = conn.unchecked_transaction()?;
    for (index, sql) in migrations().iter().enumerate() {
        let from = index as i64;
        if from < current {
            continue;
        }
        tx.execute_batch(sql)
            .with_context(|| format!("migration v{from} -> v{} failed", from + 1))?;
        // The version is bumped inside the transaction so a failure rolls
        // the whole migration back.
        tx.execute_batch(&format!("PRAGMA user_version = {}", from + 1))?;
    }
    tx.commit()?;

    // The FTS5 index is external-content, so it does not follow the `unit`
    // table on its own. The triggers installed by the migration keep it in
    // sync from now on, but an index that was written *before* the triggers
    // existed is still stale — and a stale index is invisible: every count
    // is right and every search comes back empty.
    //
    // Rebuilding is cheap for a personal-sized corpus and makes the
    // upgrade self-healing.
    if current < 2 {
        rebuild_fts(conn)?;
    }

    Ok(())
}

/// The schema version stored in the database.
pub fn version(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row("PRAGMA user_version", [], |r| r.get(0))?)
}

/// Rebuild the FTS5 index from the authoritative `unit` table.
///
/// The index is external-content, so it can always be regenerated. This is
/// the recovery path when the index is suspected to be out of sync.
pub fn rebuild_fts(conn: &Connection) -> Result<()> {
    conn.execute_batch("INSERT INTO unit_fts(unit_fts) VALUES('rebuild')")
        .context("could not rebuild the FTS5 index")?;
    Ok(())
}

/// Size of the database file on disk, in bytes.
///
/// Returns 0 when the file does not exist yet.
pub fn file_size(path: &Path) -> u64 {
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

/// Rebuild the FTS5 index and report how many rows it holds.
pub fn fts_row_count(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row("SELECT count(*) FROM unit_fts", [], |r| r.get(0))?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::UnitKind;

    #[test]
    fn in_memory_database_gets_the_full_schema() {
        let conn = open_in_memory().expect("the in-memory database must open");
        assert_eq!(version(&conn).unwrap(), SCHEMA_VERSION);

        for table in [
            "unit",
            "unit_fts",
            "unit_embedding",
            "query_log",
            "query_embedding",
            "unit_query",
            "event",
        ] {
            let n: i64 = conn
                .query_row(
                    "SELECT count(*) FROM sqlite_master WHERE type IN ('table','view') AND name = ?",
                    [table],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(n, 1, "the `{table}` table is missing");
        }
    }

    #[test]
    fn migration_is_idempotent() {
        let conn = open_in_memory().unwrap();
        migrate(&conn).expect("re-running the migration must succeed");
        migrate(&conn).expect("re-running the migration must succeed");
        assert_eq!(version(&conn).unwrap(), SCHEMA_VERSION);
    }

    #[test]
    fn a_newer_database_is_refused() {
        let conn = open_in_memory().unwrap();
        conn.execute_batch(&format!("PRAGMA user_version = {}", SCHEMA_VERSION + 5))
            .unwrap();
        let err = migrate(&conn).unwrap_err();
        assert!(
            err.to_string().contains("newer version"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn foreign_keys_are_enforced() {
        let conn = open_in_memory().unwrap();
        let enabled: i64 = conn
            .query_row("PRAGMA foreign_keys", [], |r| r.get(0))
            .unwrap();
        assert_eq!(enabled, 1, "foreign keys must be on");

        let err = conn.execute(
            "INSERT INTO unit_query(unit_id, query_id) VALUES (999, 999)",
            [],
        );
        assert!(err.is_err(), "a dangling provenance row must be rejected");
    }

    #[test]
    fn content_hash_is_unique() {
        let conn = open_in_memory().unwrap();
        let sql = "INSERT INTO unit(kind, title, url, body, source, created_at, content_hash)
                   VALUES ('web', 't', 'u', 'b', 's', 1, 'h1')";
        conn.execute(sql, []).unwrap();
        let err = conn.execute(sql, []).unwrap_err();
        assert!(
            err.to_string().contains("UNIQUE") || err.to_string().contains("constraint"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn fts5_is_available_and_external_content_rebuilds() {
        let conn = open_in_memory().unwrap();
        conn.execute(
            "INSERT INTO unit(kind, title, url, body, source, created_at, content_hash)
             VALUES ('web', 'Rust', 'https://rust-lang.org', 'Systems programming language.', 'bing', 1, 'h1')",
            [],
        )
        .unwrap();
        rebuild_fts(&conn).unwrap();
        assert_eq!(fts_row_count(&conn).unwrap(), 1);

        let hits: i64 = conn
            .query_row(
                "SELECT count(*) FROM unit_fts WHERE unit_fts MATCH 'systems'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(hits, 1, "the external-content index must answer queries");
    }

    #[test]
    fn the_lexical_index_follows_the_unit_table_on_its_own() {
        // This is the regression test for the bug that made the corpus
        // invisible: an external-content FTS5 table does not follow the
        // table it indexes unless the triggers say so. Without them every
        // unit count was correct and every search came back empty.
        let conn = open_in_memory().unwrap();

        conn.execute(
            "INSERT INTO unit(kind, title, url, body, source, created_at, content_hash)
             VALUES ('web', 'Kubernetes', 'https://k8s.io', 'Pod eviction respects disruption budgets.', 'bing', 1, 'h1')",
            [],
        )
        .unwrap();

        let hits: i64 = conn
            .query_row(
                "SELECT count(*) FROM unit_fts WHERE unit_fts MATCH 'eviction'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(hits, 1, "an insert must be indexed immediately");

        // A delete must remove the row from the index as well.
        conn.execute("DELETE FROM unit WHERE content_hash = 'h1'", [])
            .unwrap();
        let hits: i64 = conn
            .query_row(
                "SELECT count(*) FROM unit_fts WHERE unit_fts MATCH 'eviction'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(hits, 0, "a delete must remove the row from the index");

        // And an update must replace the indexed text.
        conn.execute(
            "INSERT INTO unit(kind, title, url, body, source, created_at, content_hash)
             VALUES ('web', 'K', 'u', 'first body', 'bing', 1, 'h2')",
            [],
        )
        .unwrap();
        conn.execute("UPDATE unit SET body = 'second body' WHERE content_hash = 'h2'", [])
            .unwrap();
        let hits: i64 = conn
            .query_row(
                "SELECT count(*) FROM unit_fts WHERE unit_fts MATCH 'second'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(hits, 1, "an update must be reindexed");
        let hits: i64 = conn
            .query_row(
                "SELECT count(*) FROM unit_fts WHERE unit_fts MATCH 'first'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(hits, 0, "the old text must be gone from the index");
    }

    #[test]
    fn a_database_written_before_the_triggers_is_repaired_on_open() {
        // A database at schema v1 has units but no index. Opening it with a
        // v2 build must repair the index, rather than leaving the corpus
        // silently unsearchable.
        let conn = open_in_memory().unwrap();

        // Drop the triggers and rewind the version, which is exactly the
        // state a database written by a v1 build is in.
        conn.execute_batch(
            "DROP TRIGGER IF EXISTS trg_unit_ai;
             DROP TRIGGER IF EXISTS trg_unit_ad;
             DROP TRIGGER IF EXISTS trg_unit_au;
             PRAGMA user_version = 1;",
        )
        .unwrap();

        conn.execute(
            "INSERT INTO unit(kind, title, url, body, source, created_at, content_hash)
             VALUES ('web', 'Legacy', 'u', 'a body written before the triggers existed', 'bing', 1, 'legacy')",
            [],
        )
        .unwrap();

        // The index is empty: the unit was inserted without a trigger.
        let hits: i64 = conn
            .query_row(
                "SELECT count(*) FROM unit_fts WHERE unit_fts MATCH 'triggers'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(hits, 0);

        // Migrating repairs it.
        migrate(&conn).unwrap();
        let hits: i64 = conn
            .query_row(
                "SELECT count(*) FROM unit_fts WHERE unit_fts MATCH 'triggers'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(hits, 1, "the upgrade must rebuild a stale index");
    }

    #[test]
    fn a_real_legacy_database_preserves_records_and_provenance_on_reopen() {
        let root = std::env::temp_dir().join(format!("ultron-migrate-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("legacy.db");
        {
            let conn = Connection::open(&path).unwrap();
            configure(&conn).unwrap();
            for sql in migrations().iter().take(2) { conn.execute_batch(sql).unwrap(); }
            conn.execute_batch("PRAGMA user_version = 2").unwrap();
            conn.execute("INSERT INTO unit(kind,title,url,body,source,created_at,content_hash) VALUES('web','Legacy','https://example.test','Legacy durable corpus text','fixture',123,'legacy-persist')", []).unwrap();
            conn.execute("INSERT INTO query_log(id,text,at) VALUES(7,'legacy query',123)", []).unwrap();
            conn.execute("INSERT INTO unit_query(unit_id,query_id) SELECT id,7 FROM unit WHERE content_hash='legacy-persist'", []).unwrap();
        }
        {
            let conn = open(&path).unwrap();
            assert_eq!(version(&conn).unwrap(), SCHEMA_VERSION);
            let saved: (String, String, i64) = conn.query_row("SELECT body,url,created_at FROM unit WHERE content_hash='legacy-persist'", [], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
            assert_eq!(saved, ("Legacy durable corpus text".into(), "https://example.test".into(), 123));
            let hits: i64 = conn.query_row("SELECT count(*) FROM unit_fts WHERE unit_fts MATCH 'durable'", [], |r| r.get(0)).unwrap();
            assert_eq!(hits, 1);
            let violations: i64 = conn.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| r.get(0)).unwrap();
            assert_eq!(violations, 0);
            let origin: String = conn.query_row("SELECT q.text FROM query_log q JOIN unit_query uq ON q.id=uq.query_id JOIN unit u ON u.id=uq.unit_id WHERE u.content_hash='legacy-persist'", [], |r| r.get(0)).unwrap();
            assert_eq!(origin, "legacy query");
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn unit_kind_is_stored_as_text() {
        let conn = open_in_memory().unwrap();
        conn.execute(
            "INSERT INTO unit(kind, title, url, body, source, created_at, content_hash)
             VALUES (?1, 't', 'u', 'b', 's', 1, 'h1')",
            [UnitKind::Memo.as_str()],
        )
        .unwrap();
        let kind: String = conn
            .query_row("SELECT kind FROM unit WHERE content_hash = 'h1'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(UnitKind::parse(&kind), UnitKind::Memo);
    }
}
