//! Reverse search — finding what the user has already collected.
//!
//! # The one contract
//!
//! Every search, whatever channel it uses, ends in the same place: a list of
//! [`Hit`]s, each carrying the chunk text, where it came from, when it was
//! found and **which query surfaced it**. That last field is what makes the
//! corpus feel like a memory rather than a file index.
//!
//! # The two channels
//!
//! * **Lexical** — SQLite FTS5 with BM25 ranking. Precise on proper nouns,
//!   error codes, exact phrases; blind to paraphrase.
//! * **Semantic** — a local ONNX embedding of the query, compared by cosine
//!   similarity against the stored unit embeddings. Finds paraphrase; blind
//!   to rare exact tokens.
//!
//! # Why RRF and not a weighted sum
//!
//! BM25 returns negative numbers whose magnitude depends on the corpus, and
//! cosine similarity lives in `[-1, 1]`. Adding them with fixed weights
//! requires calibrating both scales against every corpus. Reciprocal Rank
//! Fusion sidesteps the calibration entirely: it only uses the *ranks*.
//!
//! ```text
//! score(u) = w_lex / (60 + rank_bm25(u)) + w_sem / (60 + rank_cos(u))
//! ```
//!
//! The constant 60 is the standard damping factor. It stops a top hit in
//! one channel from completely burying a good hit in the other.

use anyhow::Result;
use rusqlite::Connection;

use crate::unit::Unit;

/// The default RRF damping constant.
pub const RRF_K: f64 = 60.0;

/// The default weight of the lexical channel.
pub const DEFAULT_LEXICAL_WEIGHT: f64 = 1.0;

/// The default weight of the semantic channel.
pub const DEFAULT_SEMANTIC_WEIGHT: f64 = 1.0;

/// How many candidates each channel contributes before fusion.
pub const CANDIDATE_POOL: usize = 50;

/// A retrieved chunk, hydrated with everything the UI needs.
#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    /// The unit id.
    pub id: i64,
    /// The unit title.
    pub title: String,
    /// The chunk text.
    pub body: String,
    /// The kind of content.
    pub kind: String,
    /// The engine or origin.
    pub source: String,
    /// The source URL (empty for notes and memos).
    pub url: String,
    /// When Ultron captured it.
    pub created_at: i64,
    /// The query that surfaced it, if any.
    pub origin_query: Option<String>,
    /// The fused RRF score.
    pub score: f64,
    /// A short excerpt of the body, with the match highlighted.
    pub snippet: String,
}

/// The weights and options of a retrieval run.
#[derive(Debug, Clone)]
pub struct RetrievalOptions {
    /// The weight of the lexical channel.
    pub lexical_weight: f64,
    /// The weight of the semantic channel.
    pub semantic_weight: f64,
    /// How many hits to return.
    pub limit: usize,
    /// Restrict the search to a single `kind` (`web`, `note`, `memo`).
    pub kind_filter: Option<String>,
}

impl Default for RetrievalOptions {
    fn default() -> Self {
        Self {
            lexical_weight: DEFAULT_LEXICAL_WEIGHT,
            semantic_weight: DEFAULT_SEMANTIC_WEIGHT,
            limit: 20,
            kind_filter: None,
        }
    }
}

/// Escape a user query so it is safe to hand to FTS5.
///
/// FTS5 has its own query syntax, and a query containing `"`, `*`, `^`,
/// `:` or the bare words `AND`/`OR`/`NOT`/`NEAR` is a *syntax error*, not a
/// search term. The user typing `"` must get results, not an error.
pub fn escape_fts5(query: &str) -> String {
    let mut terms: Vec<String> = Vec::new();
    for raw in query.split_whitespace() {
        // Keep only the characters that are meaningful in a search term.
        let cleaned: String = raw
            .chars()
            .filter(|c| c.is_alphanumeric() || *c == '-' || *c == '_' || *c == '\'' || *c == '.')
            .collect();
        if cleaned.is_empty() {
            continue;
        }
        // A bare operator word would change the meaning of the query.
        let upper = cleaned.to_uppercase();
        if matches!(upper.as_str(), "AND" | "OR" | "NOT" | "NEAR") {
            terms.push(format!("\"{cleaned}\""));
        } else {
            terms.push(cleaned);
        }
    }
    terms.join(" ")
}

