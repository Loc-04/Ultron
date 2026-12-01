# Ultron — Architecture

> **Local-first personal intelligence system.**
> Two search directions over one accumulating corpus, one SQLite file, zero cloud dependencies.

This document is the canonical architectural map of the system. It is written
for a reader who has to rebuild the project from scratch.

---

## 1. The one-sentence product

> Ultron remembers everything you have ever found, and gets better at finding it every time you search.

The old Ultron was a voice assistant: it searched the web, produced five
sentences of extractive summary, and **threw the fetched pages away**. The
new Ultron keeps them. The corpus *is* the product, and it grows from normal
use.

---

## 2. Design constraints (non-negotiable)

| # | Constraint | Architectural consequence |
|---|---|---|
| C1 | No API key, ever | Web search uses HTML scraping (Bing / Wikipedia / Mojeek / DuckDuckGo), never a paid API. |
| C2 | No LLM / no generative model | Summaries are **extractive** (existing sentences, selected by ranking). Embeddings are a *retrieval* model, not a generator. |
| C3 | No cloud dependency | Everything runs in-process on the user's machine. Offline except during a live forward search. |
| C4 | Data never leaves the machine | The SQLite file lives in `%LOCALAPPDATA%\Ultron`. Containers may only ever read a *snapshot*. |
| C5 | English only | One ASR model, one TTS voice, English stop words, English embeddings. |
| C6 | Single source of truth | One `ultron.db` for all machine-managed data. `config.json` holds *settings only*. |

---

## 3. System context

```mermaid
flowchart TB
    subgraph host["User's machine — the only place data exists"]
        subgraph product["PRODUCT TIER — native Windows, one .exe"]
            ui["egui / eframe UI"]
            mic["cpal microphone"]
            asr["sherpa-onnx Zipformer ASR"]
            tts["Piper VITS TTS"]
            web["Forward search<br/>Bing / Wikipedia / Mojeek / DDG"]
            retrieval["Reverse retrieval<br/>FTS5 BM25 + ONNX cosine + RRF"]
            ingest["Ingestion + chunking"]
            dash["Dashboard<br/>timeline / source mix / heat map"]
            db[("ultron.db<br/>SQLite, WAL")]
        end
        subgraph toolchain["TOOLCHAIN TIER — Docker (Linux)"]
            ci["cargo build + cargo test"]
            pkg["dist/ packaging"]
            py["Python BI (optional, off)"]
        end
        subgraph analytics["ANALYTICS TIER — Docker (Linux), optional"]
            snap["read-only snapshot<br/>?mode=ro&immutable=1"]
            report["report.json"]
        end
    end
    subgraph internet["Internet — used ONLY during forward search"]
        engines["Search engines"]
    end

    mic --> asr --> ui
    ui --> web
    web --> engines
    web --> ingest
    ui --> ingest
    ingest --> db
    db --> retrieval
    retrieval --> ui
    db --> dash
    dash --> ui
    tts --> ui
    ci --> pkg
    db -.->|"--export-snapshot"| snap
    snap --> py
    py --> report
    report -.->|"import"| dash
```

**Tier responsibilities**

| Tier | Runs on | Language | Writes |
|---|---|---|---|
| **Product** — UI, mic, ASR/TTS, web search, capture, indexing, retrieval, dashboard | Native Windows | **Rust** | `ultron.db` |
| **Toolchain** — build, test, package | Docker (Linux) | — | `dist/`, `models/` |
| **Analytics** — KPI computation, long time-series analysis | Docker (Linux), optional | **Python + pandas** | reads a snapshot, writes `report.json` |

The GUI, the microphone and the speakers are properties of the host OS. A
Linux container on this machine has no display and no audio device, and the
Docker daemon cannot run Windows containers at all. **The app is never
containerised.**

---

## 4. Why Docker exists at all

This host runs Windows **Smart App Control in enforcement mode**. SAC admits
only binaries whose *reputation* it can verify. A freshly compiled, unsigned
procedural-macro DLL (`windows_implement-*.dll`, from the `windows` crate)
has no reputation, so SAC blocks `rustc` from loading it and the build dies
with:

```
error[E0463]: can't find crate for `windows`
```

The Windows Code Integrity log names the exact culprit:

```
Microsoft-Windows-CodeIntegrity/Operational, event 3077:
  rustc.exe attempted to load
  \Device\HarddiskVolume5\Ultron\ultron\target\release\build\
    windows-implement\42a3596ac8d2e544\out\windows_implement-42a3596ac8d2e544.dll
  that did not meet the Enterprise signing level requirements.
  Policy ID:{0283ac0f-fff1-49ae-ada1-8a933130cad6}
```

