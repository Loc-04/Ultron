# Ultron

> **Delivery status — 2026-12-10.**
>
> The CLI + Web GUI delivery is **in progress**. The service, the launcher,
> the audio bridge and the CLI exist and are exercised by the automated
> suite, but the one-command daily startup and the Web GUI have **not** been
> accepted yet. Real speech recognition accuracy, real clap detection and
> audible playback are **unverified** — they need a person, a microphone and
> a pair of speakers.
>
> The authoritative verified-vs-unverified status lives in
> [docs/audio-bridge-checklist.md](docs/audio-bridge-checklist.md). Read that
> file before believing any claim in this README.
>
> **First-release speech target: English only.** One ASR model, one TTS
> voice. The Vietnamese voice and the multilingual ASR model of the previous
> desktop build are gone and are not coming back in this release.
>
> **There is no standalone executable.** The product needs a Windows Python
> launcher, an audio bridge and a Rust service running in Docker. See
> [What it is](#2-what-it-is).

Ultron is a local-first personal intelligence system: an independent search
engine, an accumulating corpus you can search again, and a voice interface
that wakes on a double clap.

**No API key. No cloud AI agent. No account. No telemetry.**

Rust · Windows + Docker · MIT

[![Rust](https://img.shields.io/badge/rust-1.85%2B-orange.svg)](https://www.rust-lang.org)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

---

## 1. Status at a glance

| Component | State | Notes |
|---|---|---|
| Rust service (`ultron-server`) | Implemented | HTTP + WebSocket API in `ultron/src/server.rs`; runs in Docker |
| Windows launcher + audio bridge | Implemented | `scripts/ultron_launcher.py`, `scripts/ultron_audio_bridge.py` |
| One-command `rusty-ultron` startup | Implemented; device acceptance open | `rusty-ultron.cmd` routes to the launcher or CLI; the launcher gates on `/api/ready`, reports port conflicts and missing bridge imports, and recovers abandoned launcher locks. Daily acceptance on real hardware is still pending |
| CLI (`rusty-ultron <command>`) | Implemented | Thin HTTP forwarder in `scripts/ultron_cli.py`; live CLI/Web parity passed 50/50 over a seeded corpus |
| Web GUI (`web/`) | Implemented; device acceptance open | Search, Recall, Dashboard and Status; built in Docker and served by Rust. Wake opens a one-use sign-in link instead of asking for a token — see [Web GUI](#8-web-gui) |
| Offline models | Installed, English only | See [Models](#5-models) |
| Verification gate | `scripts/verify.sh` | The command that answers "is this build good?" |
| Real clap, real speech, real audio out | **Unverified** | Requires the user with hardware |

The line between "implemented" and "accepted" matters. A file existing is
not evidence that it works; see [docs/audio-bridge-checklist.md](docs/audio-bridge-checklist.md)
for what was actually observed.

---

## 2. What it is

Ultron has two search directions over one accumulating corpus, one SQLite
file and zero cloud dependencies.

**Forward** — a live web search. Ultron queries public search engines and
Wikipedia directly, ranks the results itself, and produces an *extractive*
answer with citations. No search API key, no hosted summariser.

**Reverse** — a search of everything Ultron has already collected. Fetched
pages are chunked, stored in SQLite with their provenance, indexed with
FTS5/BM25 and — when the embedding model is present — a local ONNX embedding
channel. The two channels are fused with Reciprocal Rank Fusion.

The corpus *is* the product: the old Ultron searched the web, produced five
sentences of summary and threw the fetched pages away. The new one keeps
them.

**Voice** — clap twice to wake it. The microphone stream goes to the Rust
service over a websocket, the service recognises the utterance locally, and
the answer is synthesised and played back. No raw audio is written to disk.

---

## 3. Architecture

```
   Windows host (the only place audio and data exist)
   ┌──────────────────────────────────────────────────────────────┐
   │  microphone                                                 │
   │      │                                                     │
   │      ▼                                                     │
   │  Python audio bridge  ── websocket (PCM) ──┐                │
   │  scripts/ultron_audio_bridge.py           │                │
   │                                           │                │
   │  Python launcher  ── supervises both ─────┼──► browser ──┐ │
   │  scripts/ultron_launcher.py               │              │ │
   └───────────────────────────────────────────┼──────────────┼─┘
                                               │              │
   ┌───────────────────────────────────────────┼──────────────┼─┐
   │  Docker: ultron-server (Rust)             ▼              ▼ │
   │  ultron/src/server.rs, ultron/src/bin/ultron-server.rs     │
   │      ├── voice state machine  (clap → VAD → ASR → TTS)     │
   │      ├── forward search       (Bing / Wikipedia / DDG / …) │
   │      ├── corpus pipeline      (fetch → chunk → persist)   │
   │      ├── reverse retrieval    (FTS5 BM25 + cosine + RRF)  │
   │      └── dashboard            (SQL aggregates)             │
   │                                                             │
   │  SQLite: ultron.db  (units, embeddings, FTS index, events)  │
   └─────────────────────────────────────────────────────────────┘
```

### Why the split is where it is

**Python owns the hardware, Rust owns the decisions.** Windows microphone
capture and speaker playback are OS-level concerns that the Rust crates
handle awkwardly and that Python handles in a few dozen lines. Everything
that involves a *decision* — wake detection, recognition, search, ranking,
synthesis, retrieval — lives in Rust, where it is testable without any
hardware at all. The Python side never decides anything; it moves samples.

**Docker holds the build and the service.** This host runs Windows Smart
App Control in enforcement mode. SAC admits only binaries whose reputation
it can verify, so a freshly compiled, unsigned procedural-macro DLL is
blocked and the native build dies with `can't find crate for 'windows'`.
Linux has no Application Control policy, so the same source tree compiles
and tests cleanly in a container. The details and the Code Integrity log are
in [docs/architecture.md](docs/architecture.md).

**The container never touches the audio.** A Linux container has no audio
device, and the Docker daemon cannot run Windows containers at all. The
microphone stays on the host, in Python. This is why the bridge exists.

### The modules that matter

| Module | File | Responsibility |
|---|---|---|
| service | `ultron/src/server.rs` | The HTTP + WebSocket API, the auth middleware, the audio session |
| server binary | `ultron/src/bin/ultron-server.rs` | Starts the service, loads the voice models in the background |
| voice machine | `ultron/src/voice.rs` | The clap → VAD → ASR → TTS state machine, the resampler |
| audio | `ultron/src/audio.rs` | The clap detector, the streaming recogniser, playback |
| tts | `ultron/src/tts.rs` | The Piper VITS speaker |
| search | `ultron/src/search.rs` | The metasearch engine: fetch, parse, rank, synthesise |
| retrieval | `ultron/src/retrieval.rs` | FTS5 BM25 + the cosine channel + RRF fusion |
| corpus | `ultron/src/unit.rs`, `ingest.rs` | The row model, chunking, idempotent insert |
| database | `ultron/src/db.rs`, `schema.rs`, `events.rs` | Connection, migrations, the append-only event log |
| paths | `ultron/src/paths.rs` | Resolves the data dir, the model dir and the DB path |
| launcher | `scripts/ultron_launcher.py` | Takes the lock, starts Docker, the service and the bridge, supervises |
| audio bridge | `scripts/ultron_audio_bridge.py` | Captures the microphone, streams PCM, plays the answer back |
| protocol | `scripts/ultron_protocol.py` | The binary frame format shared by both sides |
| CLI | `scripts/ultron_cli.py` | The command line, forwarding to the service over HTTP |

---

## 4. Entry points

There are four. None of them is a single self-contained binary.

### The launcher — `scripts/ultron_launcher.py`

The intended one-command startup. Run `rusty-ultron` (the `.cmd` at the
repository root; it forwards to `scripts/ultron_launcher.py`). It takes a
single-instance lock, makes sure Docker Desktop is up, makes sure the
runtime image exists, checks that the configured port is not owned by
another process, starts the `server` compose service, waits for
`/api/ready` to answer — not merely for the container to be `running` —
then starts the background audio bridge, prints `WAITING_FOR_CLAPS` and
**supervises**: it restarts the bridge if it dies.

The wake → browser step belongs to the bridge: it asks the service for a
fresh, single-use sign-in code, then opens the UI URL with that code in the
fragment. A later wake mints a new code; if an already-open tab receives it,
that page reloads and redeems it. Repeated wakes inside the reuse window do
not pile up tabs.

It stays in the foreground so you can see what it is doing and stop it with
Ctrl+C. A second launcher reuses the running stack instead of fighting over
the microphone. If an earlier launcher was killed and left only its lock
metadata behind, a relaunch verifies that owner is dead and replaces the
record automatically; an unidentifiable or live owner still blocks reuse.

Before spawning the bridge the launcher imports `sounddevice` and
`websockets` with the *same* interpreter, so a missing dependency is named
immediately, along with the exact `pip install` command.

> **Status: implemented; acceptance in progress.** The startup path is
> exercised by `scripts/test_launcher.py` (ordering, port conflict, reuse,
> readiness gate, wake wiring) and a real local run reaches `/api/ready`.
> The full daily-startup acceptance — Docker initially closed, then ten
> voice cycles with hardware — remains **Unverified** and is a P7 gate.

### The service — `ultron-server` in Docker

The headless Rust service. It exposes an HTTP API and two WebSocket
endpoints, and it is the only component that performs a decision.

| Endpoint | Method | Auth | Purpose |
|---|---|---|---|
| `/api/health` | GET | public | Liveness |
| `/api/ready` | GET | public | Readiness, including the ASR/TTS availability |
| `/api/status` | GET | bearer | The runtime status |
| `/api/search` | POST | bearer | A forward (live web) search |
| `/api/recall` | POST | bearer | A reverse (corpus) search |
| `/api/cancel` | POST | bearer | Cancel a running job |
| `/api/stop` | POST | bearer | Stop the background work |
| `/api/config` | GET/PUT | bearer | Read and write the configuration |
| `/api/pipeline/run` | POST | bearer | Run the maintenance pipeline |
| `/api/dashboard` | GET | bearer | The activity dashboard |
| `/api/pipeline/export` | GET | bearer | Export the corpus |
| `/api/session` | POST | token in JSON body | Legacy/manual bootstrap of a session cookie; validates token and origin |
| `/api/session/handoff` | POST | bearer | Mint a short-lived, single-use browser sign-in code |
| `/api/session/redeem` | POST | origin guard | Redeem that code once for the HttpOnly session cookie |
| `/api/events` | GET (WS) | bearer | The event stream |
| `/api/audio` | GET (WS) | bearer | The Python audio bridge |

The service refuses to start without `ULTRON_TOKEN` (at least 32
characters). The token is never logged. Every route except the two probes
requires it — an unauthenticated service that exposes a search engine and a
microphone is not a service, it is a leak. The normal browser flow never
asks the user to paste it: the bridge mints a cryptographically random,
60-second, single-use code and opens the UI with that code in the URL
fragment. The page strips the fragment before redeeming the code for an
HttpOnly, `SameSite=Strict` cookie, so neither the long-lived token nor the
one-time code is written to an access log. `/api/session` remains for a
manual bootstrap.

Start it with:

```bash
docker compose up -d server
```

The container publishes the port to the loopback interface only. A
container that publishes `0.0.0.0:4760` exposes an authenticated API to
the network.

### The CLI — `scripts/ultron_cli.py`

A thin, honest forwarder. Python performs no search, no recall, no
ingestion and no synthesis; it adds authentication, JSON output and
readable formatting.

| Command | Description |
|---|---|
| `status` | The state of the launcher, the service and the bridge |
| `doctor` | Diagnose the installation, step by step |
| `stop` | Stop the application container and the bridge |
| `search "<query>"` | A web search; add `--offline` to search the local corpus without network access or ingestion |
| `recall "<query>"` | A search of the collected corpus |
| `pipeline` | Run the corpus pipeline |
| `run` | Run the full pipeline over a query list |
| `export [path]` | Export the corpus |
| `say "<text>"` | Synthesise and speak a text |

Every command accepts `--json`, which prints the raw JSON answer instead of
the formatted text. `--host` and `--port` override the defaults
(`127.0.0.1:4760`).

```bash
python scripts/ultron_cli.py status
python scripts/ultron_cli.py doctor
python scripts/ultron_cli.py search "what is rust" --json
```

### The Web GUI — `web/`

A TypeScript/Vite single-page client with Search, Recall, Dashboard and
Status views. The runtime image builds the bundle inside Docker and serves
it through the Rust service using `ULTRON_WEB_DIR`; no host Node install is
required. When the bridge opens the browser after a wake it supplies a
fresh one-use sign-in link; no token needs to be pasted. If the link expires
or was already used, clap again (or run `rusty-ultron`) for a fresh one.

> **Status: implemented; device acceptance remains open.** A full combined
> gate passed 11/11 steps; a packaged runtime passed 50/50 real HTTP, Python
> CLI and headless Edge assertions against a populated corpus, including
> one-use sign-in, URL-fragment stripping, refresh recovery and populated
> offline search/recall parity. Live answer quality, network-contention
> cancellation, audio playback and actual clap/speech/audibility remain
> Unverified.

---

## 5. Models

Speech inference is local and needs two model sets. They are **not** in the
repository and are fetched once by
[`scripts/fetch-models.ps1`](scripts/fetch-models.ps1) into
`<data>/models/{asr,tts}` — `<data>` being `ULTRON_HOME`, or `data/` in the
repository by default.

```powershell
powershell -ExecutionPolicy Bypass -File scripts\fetch-models.ps1
```

### ASR — English streaming Zipformer

Source: `csukuangfj/sherpa-onnx-streaming-zipformer-en-2023-06-26`

| File | Purpose |
|---|---|
| `asr/encoder.onnx` | The int8-quantised encoder |
| `asr/decoder.onnx` | The int8-quantised decoder |
| `asr/joiner.onnx` | The int8-quantised joiner |
| `asr/tokens.txt` | The token vocabulary |
| `asr/bpe.model` | The BPE model |

The int8 quantisation is why the encoder is roughly 70 MB rather than the
several hundred megabytes an fp32 Zipformer would need.

### TTS — English Piper VITS

Source: `csukuangfj/vits-piper-en_US-amy-low`

| File | Purpose |
|---|---|
| `tts/en_US-amy-low.onnx` | The voice model |
| `tts/en_US-amy-low.onnx.json` | The phoneme and speaker configuration |
| `tts/en_tokens.txt` | The phoneme vocabulary |

There is **one** voice. The previous build shipped a Vietnamese voice
(`vi_VN-vais1000-medium`) and routed between two of them by looking for
Vietnamese diacritics. That voice is not part of this release, and the
routing is gone with it.

`curl.exe` is used on purpose: `Invoke-WebRequest` buffers whole files in
memory and tends to stall on large downloads.

---

## 6. Running it

### Prerequisites

| Requirement | Version | Notes |
|---|---|---|
| Python | 3.11+ (3.12 tested) | The launcher and the audio bridge |
| Python packages | see `scripts/requirements.txt` | `sounddevice`, `numpy`, `websockets` |
| Docker Desktop | running | The Rust service runs in a container |
| Windows audio devices | input and output | Enumeration was verified; capture quality was not |
| Network | one-off | To fetch the models, and for live web search |

### The audio bridge

The bridge is the only component that touches the microphone. It captures at
the device's *native* sample rate in 100 ms chunks, sends them over the
websocket, and plays the synthesised answer back.

```bash
python scripts/ultron_audio_bridge.py --host 127.0.0.1 --port 4760 --token <token>
```

The stream is **bounded**. At most `MAX_FRAMES_PER_CHUNK` frames go out per
message and a bounded queue sits in front of the socket, so a device that
misbehaves — or a server that stops reading — becomes a counted drop rather
than unbounded memory growth.

### Verification

The gate is [`scripts/verify.sh`](scripts/verify.sh). It runs, in order:

1. the release build,
2. the headless target check,
3. the L1 unit tests,
4. the audio protocol tests,
5. the L2 behaviour tests,
6. the self-test against a real database,
7. the benchmarks.

```bash
scripts/verify.sh              # the offline gate
scripts/verify.sh --online     # plus the corpus seeding and the live recall
scripts/verify.sh --quick      # skip the release build and the self-test
```

The gate runs against a temporary data directory, so it never writes into
your corpus or settings. The online half is **reported, not asserted**: the
search engines throttle and block, and a gate that turns red because Bing
rate-limited the runner is a gate people start ignoring.

The offline gate has been run repeatedly and passes. The numbers are
single-run baseline measurements, not release p95 or quality acceptance.
Real clap detection, transcription accuracy and audible playback remain
unverified and need the user.

---

## 7. Privacy

* Speech recognition, synthesis, intent detection, retrieval and need
  analysis are **entirely local**. Raw audio never leaves the machine.
* **No raw audio is persisted by default.** The bridge holds the samples of
  one chunk in memory and drops them. The only thing it writes to disk is a
  metric summary — counters and timings, no audio and no text.
* No telemetry, no analytics, no account, no crash reporting.
* The only network traffic is the search request itself, sent to Bing,
  Wikipedia, DuckDuckGo and Mojeek — the same destinations a browser would
  contact for the same query. **Public search needs a network connection**;
  without one, the forward direction fails and the corpus direction still
  works.
* The corpus lives in one SQLite file under the data directory and can be
  deleted at any time.
* The service is authenticated and binds to the loopback interface on the
  host. The token is stored in the data directory and is never logged.

---

## 8. Web GUI

The Web GUI is a TypeScript/Vite single-page client under `web/`. The
server can serve a built bundle from `ULTRON_WEB_DIR`.

The interface is implemented and included in the runtime image. The
browser runner `scripts/check_web_client.py --url <service-url> --token-env
<variable-name>` checks the real packaged service with an isolated browser
profile. Full P5 acceptance remains open; see the checklist for measured
evidence and remaining cases.

---

## 9. Design decisions

These are the reasons behind the current architecture. They are design
rationale, not acceptance claims.

### No LLM anywhere

The brief forbids API keys and external AI agents. So the answers are
*extractive*: real sentences, selected by ranking, with a source URL for
every one of them. Nothing is generated, so nothing can be hallucinated.
The cost is accepted openly — an extractive answer is less fluent than a
generative one.

### Energy-envelope clap detection

The requirement is a *rhythm* (two transients), not a *sound*. A neural
keyword spotter would add roughly 500 MB, require a fixed phrase, and
introduce a model that can fail to load. An energy detector is a few dozen
lines, costs nothing to load and degrades gracefully.

The mechanism, in order:

1. Each frame is reduced to a single RMS value.
2. The noise floor is tracked with an asymmetric exponential filter — it
   falls quickly and rises slowly, so a sustained loud sound cannot inflate
   it.
3. A frame is a *hit* when `rms > threshold` **or**
   `rms > noise_floor * 6 + 0.02 && rms > 0.05`.
4. Consecutive hit frames accumulate into a *burst*. When the energy drops
   again the burst is evaluated: if it lasted at least `clap_min_ms`, it
   counts as one clap.
5. The first clap *arms* the detector. The second clap inside the wake
   window wakes the machine. A `reported` flag guarantees one burst is
   never counted twice — a 500 ms hand clap is one clap, not fifty.

The second clap is confirmed on the *decaying* frame, because the burst is
only known to have ended when the energy falls. Reporting on the rising edge
would make every sustained sound look like a clap.

### An explicit voice state machine

`IDLE → LISTENING → PROCESSING → SPEAKING → WAITING_FOR_CLAPS`, with three
bounded clocks: the no-speech timeout, the utterance timeout and the
playback timeout. The machine is pure — it never runs an ASR pass, a search
or a synthesis, it only says *what should happen*. That separation is what
makes the whole voice path testable without hardware.

One rule is worth naming: while the machine is **SPEAKING**, incoming audio
is not fed to the recogniser. A microphone picks the speaker straight back
up, and without this rule Ultron would hear its own voice and answer
itself, forever.

### FTS5 + embedding hybrid recall

BM25 and cosine similarity are not comparable scales, so they are not
normalised and combined directly. Each channel produces a *ranking*, and the
ranks are fused with Reciprocal Rank Fusion:

\[
\text{score}(u) \;=\; \frac{w_{\text{lex}}}{60 + \text{rank}_{\text{bm25}}(u)}
\;+\; \frac{w_{\text{sem}}}{60 + \text{rank}_{\text{emb}}(u)}
\]

The constant 60 is the standard RRF damping factor: it stops a top hit in
one channel from completely burying a good hit in the other.

The **coverage gate** counts the query terms per page, weighted by each
term's inverse document frequency. A page about inflation mentions
"inflation" in one chunk and "methodology" in another, so no single chunk
covers the query — but the page does. Without this gate, a corpus answers
"inflation measurement methodology" with a page about quantum computing.

**Degradation.** If the embedding model or the ONNX runtime is missing, the
semantic channel is disabled, the lexical channel keeps working, and the
service says so in its readiness probe. A missing model degrades a feature;
it never crashes the app.

### Extractive synthesis and the two-step Wikipedia query

With no LLM available, the only honest way to produce an answer is to quote
and rank real sentences from real pages.

Wikipedia is queried with `list=search` first and the *titles* are scored
against the query's significant words, and only then are the extracts of the
best-matching titles fetched. The obvious one-shot call
(`generator=search&prop=extracts`) does a full-text search, which matches
*anywhere in the article* — the query "compare Rust and C++ performance"
returned an article on sexual orientation, because "compare" appears in it.

### TF-IDF and cosine instead of embeddings, for need analysis

The need profile is a statistical summary — counts, clusters, percentages —
over one user's own request history. An embedding model would need a second
ONNX file and a second runtime for what a few dozen lines of Rust do just as
well on a small, highly repetitive vocabulary.

### Rules for intent detection

Nine intents and a fixed vocabulary: keyword rules are as accurate as a
trained model, cost microseconds instead of milliseconds, are trivially
inspectable, and never need retraining. A statistical classifier would only
add a failure mode.

### Anti-aliased resampling

The microphone usually runs at 44.1 kHz or 48 kHz and the recogniser wants
16 kHz. A naive decimation throws away three samples out of four without
filtering first, and everything above 8 kHz then folds back into the speech
band as a mirror image. The result is a transcript that looks plausible and
is subtly wrong — which is much worse than a recogniser that fails loudly.

So the signal is filtered **before** it is decimated, with a windowed-sinc
low-pass whose cutoff is the lower of the two Nyquist limits, and the filter
state is carried across blocks so a stream arriving in small pieces is
resampled as if it had arrived in one.

---

## 10. Repository layout

```
Ultron/
|-- ultron/                     <- the Rust crate
|   |-- Cargo.toml
|   |-- src/                    <- the modules listed in section 3
|   |   |-- server.rs           <- the HTTP + WebSocket API
|   |   |-- voice.rs            <- the voice state machine
|   |   `-- bin/ultron-server.rs
|   |-- tests/                  <- the L2 behaviour suite
|   `-- examples/               <- the audio_worker protocol example
|-- web/                        <- the packaged Web GUI client (acceptance in progress)
|-- scripts/
|   |-- ultron_launcher.py       <- the one-command launcher
|   |-- ultron_audio_bridge.py  <- the continuous microphone bridge
|   |-- ultron_cli.py           <- the command line interface
|   |-- ultron_protocol.py      <- the binary frame format
|   |-- ultron_client.py        <- the HTTP/WebSocket client
|   |-- ultron_paths.py         <- the shared filesystem layout
|   |-- ultron_lock.py          <- the single-instance locks
|   |-- ultron_token.py         <- the runtime token
|   |-- ultron_docker.py        <- the Docker Desktop control
|   |-- fetch-models.ps1        <- downloads the models
|   |-- verify.sh               <- the verification gate
|   `-- build.sh                <- the containerised build
|-- docs/
|   |-- architecture.md          <- the canonical architectural map
|   |-- audio-bridge-checklist.md <- the verified-vs-unverified status
|   `-- benchmarks.md
|-- data/                       <- the data directory (git-ignored)
|   |-- models/{asr,tts}         <- the downloaded models
|   `-- ultron.db                <- the corpus
|-- Dockerfile
|-- docker-compose.yml
|-- LICENSE                     <- MIT
`-- README.md
```

The data directory is `ULTRON_HOME` when it is set, and `data/` in the
repository otherwise. It holds the database, the models, the runtime token,
the lock files and the logs. It is not a build artefact — it is the user's
data, and nothing in this repository clears or reseeds it.

---

## 11. Legacy desktop interface (optional)

The first version of Ultron was a native Windows desktop application: a
single Rust executable with an `egui`/`eframe` interface, capturing the
microphone and playing audio directly through `cpal`, with a two-voice
Piper setup and a multilingual Zipformer model.

**That product is retired as the delivery vehicle.** The code is still in
the tree and still compiles as an optional target, but:

* it is **not** the current architecture and is not the supported entry
  point;
* the **Vietnamese voice is gone** — the English-only release ships
  `en_US-amy-low` and nothing else;
* the **multilingual Zipformer is gone** — the release ships the English
  streaming Zipformer;
* there is **no distributable ZIP** in the current delivery;
* the `--self-test` check count of the old desktop build is a historical
  number and is not the acceptance gate any more. The gate is
  `scripts/verify.sh`.

If you are looking for the historical design rationale — the clap
detector, the extractive synthesis, the hybrid retrieval, the no-LLM
argument, the privacy model — it is in section 9 above and in
[docs/architecture.md](docs/architecture.md). Those explanations are the
reason the current architecture looks the way it does.

### The legacy desktop CLI, for reference

The optional native build still exposes the original command line. These
flags belong to the legacy target, not to the current delivery.

| Flag | Description |
|---|---|
| `--search`, `-s` | A live web search, printed with its citations |
| `--deep`, `-d` | A multi-round deep research report |
| `--speak`, `-t` | Synthesise and play a text |
| `--recall`, `-r` | Search the collected corpus |
| `--self-test` | Run the self-test against a real database |
| `--bench` | Run the local benchmarks |
| `--seed-corpus` | Seed the corpus from a query list |
| `--stats` | Print the corpus statistics |
| `--dump` | Dump the database |
| `--data-dir`, `--db` | Override the data directory or the database path |
| `--version`, `-V` | Print the version |

---

## 12. Licence

MIT — see [LICENSE](LICENSE).

The model files are downloaded separately and carry their own licences
(the sherpa-onnx / k2-fsa ASR models and the Piper voice models).
