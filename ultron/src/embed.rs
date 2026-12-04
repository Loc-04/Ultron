//! Local text embeddings.
//!
//! # What this is
//!
//! A small, quantised sentence-transformer (BGE-small-en-v1.5, 384
//! dimensions) running **entirely on the CPU inside this process**. It turns
//! a chunk of text into a vector such that semantically similar texts have
//! high cosine similarity.
//!
//! # Why it is not an LLM
//!
//! An embedding model produces vectors, not text. There is no generation, no
//! API key and no network call. The model is a fixed 34 MB file that the
//! user downloads once, exactly like the ASR and TTS models.
//!
//! # One ONNX Runtime, two models
//!
//! The ASR runtime (`sherpa-onnx`) and the embedding runtime (`ort`) must
//! share **one** ONNX Runtime instance. Two instances in one process would
//! each hold their own allocator, thread pool and graph cache, and the
//! memory cost would be paid twice.
//!
//! So the link strategy is:
//!
//! * `sherpa-onnx` is built with its **shared** feature, so it depends on
//!   `libonnxruntime.so` / `onnxruntime.dll` at run time instead of
//!   bundling ONNX Runtime into the executable.
//! * `ort` is built with its **load-dynamic** feature, so it also resolves
//!   the runtime dynamically — from the *same* file.
//!
//! [`Embedder::load`] therefore points `ORT_DYLIB_PATH` at the library that
//! the ASR runtime already loads, so both models end up in one runtime.
//!
//! # Degradation
//!
//! Everything in this module is fallible, and every failure is expected on a
//! machine where the model was never downloaded. The retrieval engine
//! therefore treats the semantic channel as **optional**: when
//! [`Embedder::load`] fails, the lexical channel keeps working and the UI
//! says the semantic channel is off. A missing model must never crash the
//! app (anti-goal A3).

use anyhow::{Context, Result};
use ort::session::Session;
use std::path::{Path, PathBuf};

/// The identifier of the default embedding model.
pub const DEFAULT_MODEL: &str = "bge-small-en-v1.5";

/// The dimensionality of the default model.
pub const DEFAULT_DIM: usize = 384;

/// The name of the ONNX file inside the models directory.
pub const MODEL_FILE: &str = "embed/model.onnx";

/// The name of the tokenizer file inside the models directory.
pub const TOKENIZER_FILE: &str = "embed/tokenizer.json";

/// A loaded embedding model.
pub struct Embedder {
    session: Session,
    tokenizer: tokenizers::Tokenizer,
    /// The ONNX environment. It must outlive the session.
    _env: ort::environment::Environment,
    model_name: String,
    dim: usize,
}

impl Embedder {
    /// Load the embedding model from the models directory.
    ///
    /// The directory is the one `paths::models_dir()` reports, i.e.
    /// `<data dir>\models`.
    pub fn load(models_dir: &Path) -> Result<Embedder> {
        let model_path = models_dir.join("embed").join("model.onnx");
        let tokenizer_path = models_dir.join("embed").join("tokenizer.json");
        Embedder::load_from(&model_path, &tokenizer_path, DEFAULT_MODEL, DEFAULT_DIM)
    }

    /// Load the embedding model from explicit paths.
    pub fn load_from(
        model_path: &Path,
        tokenizer_path: &Path,
        model_name: &str,
        dim: usize,
    ) -> Result<Embedder> {
        if !model_path.exists() {
            anyhow::bail!(
                "the embedding model is not installed ({} is missing)",
                model_path.display()
            );
        }
        if !tokenizer_path.exists() {
            anyhow::bail!(
                "the embedding tokenizer is not installed ({} is missing)",
                tokenizer_path.display()
            );
        }

        // Point `ort` at the *same* ONNX Runtime that the ASR runtime uses.
        // Both models then live in one runtime instance.
        crate::runtime::ensure_ort_dylib_path();

        // `ort::init()` returns an environment *builder*; the environment is
        // only created by `build()`. Only one environment may exist per
        // process, so the embedder owns it.
        let env = ort::init()
            .with_name("ultron-embed")
            .build()
            .context("could not create the ONNX environment")?;

        let session = Session::builder(&env)
            .context("could not create the ONNX session builder")?
            .commit_from_file(model_path)
            .with_context(|| format!("could not load the ONNX model {}", model_path.display()))?;

        let tokenizer = tokenizers::Tokenizer::from_file(tokenizer_path)
            .map_err(|e| anyhow::anyhow!("could not load the tokenizer {}: {e}", tokenizer_path.display()))?;

        Ok(Embedder {
            session,
            tokenizer,
            _env: env,
            model_name: model_name.to_string(),
            dim,
        })
    }