Linux has **no Application Control policy**, so the same source tree builds
and tests cleanly in a container. Docker therefore replaces the *messy
orchestration* of the native build (four manual steps, each of which had
already broken at some point) with one command:

```bash
docker compose up build      # compile + test + self-test, on Linux
docker compose up models     # download the offline models
```

---

## 5. Module map

```mermaid
flowchart LR
    subgraph entrypoint["Entry point"]
        main["main.rs<br/>CLI dispatch + self-test"]
    end

    subgraph ui_layer["UI layer"]
        ui["ui.rs<br/>two search boxes + dashboard"]
        theme["theme.rs<br/>palette + vector painters"]
        app["app.rs<br/>state machine, owns the DB handle"]
    end

    subgraph capture["Capture"]
        audio["audio.rs<br/>clap detector + streaming ASR"]
        tts["tts.rs<br/>Piper VITS"]
    end

    subgraph retrieval_layer["Retrieval"]
        unit["unit.rs<br/>the corpus row model"]
        ingest["ingest.rs<br/>chunk + insert + provenance"]
        retr["retrieval.rs<br/>FTS5 BM25 + coverage + RRF"]
        embed["embed.rs<br/>local ONNX embeddings"]
    end

    subgraph persistence["Persistence"]
        db["db.rs<br/>connection, pragmas, migrations"]
        schema["schema.rs<br/>DDL"]
        events["events.rs<br/>append + aggregations"]
    end

    subgraph support["Support"]
        config["config.rs<br/>settings (JSON)"]
        paths["paths.rs<br/>ULTRON_HOME / portable"]
        net["net.rs<br/>HTTP + HTML sanitising"]
        search["search.rs<br/>metasearch + extractive summary"]
        wiki["wiki.rs<br/>the Wikimedia API, with backoff"]
        analysis["analysis.rs<br/>intent + keywords + research"]
        bench["bench.rs<br/>the local benchmarks"]
        seed["seed.rs<br/>corpus seeding"]
    end

    main --> ui
    main --> config
    main --> bench
    main --> seed
    ui --> app
    ui --> theme
    app --> audio
    app --> tts
    app --> search
    app --> db
    app --> retr
    app --> ingest
    search --> net
    search --> wiki
    ingest --> unit
    ingest --> embed
    retr --> embed
    retr --> unit
    db --> schema
    db --> events
    config --> paths
```

| Module | Responsibility | Status |
|---|---|---|
| `paths.rs` | Resolve the data dir, model dir and DB path. `ULTRON_HOME` / portable marker / `--data-dir`. | **new** |
| `db.rs` | Connection, pragmas, `user_version` migrations. | **new** |
| `schema.rs` | Table definitions. | **new** |
| `events.rs` | Append-only event log + the aggregation queries the dashboard reads. | **new** |
| `unit.rs` | The `unit` row model, chunking, idempotent insert. | **new** |
| `ingest.rs` | Turn raw text + metadata into units with provenance. | **new** |
| `retrieval.rs` | FTS5 lexical channel, cosine channel, RRF fusion. | **new** |
| `embed.rs` | Local ONNX text embeddings, pooled and normalised. | **new** |
| `wiki.rs` | The Wikimedia API — the one backend that is *meant* to be called, with the User-Agent their policy asks for and a backoff for `429`. | **new** |
| `bench.rs` | The local benchmarks: chunking, ingestion, deduplication, retrieval. | **new** |
| `seed.rs` | Corpus seeding: run a list of queries and store what they find. | **new** |
| `search.rs` | Multi-engine metasearch, ranking, extractive synthesis. | exists |
| `analysis.rs` | Intent detection, keyword extraction, deep research. | exists |
| `audio.rs` | Clap detector, streaming ASR. | exists |
| `tts.rs` | Piper VITS. | exists |
| `theme.rs` | Palette + vector painters. | exists |
| `ui.rs` | The screens. | exists |
| `net.rs` | HTTP client, HTML entity decoding, tag stripping. | exists |
| `config.rs` | Settings as JSON. | exists |

---

## 6. Data model

One SQLite file. One writer. WAL journalling.

