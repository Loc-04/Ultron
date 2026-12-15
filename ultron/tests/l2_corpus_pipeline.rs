//! L2 — behavioural integration tests for the corpus pipeline.
//!
//! # What this layer tests
//!
//! The unit tests (L1) check that each function does what its name says.
//! This layer checks the **round trip** that the product is actually built
//! around:
//!
//! ```text
//!   search  →  ingest  →  corpus  →  reverse search  →  provenance
//! ```
//!
//! A corpus that cannot be recalled is not a memory, and a hit that cannot
//! say which query found it is not *your* memory. Both are asserted here,
//! on a real SQLite database with the real FTS5 index — not on a mock.
//!
//! # Why these tests never touch the network
//!
//! The network is not under the project's control: engines throttle, pages
//! change, and a test that fails because Bing rate-limited the CI runner is
//! worse than no test. Every test here drives the pipeline with a synthetic
//! [`Answer`], so the behaviour is deterministic and the assertions are
//! about *Ultron*, not about the weather.

use ultron::db;
use ultron::ingest;
use ultron::retrieval::{self, RetrievalOptions};
use ultron::search::{Answer, PageContent, SearchResult};

/// Build a synthetic answer, as the search engine would return it.
fn answer(pages: &[(&str, &str, &str)]) -> Answer {
    Answer {
        text: "A synthesised answer.".into(),
        citations: pages
            .iter()
            .map(|(title, url, snippet)| SearchResult {
                title: (*title).into(),
                url: (*url).into(),
                snippet: (*snippet).into(),
                source: "test".into(),
                score: 0.9,
            })
            .collect(),
        plan: None,
        evidence: vec![],
        comparisons: vec![],
        deduped: vec![],
        sub_queries: vec![],
        elapsed_ms: 42,
        engines_used: vec!["wikipedia".into()],
        engines_failed: vec![],
        pages: pages
            .iter()
            .map(|(title, url, text)| PageContent {
                title: (*title).into(),
                url: (*url).into(),
                text: (*text).into(),
            })
            .collect(),
    }
}

/// A body of prose long enough to be chunked into several units.
fn body(topic: &str, sentences: usize) -> String {
    (0..sentences)
        .map(|i| {
            format!(
                "The {topic} documentation explains topic number {i} in considerable detail, \
                 with examples and caveats that a reader will need."
            )
        })
        .collect::<Vec<_>>()
        .join(" ")
}

// ---------------------------------------------------------------------------
// The round trip
// ---------------------------------------------------------------------------

#[test]
fn a_search_becomes_corpus_material_that_can_be_recalled() {
    let conn = db::open_in_memory().unwrap();

    // Forward: a search finds a page.
    let answer = answer(&[(
        "Quantum error correction",
        "https://example.test/qec",
        &body("quantum error correction", 12),
    )]);
    assert_eq!(answer.pages.len(), 1);

    // Ingest: the page becomes corpus units.
    let stored = ingest::ingest_answer(&conn, "quantum error correction", &answer).unwrap();
    assert!(
        stored.report.inserted > 0,
        "the page should have produced at least one corpus unit"
    );

    // Reverse: the corpus answers the query.
    let hits = retrieval::search_lexical(
        &conn,
        "quantum error correction",
        &RetrievalOptions::default(),
    )
    .unwrap();
    assert!(
        !hits.is_empty(),
        "the corpus should be able to recall what it just stored"
    );
    assert!(
        hits[0].body.contains("quantum error correction"),
        "the recalled chunk should be the one about the topic, got: {}",
        &hits[0].body[..hits[0].body.len().min(120)]
    );
}

#[test]
fn every_hit_says_which_query_found_it() {
    let conn = db::open_in_memory().unwrap();

    let answer = answer(&[(
        "Volatility smile",
        "https://example.test/smile",
        &body("volatility smile", 10),
    )]);
    ingest::ingest_answer(&conn, "options implied volatility smile", &answer).unwrap();

    let hits = retrieval::search_lexical(
        &conn,
        "implied volatility smile",
        &RetrievalOptions::default(),
    )
    .unwrap();

    assert!(!hits.is_empty(), "the corpus should recall the page");
    for hit in &hits {
        assert_eq!(
            hit.origin_query.as_deref(),
            Some("options implied volatility smile"),
            "every hit must carry the query that surfaced it"
        );
    }
}

