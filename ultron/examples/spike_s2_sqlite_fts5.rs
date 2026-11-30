//! Spike S2 — do the new native build scripts survive on this host?
//!
//! Two facts make this spike necessary:
//!
//!  1. Windows **Smart App Control** is in enforcement mode on this machine
//!     (`VerifiedAndReputablePolicyState = 1`). SAC blocks any freshly
//!     compiled, unsigned binary that `rustc` tries to load — including
//!     procedural-macro DLLs such as `windows_implement-*.dll`. The symptom is
//!     `error[E0463]: can't find crate for 'windows'`, because the proc-macro
//!     DLL that implements the `windows` crate's macros never loaded.
//!
//!  2. `rusqlite` with the `bundled` feature compiles SQLite from C source
//!     via the `cc` crate, and `ort-sys` compiles/links an ONNX Runtime
//!     binding. Both add **new unsigned build-script executables**, which is
//!     exactly the class of artefact SAC blocks.
//!
//! The spike therefore answers a two-part question:
//!   (a) does `rusqlite` + FTS5 + a WAL database work at all?
//!   (b) can the resulting binary be compiled *and executed* on this host,
//!       or must the Linux container be the build environment?
//!
//! Part (b) is answered by the CI log, not by this binary: the spike proves
//! the code works, and the *host policy* is observed externally.

use anyhow::Result;
use rusqlite::Connection;

/// Create an in-memory database, turn on FTS5, insert a row, query it back.
pub fn run() -> Result<bool> {
    let conn = Connection::open_in_memory()?;
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         CREATE VIRTUAL TABLE docs_fts USING fts5(title, body);
         INSERT INTO docs_fts(title, body)
           VALUES ('Rust', 'Rust is a systems programming language.'),
                  ('Python', 'Python is a dynamic language.');",
    )?;

    let hits: Vec<(String, f64)> = conn
        .prepare(
            "SELECT title, bm25(docs_fts) AS score FROM docs_fts
             WHERE docs_fts MATCH ? ORDER BY score",
        )?
        .query_map(["language"], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<std::result::Result<Vec<_>, _>>()?;

    assert_eq!(hits.len(), 2, "FTS5 should match both documents");
    // bm25() returns a negative number where more negative = better match.
    assert!(
        hits[0].0 == "Rust" && hits[1].0 == "Python",
        "unexpected ranking order: {hits:?}"
    );

    // WAL is a file-level pragma; verify it can actually be set.
    let tmp = std::env::temp_dir().join("ultron_spike_s2.db");
    let _ = std::fs::remove_file(&tmp);
    let file_conn = Connection::open(&tmp)?;
    let mode: String = file_conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
    assert_eq!(mode.to_lowercase(), "wal", "WAL mode should be enabled");
    let _ = std::fs::remove_file(&tmp);

    // The FTS5 external-content pattern the real schema uses.
    let conn2 = Connection::open_in_memory()?;
    conn2.execute_batch(
        "CREATE TABLE unit(id INTEGER PRIMARY KEY, title TEXT, body TEXT);
         CREATE VIRTUAL TABLE unit_fts USING fts5(title, body, content='unit', content_rowid='id');
         INSERT INTO unit(id, title, body) VALUES (1, 'Sqlite', 'Fts5 external content works.');
         INSERT INTO unit_fts(unit_fts) VALUES('rebuild');",
    )?;
    let n: i64 = conn2.query_row("SELECT count(*) FROM unit_fts", [], |r| r.get(0))?;
    assert_eq!(n, 1, "external-content FTS5 rebuild failed");

    println!("[S2] FTS5 + BM25 + WAL + external-content FTS5 all work");
    Ok(true)
}

fn main() {
    match run() {
        Ok(true) => println!("[S2] PASS"),
        Ok(false) => {
            eprintln!("[S2] FAIL");
            std::process::exit(1);
        }
        Err(e) => {
            eprintln!("[S2] ERROR: {e:#}");
            std::process::exit(1);
        }
    }
}