```mermaid
erDiagram
    unit ||--o{ unit_embedding : "has"
    unit ||--o{ unit_query : "surfaced by"
    query_log ||--o{ unit_query : "produces"
    query_log ||--o{ query_embedding : "embedded as"
    unit ||--o{ unit_fts : "indexed in"

    unit {
        integer id PK
        text kind "web | note | memo"
        text title
        text url
        text body
        text source "bing | wikipedia | mojeek | ddg | user | voice"
        integer created_at "when we captured it"
        integer origin_at "when it was published"
        text content_hash UK "idempotency key"
        text embedding_model
        integer dim
    }
    unit_fts {
        text title
        text body
    }
    unit_embedding {
        integer unit_id PK,FK
        text model PK
        integer dim
        blob vec "f32 little-endian"
    }
    query_log {
        integer id PK
        text text
        integer at
        text mode "web | recall"
        integer result_count
        integer elapsed_ms
    }
    query_embedding {
        integer query_id PK,FK
        text model PK
        blob vec
    }
    unit_query {
        integer unit_id PK,FK
        integer query_id PK,FK
    }
    event {
        integer id PK
        integer ts
        text kind
        text subject
        text meta "JSON"
    }
```

**Invariants**

- `unit.content_hash` is unique → re-ingesting the same page is a no-op, never a duplicate.
- `unit_fts` is an **external-content** FTS5 table over `unit`: `unit` stays authoritative, the index can always be rebuilt.
- `unit_fts` is kept in sync by **triggers** (`trg_unit_ai`, `trg_unit_ad`, `trg_unit_au` — insert, delete, update). An external-content FTS5 table does not watch the table it indexes, so without the triggers a corpus that had just been filled returned *nothing* when it was searched. Schema v2 adds them, and `db::migrate` rebuilds a stale v1 index on sight.
- `unit_query` is the provenance bridge: it answers *"which query found this?"* — the "I was looking for X" recall.
- `event` is append-only. The dashboard reads **only** `event` and `query_log`, so it can never claim data it did not observe.
- Migrations are keyed on `PRAGMA user_version`, additive, reversible-by-rebuild. Never destructive.

---

## 7. The two search directions

```mermaid
flowchart TB
    subgraph fwd["FORWARD — live web"]
        q1["query"] --> engine["Bing / Mojeek / DDG<br/>+ the Wikimedia API"]
        engine --> gate["relevance gate<br/>2 of the query's words"]
        gate --> fetch["fetch + sanitise"]
        fetch --> rank["rank"]
        rank --> synth["extractive synthesis"]
        fetch --> chunk["chunk + persist"]
        chunk --> prov[("unit_query<br/>provenance")]
    end
    subgraph rev["REVERSE — collected corpus"]
        q2["query"] --> lex["FTS5 / BM25"]
        q2 --> emb["ONNX embed"]
        emb --> cos["cosine over unit_embedding"]
        lex --> cov["coverage gate<br/>per page, weighted by IDF"]
        cov --> rrf["RRF fusion<br/>1/(60+rank)"]
        cos --> rrf
        rrf --> hydrate["hydrate top-N units"]
        hydrate --> hits["chunk hits<br/>title · text · source · date · origin query"]
    end
```

**Reciprocal Rank Fusion.** BM25 scores and cosine similarities are not
comparable scales, so they are not normalised and combined directly. Instead
each channel produces a *ranking*, and the ranks are fused:

\[
\text{score}(u) \;=\; \frac{w_{\text{lex}}}{60 + \text{rank}_{\text{bm25}}(u)}
\;+\; \frac{w_{\text{sem}}}{60 + \text{rank}_{\text{emb}}(u)}
\]

The constant 60 is the standard RRF damping factor: it prevents a top hit in
one channel from completely burying a good hit in the other.

**The coverage gate.** The query terms are joined with `OR`, which is what
makes the recall forgiving: a chunk rarely contains every word of a
question. But `OR` also makes every chunk that mentions *one* word a
candidate, and BM25 alone cannot separate "this chunk is about the question"
from "this chunk happens to contain the word `measurement`".

The gate therefore counts the coverage **per page**, weighted by each term's
inverse document frequency. Two properties follow:

* a page about inflation mentions "inflation" in one chunk and "methodology"
  in another, so no single chunk covers the query — but the page does;
* covering a rare term ("eviction") counts for much more than covering a
  common one ("kubernetes").

The score becomes the BM25 magnitude times the coverage. Without this gate,
a corpus answers "inflation measurement methodology" with a page about
quantum computing.

**Degradation.** If the embedding model or the ONNX runtime is missing, the
semantic channel is disabled, the lexical channel keeps working, and the UI
says so. A missing model degrades a feature; it never crashes the app.

**The engines degrade too.** The scraped engines throttle and block. The
Wikimedia API is the one backend that is *meant* to be called, so it gets
its own module (`wiki.rs`) with the User-Agent their policy asks for, a
backoff for `429`, and one lookup per query. The corpus survives the loss
of every scraped engine.

---

## 8. Ingestion and chunking

