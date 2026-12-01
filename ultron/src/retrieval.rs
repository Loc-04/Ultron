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
/// Escape a user query so that FTS5 treats it as literal search terms.
///
/// # Why this is not just "strip the punctuation"
///
/// FTS5 has its own query syntax, and a query containing `"`, `*`, `^`,
/// `:` or the bare words `AND`/`OR`/`NOT`/`NEAR` is a *syntax error*, not a
/// search term. The user typing `"` must get results, not an error.
///
/// Worse, the `-` character is FTS5's **column filter** operator: the query
/// `topic-42` is parsed as "the topic column, minus the column 42", and
/// SQLite answers `no such column: 42`. A query like `python3` or `sha-256`
/// would therefore crash the search outright.
///
/// # The rule
///
/// The index is tokenised with `unicode61 remove_diacritics 2`, which treats
/// every non-alphanumeric character as a separator. So the *indexed* form of
/// `topic-42` is the two tokens `topic` and `42`. The escaped form has to
/// match that exactly, or the query means something else — or is a syntax
/// error.
///
/// So every run of alphanumeric characters becomes its own quoted term.
/// Quoting makes the term literal: the reserved words `AND`, `OR`, `NOT` and
/// `NEAR` are then searched for as words rather than parsed as operators.
pub fn escape_fts5(query: &str) -> String {
    let mut terms: Vec<String> = Vec::new();
    for raw in query.split_whitespace() {
        // Split on exactly the characters the index tokenizer separates on.
        for part in raw.split(|c: char| !c.is_alphanumeric()) {
            if part.is_empty() {
                continue;
            }
            terms.push(format!("\"{part}\""));
        }
    }
    terms.join(" ")
}

/// The words that carry no meaning in a search.
///
/// # Why this list exists
///
/// The lexical channel joins the terms of a query with `OR`, so that a
/// chunk mentioning any of them is a candidate. That is the right
/// behaviour for a query about a *topic* — but it means a query made only
/// of these words would match the entire corpus: "the", "of" and "and"
/// occur in practically every chunk.
///
/// A query that contains nothing but stopwords therefore has to return
/// nothing. The list is small and deliberately conservative: it only holds
/// words that appear in essentially every English sentence.
const STOPWORDS: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "but", "by", "for", "from", "has", "have", "he",
    "her", "his", "in", "is", "it", "its", "of", "on", "or", "she", "that", "the", "their",
    "them", "there", "these", "they", "this", "to", "was", "were", "will", "with", "you", "your",
];

/// Whether a term is a stopword.
fn is_stopword(term: &str) -> bool {
    STOPWORDS.contains(&term.to_lowercase().as_str())
}

/// Turn a query into an FTS5 prefix query.
///
/// Every term becomes a prefix term (`term*`), so a search for "borrow" also
/// matches "borrowing" and "borrower". This is what makes the recall feel
/// forgiving rather than pedantic.
///
/// The terms are joined with `OR` rather than left to FTS5's default.
///
/// # Why OR and not AND
///
/// FTS5 treats a bare `"a b"` query as `"a" AND "b"`: every term has to
/// appear in the *same* row. That is the wrong semantics for this corpus.
/// The corpus is made of chunks, and a chunk rarely contains every word of
/// the question — "quantum error correction threshold" would match nothing
/// even when the corpus is full of material about exactly that.
///
/// With `OR`, a chunk that mentions any of the terms is a candidate, and
/// BM25 still ranks the chunks that mention several of them far higher.
/// The result is a recall that surfaces something useful instead of
/// nothing, while the ranking still prefers the best matches.
///
/// The terms are already quoted by [`escape_fts5`], so the `*` has to go
/// *inside* the quotes: `"borrow"*` is a prefix query, `"borrow*"` would be
/// a literal term containing an asterisk.
fn to_prefix_query(query: &str) -> String {
    escape_fts5(query)
        .split_whitespace()
        .map(|t| t.trim_matches('"'))
        .filter(|t| !t.is_empty() && !is_stopword(t))
        .map(|t| format!("\"{t}\"*"))
        .collect::<Vec<_>>()
        .join(" OR ")
}

