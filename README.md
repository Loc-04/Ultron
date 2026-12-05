# Ultron

> **Delivery status (2026-12-05):** CLI + Web GUI migration is in progress, not a released one-command product. The supported first-release speech target is English only. The architecture is a Windows Python launcher/audio bridge and a local Rust service in Docker, with SAC unchanged. The legacy desktop interface is optional. Public web search needs network access and uses keyless HTTP APIs/pages; corpus recall and speech inference are local. Runtime ONNX libraries and models are required: this is not a standalone executable.
>
> The sections below describe the historical desktop implementation and are being reconciled with delivery. Claims of Vietnamese support, a standalone executable, and finished Web GUI delivery below are not current acceptance claims. See [the acceptance checklist](docs/audio-bridge-checklist.md) for verified versus unverified results.

> Personal AI Assistant — offline Vietnamese + English speech, an independent
> search engine, deep research and local need analysis.
> **No API key. No cloud AI agent. No account. No telemetry.**

Rust · Windows · fully self-contained · MIT

[![Rust](https://img.shields.io/badge/rust-1.85%2B-orange.svg)](https://www.rust-lang.org)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

---

## 1. What it is

Ultron is a **desktop personal assistant** written entirely in Rust. It is
designed to be *the only assistant on your machine that needs nothing*:

| Requirement | How Ultron satisfies it |
|---|---|
| Understands Vietnamese and English | Offline Zipformer transducer (ONNX) — one model, both languages |
| Speaks Vietnamese and English | Offline Piper VITS neural TTS — two voices, automatic language routing |
| No API key | Every subsystem is local or scrapes public endpoints anonymously |
| No external AI agent | There is no LLM anywhere. All reasoning is deterministic statistics |
| Wakes on a double clap | Pure-Rust DSP transient detector on the microphone RMS envelope |
| Works as a search engine | A concurrent multi-engine metasearch with its own ranking and synthesis |
| Customisable interface | egui/eframe with custom painters for the reactor core, grid and scan lines |
| Ships as one executable | `cargo build --release` produces a standalone `.exe` |

Ultron's first words are always:

> *Hello sir, my pleasure to serve, what shall we do now*

---

## 2. Architecture at a glance

```
                 +-----------------------------------------------+
                 |                  ULTRON                       |
                 |                                               |
  microphone --> |  [1] ClapDetector  (RMS transient)           |
                 |         |                                     |
                 |         v                                     |
                 |  [2] Recognizer    (sherpa-onnx Zipformer)   |
                 |         |  text (vi | en)                    |
                 |         v                                     |
                 |  [3] NLU            (language / intent /     |
                 |                      TF-IDF keywords)          |
                 |         |                                     |
                 |    +----+----+                                |
                 |    |         |                                |
                 |    v         v                                |
                 |  [4] Search  [5] NeedProfile                |
                 |      |         (TF-IDF + cosine clustering)   |
                 |      |                                     |
                 |      v                                     |
                 |  [6] Extractive synthesis + citations        |
                 |      |                                     |
                 |      v                                     |
                 |  [7] Piper VITS  --> speakers               |
                 +-----------------------------------------------+
                                 |
                                 v
                     egui / eframe  (mech UI)
```

Every numbered stage is explained, with its *why*, in
[section 8 — How each subsystem works](#8-how-each-subsystem-works).

### Module map

| Module | File | Responsibility |
|---|---|---|
| `main` | `ultron/src/main.rs` | CLI dispatcher (`--search`, `--deep`, `--speak`, `--self-test`) and GUI bootstrap |
| `lib` | `ultron/src/lib.rs` | Module tree, `GREETING` constant, `VERSION` |
| `app` | `ultron/src/app.rs` | `UltronApp` — owns state, wires threads, audio events and TTS playback |
| `audio` | `ultron/src/audio.rs` | Microphone capture (`cpal`), clap detector, ASR recogniser, audio playback |
| `tts` | `ultron/src/tts.rs` | Piper VITS speaker, voice selection, text normalisation for speech |
| `search` | `ultron/src/search.rs` | The metasearch engine: fetch, parse, rank, synthesise, deep-research fan-out |
| `analysis` | `ultron/src/analysis.rs` | Language/intent detection, keyword extraction, need profile, deep research report |
| `net` | `ultron/src/net.rs` | HTTP client, HTML entity decoding, tag stripping, JSON residue removal |
| `config` | `ultron/src/config.rs` | Persistent settings (`%APPDATA%\Ultron\config.json`) and model path resolution |
| `theme` | `ultron/src/theme.rs` | Palette computation and custom painters (reactor core, grid, scan lines) |
| `ui` | `ultron/src/ui.rs` | Widget layout for the console / research / analysis / settings tabs |

---

## 3. Repository layout

```
Ultron/
|-- ultron/                     <- the Rust crate
|   |-- Cargo.toml
|   |-- Cargo.lock
|   |-- .cargo/config.toml      <- keeps build artefacts inside the project
|   |-- src/                    <- 11 Rust modules (see table above)
|   `-- target/                 <- build output (git-ignored)
|-- models/                     <- ONNX models (git-ignored, ~444 MB)
|   |-- asr/                    <- Zipformer encoder/decoder/joiner + tokens + bpe
|   `-- tts/                    <- two Piper VITS voices + tokens
|-- scripts/
|   |-- fetch-models.ps1        <- downloads the models from Hugging Face
|   `-- build-release.ps1       <- builds + packages a distributable bundle
|-- dist/                       <- packaged releases (git-ignored)
|-- .gitignore
|-- LICENSE                     <- MIT
`-- README.md
```

**Why the repository root is `Ultron/` and not `ultron/`:** the source lives in
`ultron/` and the models in `models/`, and the model resolver looks for
`../models` relative to the executable. Keeping both at the repository root
means a fresh clone has the same shape as the author's working copy.

---

## 4. Quick start

### 4.1 Prerequisites

| Requirement | Version | Notes |
|---|---|---|
| Rust | 1.85+ (edition 2024) | `rustup toolchain install stable` |
| Visual Studio Build Tools | 2022, "Desktop development with C++" | Required by `sherpa-onnx-sys` and `piper-phonemize` |
| CMake | 3.20+ | Required by `piper-phonemize` (espeak-ng) |
| Network | one-off | Only to fetch the 444 MB of models |

### 4.2 Fetch the offline models

The models are **not** in the repository (444 MB, and one file exceeds the
100 MB per-file limit of plain git). Fetch them once:

```powershell
powershell -ExecutionPolicy Bypass -File scripts\fetch-models.ps1
```

| File | Size | Source |
|---|---|---|
| `models/asr/encoder.onnx` | 282.8 MB | `csukuangfj/sherpa-onnx-streaming-zipformer-ar_en_id_ja_ru_th_vi_zh-2025-02-10` |
| `models/asr/decoder.onnx` | 32.3 MB | same |
| `models/asr/joiner.onnx` | 7.9 MB | same |
| `models/asr/tokens.txt` | 191 KB | same |
| `models/asr/bpe.model` | 465 KB | same |
| `models/tts/vi_VN-vais1000-medium.onnx` | 61.7 MB | `csukuangfj/vits-piper-vi_VN-vais1000-medium` |
| `models/tts/en_US-amy-low.onnx` | 61.6 MB | `csukuangfj/vits-piper-en_US-amy-low` |
| `models/tts/*.json`, `tokens.txt` | ~11 KB | same |

`curl.exe` is used on purpose — `Invoke-WebRequest` buffers whole files in
memory and tends to stall on multi-hundred-megabyte downloads.

### 4.3 Build

```powershell
cd ultron
cargo build --release
# -> ultron\target\release\ultron.exe
```

> **Note:** `piper-phonemize` needs espeak-ng data at build time. If the
> first build fails with `ESPEAK_NG_DATA_PATH not defined`, build the sys
> crate first so it downloads and unpacks the data:
>
> ```powershell
> cargo build -p piper-phonemize-sys
> ```

### 4.4 Run

```powershell
# Graphical interface
.\target\release\ultron.exe

# Command line
.\target\release\ultron.exe --search "Rust là gì"
.\target\release\ultron.exe --deep "So sánh Rust và C++ về hiệu năng"
.\target\release\ultron.exe --speak "Xin chào ngài"
.\target\release\ultron.exe --self-test
.\target\release\ultron.exe --version
```

### 4.5 Package a distributable

```powershell
powershell -ExecutionPolicy Bypass -File scripts\build-release.ps1
# -> dist\Ultron-0.1.0-win64.zip  (executable + models + SHA256)
```

---

## 5. Command line interface

| Flag | Description |
|---|---|
| *(none)* | Launch the graphical interface |
| `--search`, `-s` | Fast lookup; prints the answer and the citation list |
| `--deep`, `-d` | Multi-round deep research; prints a structured report |
| `--speak`, `-p` | Synthesise and play the text aloud |
| `--self-test` | Run the 50-check automated suite and print the pass rate |
| `--version`, `-V` | Print the version |
| `--help`, `-h` | Print usage |

---

## 6. The graphical interface

Four tabs, rendered with `egui`/`eframe` and a bespoke Ultron theme.

### Console

The main conversation surface. Type a question, press Enter, and Ultron
answers with an inline citation list. A live microphone meter sits in the
sidebar, so you can see that the wake word is listening.

### Research

The deep-research dossier: the original question, every sub-query that was
issued, the thematic sections that were discovered, and the full source list
with URLs.

### Analysis

Ultron's model of *you*. It records every request, classifies its intent,
extracts keywords with TF-IDF, clusters them into interest groups, and shows
the result as a summary plus a timeline. Notes typed here are remembered
across restarts.

### Settings

Everything is tunable at runtime and persisted to
`%APPDATA%\Ultron\config.json`:

| Group | Setting | Default |
|---|---|---|
| Wake | clap-to-wake on/off | on |
| Wake | clap energy threshold | 0.15 |
| Wake | double-clap window | 800 ms |
| Wake | minimum burst length | 20 ms |
| Wake | start minimised / background listening | off / on |
| ASR | model directory, thread count, enable/disable | auto-detected |
| TTS | voice directories, speed, volume, thread count | 1.0 speed |
| Search | language (`vi`/`en`), max results, timeout | `vi`, 8, 15 s |
| Search | deep research on/off, parallelism, rounds | off, 2, 1 |
| Theme | accent hue, glow intensity, animated core | 350°, 0.7 |
| Theme | scan lines, grid density, panel radius | on, 40 px, 4 |
| Theme | light theme | off |

### The Ultron look

The interface is themed after the Marvel character: etched graphite panels,
glowing crimson accents, a hexagonal **reactor core** that breathes with the
animation phase, a slowly drifting holographic grid behind the panels, and
CRT scan lines over the whole viewport. All of it is drawn with custom
`egui::Painter` code — there are no image assets, so the theme recolours
instantly when you move the accent-hue slider.

---

## 7. Configuration reference

`%APPDATA%\Ultron\config.json` — created on first run.

```jsonc
{
  "asr": {
    "model_dir": "...\\Ultron\\models\\asr",
    "num_threads": 2,
    "enabled": true
  },
  "tts": {
    "vi_model_dir": "...\\Ultron\\models\\tts\\vi",
    "en_model_dir": "...\\Ultron\\models\\tts\\en",
    "num_threads": 2,
    "speed": 1.0,
    "enabled": true,
    "volume": 1.0
  },
  "search": {
    "language": "vi",
    "max_results": 8,
    "timeout_secs": 15,
    "deep_research": false,
    "deep_parallelism": 2,
    "deep_rounds": 1
  },
  "wake": {
    "clap_to_wake": true,
    "clap_threshold": 0.15,
    "clap_window_ms": 800,
    "clap_min_ms": 20,
    "start_minimized": false,
    "background_listening": true
  },
  "theme": {
    "accent_hue": 350.0,
    "glow_intensity": 0.7,
    "animated_core": true,
    "scanlines": true,
    "grid_density": 40.0,
    "panel_radius": 4.0,
    "light_theme": false
  },
  "user_notes": [],
  "interests": []
}
```

Model files are resolved by trying, in order:

1. the configured directory,
2. `%LOCALAPPDATA%\Ultron\models\...`,
3. `models/...` next to the executable,
4. `../models/...` (development layout).

---

## 8. How each subsystem works

### 8.1 Wake word — double clap

**What:** the microphone RMS envelope is tracked continuously. A *clap* is a
short burst of energy far above the rolling noise floor. Ultron fires when
two such bursts land inside a refractory window.

**Why not a neural wake-word model?** A keyword spotter ("Hey Ultron") would
add roughly 500 MB and require a fixed phrase. The requirement is a *rhythm*
(two transients), not a *sound*, and an energy-envelope detector captures
rhythm far more cheaply and with zero false-phrase risk. It also degrades
gracefully: no model means no model to fail to load.

**How it works, precisely:**

1. Each audio frame is reduced to a single RMS value.
2. The noise floor is tracked with an asymmetric exponential filter — it
   falls quickly and rises slowly, so a sustained loud sound cannot inflate
   it.
3. A frame is a *hit* when `rms > threshold` **or**
   `rms > noise_floor * 6 + 0.02 && rms > 0.05`.
4. Consecutive hit frames accumulate into a *burst*. When the energy drops
   again the burst is evaluated: if it lasted at least `clap_min_ms`, it
   counts as one clap.
5. The first clap *arms* the detector. The second clap inside
   `clap_window_ms` wakes Ultron. A `reported` flag guarantees one burst is
   never counted twice — a 500 ms hand clap is one clap, not fifty.

**Why the second clap is confirmed on the decaying frame:** the burst is only
*known* to have ended when the energy falls. Reporting on the rising edge
would make every sustained sound look like a clap.

### 8.2 Speech recognition — offline Vietnamese + English

**What:** `sherpa-onnx` streaming transducer, a multilingual Zipformer
trained on Arabic, English, Indonesian, Japanese, Russian, Thai, Vietnamese
and Chinese. One model serves both languages.

**Why sherpa-onnx?** It is the only mature offline ASR runtime that ships
streaming Zipformer models with a permissive licence and no Python
dependency. The model is int8-quantised, which is why the encoder is
282.8 MB yet still runs comfortably on CPU.

**How it works:**

1. `cpal` opens the default input device and delivers 16-bit / 32-bit float
   frames at the device's native rate.
2. Frames are downmixed to mono and resampled to 16 kHz.
3. The recogniser consumes 200 ms chunks; `is_ready`/`decode` are polled so
   that partial hypotheses can be shown live in the sidebar.
4. Endpointing rules (`rule1`/`rule2`/`rule3`) decide where an utterance ends.
5. The final transcript is fed to the NLU stage.

**Where the language decision happens:** not in the ASR. The recogniser
returns whatever it heard; `detect_language` then inspects the text for
Vietnamese diacritics. This is deliberate — a single multilingual model
avoids the accuracy cliff that comes from switching between two
language-specific models, and the diacritic test is essentially 100 %
accurate for the vi/en pair this assistant targets.

### 8.3 Language and intent detection

**What:** `detect_language` counts Vietnamese diacritical characters
(`ă â đ ê ô ơ ư` and every tone mark) against the total letter count and
returns `"vi"` above a threshold, otherwise `"en"`.

`detect_intent` matches the lowercased text against a keyword table:

| Intent | Trigger words (examples) |
|---|---|
| `definition` | là gì, định nghĩa, define, what is |
| `howto` | cách, hướng dẫn, how to, làm sao |
| `compare` | so sánh, khác nhau, vs, compare, difference |
| `news` | mới nhất, tin tức, latest, hôm nay |
| `code` | code, viết, lập trình, function, compile |
| `recommend` | nên, gợi ý, recommend, chọn, best |
| `explain` | giải thích, tại sao, why |
| `price` | giá, mua, price, cost, bao nhiêu |
| `query` | *(fallback)* |

**Why a rule table and not a classifier?** With nine intents and a fixed
vocabulary, keyword rules are exactly as accurate as a trained model, cost
microseconds instead of milliseconds, are trivially inspectable, and never
need retraining. A statistical classifier would only add a failure mode.

### 8.4 The independent search engine

**The hard constraint:** no API key, and no external AI agent. So Ultron
cannot call a commercial search API and cannot ask a hosted LLM to summarise.
It has to *be* the search engine.

**How it works:**

1. **Concurrent fetch.** Several independent sources are queried in parallel:
   - **Bing** HTML SERP (`www.bing.com/search`). The results are parsed from
     the raw HTML; the opaque `bing.com/ck/a?u=a1<base64>` redirect URLs are
     decoded by a small built-in base64 decoder to recover the real target.
   - **Wikipedia** (vi and en) via the MediaWiki action API. It is queried in
     two steps: first `list=search` to obtain candidate article titles, then
     the extracts of only the best-matching titles.
   - **DuckDuckGo** Instant Answer API for fact boxes.
   - **Mojeek** as a fallback SERP when the others return too little.
2. **Ranking.** `rank_results` deduplicates by normalised URL, scores every
   result against the query with a stemmed term overlap (title hits weigh
   double), and rejects unsafe results.
3. **Page enrichment.** The top four results are fetched and their text
   extracted.
4. **Synthesis.** `synthesize` produces an extractive answer: the strongest
   encyclopaedic snippet leads, then the most relevant sentences from the
   fetched pages, then a bulleted citation list.
5. **Citations.** Every claim is traceable to a URL. Nothing is generated, so
   nothing can be hallucinated.

**Why the two-step Wikipedia query is important.** The obvious call is
`generator=search&prop=extracts`, which does a full-text search and returns
extracts for every hit. The problem is that full-text search matches
*anywhere in the article*, so the query *"So sánh Rust và C++ về hiệu năng"*
returned the article on *sexual orientation* — because the Vietnamese word
*"so sánh"* and the English *"compare"* both appear in it. Switching to
`list=search` and then scoring the *titles* against the query's significant
words fixes this completely.

**Why `title_match_score` ignores stop words.** A query like *"So sánh Rust và
C++"* contains only two content words. Scoring against the raw word list
would let *"so"* and *"và"* dominate the score and match unrelated titles.
The scorer therefore drops Vietnamese/English stop words and weights exact
title-token matches above substring matches.

**Why results are filtered before synthesis.** Search engines return
everything from spam to adult content. Ultron drops results whose host or
snippet matches a blocklist (`is_blocked`) so the assistant never reads
such a page aloud, and drops sentences containing raw markup or leftover
escape sequences.

**Latency.** Because the engines run concurrently, response time is roughly
the *slowest* engine, not the sum. A typical query answers in 3–4 seconds;
a deep-research report (2 rounds, ~15 sub-queries, 15+ sources) in ~17
seconds.

### 8.5 Deep research

**What:** a multi-round fan-out that goes beyond a single query.

**How it works:**

1. **Round 0** — the user's question, run through the normal pipeline.
2. **Derived queries** — `derive_queries` strips the question marker
   (*"là gì"*, *"what is"*, *"so sánh"*, …) to recover the bare topic, and
   adds the titles of high-scoring results as facets. Only titles that
   actually match the query are used, so the fan-out cannot drift.
3. **Angles** — four additional angles are appended (*"lợi ích và hạn chế"*,
   *"ví dụ thực tế"*, *"so sánh các lựa chọn"*, *"xu hướng mới nhất"* for
   Vietnamese; the English equivalents otherwise).
4. **Parallel execution** — sub-queries are dispatched in chunks of
   `deep_parallelism` via `tokio::spawn`.
5. **Round 1+** — `derive_follow_ups` mines titles from the results of the
   previous round to form new queries, then the cycle repeats up to
   `deep_rounds`.
6. **Evidence clustering** — sentences from the fetched pages are scored
   against the question and grouped by source host into thematic sections.
7. **Report** — a summary, the thematic sections, every sub-query that was
   issued, and the full source list with timings.

**Why it is fan-out and not a chain:** a chain (read this, then search that)
is serial and slow. Fan-out explores several facets of the question at once,
and the rounds then *feed each other* — that is the hybrid that makes it
both broad and coherent.

**Why extractive rather than abstractive:** with no LLM available, the only
honest way to produce a report is to quote and rank real sentences from real
pages. Every sentence in a Ultron report has a source.

### 8.6 Need analysis ("phân tích nhu cầu")

**What:** Ultron builds a persistent model of what its user actually wants.

**How it works:**

1. Every request is recorded with its timestamp, detected language, intent
   and extracted keywords.
2. Keywords are extracted with a TF-IDF-style scorer over the request
   history, so a word that appears in every request stops being informative.
3. Requests are clustered by **cosine similarity** over their keyword bags.
4. Each cluster becomes an `InterestCluster`: a label, its top keywords, how
   many requests it covers, and its share of the total.
5. The dominant intent is reported alongside the clusters.
6. Notes typed by the user are stored separately and survive restarts.

**Why TF-IDF and cosine instead of an embedding model:** an embedding model
would need a sentence-transformer ONNX file and a second runtime. TF-IDF with
cosine similarity is a few dozen lines of Rust, has no model to download, and
on a corpus of one user's requests it performs just as well — the vocabulary
is small and highly repetitive, which is exactly the regime where TF-IDF
shines.

**Why no LLM is needed here either:** the output is a statistical summary
(counts, clusters, percentages), not prose. Producing it with an LLM would
add cost, latency, and hallucination risk for no benefit.

### 8.7 Speech synthesis

**What:** offline neural TTS with automatic Vietnamese/English voice routing.

**How it works:**

1. `Voice::detect` inspects the text for Vietnamese diacritics and picks
   `vi_VN-vais1000-medium` or `en_US-amy-low`.
2. `normalise_for_speech` strips markdown: emphasis markers, code fences,
   heading marks, and the URL part of `[label](url)` links — while keeping
   the label, which is what should actually be spoken.
3. The text is phonemised with `piper-phonemize` (espeak-ng) and passed to
   the Piper VITS ONNX model through `sherpa-onnx`'s offline TTS wrapper.
4. The generated waveform is resampled to the output device's rate and
   played through `cpal`.

**Why two separate voices instead of one multilingual model:** the two Piper
voices are small (61 MB each), high quality, and each is *native* to its
language. A single multilingual TTS is either larger, lower quality per
language, or both. Language detection is reliable enough here that a routing
error is essentially impossible.

**Why the markdown stripper keeps link labels:** a spoken answer that says
*"see https://example.com"* is unusable. Replacing it with *"see the link
label"* is what a human would do.

### 8.8 The Ultron interface

The theme is computed from a single hue value, so the whole interface
recolours instantly.

* **Reactor core** — a hexagonal emblem with a breathing glow, drawn with
  `Painter::convex_polygon` and layered circles. It is the logo, the
  listening indicator and the empty-state illustration.
* **Holographic grid** — a slowly drifting line grid behind the panels,
  offset by the animation phase.
* **Scan lines** — horizontal CRT lines at low alpha over the viewport.
* **Panels** — graphite fills with 1 px crimson-tinted borders and a small
  corner radius.

Everything is vector drawing. There are no image files, no icon fonts and no
theme assets to ship.

---
## 9. Design decisions and trade-offs

| Decision | Rationale | Cost accepted |
|---|---|---|
| No LLM anywhere | The brief forbids API keys and external AI agents | Answers are extractive, not conversational |
| Single multilingual ASR model | Avoids the accuracy cliff of per-language models | 282.8 MB encoder |
| Energy-envelope clap detection | A rhythm detector is far lighter than a neural keyword spotter | Does not detect a spoken wake word |
| Extractive synthesis | Every sentence is traceable; nothing can be hallucinated | Less fluent than a generative answer |
| TF-IDF + cosine clustering | No second model to download; ideal for a small personal corpus | Loses semantic similarity that embeddings would catch |
| Wikipedia via `list=search` then title scoring | Full-text search returns topically unrelated articles | One extra HTTP round trip |
| Rules for intent detection | Exact for a nine-intent table, inspectable, instant | Does not generalise past the keyword list |
| Custom vector painters | No image assets, instant live theming | More code than loading a PNG sprite sheet |
| Models fetched by script | Keeps the repository small and clonable | A one-off 444 MB download |

---

## 10. Testing

Ultron ships with an automated self-test that exercises the pure logic, the
parsers, the ranker, the synthesiser, the detector and the live network
path:

```powershell
.\target\release\ultron.exe --self-test
```

```
[logic]         language detection, intent detection, keyword extraction, cosine
[parsers]       Bing HTML parsing, redirect decoding, entity decoding, tag stripping
[ranking]       relevance ranking, URL dedup, URL normalisation
[synthesiser]   answer composition, sentence splitting, truncation
[research]      query derivation, research angles
[profile]       need profile counts, clusters, summary
[clap detector] single clap rejected, double clap accepted, background noise ignored
[audio]         resampling, mono downmix
[tts]           markdown normalisation, voice selection
[theme]         palette computation
[models]        ASR and TTS model presence
[network]       live search against Bing, Wikipedia and DuckDuckGo

=================================================
  RESULT: 50/50 checks passed (100.0%)
=================================================
```

The suite exits with a non-zero status if any check fails, so it can be used
directly in CI.

---

## 11. Privacy

* Speech recognition, synthesis, intent detection and need analysis are
  **entirely local**. Raw audio never leaves the machine.
* The only network traffic is the search request itself, sent to Bing,
  Wikipedia, DuckDuckGo and Mojeek — the same destinations a browser would
  contact for the same query.
* Ultron has no account system, no analytics and no telemetry.
* The need profile and your notes are stored in a plain JSON file under
  `%APPDATA%\Ultron\` and can be deleted at any time.

---

## 12. Building a release

```powershell
powershell -ExecutionPolicy Bypass -File scripts\build-release.ps1
```

This produces `dist/Ultron-0.1.0-win64/` containing the executable, the
models, the model-fetch script and the documentation, plus a ZIP and a
SHA-256 checksum file.

---

## 13. Licence

MIT — see [LICENSE](LICENSE).

The model files are downloaded separately and carry their own licences
(sherpa-onnx / k2-fsa models and the Piper voice models).