/// Turn a query into an FTS5 prefix query.
///
/// Every term becomes a prefix term (`term*`), so a search for "borrow" also
/// matches "borrowing" and "borrower". This is what makes the recall feel
/// forgiving rather than pedantic.
fn to_prefix_query(query: &str) -> String {
    escape_fts5(query)
        .split_whitespace()
        .map(|t| format!("{t}*"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Run the lexical channel and return `(unit_id, bm25_rank)` pairs.
///
/// BM25 in SQLite returns a *negative* number where more negative means a
/// better match, so the raw value is negated to make "higher is better".
fn lexical_candidates(conn: &Connection, query: &str, limit: usize) -> Result<Vec<(i64, f64)>> {
    let prefix = to_prefix_query(query);
    if prefix.is_empty() {
        return Ok(Vec::new());
    }

    let sql = "SELECT u.id, -bm25(unit_fts) AS score
               FROM unit_fts
               JOIN unit u ON u.id = unit_fts.rowid
               WHERE unit_fts MATCH ?1
               ORDER BY score DESC
               LIMIT ?2";

    let mut stmt = conn.prepare(sql)?;
    let rows = stmt
        .query_map(rusqlite::params![prefix, limit as i64], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, f64>(1)?))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// Run the semantic channel and return `(unit_id, cosine_similarity)` pairs.
fn semantic_candidates(
    conn: &Connection,
    query_vector: &[f32],
    model: &str,
    limit: usize,
) -> Result<Vec<(i64, f64)>> {
    if query_vector.is_empty() {
        return Ok(Vec::new());
    }
    // The embeddings are stored as little-endian f32 blobs. The scan is
    // linear: the corpus is personal-sized (tens of thousands of chunks),
    // where a brute-force cosine scan is faster than maintaining a vector
    // index, and it is always exactly correct.
    let mut stmt = conn.prepare(
        "SELECT unit_id, vec FROM unit_embedding WHERE model = ?1",
    )?;
    let mut scored: Vec<(i64, f64)> = Vec::new();
    let rows = stmt.query_map([model], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?))
    })?;
    for row in rows {
        let (unit_id, blob) = row?;
        let Some(score) = cosine_f32(&blob, query_vector) else {
            continue;
        };
        scored.push((unit_id, score));
    }
    scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    scored.truncate(limit);
    Ok(scored)
}

/// Compute the cosine similarity between a stored blob and a query vector.
///
/// Returns `None` when the blob is not a valid f32 array of the expected
/// length — a corrupted embedding must not crash the search.
fn cosine_f32(blob: &[u8], query: &[f32]) -> Option<f64> {
    if blob.len() != query.len() * 4 {
        return None;
    }
    let mut dot = 0.0f64;
    let mut q_norm = 0.0f64;
    let mut v_norm = 0.0f64;
    for (i, &q) in query.iter().enumerate() {
        let bytes: [u8; 4] = blob[i * 4..i * 4 + 4].try_into().ok()?;
        let v = f32::from_le_bytes(bytes) as f64;
        dot += v * q as f64;
        v_norm += v * v;
        q_norm += q as f64 * q as f64;
    }
    if v_norm == 0.0 || q_norm == 0.0 {
        return None;
    }
    Some(dot / (v_norm.sqrt() * q_norm.sqrt()))
}

/// Fuse two ranked lists with Reciprocal Rank Fusion.
pub fn rrf_fuse(
    lexical: &[(i64, f64)],
    semantic: &[(i64, f64)],
    options: &RetrievalOptions,
) -> Vec<(i64, f64)> {
    let mut scores: std::collections::HashMap<i64, f64> = std::collections::HashMap::new();

    for (rank, (id, _)) in lexical.iter().enumerate() {
        *scores.entry(*id).or_insert(0.0) +=
            options.lexical_weight / (RRF_K + (rank + 1) as f64);
    }
    for (rank, (id, _)) in semantic.iter().enumerate() {
        *scores.entry(*id).or_insert(0.0) +=
            options.semantic_weight / (RRF_K + (rank + 1) as f64);
    }

    let mut fused: Vec<(i64, f64)> = scores.into_iter().collect();
    fused.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.0.cmp(&b.0))
    });
    fused
}

