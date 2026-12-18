# Ultron

Ultron is a local-first search and recall system. It searches public web sources, extracts source-backed evidence, and stores fetched page content in a local SQLite corpus so it can be searched again later.

Ultron is not a generative AI assistant. It does not use an LLM to write answers. Its answer text is assembled from sentences extracted from pages and snippets, with links back to their sources. This makes the evidence inspectable, while limiting fluency and making answer quality depend on what the search sources return.

**No search API key, account, cloud AI service, or telemetry is required.** Live web search does require an internet connection and sends the query to public search services. Voice recognition and speech synthesis use local models. The first-release speech path targets English. Ultron runs as a local service in Docker with a Windows launcher and audio bridge; it is not a standalone executable.

> **Implementation and acceptance are different.** The CLI, Web GUI, service, launcher, and audio bridge are implemented. Some integration and real-device acceptance checks remain open. Real clap detection, spoken-English accuracy, and audible playback are **Unverified**. See [the delivery checklist](docs/audio-bridge-checklist.md) for recorded evidence and open checks.

## What Ultron does

Ultron has two search directions over a local corpus:

- **Search** sends a query to public search backends, ranks and filters results, fetches selected pages, extracts evidence, returns an answer with citations, and stores fetched page text in the corpus.
- **Recall** searches the corpus that Ultron has already collected. The current HTTP path used by the CLI and Web GUI uses SQLite FTS5/BM25 lexical search. The Rust code also contains an ONNX embedding and hybrid-retrieval implementation, but that does not mean the current HTTP Recall path uses it.

A **corpus** is the local, searchable collection of captured page text. Ultron splits pages into sentence-aligned chunks and records their title, URL, source, capture time, and query provenance. SQLite is the durable store; raw captures and evidence lineage support traceability. Notes and memos are represented in the data model, but the current Web GUI and service route list do not expose a general note-taking workflow.

## Workflow at a glance

```mermaid
flowchart TD
    person["User"] -->|typed question| clients["CLI or Web GUI"]
    mic["Microphone"] --> bridge["Windows Python audio bridge"]
    bridge -->|PCM over WebSocket| service["Rust service in Docker"]
    clients -->|authenticated HTTP| service
    service -->|audio session| asr["Local English ASR"]
    asr -->|recognized text| plan["Plan queries from the question"]
    clients -->|typed query via service| plan
    plan --> sources["Search backends"]
    sources --> rank["Rank, filter, and deduplicate results"]
    rank --> pages["Fetch selected pages and Wikipedia extracts"]
    pages --> evidence["Extract source-backed sentences"]
    evidence --> answer["Return answer, citations, and evidence"]
    pages --> corpus["Chunk and store page text and provenance"]
    corpus --> db[("Local SQLite corpus")]
    answer --> clients
    answer --> tts["Local English TTS"]
    tts -->|audio over WebSocket| bridge
    bridge --> speaker["Windows speakers"]

    clients -->|Recall query| recall["FTS5 / BM25 retrieval"]
    db --> recall
    recall --> hits["Corpus chunks with source and origin query"]
    hits --> clients
```

### Search workflow

1. The CLI or Web GUI sends a query to the authenticated Rust service. The voice path also reaches the same search operation after local speech recognition produces text.
2. The service validates the query and creates a cancellable job.
3. Rust builds a deterministic query plan from the question text and recognized intent. Intent detection and plan construction use explicit lexical rules, not a language model.
4. For the primary query, Ultron calls Bing HTML, DuckDuckGo Instant Answer API, DuckDuckGo HTML, and Mojeek HTML, and queries Wikipedia separately through its public API. Planned follow-up queries use a subset of the web connectors. These connector calls are not all guaranteed to succeed or return usable results.
5. Results are ranked, filtered for relevance, deduplicated, and capped. The engine attempts to fetch up to six high-ranked web result pages; Wikipedia may contribute up to three article extracts. These are caps, not guarantees: network errors, throttling, blocked pages, or relevance filtering can reduce the actual count.
6. Ultron extracts relevant sentences and associates them with source URLs. It reports some detectable differences between evidence, but does not decide which source is correct.
7. Fetched page text is captured, split into chunks, and written to SQLite with query provenance and evidence lineage. Duplicate content is handled idempotently. The current service ingestion path stores lexical content; embedding-aware ingestion code exists but is not wired into this HTTP Search path.
8. The service returns the answer and source data. The Web GUI renders it; the CLI prints formatted text or JSON. In voice mode, local TTS synthesizes the answer for the Windows bridge to play.

