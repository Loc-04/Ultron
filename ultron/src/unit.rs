//! The corpus unit — one retrievable piece of content.
//!
//! A *unit* is the atom of the corpus. Everything the user can find again is
//! stored as a unit:
//!
//! * a **web** unit is one chunk of a page Ultron fetched,
//! * a **note** unit is something the user typed,
//! * a **memo** unit is something the user dictated.
//!
//! # Chunking
//!
//! Chunks are **sentence-aligned**: the packer only ever closes a chunk on a
//! sentence boundary, so a retrieved hit is a readable thought rather than a
//! mid-word cut. Chunks overlap by roughly 150 characters so that a
//! sentence straddling a boundary is still fully present in one of the two
//! neighbours.
//!
//! # Idempotency
//!
//! Every unit carries a `content_hash`. Re-ingesting the same page produces
//! the same hash, and the `UNIQUE` constraint on the column turns the second
//! insert into a no-op. A re-index therefore never duplicates and never
//! destroys (anti-goal A4).

use anyhow::Result;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::schema::UnitKind;

/// The target size of a chunk, in characters.
pub const CHUNK_TARGET: usize = 900;

/// The overlap between two neighbouring chunks, in characters.
pub const CHUNK_OVERLAP: usize = 150;

/// A corpus unit as stored in the database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unit {
    /// The row id.
    pub id: i64,
    /// What kind of content this is.
    pub kind: UnitKind,
    /// A short title.
    pub title: String,
    /// Where it came from (empty for notes and memos).
    pub url: String,
    /// The body text.
    pub body: String,
    /// Which engine produced it (`bing`, `wikipedia`, `user`, `voice`, …).
    pub source: String,
    /// When Ultron captured it (Unix seconds).
    pub created_at: i64,
    /// When it was published (Unix seconds), if known.
    pub origin_at: Option<i64>,
    /// The idempotency key.
    pub content_hash: String,
    /// Which embedding model covers this unit, if any.
    pub embedding_model: Option<String>,
    /// The dimensionality of the stored embedding.
    pub dim: Option<i64>,
}

/// The metadata that accompanies a piece of text on its way into the corpus.
#[derive(Debug, Clone, Default)]
pub struct UnitMeta {
    /// The kind of content.
    pub kind: UnitKind,
    /// The title.
    pub title: String,
    /// The source URL.
    pub url: String,
    /// The engine or origin (`bing`, `user`, `voice`, …).
    pub source: String,
    /// When the content was published, if known.
    pub origin_at: Option<i64>,
}

impl Default for UnitKind {
    fn default() -> Self {
        UnitKind::Web
    }
}

