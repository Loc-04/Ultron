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