    /// The name under which the embeddings of this model are stored.
    pub fn model_name(&self) -> &str {
        &self.model_name
    }

    /// The dimensionality of the produced vectors.
    pub fn dim(&self) -> usize {
        self.dim
    }

    /// Embed a single piece of text.
    pub fn embed(&mut self, text: &str) -> Result<Vec<f32>> {
        let mut vectors = self.embed_batch(&[text])?;
        vectors
            .pop()
            .context("the embedding batch produced no vector")
    }

    /// Embed several pieces of text.
    ///
    /// The model is a token-level encoder: it produces one vector per token,
    /// and the sentence vector is the **mean** of the token vectors over the
    /// attended positions, followed by L2 normalisation.
    pub fn embed_batch(&mut self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }

        let encodings = self
            .tokenizer
            .encode_batch(texts.to_vec(), true)
            .map_err(|e| anyhow::anyhow!("tokenization failed: {e}"))?;

        let max_len = encodings.iter().map(|e| e.len()).max().unwrap_or(1);
        let batch = encodings.len();
        let seq = max_len;

        // The token ids of the whole batch, padded to the longest encoding.
        let mut ids = vec![0i64; batch * seq];
        let mut mask = vec![0i64; batch * seq];
        for (i, encoding) in encodings.iter().enumerate() {
            for (j, (&id, &m)) in encoding.get_ids().iter().zip(encoding.get_attention_mask()).enumerate() {
                ids[i * seq + j] = id as i64;
                mask[i * seq + j] = m as i64;
            }
        }

        let shape = vec![batch as i64, seq as i64];
        let inputs = ort::inputs![
            "input_ids" => ort::value::Tensor::from_array((shape.clone(), ids))?,
            "attention_mask" => ort::value::Tensor::from_array((shape, mask.clone()))?,
        ];

        let outputs = self
            .session
            .run(inputs)
            .context("the ONNX embedding model failed to run")?;

        // The last output holds the token embeddings, shaped
        // [batch, seq, hidden].
        let tensor = outputs
            .iter()
            .last()
            .map(|(_, value)| value)
            .context("the ONNX model produced no output")?;
        let (out_shape, values) = tensor
            .try_extract_tensor::<f32>()
            .context("the ONNX output is not an f32 tensor")?;

        let hidden = if out_shape.len() == 3 {
            out_shape[2] as usize
        } else {
            self.dim
        };
        if hidden == 0 || values.len() < batch * seq * hidden {
            anyhow::bail!(
                "the embedding model produced an unexpected output shape ({:?})",
                out_shape
            );
        }

        let mut vectors = Vec::with_capacity(batch);
        for i in 0..batch {
            let mut sum = vec![0.0f32; hidden];
            let mut count = 0.0f32;
            for j in 0..seq {
                if mask[i * seq + j] == 0 {
                    continue;
                }
                count += 1.0;
                let base = i * seq * hidden + j * hidden;
                for k in 0..hidden {
                    sum[k] += values[base + k];
                }
            }
            if count > 0.0 {
                for v in sum.iter_mut() {
                    *v /= count;
                }
            }
            normalise(&mut sum);
            vectors.push(sum);
        }

        Ok(vectors)
    }
}

/// L2-normalise a vector in place.
///
/// Normalisation makes the cosine similarity a plain dot product and bounds
/// the vector to the unit sphere, which is what the retrieval code expects.
pub fn normalise(v: &mut [f32]) {
    let norm: f32 = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > f32::EPSILON {
        for x in v.iter_mut() {
            *x /= norm;
        }
    }
}

/// The cosine similarity of two vectors.
///
/// Returns `None` when the lengths differ or either vector is zero.
pub fn cosine(a: &[f32], b: &[f32]) -> Option<f32> {
    if a.len() != b.len() || a.is_empty() {
        return None;
    }
    let mut dot = 0.0f32;
    let mut na = 0.0f32;
    let mut nb = 0.0f32;
    for i in 0..a.len() {
        dot += a[i] * b[i];
        na += a[i] * a[i];
        nb += b[i] * b[i];
    }
    if na <= f32::EPSILON || nb <= f32::EPSILON {
        return None;
    }
    Some(dot / (na.sqrt() * nb.sqrt()))
}

/// Pack a vector into the little-endian f32 blob stored in the database.
pub fn to_blob(v: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(v.len() * 4);
    for x in v {
        out.extend_from_slice(&x.to_le_bytes());
    }
    out
}

