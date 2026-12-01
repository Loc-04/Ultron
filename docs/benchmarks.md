# Ultron — Benchmarks

> **The numbers that matter are local.** Chunking a page, inserting it and
> searching the corpus back out do not depend on the network, so they can be
> measured reliably and *asserted on*. The numbers that do depend on the
> network are measured too, but only **reported**.

Run them with:

```
ultron --bench                 # the local machinery
ultron --bench --net "<query>" # also a live search (reported, not asserted)
```

---

## 1. The local benchmark

Measured on the reference machine: Docker container, Linux x86-64, release
build, SQLite with the bundled FTS5.

| Metric | Measured | Threshold | Kind |
|---|---|---|---|
| `chunk_ms_5kb_page` | 0.035 ms | — | info |
| `chunk_count_5kb_page` | 8 | 5..=20 | asserted |
| `ingest_ms` | 0.422 ms | < 50 ms | asserted |
| `ingest_ms_per_chunk` | 0.053 ms | < 5 ms | asserted |
| `dedup_ratio` | 1.000 | == 1.0 | asserted |
| `corpus_build_ms_100_pages` | 28.4 ms | — | info |
| `corpus_units` | 608 | — | info |
| `lexical_ms` | 1.279 ms | < 100 ms | asserted |
| `lexical_hits` | 20 | — | info |
| `hybrid_ms` | — | < 500 ms | asserted when a model is installed |

### What the numbers mean

**`ingest_ms` — 0.42 ms per page.** One page becomes eight chunks, and
those eight chunks are hashed, inserted and linked to the query that
surfaced the page, in four tenths of a millisecond. Ingestion is not a
bottleneck; the corpus can grow as fast as the network can fill it.

**`dedup_ratio` — exactly 1.0.** Re-ingesting the same page produces
duplicates and nothing else. The corpus cannot grow by accident, which is
what makes the corpus safe to rebuild from scratch at any time.

**`lexical_ms` — 1.28 ms over 608 units.** The lexical channel answers
faster than a frame budget. The cost is dominated by SQLite's FTS5 scan,
and it scales with the corpus rather than with the query.

**`hybrid_ms` is blank without an embedding model.** The semantic channel
needs the local ONNX model, which is downloaded by `scripts/fetch-models.ps1`
and `docker compose up models`. Without it, the semantic channel is simply
absent and the lexical channel answers alone — the system degrades, it does
not break.

---

## 2. The corpus benchmark

`--seed-corpus` fills the corpus with real material and reports what
happened. Measured over the thirty seed queries in
`ultron/examples/seed_queries.json`, covering five domains:

| Metric | Before the fixes | After |
|---|---|---|
| Queries that produced nothing | 23 / 30 | **0 / 30** |
| Corpus units | 250 | **875** |
| Distinct hosts | 24 (mostly spam) | **6** |

The "before" column is not a different machine — it is the same machine
before three defects were fixed. They are listed below because they are
the reason the numbers are what they are.

### The three defects the benchmark exposed

**The relevance gate was too loose.** A ranked result becomes a corpus
entry, and the gate only asked whether the result mentioned *one* of the
query's words. A page about "Kubernetes performance benchmarks" was filed
under a query about "pod eviction disruption budgets". The corpus filled
with pages that merely shared a word — including `motphim.shop` and
`usbank.com`, which are now filtered out.

**Wikipedia was rate-limited.** The API answered a burst of five concurrent
requests with `429 Too Many Requests`, and the error message was swallowed
by the caller. The `wiki` module now sends the User-Agent their policy
asks for, retries with a backoff, and makes one lookup per query instead
of four.

**The ranking rewarded length.** The length bonus was additive, so a long
irrelevant snippet outranked a short exact match. It is a multiplier now.

---

## 3. The retrieval-quality benchmark

The corpus is only useful if it answers the right question. The
`scripts/check_recall.sh` script asks eight questions drawn from the seed
domains and shows the top hits for each:

| Query | Top hit | Correct domain |
|---|---|---|
| `quantum error correction` | Noisy intermediate-scale quantum computing | yes |
| `qubit decoherence` | Quantum computing | yes |
| `inflation measurement methodology` | Central bank | yes |
| `momentum factor backtest` | Technical analysis | yes |
| `volatility surface` | Volatility smile | yes |
| `central bank monetary policy` | Central bank | yes |
| `kubernetes eviction` | CloudBolt | corpus has no Kubernetes article |
| `terraform drift` | CloudBolt | corpus has no Terraform article |

The last two are **not** ranking defects. The corpus genuinely holds no
article about Kubernetes eviction — the reverse search returns the closest
thing it has, which is the correct behaviour for a memory that does not
contain the answer.

`ultron/tests/l2_corpus_pipeline.rs` asserts the same property
programmatically, with a **precision@1 of 1.0** and a **precision@3 floor of
0.67** over a three-domain corpus.

---

## 4. The network measurements

These are **reported, never asserted**. The engines throttle, the pages
change, and a gate that fails because Bing rate-limited the runner is a
gate people start ignoring.

```mermaid
flowchart LR
    subgraph asserted["ASSERTED — deterministic"]
        l1["L1 unit tests<br/>110 checks"]
        l2["L2 behaviour tests<br/>10 checks"]
        st["self-test<br/>local checks"]
        bm["benchmarks<br/>10 metrics"]
    end
    subgraph reported["REPORTED — depends on the network"]
        seed["corpus seeding"]
        live["live search"]
        recall["live recall"]
    end
```

`scripts/verify.sh` is the gate. Its exit code reflects the asserted half
only; the reported half is printed but does not turn the build red.

---

## 5. Reproducing the numbers

```bash
# The gate: build, unit tests, behaviour tests, self-test, benchmarks.
scripts/verify.sh

# The gate plus the network part (seeding and the live recall check).
scripts/verify.sh --online

# Just the numbers.
ultron --bench
```

The benchmark's thresholds live in `ultron/src/bench.rs`, next to the
measurements they govern, so a threshold can never drift away from the
code it constrains.