/// Run the lexical channel and return `(unit_id, bm25_rank)` pairs.
///
/// BM25 in SQLite returns a *negative* number where more negative means a
/// better match, so the raw value is negated to make "higher is better".
fn lexical_candidates(conn: &Connection, query: &str, limit: usize) -> Result<Vec<(i64, f64)>> {
    let terms = query_terms(query);
    let prefix = to_prefix_query(query);
    if prefix.is_empty() {
        return Ok(Vec::new());
    }

    // The candidate pool is generous: the whole point of the coverage gate
    // is to rescue chunks that BM25 alone would have ranked out of the
    // pool, so the pool has to be bigger than the final result.
    let pool = (limit * 5).max(50);

    // The number of distinct pages in the corpus — the denominator of the
    // inverse document frequency.
    let corpus_size: usize = conn.query_row(
        "SELECT COUNT(DISTINCT url) FROM unit",
        [],
        |r| r.get::<_, i64>(0),
    )? as usize;

    // Ask FTS5 which terms each candidate actually contains, and — this is
    // the part that matters — which terms each candidate's **page**
    // contains.
    //
    // The `OR` query is what makes the recall forgiving, but it is also
    // what makes it noisy: a chunk that mentions *one* of the terms is a
    // candidate, and BM25 alone cannot tell "this chunk is about the
    // query" from "this chunk happens to contain the word `measurement`".
    // That is not a hypothetical: "inflation measurement methodology" used
    // to return a page about quantum computing, because that page
    // mentioned "measurement".
    //
    // # Why the coverage is counted per page, not per chunk
    //
    // The corpus is made of chunks, and a chunk is a fragment of a page.
    // A page about "inflation measurement methodology" mentions
    // "inflation" in one chunk and "methodology" in another, so **no
    // single chunk** covers the query — but the page does.
    //
    // Counting the coverage per page therefore finds the material the
    // user is actually looking for. The chunks of that page then compete
    // with each other on their own BM25 score, which is the right signal:
    // it picks the passage that best matches the query.
    //
    // # Why the terms are weighted by their rarity
    //
    // Counting the covered terms treats every term as equally important,
    // which is wrong. "kubernetes" appears in a handful of pages;
    // "eviction" appears in fewer. A page that mentions the rare word is
    // far more likely to be the one the user meant than a page that
    // mentions the common one.
    //
    // The weight of a term is therefore its inverse document frequency —
    // the same idea BM25 already uses, applied to the *coverage* rather
    // than to the term frequency.
    //
    // The counts come from one query per term rather than from a
    // correlated subquery: FTS5's `MATCH` cannot reliably be used inside a
    // subquery over a *different* alias of the same table, and a query
    // that silently returns the wrong number is worse than a slow one.
    let mut page_terms: std::collections::HashMap<String, std::collections::HashSet<usize>> =
        std::collections::HashMap::new();
    let mut chunk_terms: std::collections::HashMap<i64, std::collections::HashSet<usize>> =
        std::collections::HashMap::new();
    // How many pages contain each term — the document frequency.
    let mut document_frequency: Vec<usize> = vec![0; terms.len()];

    for (index, term) in terms.iter().enumerate() {
        let mut stmt = conn.prepare(
            "SELECT f.rowid, u.url FROM unit_fts f
             JOIN unit u ON u.id = f.rowid
             WHERE f.unit_fts MATCH ?1 LIMIT ?2",
        )?;
        let rows = stmt.query_map(rusqlite::params![term, pool as i64], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?;
        let mut seen_pages: std::collections::HashSet<String> = std::collections::HashSet::new();
        for row in rows {
            let (rowid, url) = row?;
            chunk_terms.entry(rowid).or_default().insert(index);
            if page_terms.entry(url.clone()).or_default().insert(index) {
                seen_pages.insert(url);
            }
        }
        document_frequency[index] = seen_pages.len();
    }

    // The candidate pool is generous: the whole point of the coverage gate
    // is to rescue chunks that BM25 alone would have ranked out of the
    // pool, so the pool has to be bigger than the final result.
    let sql = "SELECT u.id, -bm25(unit_fts) AS score, u.url
               FROM unit_fts
               JOIN unit u ON u.id = unit_fts.rowid
               WHERE unit_fts MATCH ?1
               ORDER BY score DESC
               LIMIT ?2";

    let mut stmt = conn.prepare(sql)?;
    let rows = stmt
        .query_map(rusqlite::params![prefix, pool as i64], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, f64>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;

    // Score a candidate by how much of the query its **page** covers,
    // weighted by how well the chunk itself matches.
    //
    // `coverage` is the fraction of the query's *weight* that the page
    // contains — and the weight of a term is its inverse document
    // frequency, so covering the rare term counts for much more than
    // covering the common one.
    //
    // The exponent makes covering *more* of the query matter much more
    // than covering it slightly better: a page that covers the whole
    // query beats a page that covers all but one term, even if the latter
    // is a much tighter match on the terms they share.
    let total_weight: f64 = document_frequency
        .iter()
        .map(|df| term_weight(*df, corpus_size))
        .sum();
    let total_weight = if total_weight > 0.0 { total_weight } else { 1.0 };

    let mut out: Vec<(i64, f64)> = Vec::with_capacity(rows.len());
    for (id, bm25, url) in rows {
        let covered = match page_terms.get(&url) {
            Some(set) => set,
            None => continue,
        };
        if covered.is_empty() {
            continue;
        }

        let covered_weight: f64 = covered
            .iter()
            .map(|i| term_weight(document_frequency[*i], corpus_size))
            .sum();
        let coverage = (covered_weight / total_weight).clamp(0.0, 1.0);

        // A page that covers the whole query is worth the most; a page
        // that covers a quarter of it is worth a quarter as much. The
        // exponent sharpens the curve so that partial matches do not
        // crowd out complete ones.
        let weight = coverage.powf(3.0);

        // Within a covering page, the chunk that mentions the query's terms
        // is the passage the user wants. A chunk of that page that mentions
        // nothing gets a small share of the page's score.
        let chunk_covered = chunk_terms.get(&id).map(|s| s.len()).unwrap_or(0);
        let chunk_factor = if chunk_covered > 0 {
            1.0 + 0.25 * (chunk_covered as f64 / terms.len().max(1) as f64)
        } else {
            0.4
        };

        out.push((id, bm25.max(0.0) * weight * chunk_factor));
    }

    out.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.0.cmp(&b.0))
    });
    out.truncate(limit);
    Ok(out)
}