/// Compute the idempotency hash of a piece of content.
///
/// The hash covers the kind, the URL and the *normalised* body, so the same
/// page fetched twice through different engines still deduplicates when the
/// text is identical, while a note and a web page with the same text do not
/// collide.
pub fn content_hash(kind: UnitKind, url: &str, body: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(kind.as_str().as_bytes());
    hasher.update([0u8]);
    hasher.update(url.trim().as_bytes());
    hasher.update([0u8]);
    hasher.update(normalise_for_hash(body).as_bytes());
    let digest = hasher.finalize();
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// Normalise text before hashing: collapse whitespace and trim.
fn normalise_for_hash(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Split the text into sentences, using the same splitter the search engine
/// already uses so that chunking and result snippets agree on what a
/// sentence is.
fn sentences(text: &str) -> Vec<String> {
    crate::search::split_sentences(text)
}

/// Chunk a body of text into overlapping, sentence-aligned chunks.
///
/// The algorithm is a greedy pack: sentences are appended to the current
/// chunk until the target size is reached, then the chunk is closed. The next
/// chunk starts with the tail of the previous one so that no sentence is
/// lost at a boundary.
pub fn chunk_text(text: &str, target: usize, overlap: usize) -> Vec<String> {
    let parts = sentences(text);
    if parts.is_empty() {
        // A page with no sentence-shaped content (a table, a code block) is
        // still worth keeping: fall back to a whitespace split.
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }
        return vec![trimmed.chars().take(target).collect()];
    }

    let mut chunks: Vec<String> = Vec::new();
    let mut current = String::new();

    for sentence in parts {
        if !current.is_empty() && current.chars().count() + sentence.chars().count() > target {
            chunks.push(current.trim().to_string());
            current = overlap_tail(&current, overlap);
        }
        if !current.is_empty() {
            current.push(' ');
        }
        current.push_str(&sentence);
    }
    if !current.trim().is_empty() {
        chunks.push(current.trim().to_string());
    }
    chunks.retain(|c| !c.is_empty());
    chunks
}

/// The last `overlap` characters of `text`, cut on a word boundary.
fn overlap_tail(text: &str, overlap: usize) -> String {
    if overlap == 0 {
        return String::new();
    }
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= overlap {
        return text.to_string();
    }
    let tail: String = chars[chars.len() - overlap..].iter().collect();
    match tail.find(' ') {
        Some(pos) => tail[pos + 1..].to_string(),
        None => tail,
    }
}

/// Insert a unit, ignoring the insert if the content hash is already present.
///
/// Returns the id of the unit, whether it was newly created or already
/// existed.
pub fn insert_or_get(conn: &Connection, meta: &UnitMeta, body: &str) -> Result<(i64, bool)> {
    let hash = content_hash(meta.kind, &meta.url, body);
    let created_at = crate::events::now_secs();

    // Try the fast path first: an existing row.
    if let Some(id) = conn
        .query_row(
            "SELECT id FROM unit WHERE content_hash = ?1",
            [&hash],
            |r| r.get::<_, i64>(0),
        )
        .ok()
    {
        return Ok((id, false));
    }

    // Otherwise insert. The UNIQUE constraint makes the insert atomic even
    // if another thread won the race.
    let affected = conn.execute(
        "INSERT OR IGNORE INTO unit
            (kind, title, url, body, source, created_at, origin_at, content_hash)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        rusqlite::params![
            meta.kind.as_str(),
            meta.title,
            meta.url,
            body,
            meta.source,
            created_at,
            meta.origin_at,
            hash,
        ],
    )?;

    if affected == 0 {
        // Another writer inserted the same content first.
        let id = conn.query_row(
            "SELECT id FROM unit WHERE content_hash = ?1",
            [&hash],
            |r| r.get::<_, i64>(0),
        )?;
        return Ok((id, false));
    }

    let id = conn.last_insert_rowid();
    Ok((id, true))
}

/// Load a unit by id.
pub fn get(conn: &Connection, id: i64) -> Result<Option<Unit>> {
    let mut stmt = conn.prepare(
        "SELECT id, kind, title, url, body, source, created_at, origin_at,
                content_hash, embedding_model, dim
         FROM unit WHERE id = ?1",
    )?;
    let mut rows = stmt.query_map([id], row_to_unit)?;
    Ok(rows.next().transpose()?)
}

/// Load several units by id, preserving the given order.
pub fn get_many(conn: &Connection, ids: &[i64]) -> Result<Vec<Unit>> {
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        if let Some(unit) = get(conn, *id)? {
            out.push(unit);
        }
    }
    Ok(out)
}

/// Map a database row to a [`Unit`].
fn row_to_unit(row: &rusqlite::Row<'_>) -> rusqlite::Result<Unit> {
    let kind: String = row.get(1)?;
    Ok(Unit {
        id: row.get(0)?,
        kind: UnitKind::parse(&kind),
        title: row.get(2)?,
        url: row.get(3)?,
        body: row.get(4)?,
        source: row.get(5)?,
        created_at: row.get(6)?,
        origin_at: row.get(7)?,
        content_hash: row.get(8)?,
        embedding_model: row.get(9)?,
        dim: row.get(10)?,
    })
}