### Recall workflow

Recall takes a query and searches the already stored corpus. The current service handler calls FTS5/BM25 and returns matching chunks with metadata such as title, URL, source, and the query that originally surfaced the content. Recall does not run a new public web search or ingest new pages.

The repository also has a semantic embedding channel and a hybrid BM25-plus-cosine fusion implementation. These are capabilities in the Rust code, but the current `/api/recall` call path uses lexical retrieval. Treat hybrid Recall as not wired into the current CLI/Web workflow unless that call path changes.

## Search sources and network behavior

There are **five backend implementations** in the search code: Bing, Wikipedia, DuckDuckGo Instant Answer, DuckDuckGo HTML, and Mojeek. DuckDuckGo's two endpoints are separate backends but one provider, so this is four providers. Wikipedia uses its public API; the other search results are obtained from public HTML/API endpoints without a paid search key.

Ultron does not guarantee that all five return usable results for every query. A backend can throttle, block, time out, return no relevant result, or fail parsing. Search reports participating and failed engines where available and continues with results it can use. The actual number of cited pages varies by query and network conditions. No network search was performed to write this README, so no current per-query success count is claimed.

## Architecture

```mermaid
flowchart LR
    subgraph Windows["Windows host"]
        launcher["Python launcher"]
        audio["Python audio bridge"]
        browser["Browser: Web GUI"]
        cli["Python CLI"]
        mic["Microphone and speakers"]
        data["Mounted Ultron data directory"]
        mic <--> audio
        launcher --> audio
        launcher --> service
        browser --> service
        cli --> service
        data -. "mounted into container" .-> Docker
    end

    subgraph Docker["Docker runtime"]
        service["Rust HTTP and WebSocket service"]
        search["Search and evidence extraction"]
        recall["Corpus Recall: FTS5 / BM25"]
        sqlite[("SQLite database")]
        bundle["Packaged Web assets"]
        service --> search
        service --> recall
        search --> sqlite
        recall --> sqlite
        service --> bundle
    end

    audio <-->|"authenticated audio WebSocket"| service
    browser -->|"same-origin HTTP / WebSocket"| service
    Docker --> sqlite
    search <-->|"public network requests"| internet(("Public search services"))
```

**Python handles Windows integration.** The launcher manages startup and supervises the audio bridge. The bridge captures microphone samples, sends them to the service, and plays returned audio. Search decisions, retrieval, recognition, and speech synthesis are implemented in Rust. Hardware acceptance for real clap wake, spoken-English accuracy, and audible playback remains Unverified.

**Docker runs the Rust service and packages the Web client.** The host data directory is mounted into the container. Compose publishes the service on loopback (`127.0.0.1`) by default. Docker being installed or its daemon running does not imply the Ultron service container is running.

### Main code areas

| Area | Files | Role |
|---|---|---|
| HTTP/WebSocket service | `ultron/src/server.rs` | Authenticated API, jobs, browser sessions, event stream, audio session, and dispatch to search/recall |
| Search | `ultron/src/search.rs`, `ultron/src/wiki.rs` | Query planning, public search connectors, ranking, fetching, evidence extraction, and answer assembly |
| Corpus and retrieval | `ultron/src/ingest.rs`, `unit.rs`, `retrieval.rs` | Chunking, provenance, idempotent storage, FTS5 retrieval, and optional semantic/hybrid primitives |
| Persistence and read models | `ultron/src/db.rs`, `schema.rs`, `pipeline.rs`, `events.rs` | SQLite schema/migrations, lineage, pipeline, dashboard aggregates, and export |
| Voice | `ultron/src/voice.rs`, `audio.rs`, `tts.rs` | Voice state machine, clap/VAD/ASR handling, and local TTS |
| Windows integration | `scripts/ultron_launcher.py`, `ultron_bridge_main.py`, `ultron_audio_bridge.py` | Startup, supervision, microphone capture, browser wake flow, and playback |
| CLI | `scripts/ultron_cli.py`, `scripts/ultron_client.py` | Authenticated HTTP client and command-line interface |
| Web GUI | `web/src/` | Search, Recall, Dashboard, and Status single-page interface |

## Interfaces

### CLI

The root `rusty-ultron.cmd` dispatches launcher usage or CLI subcommands. The CLI is a thin client: it forwards requests to the Rust service and does not implement a separate search engine.

Current commands in `scripts/ultron_cli.py`:

| Command | Purpose |
|---|---|
| `status` | Report service, Docker, launcher/bridge, and UI status |
| `doctor` | Diagnose required runtime pieces and Python audio dependencies |
| `stop` | Stop the bridge and server service |
| `search "<query>"` | Search public sources and ingest fetched pages; `--offline` searches the corpus without web search or ingestion |
| `recall "<query>"` | Search the collected corpus |
| `pipeline` | Run corpus maintenance/lineage processing |
| `export` | Return a corpus export as JSON |

Commands accept `--json`; `--host` and `--port` select the service address. For example:

```powershell
python scripts/ultron_cli.py status
python scripts/ultron_cli.py doctor
python scripts/ultron_cli.py search "what is rust" --json
python scripts/ultron_cli.py search "rust ownership" --offline
python scripts/ultron_cli.py recall "rust ownership"
```

### Web GUI

The TypeScript/Vite single-page client has **Search**, **Recall**, **Dashboard**, and **Status** views. The runtime Docker image builds and packages the Web assets, which the Rust service serves. The browser can receive a short-lived, single-use sign-in handoff from the audio bridge; manual token bootstrap is also available.

The GUI includes request cancellation, a service stop action, progress events, and dashboard refresh. Its presence in the repository or a successful browser contract check does not by itself establish every live-network, populated-corpus, reconnect, or device acceptance case.

### Service API

The service exposes health/readiness probes, status, search, recall, cancellation, stop, configuration, pipeline, dashboard, export, browser session, event WebSocket, and audio WebSocket endpoints. See the route table and handlers in `ultron/src/server.rs` for the current contract. The service requires `ULTRON_TOKEN` with at least 32 characters and binds to loopback through the supplied Compose configuration.

## Voice and models

The voice path is intended to work as follows: double-clap wake on Windows → the bridge opens the Web GUI with a one-use session handoff → microphone PCM streams to the Rust service → local English streaming ASR transcribes the utterance → the shared search path runs → local Piper TTS generates audio → the bridge plays it through the Windows output device.

The ASR and TTS model files are downloaded separately and are not stored in Git. Use `scripts/fetch-models.ps1` or the Compose `models` profile. The release configuration targets one English ASR model and one English Piper voice (`en_US-amy-low`). Missing voice models can leave text search available while voice readiness is degraded.

**Hardware acceptance remains open.** Transport and inference execution have been observed, but known-phrase transcription accuracy, dependable real clap wake, and audible playback have not been accepted. These require the actual Windows audio devices and a person speaking/listening; they are not established by code inspection or automated service tests.

## Data, privacy, and limits

- The SQLite database, settings, token, and downloaded models live under `ULTRON_HOME` or the configured data directory. They are user data; verification should use temporary roots and fixtures.
- Raw microphone audio is streamed in memory and is not persisted by default. The bridge may write aggregate counters/timings, not raw recordings or recognized text.
- Search queries and page fetches go to public services when Search is used. Offline Recall does not need the public network.
- Answers are extractive, not generated. Search quality depends on public sources, parsers, relevance rules, and network availability.
- Intent detection uses fixed keyword rules. It can miss intent expressed in unfamiliar wording.
- Page fetching is bounded; PDF parsing is not implemented. Search engines may change HTML, throttle, or block requests.
- Current HTTP Recall uses lexical FTS5/BM25; semantic/hybrid retrieval is not established on that user-facing path.
- The code has note and memo data types, but there is no general note editor in the current Web GUI/API surface.
- This delivery is not a standalone executable: it uses a Windows Python launcher/bridge and a Rust service in Docker.

## Running Ultron

Requirements: Windows, Python 3.11 or newer, packages from `scripts/requirements.txt`, Docker Desktop, and audio input/output devices for voice. Internet is needed for model downloads and live Search, but not for Recall over an existing corpus.

Start the integrated launcher from PowerShell:

```powershell
.\rusty-ultron.cmd
```

The launcher checks Docker, ensures the runtime image exists, waits for `/api/ready`, then starts and supervises the audio bridge. To run the CLI directly against an already-running service:

```powershell
python scripts/ultron_cli.py --help
```

For model downloads:

```powershell
powershell -ExecutionPolicy Bypass -File scripts\fetch-models.ps1
```

For build and service details, see [the architecture notes](docs/architecture.md). For measured verification and still-open acceptance items, see [the delivery checklist](docs/audio-bridge-checklist.md). Benchmark figures in [the benchmark notes](docs/benchmarks.md) are recorded runs, not universal latency or answer-quality guarantees.

## License

Ultron is licensed under MIT; see [LICENSE](LICENSE). Downloaded model files have their own licenses.
