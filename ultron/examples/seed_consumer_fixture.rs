//! Seed a temporary corpus for the P1 consumer-parity acceptance check.
//!
//! # Why this is an example and not a service route
//!
//! The parity check needs a *populated* corpus that both the real Python CLI
//! and the real Web client can read back over HTTP. The only honest way to
//! build one is through the production ingestion path
//! ([`ultron::ingest::ingest_search`]), not through a test-only endpoint that
//! would exist only to make the gate pass.
//!
//! # What it does
//!
//! Opens (or creates) `<root>/ultron.db`, ingests one fixed page through the
//! real search-ingest path, then prints the ground truth as JSON so the
//! parity script can compare it against what the API, the CLI and the DOM
//! actually serialise:
//!
//! * the page's title, source URL and a distinctive body phrase;
//! * for every chunk the ingestion created, the stored title, URL, body,
//!   snippet (the exact function recall uses) and origin query.
//!
//! The Snippet finding
//! -------------------
//! The snippet is computed here with the same `retrieval::snippet` the recall
//! handler calls, which is why it can be expected verbatim: the snippet is a
//! function of the stored body, not of the query.
//!
//! # Usage
//!
//!     cargo run --example seed_consumer_fixture -- <data-root>
//!
//! The database is `<data-root>/ultron.db`. Nothing is written outside it.

use std::path::PathBuf;

use serde_json::json;
use ultron::{db, ingest, retrieval};

/// The fixture page. One title, one source URL, and three sentences that are
/// long enough to survive the sentence splitter (which drops fragments of
/// ten characters or fewer).
const FIXTURE_TITLE: &str = "Ultron fixture: coastal weather station";
const FIXTURE_URL: &str = "https://fixture.ultron.invalid/weather/coastal-station";
const FIXTURE_SOURCE: &str = "fixture-engine";
const FIXTURE_QUERY: &str = "coastal weather station observations";

/// A phrase that only exists in this fixture, so a hit can be attributed to
/// it and nothing else. It is compared case-sensitively against the stored
/// body, so it must match the body's capitalisation.
const FIXTURE_MARKER: &str = "Barometric pressure held steady at 1013 hectopascals";

const FIXTURE_BODY: &str = "\
The coastal weather station recorded wind speeds of 42 kilometres per hour during the morning shift. \
Barometric pressure held steady at 1013 hectopascals for most of the observation window. \
The station operator noted that sea surface temperatures rose by two degrees compared with last week.";

fn main() {
    if let Err(error) = run() {
        eprintln!("seed_consumer_fixture: {error}");
        std::process::exit(1);
    }
}

fn run() -> anyhow::Result<()> {
    let root: PathBuf = std::env::args()
        .nth(1)
        .ok_or_else(|| anyhow::anyhow!("usage: seed_consumer_fixture <data-root>"))?
        .into();
    std::fs::create_dir_all(&root)?;

    // The one data root: the caller passes it explicitly, and the database
    // lives directly inside it, exactly like the real layout.
    let database = root.join("ultron.db");
    let conn = db::open(&database)?;

    let pages = vec![(
        FIXTURE_TITLE.to_string(),
        FIXTURE_URL.to_string(),
        FIXTURE_BODY.to_string(),
    )];
    let stored = ingest::ingest_search(
        &conn,
        FIXTURE_QUERY,
        &pages,
        FIXTURE_SOURCE,
        pages.len(),
        7,
    )?;

    // Read the stored chunks back exactly as recall hydrates them: title,
    // body, source, url and origin query from the same tables and the same
    // provenance join.
    let mut statement = conn.prepare(
        "SELECT u.id, u.title, u.url, u.source, u.body,
                (SELECT q.text FROM unit_query uq
                   JOIN query_log q ON q.id = uq.query_id
                  WHERE uq.unit_id = u.id
                  ORDER BY q.at DESC LIMIT 1) AS origin_query
           FROM unit u
          WHERE u.url = ?1
          ORDER BY u.id",
    )?;
    let rows: Vec<serde_json::Value> = statement
        .query_map([FIXTURE_URL], |row| {
            let id: i64 = row.get(0)?;
            let title: String = row.get(1)?;
            let url: String = row.get(2)?;
            let source: String = row.get(3)?;
            let body: String = row.get(4)?;
            let origin_query: Option<String> = row.get(5)?;
            Ok(json!({
                "id": id,
                "title": title,
                "url": url,
                "source": source,
                "body": body,
                "snippet": retrieval::snippet(&body),
                "origin_query": origin_query,
            }))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "database": database,
            "query": FIXTURE_QUERY,
            "marker": FIXTURE_MARKER,
            "page": {
                "title": FIXTURE_TITLE,
                "url": FIXTURE_URL,
                "source": FIXTURE_SOURCE,
            },
            "ingest": {
                "pages": stored.pages,
                "inserted": stored.report.inserted,
                "duplicates": stored.report.duplicates,
                "unit_ids": stored.report.unit_ids,
            },
            "units": rows,
        }))?
    );
    Ok(())
}