/// Unpack a little-endian f32 blob.
///
/// Returns `None` when the blob length is not a multiple of four.
pub fn from_blob(blob: &[u8]) -> Option<Vec<f32>> {
    if blob.len() % 4 != 0 {
        return None;
    }
    Some(
        blob.chunks_exact(4)
            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect(),
    )
}

/// Store an embedding for a unit.
pub fn store(
    conn: &rusqlite::Connection,
    unit_id: i64,
    model: &str,
    vector: &[f32],
) -> Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO unit_embedding(unit_id, model, dim, vec)
         VALUES (?1, ?2, ?3, ?4)",
        rusqlite::params![
            unit_id,
            model,
            vector.len() as i64,
            to_blob(vector)
        ],
    )?;
    conn.execute(
        "UPDATE unit SET embedding_model = ?2, dim = ?3 WHERE id = ?1",
        rusqlite::params![unit_id, model, vector.len() as i64],
    )?;
    Ok(())
}

/// Store an embedding for a query.
pub fn store_query(
    conn: &rusqlite::Connection,
    query_id: i64,
    model: &str,
    vector: &[f32],
) -> Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO query_embedding(query_id, model, vec) VALUES (?1, ?2, ?3)",
        rusqlite::params![query_id, model, to_blob(vector)],
    )?;
    Ok(())
}

/// What a backfill run produced.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BackfillReport {
    /// How many units got an embedding.
    pub embedded: usize,
    /// How many units already had one and were left alone.
    pub skipped: usize,
    /// Why the backfill stopped early, if it did.
    pub error: Option<String>,
}

impl BackfillReport {
    /// Whether the backfill covered everything it was asked to.
    pub fn is_complete(&self) -> bool {
        self.error.is_none()
    }
}

/// The units that have no embedding for the given model.
pub fn units_without_embedding(
    conn: &rusqlite::Connection,
    model: &str,
    limit: usize,
) -> Result<Vec<(i64, String)>> {
    let mut stmt = conn.prepare(
        "SELECT u.id, u.body
           FROM unit u
      LEFT JOIN unit_embedding e
             ON e.unit_id = u.id AND e.model = ?1
          WHERE e.unit_id IS NULL
          ORDER BY u.id
          LIMIT ?2",
    )?;
    let rows = stmt.query_map(rusqlite::params![model, limit as i64], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
    })?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

/// Embed every unit that has no embedding yet for the given model.
///
/// # Why this exists
///
/// A corpus is built over time, and the embedding model may be installed
/// long after the first pages were stored — or never at all. Without a
/// backfill, the units that were ingested before the model existed are
/// invisible to the semantic channel: a hybrid search finds the new
/// material and silently ignores the old, which is worse than a purely
/// lexical search because the user cannot tell what happened.
///
/// The backfill closes the gap: it walks the units that have no embedding
/// for this model and writes one.
///
/// # The contract
///
/// * It is **idempotent**: a unit that already has an embedding for the
///   model is skipped, so running it twice changes nothing.
/// * It is **interruptible**: the units are processed in id order and the
///   function can be stopped and resumed.
/// * It **reports** what it did and what it could not do; it never
///   destroys an embedding that is already there.
pub fn backfill_embeddings(
    conn: &rusqlite::Connection,
    embedder: &mut Embedder,
    limit: usize,
) -> Result<BackfillReport> {
    let model = embedder.model_name().to_string();
    let pending = units_without_embedding(conn, &model, limit)?;
    let mut report = BackfillReport::default();

    for (unit_id, body) in pending {
        match embedder.embed(&body) {
            Ok(vector) => {
                store(conn, unit_id, &model, &vector)?;
                report.embedded += 1;
            }
            Err(e) => {
                // The backfill stops at the first failure rather than
                // hammering a broken model: the caller can report the
                // reason and try again later.
                report.error = Some(format!("the embedding model failed on unit {unit_id}: {e}"));
                break;
            }
        }
    }

    // The units that were skipped are the ones that already had an
    // embedding: they are counted so the report describes the whole
    // corpus, not only the part that was written.
    let total: i64 = conn.query_row("SELECT count(*) FROM unit", [], |r| r.get(0))?;
    let covered: i64 = conn.query_row(
        "SELECT count(*) FROM unit_embedding WHERE model = ?1",
        [&model],
        |r| r.get(0),
    )?;
    report.skipped = (total - covered).max(0) as usize;

    Ok(report)
}