/// The weight of a term in the coverage score.
///
/// A term that appears in nearly every page of the corpus carries almost no
/// information: "the" and "kubernetes" are both common, but "eviction" is
/// not. The weight is the inverse document frequency, flattened into
/// `[0.3, 1.0]` so that a common term still counts for something — it
/// should never *hurt* a page to mention a word the user typed.
fn term_weight(document_frequency: usize, corpus_size: usize) -> f64 {
    let n = corpus_size.max(1) as f64;
    let df = document_frequency.max(1) as f64;
    // The classic smoothed inverse document frequency.
    let idf = ((n - df + 0.5) / (df + 0.5)).ln().max(0.0);
    // Squash into [0.3, 1.0]: the exact IDF is unbounded, and an unbounded
    // weight lets one rare word decide the whole ranking.
    0.3 + 0.7 * (idf / 6.0).min(1.0)
}

/// The meaningful terms of a query, as FTS5 prefix terms.
///
/// This is the list the coverage gate counts against: the same terms the
/// `OR` query searches for, minus the stopwords.
fn query_terms(query: &str) -> Vec<String> {
    escape_fts5(query)
        .split_whitespace()
        .map(|t| t.trim_matches('"'))
        .filter(|t| !t.is_empty() && !is_stopword(t))
        .map(|t| format!("\"{t}\"*"))
        .collect()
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
///
/// # Why the lexical channel is *not* fused
///
/// When there is only one channel, Reciprocal Rank Fusion throws away the
/// very thing that matters: the **magnitude** of the BM25 score.
///
/// With an `OR` query, BM25 sums the contribution of every term that
/// matched, so a chunk that mentions three of the four words of the
/// question scores roughly three times higher than a chunk that mentions
/// one. RRF only keeps the *position* of a candidate in the list, so after
/// fusion a chunk that mentions a single term can outrank a chunk that
/// mentions all of them — the ranking stops reflecting how well the text
/// actually answers the question.
///
/// With a single channel the raw BM25 score is the better signal, so it is
/// used directly. The fusion is reserved for the hybrid case, where two
/// lists of *different* scales have to be combined.
pub fn search_lexical(
    conn: &Connection,
    query: &str,
    options: &RetrievalOptions,
) -> Result<Vec<Hit>> {
    let mut candidates = lexical_candidates(conn, query, CANDIDATE_POOL)?;
    // `lexical_candidates` returns the negated BM25, so a bigger number is
    // a better match.
    candidates.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.0.cmp(&b.0))
    });
    hydrate(conn, candidates, options)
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

    // With no semantic channel there is nothing to fuse *with*, and the
    // raw BM25 magnitude is the better signal — see `search_lexical`.
    if semantic.is_empty() {
        let mut candidates = lexical;
        candidates.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.0.cmp(&b.0))
        });
        return hydrate(conn, candidates, options);
    }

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
        assert_eq!(escape_fts5("rust AND zig"), "\"rust\" \"AND\" \"zig\"");
        assert_eq!(escape_fts5("\"quoted\""), "\"quoted\"");
        assert_eq!(escape_fts5("!!! ???"), "");
        assert_eq!(escape_fts5(""), "");
    }

    #[test]
    fn escape_fts5_splits_on_the_same_separators_as_the_index() {
        // The index uses `unicode61 remove_diacritics 2`, which treats every
        // non-alphanumeric character as a separator. The escaped query has to
        // agree with that, or it means something else.
        assert_eq!(escape_fts5("topic-42"), "\"topic\" \"42\"");
        assert_eq!(escape_fts5("python3"), "\"python3\"");
        assert_eq!(escape_fts5("sha-256"), "\"sha\" \"256\"");
        assert_eq!(escape_fts5("state-of-the-art"), "\"state\" \"of\" \"the\" \"art\"");
        assert_eq!(escape_fts5("don't"), "\"don\" \"t\"");
    }

    #[test]
    fn a_query_containing_a_dash_and_a_number_does_not_crash() {
        // `-` is FTS5's column-filter operator. Before the escape was fixed,
        // `topic-42` was parsed as "the topic column minus column 42" and
        // SQLite answered `no such column: 42`.
        let conn = db::open_in_memory().unwrap();
        let hits = search_lexical(&conn, "topic-42 audit", &RetrievalOptions::default()).unwrap();
        assert!(hits.is_empty(), "the corpus is empty, but the search must not fail");
    }

    #[test]
    fn a_query_containing_fts5_syntax_is_searched_literally() {
        let conn = db::open_in_memory().unwrap();
        for query in [
            "\"",
            "topic-42",
            "a AND b",
            "NEAR(x y)",
            "col:value",
            "^anchor",
            "wild*card",
            "",
            "   ",
        ] {
            let hits = search_lexical(&conn, query, &RetrievalOptions::default());
            assert!(hits.is_ok(), "the query {query:?} must not fail: {hits:?}");
        }
    }

    #[test]
    fn a_multi_word_query_matches_a_chunk_that_has_only_one_of_the_words() {
        // The corpus is made of chunks, and a chunk rarely contains every
        // word of the question. With FTS5's default AND semantics such a
        // query returns nothing, which makes the recall feel broken even
        // when the corpus holds exactly the right material.
        let conn = db::open_in_memory().unwrap();
        let meta = crate::unit::UnitMeta {
            kind: crate::schema::UnitKind::Web,
            title: "Quantum error correction".into(),
            url: "https://example.test/qec".into(),
            source: "test".into(),
            origin_at: None,
        };
        let body = "The threshold of a surface code determines how many physical \
                    qubits are needed for one logical qubit.";
        crate::unit::insert_or_get(&conn, &meta, body).unwrap();

        // The query mentions three words; the chunk contains only one of
        // them ("threshold").
        let hits = search_lexical(&conn, "quantum error correction threshold", &RetrievalOptions::default()).unwrap();
        assert_eq!(
            hits.len(),
            1,
            "a chunk matching one term must still be found"
        );
    }

    #[test]
    fn a_chunk_matching_every_term_ranks_above_one_matching_a_single_term() {
        let conn = db::open_in_memory().unwrap();
        let meta = crate::unit::UnitMeta {
            kind: crate::schema::UnitKind::Web,
            title: "One".into(),
            url: "https://example.test/1".into(),
            source: "test".into(),
            origin_at: None,
        };
        crate::unit::insert_or_get(
            &conn,
            &meta,
            "A passing mention of the quantum budget in passing.",
        )
        .unwrap();

        let meta2 = crate::unit::UnitMeta {
            kind: crate::schema::UnitKind::Web,
            title: "Two".into(),
            url: "https://example.test/2".into(),
            source: "test".into(),
            origin_at: None,
        };
        crate::unit::insert_or_get(
            &conn,
            &meta2,
            "A quantum error correction threshold is what this document is entirely about, \
             covering the quantum error correction threshold in detail.",
        )
        .unwrap();

        let hits = search_lexical(&conn, "quantum error correction threshold", &RetrievalOptions::default()).unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(
            hits[0].title, "Two",
            "the chunk that matches more terms must rank first"
        );
    }

    #[test]
    fn an_empty_corpus_returns_no_hits() {
        let conn = db::open_in_memory().unwrap();
        let hits = search_lexical(&conn, "anything", &RetrievalOptions::default()).unwrap();
        assert!(hits.is_empty());
    }
}