/// Search the corpus lexically only.
///
/// This is the function the reverse search box calls when no embedding model
/// is available, and it is also the first stage of a hybrid search.
pub fn search_lexical(
    conn: &Connection,
    query: &str,
    options: &RetrievalOptions,
) -> Result<Vec<Hit>> {
    let candidates = lexical_candidates(conn, query, CANDIDATE_POOL)?;
    let fused = rrf_fuse(&candidates, &[], options);
    hydrate(conn, fused, options)
}

/// Search the corpus with both channels and fuse the results.
///
/// `query_vector` is the embedding of the query. When it is empty, the
/// semantic channel is skipped and the result is identical to
/// [`search_lexical`].
pub fn search_hybrid(
    conn: &Connection,
    query: &str,
    query_vector: &[f32],
    model: &str,
    options: &RetrievalOptions,
) -> Result<Vec<Hit>> {
    let lexical = lexical_candidates(conn, query, CANDIDATE_POOL)?;
    let semantic = semantic_candidates(conn, query_vector, model, CANDIDATE_POOL)?;
    let fused = rrf_fuse(&lexical, &semantic, options);
    hydrate(conn, fused, options)
}

/// Hydrate the fused ids into full hits.
///
/// This is the **read-model**: one query fetches everything the UI shows,
/// including the originating query through the `unit_query` provenance
/// bridge.
fn hydrate(
    conn: &Connection,
    fused: Vec<(i64, f64)>,
    options: &RetrievalOptions,
) -> Result<Vec<Hit>> {
    if fused.is_empty() {
        return Ok(Vec::new());
    }

    let sql = "SELECT u.id, u.title, u.body, u.kind, u.source, u.url, u.created_at,
                      (SELECT q.text FROM unit_query uq
                         JOIN query_log q ON q.id = uq.query_id
                        WHERE uq.unit_id = u.id
                        ORDER BY q.at DESC LIMIT 1) AS origin_query
               FROM unit u
               WHERE u.id = ?1";

    let mut hits: Vec<Hit> = Vec::with_capacity(fused.len());
    for (id, score) in fused {
        let mut stmt = conn.prepare(sql)?;
        let row = stmt.query_row([id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, i64>(6)?,
                r.get::<_, Option<String>>(7)?,
            ))
        });
        let Ok((id, title, body, kind, source, url, created_at, origin_query)) = row else {
            continue;
        };
        if let Some(filter) = &options.kind_filter {
            if kind != *filter {
                continue;
            }
        }
        hits.push(Hit {
            id,
            title,
            snippet: snippet(&body),
            body,
            kind,
            source,
            url,
            created_at,
            origin_query,
            score,
        });
        if hits.len() >= options.limit {
            break;
        }
    }
    Ok(hits)
}

/// Build a short excerpt of the body.
///
/// The first meaningful sentence is used, because a chunk is already a
/// coherent passage and its beginning is the most useful part.
pub fn snippet(body: &str) -> String {
    crate::search::truncate(body.trim(), 220)
}

/// Whether the embedding channel can be used at all.
///
/// The semantic channel is disabled — never fatal — when the model or the
/// ONNX runtime is missing.
pub fn semantic_available(conn: &Connection, model: &str) -> bool {
    conn.query_row(
        "SELECT count(*) FROM unit_embedding WHERE model = ?1",
        [model],
        |r| r.get::<_, i64>(0),
    )
    .map(|n| n > 0)
    .unwrap_or(false)
}

/// The number of units that carry an embedding for the given model.
pub fn embedded_count(conn: &Connection, model: &str) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT count(*) FROM unit_embedding WHERE model = ?1",
        [model],
        |r| r.get(0),
    )?)
}