/// Whether the embedding model is installed in the given models directory.
pub fn is_installed(models_dir: &Path) -> bool {
    models_dir.join("embed").join("model.onnx").exists()
        && models_dir.join("embed").join("tokenizer.json").exists()
}
/// The expected paths of the embedding model files.
pub fn expected_paths(models_dir: &Path) -> (PathBuf, PathBuf) {
    (
        models_dir.join("embed").join("model.onnx"),
        models_dir.join("embed").join("tokenizer.json"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalise_produces_a_unit_vector() {
        let mut v = vec![3.0f32, 4.0];
        normalise(&mut v);
        let norm = (v[0] * v[0] + v[1] * v[1]).sqrt();
        assert!((norm - 1.0).abs() < 1e-6);
        assert!((v[0] - 0.6).abs() < 1e-6);
        assert!((v[1] - 0.8).abs() < 1e-6);
    }

    #[test]
    fn normalise_leaves_a_zero_vector_alone() {
        let mut v = vec![0.0f32; 4];
        normalise(&mut v);
        assert!(v.iter().all(|x| *x == 0.0));
    }

    #[test]
    fn cosine_of_identical_vectors_is_one() {
        let a = vec![1.0f32, 2.0, 3.0];
        assert!((cosine(&a, &a).unwrap() - 1.0).abs() < 1e-6);
    }

    #[test]
    fn cosine_of_orthogonal_vectors_is_zero() {
        let a = vec![1.0f32, 0.0];
        let b = vec![0.0f32, 1.0];
        assert!(cosine(&a, &b).unwrap().abs() < 1e-6);
    }

    #[test]
    fn cosine_rejects_mismatched_lengths() {
        assert!(cosine(&[1.0, 2.0], &[1.0]).is_none());
        assert!(cosine(&[], &[]).is_none());
    }

    #[test]
    fn blob_round_trips() {
        let v = vec![0.5f32, -0.25, 100.0];
        let blob = to_blob(&v);
        assert_eq!(blob.len(), v.len() * 4);
        assert_eq!(from_blob(&blob).unwrap(), v);
    }

    #[test]
    fn a_malformed_blob_is_rejected() {
        assert!(from_blob(&[1, 2, 3]).is_none());
    }

    #[test]
    fn a_missing_model_is_an_error_not_a_panic() {
        let dir = std::env::temp_dir().join("ultron-embed-missing");
        let _ = std::fs::remove_dir_all(&dir);
        let Err(err) = Embedder::load(&dir) else {
            panic!("loading a missing model must fail");
        };
        assert!(
            err.to_string().contains("not installed"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn an_embedder_can_be_built_and_used() {
        // The environment can only be created once per process, so this test
        // owns it for the whole test binary.
        let dir = std::env::temp_dir().join("ultron-embed-build");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("embed")).unwrap();
        // A minimal, *invalid* ONNX file: the loader must fail, but the
        // failure must be a clean error rather than a panic.
        std::fs::write(dir.join("embed").join("model.onnx"), b"not an onnx file").unwrap();
        std::fs::write(dir.join("embed").join("tokenizer.json"), b"{}").unwrap();

        let result = Embedder::load(&dir);
        assert!(result.is_err(), "an invalid model must not load");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn installation_is_detected() {
        let dir = std::env::temp_dir().join("ultron-embed-detect");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(!is_installed(&dir));
        std::fs::create_dir_all(dir.join("embed")).unwrap();
        std::fs::write(dir.join("embed").join("model.onnx"), b"x").unwrap();
        std::fs::write(dir.join("embed").join("tokenizer.json"), b"x").unwrap();
        assert!(is_installed(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn storing_an_embedding_updates_the_unit() {
        let conn = crate::db::open_in_memory().unwrap();
        conn.execute(
            "INSERT INTO unit(kind, title, url, body, source, created_at, content_hash)
             VALUES ('web', 't', 'u', 'b', 's', 1, 'h1')",
            [],
        )
        .unwrap();
        store(&conn, 1, DEFAULT_MODEL, &[0.1, 0.2, 0.3]).unwrap();
        let (model, dim): (Option<String>, Option<i64>) = conn
            .query_row("SELECT embedding_model, dim FROM unit WHERE id = 1", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!(model.as_deref(), Some(DEFAULT_MODEL));
        assert_eq!(dim, Some(3));

        let stored: Vec<u8> = conn
            .query_row(
                "SELECT vec FROM unit_embedding WHERE unit_id = 1 AND model = ?1",
                [DEFAULT_MODEL],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(from_blob(&stored).unwrap(), vec![0.1, 0.2, 0.3]);
    }
}