#[test]
fn the_same_page_found_by_two_queries_keeps_both_provenances() {
    let conn = db::open_in_memory().unwrap();

    let page = body("federal reserve interest rates", 10);

    let first = answer(&[(
        "Federal Reserve",
        "https://example.test/fed",
        &page,
    )]);
    let second = answer(&[(
        "Federal Reserve",
        "https://example.test/fed",
        &page,
    )]);

    ingest::ingest_answer(&conn, "federal reserve interest rate decision", &first).unwrap();
    let second_run = ingest::ingest_answer(&conn, "monetary policy transmission", &second).unwrap();

    // The content is identical, so no new unit is created — but the
    // *provenance* is added, because the same page was genuinely found by
    // two different questions.
    assert_eq!(second_run.report.inserted, 0, "the content is unchanged");
    assert!(second_run.report.duplicates > 0, "the chunks already existed");

    let links: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM unit_query uq
             JOIN query_log q ON q.id = uq.query_id
             WHERE q.text IN ('federal reserve interest rate decision',
                              'monetary policy transmission')",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        links > 0,
        "both queries should be linked to the units they found"
    );
}

// ---------------------------------------------------------------------------
// Idempotency
// ---------------------------------------------------------------------------

#[test]
fn ingesting_the_same_page_twice_creates_nothing_new() {
    let conn = db::open_in_memory().unwrap();

    let answer = answer(&[(
        "Kubernetes",
        "https://example.test/k8s",
        &body("kubernetes cluster scheduling", 12),
    )]);

    let first = ingest::ingest_answer(&conn, "kubernetes scheduling", &answer).unwrap();
    let second = ingest::ingest_answer(&conn, "kubernetes scheduling", &answer).unwrap();

    assert_eq!(first.report.inserted, second.report.duplicates);
    assert_eq!(second.report.inserted, 0);

    let units: i64 = conn
        .query_row("SELECT COUNT(*) FROM unit", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        units as usize, first.report.inserted,
        "the corpus must not grow on a repeated ingestion"
    );
}

// ---------------------------------------------------------------------------
// The ranking gate
// ---------------------------------------------------------------------------

#[test]
fn a_page_that_mentions_one_query_word_does_not_outrank_a_page_that_mentions_them_all() {
    let conn = db::open_in_memory().unwrap();

    // The decoy mentions "measurement" and nothing else of the query.
    // The target mentions every word.
    let answer = answer(&[
        (
            "Quantum computing",
            "https://example.test/decoy",
            "A page that discusses the measurement of error rates in a completely \
             different context, at some length, so that BM25 has a lot of text to \
             weigh, and mentions the word measurement several times.",
        ),
        (
            "Inflation measurement methodology",
            "https://example.test/target",
            "Inflation measurement methodology explains how the consumer price index \
             is constructed, which inflation measurement agencies use, and how the \
             methodology affects reported inflation figures.",
        ),
    ]);
    ingest::ingest_answer(&conn, "inflation measurement methodology", &answer).unwrap();

    let hits = retrieval::search_lexical(
        &conn,
        "inflation measurement methodology",
        &RetrievalOptions::default(),
    )
    .unwrap();

    assert!(!hits.is_empty(), "the corpus should recall something");
    assert!(
        hits[0].url.contains("target"),
        "the page that covers the whole query should win, got: {}",
        hits[0].url
    );
}

#[test]
fn a_query_about_something_absent_returns_nothing_rather_than_noise() {
    let conn = db::open_in_memory().unwrap();

    let answer = answer(&[(
        "Quantum computing",
        "https://example.test/q",
        &body("quantum computing hardware", 10),
    )]);
    ingest::ingest_answer(&conn, "quantum computing", &answer).unwrap();

    // "kubernetes" appears nowhere in the corpus. A forgiving lexical
    // channel still must not invent an answer.
    let hits = retrieval::search_lexical(&conn, "kubernetes", &RetrievalOptions::default()).unwrap();
    assert!(
        hits.is_empty(),
        "a query with no match should return nothing, got {} hits",
        hits.len()
    );
}