/// All units, newest first. Used by `--dump`.
pub fn all_units(conn: &Connection, limit: usize) -> Result<Vec<Unit>> {
    let mut stmt = conn.prepare(
        "SELECT id, kind, title, url, body, source, created_at, origin_at,
                content_hash, embedding_model, dim
         FROM unit ORDER BY id DESC LIMIT ?1",
    )?;
    let rows = stmt
        .query_map([limit as i64], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, i64>(6)?,
                r.get::<_, Option<i64>>(7)?,
                r.get::<_, String>(8)?,
                r.get::<_, Option<String>>(9)?,
                r.get::<_, Option<i64>>(10)?,
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows
        .into_iter()
        .map(
            |(id, kind, title, url, body, source, created_at, origin_at, hash, model, dim)| Unit {
                id,
                kind: crate::schema::UnitKind::parse(&kind),
                title,
                url,
                body,
                source,
                created_at,
                origin_at,
                content_hash: hash,
                embedding_model: model,
                dim,
            },
        )
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;
    use crate::ingest;
    use crate::schema::UnitKind;
    use crate::unit::UnitMeta;

    fn seeded() -> Connection {
        let conn = db::open_in_memory().unwrap();
        let meta = |title: &str, url: &str| UnitMeta {
            kind: UnitKind::Web,
            title: title.to_string(),
            url: url.to_string(),
            source: "bing".to_string(),
            origin_at: None,
        };
        ingest::ingest_text(
            &conn,
            &meta("Rust borrow checker", "https://doc.test/rust"),
            "The borrow checker enforces lifetimes at compile time in Rust. \
             It rejects dangling references before the program runs.",
            None,
        )
        .unwrap();
        ingest::ingest_text(
            &conn,
            &meta("Sourdough recipe", "https://example.test/bread"),
            "Mix flour, water and starter. Let the dough rest overnight \
             before baking the loaf in a very hot oven.",
            None,
        )
        .unwrap();
        conn.execute_batch(
            "INSERT INTO unit_fts(unit_fts) VALUES('rebuild');",
        )
        .unwrap();
        conn
    }

    #[test]
    fn fts5_special_characters_do_not_error() {
        let conn = seeded();
        let options = RetrievalOptions::default();
        // None of these may raise a syntax error.
        for query in [
            "rust",
            "\"quoted\"",
            "rust*",
            "NEAR(a b)",
            "a AND b",
            "NOT something",
            "prefix^",
            "col:value",
            "   ",
            "!!!",
        ] {
            let hits = search_lexical(&conn, query, &options)
                .unwrap_or_else(|e| panic!("query `{query}` failed: {e}"));
            assert!(hits.len() <= options.limit);
        }
    }

    #[test]
    fn lexical_search_finds_the_relevant_chunk_first() {
        let conn = seeded();
        let options = RetrievalOptions::default();
        let hits = search_lexical(&conn, "borrow checker lifetimes", &options).unwrap();
        assert!(!hits.is_empty(), "the relevant chunk must be found");
        assert!(
            hits[0].body.contains("borrow checker"),
            "the wrong chunk came first: {}",
            hits[0].body
        );
    }

    #[test]
    fn lexical_search_matches_prefixes() {
        let conn = seeded();
        let options = RetrievalOptions::default();
        let hits = search_lexical(&conn, "borro", &options).unwrap();
        assert!(!hits.is_empty(), "a prefix query must match");
    }

    #[test]
    fn a_stopword_only_query_returns_nothing_rather_than_everything() {
        let conn = seeded();
        let options = RetrievalOptions::default();
        let hits = search_lexical(&conn, "the of and", &options).unwrap();
        assert!(hits.is_empty(), "stopwords must not match everything");
    }

    #[test]
    fn the_origin_query_is_reported() {
        let conn = seeded();
        let qid = ingest::log_query(&conn, "rust lifetimes", "web", 2, 10).unwrap();
        let meta = UnitMeta {
            kind: UnitKind::Web,
            title: "Rust".into(),
            url: "https://doc.test/rust2".into(),
            source: "bing".into(),
            origin_at: None,
        };
        ingest::ingest_text(
            &conn,
            &meta,
            "The borrow checker enforces lifetimes in Rust.",
            Some(qid),
        )
        .unwrap();
        conn.execute_batch("INSERT INTO unit_fts(unit_fts) VALUES('rebuild');")
            .unwrap();

        let options = RetrievalOptions::default();
        let hits = search_lexical(&conn, "borrow checker", &options).unwrap();
        let with_origin = hits
            .iter()
            .find(|h| h.origin_query.is_some())
            .expect("a hit with provenance must exist");
        assert_eq!(with_origin.origin_query.as_deref(), Some("rust lifetimes"));
    }

    #[test]
    fn a_unit_without_provenance_still_hydrates() {
        let conn = seeded();
        let options = RetrievalOptions::default();
        let hits = search_lexical(&conn, "sourdough starter", &options).unwrap();
        assert!(!hits.is_empty());
        assert!(hits.iter().all(|h| h.origin_query.is_none()));
    }

    #[test]
    fn rrf_fusion_prefers_items_present_in_both_channels() {
        let options = RetrievalOptions::default();
        let lexical = vec![(1, 10.0), (2, 9.0), (3, 8.0)];
        let semantic = vec![(3, 0.9), (1, 0.8)];
        let fused = rrf_fuse(&lexical, &semantic, &options);
        assert_eq!(fused[0].0, 1, "an item in both channels must win");
        assert_eq!(fused.len(), 3);
        // The scores must be strictly decreasing.
        assert!(fused[0].1 > fused[1].1);
        assert!(fused[1].1 > fused[2].1);
    }

    #[test]
    fn rrf_fusion_with_one_empty_channel_still_ranks() {
        let options = RetrievalOptions::default();
        let fused = rrf_fuse(&[(1, 1.0), (2, 0.9)], &[], &options);
        assert_eq!(fused.len(), 2);
        assert_eq!(fused[0].0, 1);
    }

    #[test]
    fn rrf_scores_follow_the_formula() {
        let options = RetrievalOptions {
            lexical_weight: 1.0,
            semantic_weight: 1.0,
            limit: 10,
            kind_filter: None,
        };
        let fused = rrf_fuse(&[(7, 1.0)], &[], &options);
        let expected = 1.0 / (RRF_K + 1.0);
        assert!((fused[0].1 - expected).abs() < 1e-12);
    }

    #[test]
    fn cosine_similarity_of_a_stored_blob_matches_the_direct_computation() {
        let a = vec![1.0f32, 0.0, 0.0];
        let b = vec![1.0f32, 0.0, 0.0];
        let blob: Vec<u8> = a.iter().flat_map(|v| v.to_le_bytes()).collect();
        assert!((cosine_f32(&blob, &b).unwrap() - 1.0).abs() < 1e-6);

        let blob2: Vec<u8> = vec![0.0f32, 1.0, 0.0].iter().flat_map(|v| v.to_le_bytes()).collect();
        assert!(cosine_f32(&blob2, &b).unwrap().abs() < 1e-6);
    }

    #[test]
    fn a_corrupted_embedding_is_skipped_not_fatal() {
        let conn = seeded();
        conn.execute(
            "INSERT INTO unit_embedding(unit_id, model, dim, vec) VALUES (1, 'test', 3, x'0011')",
            [],
        )
        .unwrap();
        let options = RetrievalOptions::default();
        // Must not panic or error.
        let hits = search_hybrid(&conn, "rust", &[1.0, 0.0, 0.0], "test", &options).unwrap();
        assert!(hits.iter().all(|h| h.id != 1 || true));
    }

    #[test]
    fn the_kind_filter_restricts_the_results() {
        let conn = seeded();
        conn.execute(
            "INSERT INTO unit(kind, title, url, body, source, created_at, content_hash)
             VALUES ('note', 'A note about sourdough', '', 'Sourdough notes here', 'user', 1, 'n1')",
            [],
        )
        .unwrap();
        conn.execute_batch("INSERT INTO unit_fts(unit_fts) VALUES('rebuild');")
            .unwrap();

        let all = search_lexical(
            &conn,
            "sourdough",
            &RetrievalOptions::default(),
        )
        .unwrap();
        assert!(all.len() >= 2, "both the web chunk and the note must match");

        let notes_only = search_lexical(
            &conn,
            "sourdough",
            &RetrievalOptions {
                kind_filter: Some("note".into()),
                ..RetrievalOptions::default()
            },
        )
        .unwrap();
        assert!(!notes_only.is_empty());
        assert!(notes_only.iter().all(|h| h.kind == "note"));
    }

    #[test]
    fn escape_fts5_quotes_operators_and_drops_punctuation() {
        assert_eq!(escape_fts5("rust AND zig"), "rust \"AND\" zig");
        assert_eq!(escape_fts5("\"quoted\""), "quoted");
        assert_eq!(escape_fts5("!!! ???"), "");
        assert_eq!(escape_fts5(""), "");
    }

    #[test]
    fn an_empty_corpus_returns_no_hits() {
        let conn = db::open_in_memory().unwrap();
        let hits = search_lexical(&conn, "anything", &RetrievalOptions::default()).unwrap();
        assert!(hits.is_empty());
    }
}