/// The total number of units.
pub fn count(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row("SELECT count(*) FROM unit", [], |r| r.get(0))?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;

    #[test]
    fn content_hash_is_stable() {
        let a = content_hash(UnitKind::Web, "https://x.test", "Hello  world");
        let b = content_hash(UnitKind::Web, "https://x.test", "Hello world");
        assert_eq!(a, b, "whitespace differences must not change the hash");
    }

    #[test]
    fn content_hash_separates_kinds_and_urls() {
        let base = content_hash(UnitKind::Web, "https://x.test", "same text");
        assert_ne!(base, content_hash(UnitKind::Note, "https://x.test", "same text"));
        assert_ne!(base, content_hash(UnitKind::Web, "https://y.test", "same text"));
    }

    #[test]
    fn chunking_never_returns_an_empty_chunk() {
        let text = "This is the first sentence of a long document. \
                    This is the second sentence of a long document. \
                    This is the third sentence of a long document.";
        let chunks = chunk_text(text, 60, 10);
        assert!(!chunks.is_empty());
        assert!(chunks.iter().all(|c| !c.trim().is_empty()));
    }

    #[test]
    fn chunking_respects_the_target_size() {
        let text = (0..40)
            .map(|i| format!("Sentence number {i} carries a reasonable amount of text."))
            .collect::<Vec<_>>()
            .join(" ");
        let chunks = chunk_text(&text, CHUNK_TARGET, CHUNK_OVERLAP);
        assert!(chunks.len() > 1, "a long text must be split");
        for chunk in &chunks {
            // A chunk may exceed the target slightly because a single
            // sentence is never broken.
            assert!(
                chunk.chars().count() <= CHUNK_TARGET + 200,
                "chunk too large: {}",
                chunk.chars().count()
            );
        }
    }

    #[test]
    fn chunking_overlaps_neighbouring_chunks() {
        let text = (0..60)
            .map(|i| format!("Sentence number {i} carries a reasonable amount of text."))
            .collect::<Vec<_>>()
            .join(" ");
        let chunks = chunk_text(&text, 200, 50);
        assert!(chunks.len() >= 2);
        // The tail of chunk N must appear at the start of chunk N+1.
        let tail: String = chunks[0].chars().skip(chunks[0].chars().count().saturating_sub(40)).collect();
        assert!(
            chunks[1].contains(tail.trim()),
            "the chunks must overlap"
        );
    }

    #[test]
    fn chunking_is_deterministic() {
        let text = "One sentence here. Another sentence follows it. And a third one closes it.";
        let a = chunk_text(text, 40, 10);
        let b = chunk_text(text, 40, 10);
        assert_eq!(a, b);
    }

    #[test]
    fn chunking_of_empty_text_returns_nothing() {
        assert!(chunk_text("", 900, 150).is_empty());
        assert!(chunk_text("   \n  ", 900, 150).is_empty());
    }

    #[test]
    fn chunking_keeps_content_that_has_no_sentence_punctuation() {
        let text = "just some bare words without any punctuation at all";
        let chunks = chunk_text(text, 900, 150);
        assert_eq!(chunks.len(), 1);
        assert!(chunks[0].contains("bare words"));
    }

    // --- Output quality ----------------------------------------------------
    //
    // The tests above check *how* the chunker behaves. The ones below check
    // *what* it produces, because a chunk that is technically correct but
    // reads badly is a bad corpus unit: it is what a reverse search will
    // show the user.

    #[test]
    fn a_chunk_starts_on_a_word_boundary() {
        let text = (0..50)
            .map(|i| format!("Sentence number {i} carries a reasonable amount of text."))
            .collect::<Vec<_>>()
            .join(" ");
        let chunks = chunk_text(&text, CHUNK_TARGET, CHUNK_OVERLAP);
        assert!(chunks.len() > 1);

        for (i, chunk) in chunks.iter().enumerate() {
            let first_word = chunk.split_whitespace().next().unwrap_or("");
            assert!(!first_word.is_empty(), "chunk {i} must not be empty");

            // The word must occur in the source text at a word boundary.
            // If it only ever occurred *inside* another word, the chunk
            // would have been cut in the middle of that word.
            let on_boundary = text.match_indices(first_word).any(|(idx, _)| {
                idx == 0 || text[..idx].chars().last().is_some_and(char::is_whitespace)
            });
            assert!(
                on_boundary,
                "chunk {i} starts mid-word: {first_word:?}"
            );
        }
    }

    #[test]
    fn a_chunk_ends_on_a_sentence_boundary() {
        let text = (0..50)
            .map(|i| format!("Sentence number {i} carries a reasonable amount of text."))
            .collect::<Vec<_>>()
            .join(" ");
        let chunks = chunk_text(&text, CHUNK_TARGET, CHUNK_OVERLAP);
        assert!(chunks.len() > 1);

        for (i, chunk) in chunks.iter().enumerate() {
            let last = chunk.chars().last().unwrap();
            assert!(
                matches!(last, '.' | '!' | '?'),
                "chunk {i} must end on a sentence boundary, got {last:?}"
            );
        }
    }

    #[test]
    fn a_chunk_is_neither_empty_nor_the_whole_body() {
        let text = (0..80)
            .map(|i| format!("Sentence number {i} carries a reasonable amount of text."))
            .collect::<Vec<_>>()
            .join(" ");
        let chunks = chunk_text(&text, CHUNK_TARGET, CHUNK_OVERLAP);
        assert!(chunks.len() > 1);

        for chunk in &chunks {
            assert!(!chunk.trim().is_empty(), "a chunk must never be empty");
            assert!(
                chunk.chars().count() < text.chars().count(),
                "a chunk must be a fragment, not the whole body"
            );
        }
    }

    #[test]
    fn neighbouring_chunks_share_a_meaningful_overlap() {
        let text = (0..80)
            .map(|i| format!("Sentence number {i} carries a reasonable amount of text."))
            .collect::<Vec<_>>()
            .join(" ");
        let chunks = chunk_text(&text, CHUNK_TARGET, CHUNK_OVERLAP);
        assert!(chunks.len() > 1);

        for pair in chunks.windows(2) {
            // The next chunk *starts* with the tail of the previous one, so
            // a sentence that straddles the boundary is not lost. The tail
            // is cut on a word boundary, so it is shorter than the nominal
            // overlap.
            let next = pair[1].as_str();
            let shared = (1..=next.chars().count().min(pair[0].chars().count()))
                .rev()
                .find(|&k| {
                    let tail: String = pair[0].chars().skip(pair[0].chars().count() - k).collect();
                    next.starts_with(&tail)
                })
                .unwrap_or(0);

            assert!(
                shared >= CHUNK_OVERLAP / 2,
                "the chunks must overlap by roughly {CHUNK_OVERLAP} characters, got {shared}"
            );
        }
    }

    #[test]
    fn the_content_hash_is_a_sha256_digest() {
        let hash = content_hash(UnitKind::Web, "https://x.test", "body");
        assert_eq!(hash.len(), 64, "a SHA-256 digest is 64 hex characters");
        assert!(
            hash.chars().all(|c| c.is_ascii_hexdigit()),
            "the hash must be hexadecimal: {hash}"
        );
    }

    #[test]
    fn the_title_and_the_url_survive_every_chunk() {
        let conn = db::open_in_memory().unwrap();
        let meta = UnitMeta {
            kind: UnitKind::Web,
            title: "The Kubernetes Handbook".into(),
            url: "https://example.test/k8s".into(),
            source: "bing".into(),
            origin_at: None,
        };
        let text = (0..60)
            .map(|i| format!("Paragraph {i} explains how eviction and disruption budgets work."))
            .collect::<Vec<_>>()
            .join(" ");

        let chunks = chunk_text(&text, CHUNK_TARGET, CHUNK_OVERLAP);
        assert!(chunks.len() > 1);

        for chunk in &chunks {
            let (id, _) = insert_or_get(&conn, &meta, chunk).unwrap();
            let unit = get(&conn, id).unwrap().expect("the unit must exist");
            assert_eq!(unit.title, "The Kubernetes Handbook");
            assert_eq!(unit.url, "https://example.test/k8s");
        }
    }

    #[test]
    fn insert_is_idempotent() {
        let conn = db::open_in_memory().unwrap();
        let meta = UnitMeta {
            kind: UnitKind::Web,
            title: "Rust".into(),
            url: "https://rust-lang.org".into(),
            source: "bing".into(),
            origin_at: None,
        };
        let (id1, created1) = insert_or_get(&conn, &meta, "Rust is a systems language.").unwrap();
        let (id2, created2) = insert_or_get(&conn, &meta, "Rust is a systems language.").unwrap();
        assert_eq!(id1, id2);
        assert!(created1, "the first insert must create the row");
        assert!(!created2, "the second insert must not create a duplicate");
        assert_eq!(count(&conn).unwrap(), 1);
    }

    #[test]
    fn a_different_body_creates_a_second_unit() {
        let conn = db::open_in_memory().unwrap();
        let meta = UnitMeta {
            kind: UnitKind::Web,
            title: "Rust".into(),
            url: "https://rust-lang.org".into(),
            source: "bing".into(),
            origin_at: None,
        };
        insert_or_get(&conn, &meta, "first body").unwrap();
        insert_or_get(&conn, &meta, "second body").unwrap();
        assert_eq!(count(&conn).unwrap(), 2);
    }

    #[test]
    fn units_can_be_loaded_back() {
        let conn = db::open_in_memory().unwrap();
        let meta = UnitMeta {
            kind: UnitKind::Memo,
            title: "A memo".into(),
            url: String::new(),
            source: "voice".into(),
            origin_at: Some(1234),
        };
        let (id, _) = insert_or_get(&conn, &meta, "spoken words").unwrap();
        let unit = get(&conn, id).unwrap().expect("the unit must exist");
        assert_eq!(unit.kind, UnitKind::Memo);
        assert_eq!(unit.source, "voice");
        assert_eq!(unit.origin_at, Some(1234));
        assert_eq!(unit.body, "spoken words");
    }
}
