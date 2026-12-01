//! Corpus seeding — fill the corpus with real material.
//!
//! # Why this exists
//!
//! A local-first intelligence system is only interesting once it has
//! something to remember. This module runs a list of queries through the
//! forward search engine, stores everything it finds in the corpus, and
//! reports what happened.
//!
//! It exists for three reasons:
//!
//! * **to demonstrate the system.** A corpus of thirty real pages across
//!   five domains exercises the chunker, the FTS index, the provenance
//!   bridge and the dashboard at once.
//! * **to test the round trip.** "Search → corpus → recall" is the core
//!   claim of the product; seeding is how that claim gets verified.
//! * **to be reproducible.** The query list is a file in the repository, so
//!   anyone can rebuild the same corpus.
//!
//! # The queries are run one at a time
//!
//! Deliberately. The search engines are scraped, not called through an API,
//! and firing thirty requests at them in parallel looks exactly like an
//! attack. A short pause between queries keeps the load human.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::db;
use crate::ingest;
use crate::search::{SearchEngine, SearchOptions};

/// One entry of the seed list.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SeedQuery {
    /// The domain the query belongs to.
    ///
    /// The domain is not used by the seeding itself; it is the ground truth
    /// for the retrieval-quality test, which checks that the first hit for a
    /// query belongs to the right domain.
    pub domain: String,
    /// The query text.
    pub query: String,
}

/// What one seeded query produced.
#[derive(Debug, Clone)]
pub struct SeedOutcome {
    /// The query that was run.
    pub query: String,
    /// The domain it belongs to.
    pub domain: String,
    /// How many pages were fetched.
    pub pages: usize,
    /// How many corpus units were created.
    pub inserted: usize,
    /// How many units already existed.
    pub duplicates: usize,
    /// How long the whole thing took.
    pub elapsed_ms: u128,
    /// Whether the query produced any citations.
    pub had_citations: bool,
    /// Whether the query produced any corpus material.
    ///
    /// This is not the same as `had_citations`. The corpus is built from the
    /// pages that were read, and a page can exist without a citation —
    /// the Wikipedia full-text path adds pages but no ranking entry. A
    /// report that only counted citations would call a query that filled
    /// the corpus "empty", which is exactly the kind of bug this field
    /// exists to prevent.
    pub had_material: bool,
    /// The engines that answered for this query.
    pub engines_used: Vec<String>,
    /// The engines that failed for this query.
    pub engines_failed: Vec<String>,
}

/// The summary of a whole seeding run.
#[derive(Debug, Clone, Default)]
pub struct SeedReport {
    /// What happened for each query.
    pub outcomes: Vec<SeedOutcome>,
}

impl SeedReport {
    /// The total number of units created.
    pub fn inserted(&self) -> usize {
        self.outcomes.iter().map(|o| o.inserted).sum()
    }

    /// The total number of units that already existed.
    pub fn duplicates(&self) -> usize {
        self.outcomes.iter().map(|o| o.duplicates).sum()
    }

    /// The number of queries that returned nothing.
    pub fn empty(&self) -> usize {
        self.outcomes
            .iter()
            .filter(|o| !o.had_material)
            .count()
    }

    /// The domains that produced at least one citation.
    pub fn covered_domains(&self) -> Vec<&str> {
        let mut domains: Vec<&str> = self
            .outcomes
            .iter()
            .filter(|o| o.had_citations)
            .map(|o| o.domain.as_str())
            .collect();
        domains.sort_unstable();
        domains.dedup();
        domains
    }
}

/// Read a seed list from a JSON file.
pub fn load_queries(path: &Path) -> Result<Vec<SeedQuery>> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("could not read the seed list {}", path.display()))?;
    let queries: Vec<SeedQuery> = serde_json::from_str(&text)
        .with_context(|| format!("could not parse the seed list {}", path.display()))?;
    Ok(queries)
}

/// Run every query in the list and store the results in the corpus.
///
/// The queries are run **sequentially**, with a pause between them, because
/// the search engines are scraped rather than called through an API.
pub async fn seed(
    database: &Path,
    queries: &[SeedQuery],
    pause: Duration,
) -> Result<SeedReport> {
    let conn = db::open(database)?;
    let options = SearchOptions {
        max_results: 8,
        timeout: Duration::from_secs(20),
        deep: false,
        parallelism: 2,
        rounds: 1,
    };
    let engine = SearchEngine::new(options)?;

    let mut report = SeedReport::default();

    for (index, seed_query) in queries.iter().enumerate() {
        let started = std::time::Instant::now();

        let answer = engine.search(&seed_query.query).await;
        let mut pages = 0usize;
        let mut inserted = 0usize;
        let mut duplicates = 0usize;
        let mut had_citations = false;
        let mut had_material = false;
        let mut engines_used: Vec<String> = Vec::new();
        let mut engines_failed: Vec<String> = Vec::new();

        match answer {
            Ok(answer) => {
                had_citations = !answer.citations.is_empty();
                had_material = !answer.pages.is_empty();
                engines_used = answer.engines_used.clone();
                engines_failed = answer.engines_failed.clone();
                pages = answer.pages.len();
                match ingest::ingest_answer(&conn, &seed_query.query, &answer) {
                    Ok(stored) => {
                        inserted = stored.report.inserted;
                        duplicates = stored.report.duplicates;
                    }
                    Err(e) => {
                        eprintln!(
                            "Warning: could not store the results for {:?}: {e}",
                            seed_query.query
                        );
                    }
                }
            }
            Err(e) => {
                eprintln!("Warning: the search for {:?} failed: {e}", seed_query.query);
            }
        }

        report.outcomes.push(SeedOutcome {
            query: seed_query.query.clone(),
            domain: seed_query.domain.clone(),
            pages,
            inserted,
            duplicates,
            elapsed_ms: started.elapsed().as_millis(),
            had_citations,
            had_material,
            engines_used,
            engines_failed,
        });

        // Pause between the queries, except after the last one.
        if index + 1 < queries.len() && !pause.is_zero() {
            tokio::time::sleep(pause).await;
        }
    }

    Ok(report)
}