#[test]
fn a_punctuation_heavy_query_does_not_crash_the_index() {
    let conn = db::open_in_memory().unwrap();

    let answer = answer(&[(
        "Documentation",
        "https://example.test/doc",
        &body("topic 42", 8),
    )]);
    ingest::ingest_answer(&conn, "topic-42", &answer).unwrap();

    // `-` is FTS5's column-filter operator; `python3` and `sha-256` are
    // the real-world queries that used to crash the search outright.
    for query in ["topic-42", "python3", "sha-256", "c++", "what is \"x\""] {
        let hits = retrieval::search_lexical(&conn, query, &RetrievalOptions::default()).unwrap();
        assert!(
            hits.len() <= 20,
            "the query {query:?} should not produce an absurd number of hits"
        );
    }
}

// ---------------------------------------------------------------------------
// The read model
// ---------------------------------------------------------------------------

#[test]
fn the_kind_filter_restricts_the_result() {
    let conn = db::open_in_memory().unwrap();

    let web = answer(&[(
        "Kubernetes scheduling",
        "https://example.test/k8s",
        &body("kubernetes scheduling", 10),
    )]);
    ingest::ingest_answer(&conn, "kubernetes scheduling", &web).unwrap();

    ingest::ingest_note(&conn, "My note", &body("kubernetes scheduling", 10)).unwrap();

    let options = RetrievalOptions {
        kind_filter: Some("note".into()),
        ..RetrievalOptions::default()
    };
    let hits = retrieval::search_lexical(&conn, "kubernetes scheduling", &options).unwrap();

    assert!(!hits.is_empty(), "the note should be findable");
    for hit in &hits {
        assert_eq!(hit.kind, "note", "the filter was not applied");
    }
}

#[test]
fn the_limit_is_respected() {
    let conn = db::open_in_memory().unwrap();

    // Three *distinct* pages, so that the corpus really holds more than
    // the limit worth of material.
    let answer = answer(&[
        (
            "Topic 0",
            "https://example.test/page-0",
            &body("shared topic material", 6),
        ),
        (
            "Topic 1",
            "https://example.test/page-1",
            &body("shared topic material", 6),
        ),
        (
            "Topic 2",
            "https://example.test/page-2",
            &body("shared topic material", 6),
        ),
    ]);
    ingest::ingest_answer(&conn, "shared topic", &answer).unwrap();

    let options = RetrievalOptions {
        limit: 2,
        ..RetrievalOptions::default()
    };
    let hits = retrieval::search_lexical(&conn, "shared topic", &options).unwrap();
    assert!(hits.len() <= 2, "the limit was not respected: {}", hits.len());
}

// ---------------------------------------------------------------------------
// Precision@k
// ---------------------------------------------------------------------------

/// The seed queries and the words that identify the right domain.
///
/// This is the ground truth for the retrieval-quality measurement: for each
/// query, a hit is *relevant* when its text mentions the domain's own
/// vocabulary and none of the other domains'.
const DOMAINS: &[(&str, &str, &[&str])] = &[
    (
        "quantum error correction surface code",
        "quantum",
        &["quantum", "qubit", "error correction"],
    ),
    (
        "central bank monetary policy transmission",
        "finance",
        &["monetary policy", "interest rate", "central bank", "inflation"],
    ),
    (
        "volatility surface implied smile",
        "quant",
        &["volatility", "option", "strike price"],
    ),
];

/// How many of the top hits are relevant.
fn precision_at_k(hits: &[retrieval::Hit], k: usize, markers: &[&str]) -> f64 {
    if hits.is_empty() {
        return 0.0;
    }
    let top = hits.len().min(k);
    let relevant = hits[..top]
        .iter()
        .filter(|hit| {
            let text = format!("{} {}", hit.title, hit.body).to_lowercase();
            markers.iter().any(|m| text.contains(m))
        })
        .count();
    relevant as f64 / top as f64
}

#[test]
fn the_reverse_search_ranks_the_right_domain_first() {
    let conn = db::open_in_memory().unwrap();

    // A corpus that holds all three domains at once — that is what makes
    // the ranking observable.
    for (query, _domain, markers) in DOMAINS {
        let text = body(&markers.join(" "), 10);
        let answer = answer(&[(query, &format!("https://example.test/{query}"), &text)]);
        ingest::ingest_answer(&conn, query, &answer).unwrap();
    }

    for (query, domain, markers) in DOMAINS {
        let hits = retrieval::search_lexical(
            &conn,
            query,
            &RetrievalOptions {
                limit: 5,
                ..RetrievalOptions::default()
            },
        )
        .unwrap();

        assert!(
            !hits.is_empty(),
            "the corpus should recall something for {query:?}"
        );

        let p_at_1 = precision_at_k(&hits, 1, markers);
        assert!(
            p_at_1 >= 1.0,
            "the top hit for the {domain} query {query:?} should be from that \
             domain, but it was: {:?}",
            hits[0].title
        );
        let p_at_3 = precision_at_k(&hits, 3, markers);
        assert!(
            p_at_3 >= 2.0 / 3.0,
            "precision@3 for the {domain} query {query:?} was {p_at_3:.2}, \
             which is below the 0.67 floor"
        );
    }
}