```
raw page text
    │
    ├─ sentence split (existing search.rs splitter)
    ├─ greedy pack into ~900-char chunks with ~150-char overlap
    ├─ content_hash = sha256(kind + url + normalised body)
    ├─ INSERT OR IGNORE INTO unit            ← idempotent
    ├─ INSERT INTO unit_query(unit_id, query_id)  ← provenance
    └─ (Phase 4) embed → INSERT INTO unit_embedding
```

Chunking is **sentence-aligned**: chunks end on sentence boundaries so a
retrieved chunk is a readable thought rather than a mid-word cut.

---

## 9. Dashboard

Every view is a single SQL aggregate over `event` + `query_log`.

| View | Definition |
|---|---|
| **Timeline** | events bucketed by hour / day / week / month, switchable |
| **Source mix** | counts by `unit.kind` and by `unit.source`, stacked bar |
| **Calendar heat map** | one row per ISO week, one column per weekday, intensity = events that day |
| **Top topics** | `analysis::extract_keywords` over `query_log.text` in the window |

**Period semantics are rolling, not calendar-bounded:**

- `daily` = today
- `weekly` = the last 7 days
- `monthly` = the last 30 days

Rolling windows are what a personal-activity view is actually for; calendar
month boundaries produce near-empty charts.

The heat map's colour is derived from `palette.accent` scaled by intensity,
so it recolours with the rest of the theme and needs no image assets.

---

## 10. Voice flow

```mermaid
sequenceDiagram
    participant User
    participant Clap as ClapDetector
    participant ASR as Recognizer (Zipformer)
    participant Box as Search box
    participant Engine as Search engine

    User->>Clap: clap clap
    Clap->>Box: focus the search box
    loop while speaking
        ASR->>Box: partial hypothesis (live text)
    end
    User->>Box: stop speaking (endpoint)
    Box->>Engine: submit the transcript
    Engine->>Box: results
```

`Recognizer::accept` already returns the partial hypothesis — the current code
simply discards it. Wiring it into the box is the entire change. **No new
ASR work.**

The same input path serves both search boxes and note capture. A voice memo
is stored as a `unit` with `kind = 'memo'`; a typed note with `kind = 'note'`.

---

## 11. Path independence

The product contains **no absolute path to any file**. Resolution order:

```mermaid
flowchart LR
    a["--data-dir flag"] --> z["data dir"]
    b["ULTRON_HOME env var"] --> z
    c[".ultron-portable marker<br/>next to the exe"] --> z
    d["%LOCALAPPDATA%\\Ultron"] --> z
    z --> db["ultron.db"]
    z --> models["models/"]
```

Portable mode: copy the folder, copy everything, including the database.

---

## 12. Test strategy

| Layer | Tool | Where it runs | Network |
|---|---|---|---|
| L1 — unit | `cargo test --lib` (in-crate `#[cfg(test)]`) | Docker | no |
| L2 — behaviour | `cargo test --test l2_corpus_pipeline` | Docker | no |
| L3 — benchmarks | `ultron --bench` | Docker + native | no |
| End-to-end | `ultron --self-test` | Docker + native | partly |
| Manual | the GUI | native Windows, by the user | — |

The Docker build **fails** if the test suite is red. Tests are a gate, not a
formality.

### The gate

`scripts/verify.sh` is the single command that answers "is this build
good?". It runs, in order:

1. the release build,
2. the L1 unit tests,
3. the L2 behaviour tests,
4. the self-test,
5. the benchmarks.

`scripts/verify.sh --online` adds the network-dependent part: the corpus
seeding and the live recall check.

### What is asserted, and what is only reported

The **asserted** half must never fail for a reason Ultron cannot control.
The engines throttle, the pages change, and a machine on a plane has no
network at all — so the live checks in the self-test are *reported*, and
the corpus seeding and the live recall are *reported* too. A gate that
turns red because Bing decided the client was a bot is a gate people start
ignoring.

### The L2 layer

The unit tests check that each function does what its name says. The
behaviour tests check the round trip the product is built around:

```text
search  ->  ingest  ->  corpus  ->  reverse search  ->  provenance
```

A corpus that cannot be recalled is not a memory, and a hit that cannot say
which query found it is not *your* memory. Both are asserted, on a real
SQLite database with the real FTS5 index — never on a mock. The tests
drive the pipeline with a synthetic `Answer`, so they are deterministic and
the assertions are about *Ultron*, not about the weather.

The suite also asserts the retrieval quality: a **precision@1 of 1.0** and
a **precision@3 floor of 0.67** over a corpus that holds three domains at
once. See `docs/benchmarks.md` for the measured numbers.