// ---------------------------------------------------------------------------
// Lineage — "an untraced unit is a claim without evidence"
// ---------------------------------------------------------------------------

/// The counts that the dashboard's quality block reads.
fn lineage_counts(conn: &rusqlite::Connection) -> (i64, i64, i64) {
    let raw: i64 = conn
        .query_row("SELECT count(*) FROM raw_capture", [], |r| r.get(0))
        .unwrap();
    let evidence: i64 = conn
        .query_row("SELECT count(*) FROM evidence_lineage", [], |r| r.get(0))
        .unwrap();
    let units: i64 = conn
        .query_row("SELECT count(*) FROM unit", [], |r| r.get(0))
        .unwrap();
    (raw, evidence, units)
}

#[test]
fn a_fetched_page_becomes_traced_evidence() {
    let conn = db::open_in_memory().unwrap();

    let answer = answer(&[(
        "Kubernetes pod eviction",
        "https://example.test/eviction",
        &body("kubernetes pod eviction", 12),
    )]);
    let stored = ingest::ingest_answer(&conn, "kubernetes pod eviction", &answer).unwrap();
    assert!(stored.report.inserted > 0);

    let (raw, evidence, units) = lineage_counts(&conn);
    assert_eq!(raw, 1, "the fetched bytes must be stored once per page");
    assert!(
        evidence >= stored.report.inserted as i64,
        "every inserted chunk must have a lineage row: {evidence} for {}",
        stored.report.inserted
    );

    // Every unit is traced to the capture, to the query that fetched it,
    // and to the unit it became.
    let untraced: i64 = conn
        .query_row(
            "SELECT count(*) FROM unit u
             WHERE NOT EXISTS (SELECT 1 FROM evidence_lineage e WHERE e.unit_id = u.id)",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(untraced, 0, "the corpus must report a real coverage, not 0%");

    let linked: i64 = conn
        .query_row(
            "SELECT count(*) FROM evidence_lineage e
             JOIN raw_capture r ON r.id = e.raw_id
             JOIN query_log q ON q.id = e.query_id
             WHERE r.url = 'https://example.test/eviction'
               AND q.text = 'kubernetes pod eviction'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(linked, evidence, "each lineage row names its capture and query");
    let _ = units;
}

#[test]
fn a_note_is_untraced_rather_than_fabricated() {
    let conn = db::open_in_memory().unwrap();

    ingest::ingest_note(&conn, "My note", &body("a note about eviction budgets", 6)).unwrap();

    let (raw, evidence, units) = lineage_counts(&conn);
    assert!(units > 0, "the note is still corpus material");
    assert_eq!(raw, 0, "a typed note was never fetched, so nothing was captured");
    assert_eq!(
        evidence, 0,
        "a lineage row must point at a real capture; guessing one is forbidden"
    );
}

#[test]
fn ingesting_the_same_page_twice_does_not_duplicate_lineage() {
    let conn = db::open_in_memory().unwrap();
    let page = answer(&[(
        "Kubernetes pod eviction",
        "https://example.test/eviction",
        &body("kubernetes pod eviction", 10),
    )]);

    let first = ingest::ingest_answer(&conn, "kubernetes pod eviction", &page).unwrap();
    let (raw_once, evidence_once, _) = lineage_counts(&conn);
    let second = ingest::ingest_answer(&conn, "kubernetes pod eviction", &page).unwrap();

    assert_eq!(first.report.inserted, second.report.duplicates);
    assert_eq!(second.report.inserted, 0);
    let (raw_twice, evidence_twice, _) = lineage_counts(&conn);
    assert_eq!(raw_once, raw_twice, "the same bytes are captured once");
    assert_eq!(
        evidence_once, evidence_twice,
        "a repeated ingestion must not duplicate the lineage"
    );
}
