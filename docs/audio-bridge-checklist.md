# Python → Rust audio bridge checklist

This is a local feasibility spike, not a production voice service.
Python captures Windows microphone samples; Rust in Docker validates PCM,
resamples it to 16 kHz, and runs the existing local English ASR model.
No search, TTS playback, automatic wake, or background microphone service is added.

- [x] Python interpreter and audio dependencies run on Windows.
- [x] Windows input/output devices enumerate.
- [x] Python capture-only sender implemented: `scripts/audio_bridge.py`.
- [x] Rust one-request worker implemented: `ultron/examples/audio_worker.rs`.
- [x] Protocol limits: header ≤ 4 KiB, audio ≤ 60 seconds, finite mono float32 samples, socket timeouts.
- [x] ASR finalization feeds the last partial audio chunk instead of dropping it.
- [x] Compile worker in Docker and run protocol tests (3 passed).
- [x] Run existing Rust unit and corpus integration tests (110 + 10 passed).
- [x] Capture real Windows microphone audio and receive Rust ASR response (transport/inference passed; speech quality not validated).
- [ ] Verify known spoken English against expected transcription.
- [ ] User confirms speech is captured clearly.

## CLI + Web GUI continuation: P0 baseline

The one-request spike above is historical evidence, not acceptance of the continuous service. The current delivery remains in progress. No phase is complete merely because files or tests exist.

- [x] Headless all-target compile passed after service/core integration repairs.
- [x] Optional legacy desktop all-target compile passed (warnings remain).
- [x] Offline unit/corpus/protocol regression run passed: 176 + 10 + 3 tests before the additional baseline cases.
- [x] Runtime image built from its compiled artifact stage without pre-existing application artifacts in that stage; both binaries and shared libraries are present.
- [x] Updated verification gate and additional migration/streaming cases pass: 178 library tests, 10 corpus tests, 3 protocol tests; the model-backed test is separately executed, not silently counted as passed when ignored.
- [x] Runtime health/readiness probes verified over HTTP with isolated data: health `ok`, readiness `degraded` with ASR/TTS unavailable.
- [x] Model installation/repeated-download behavior verified in an isolated data root.
- [x] Full release/offline gate passed in an isolated temporary data root (release build, target check, L1, protocol, L2, offline self-test, benchmarks; 200 seconds total). Installed-model short-tail/repeated-silence-session test passed separately (22.89 seconds test execution); this is not speech-quality acceptance.
- [x] P0 accepted, committed and pushed.

### P0 evidence log (2026-12-06)

Measured in this session, not carried over from earlier reports.

| Row | What was checked | Observed result | Outcome |
|---|---|---|---|
| P0-1 | `git ls-files` filtered for `__pycache__`, `.tmp-p0-base05`, `.pyc` | empty; local copies still on disk (8 + 10 files) | Passed |
| P0-2 | `git check-ignore -v` on junk paths, `*.partial`, `.venv/x` | all matched by `.gitignore:34/39/43/44`; no pre-existing rule removed | Passed |
| P0-3 | `docker compose --profile models run --rm models` into an isolated temp root | exit 0, `models ready`, 8/8 files in the `asr/` + `tts/` layout | Passed |
| P0-4 | `git grep ULTRON_MODELS_DIR` repo-wide | no match | Passed |
| P0-5 | `scripts/fetch-models.ps1` against the installed models; plus a 1 KiB-truncated copy in a separate temp root | 8/8 `[skip]` when sizes match; the truncated file is re-downloaded to its true 4164 bytes | Passed |
| P0-6 | second compose run; SHA256 of all 8 compose files vs all 8 PowerShell files | all 8 identical; second run skipped 8/8 with mtime unchanged | Passed |
| P0-7 | `ultron-server` with a read-only model mount and a writable temp data root | logs: `voice models are ready`; `/api/health` → `{"status":"ok"}`; `/api/ready` → `{"status":"ready","voice":{"asr_ready":true,"tts_ready":true}}` | Passed |
| P0-8 | `Select-String` on README for the removed claims | only two hits remain, both explicit negations/history: line 20 "There is no standalone executable", line 288 "The previous build shipped…" | Passed |
| P0-11 | `docker compose build --no-cache server` (empty build cache), then self-test and probes on that image | rebuilt in 169 s, exit 0, new image `611f7f29b9f4`; self-test 41/41 with models mounted; `/api/health` → ok; `/api/ready` → `asr_ready:true`, `tts_ready:true`; server log `voice models are ready` | Passed |
| P0-12 | `git push origin master` after four scoped commits | `b37f643..f2c0f35`, working tree clean, `## master...origin/master` | Passed |

- The self-test fails 6 checks when no model is mounted, and passes 41/41 when the models
  are mounted read-only. This is correct behaviour, not a broken image: the self-test
  reports missing models. Do not run the image's default `CMD` and call it a failure.

Notes recorded during P0:

- `/api/ready` answers without a bearer token. This is deliberate and unit-tested
  (`only_the_probes_are_public`); health and readiness must answer when the token is
  wrong, which is when a supervisor needs them. The port stays loopback-only.
- Three orphan `ultron-server:local` containers from the previous P0 session were still
  running after 25 hours against deleted temp paths, holding ~217 MB RAM. Stopped and
  removed. Any probe container must now use `--rm` and a temp root deleted in the same run.
- The image's default `CMD` is `--self-test`, so a bare `docker run ultron-server:local`
  runs the self-test and exits. Services must override the entrypoint.
- Known defect for P2-9 (not P0), measured 2026-12-06 and **fixed** in the CLI:
  `scripts/ultron_cli.py` advertised nine commands, four of which posted to routes the
  service never served (`pipeline` → `/api/pipeline`, `run` → `/api/run`,
  `export` → `POST /api/export`, `say` → `/api/speak`). The CLI now calls
  `POST /api/pipeline/run`, `GET /api/pipeline/export` and no longer advertises `run`
  or `say`; `scripts/test_cli_contract.py` fails if a route drifts again.
- `web/` was once only `api/normalize.ts` and `api/types.ts`. It now has a full
  Vite/React client (`src/main.ts`, views) built in the Docker Web stage; this host
  still has no node/npm, so the host must never be used for the frontend build.


Latest repeat of the full offline gate passed in 142 seconds. Local synthetic benchmark (608 units): ingestion 1.975 ms, lexical recall 7.638 ms; hybrid unavailable without the embedding model. These are single-run baseline measurements, not release p95 or quality acceptance. Python 3.12.10 dependency dry-run resolved all pinned runtime packages. Rust formatting check reports pre-existing formatting drift across the crate; this is not reported as passed.

Tests use isolated databases/data roots. No user database is cleared or reseeded. Real clap, transcription quality, and audibility remain unverified and require user participation in later phases. The Web GUI and `rusty-ultron` daily startup have not been accepted.

## Execution boundaries

The assistant installs/runs Python dependencies, implements the sender and worker,
builds/tests in Docker, and records the observed results. The user supplies a
known spoken phrase for an accuracy check. Empty recognition of near-silent audio
is not a passing speech-quality result.

## P1 service verification (2026-12-09)

P1 is **11 of 12 rows Passed**. P1-1 is the only open row: the Rust types are
frozen, but the Web client still carries its own hand-written duplicate types
and the Python CLI still calls four routes that do not exist, so neither
consumer actually uses the frozen contract. Nothing here implies speech, clap
or playback acceptance.

Service behaviour established in this phase:

- readiness reports `asr_error` / `tts_error` and says the models have not been
  checked yet before the load attempt runs, instead of a bare `degraded`;
- every HTTP error, including extractor failures on malformed JSON, carries an
  `x-request-id` header and the same `error.code` / `error.message` /
  `error.request_id` envelope;
- `/api/search` returns `request_id` and `offline`, so a client finally has a
  handle for `/api/cancel`; a caller-supplied id is validated, echoed, and a
  duplicate while the job is running is a `409` rather than a silent takeover;
- offline search answers in the same envelope as online search and writes
  nothing;
- voice search runs through the same bounded job path and the same
  `search_inner` as HTTP, so cancellation and storage behave identically;
- owned network futures are dropped on cancellation instead of finishing in
  the background; ingestion is transactional and rolls back if cancellation
  arrives before commit; a storage failure is an error, not a warning-then-success;
- `/api/stop` cancels active jobs, and the listener and both WebSocket loops
  close through graceful shutdown; data survives a reopen;
- typed `Progress` events (`query_progress`) with a closed stage set now exist
  and are emitted by the service rather than only declared in the Web client.

Measured verification:

| Check | Command | Observed |
|---|---|---|
| P1 HTTP suite | `cargo test --no-default-features --test p1_service_http` | 15 passed, 0 failed |
| Flakiness | same target, 10 consecutive runs | 15/15 each run, no flake |
| Library | `cargo test --no-default-features --lib` | 181 passed |
| Corpus | `cargo test --no-default-features --test l2_corpus_pipeline` | 10 passed |
| Full gate | `scripts/verify.sh` | GATE PASSED, all 8 steps, 42 s |

Two defects were found by the new tests and fixed rather than waived: the
offline search envelope did not match the documented response, and the compose
file was not mounted into the build container, so the port-policy assertion
could not read the real declaration.

Still Unverified for this phase: P1-1 alone. Web has no `ng update`-free path to
the Rust types yet, and `ultron_cli.py` still posts to `/api/pipeline`,
`/api/run`, `/api/export` and `/api/speak`, none of which exist. Cancellation
and shutdown are verified against a stalled in-process future and a real
listener, not against a throttled network fixture.

## Service and packaged Web follow-up (2026-12-10)

This section supersedes the older CLI/Web implementation gaps above; it does
not close P1-1 or the full P5 gate.

- The CLI now calls `POST /api/pipeline/run` and `GET /api/pipeline/export`;
  unsupported `run` and `say` commands are no longer advertised.
- The Web interface now includes Search, Recall, Dashboard and Status. Its
  TypeScript/Vite bundle is built inside Docker and packaged with the Rust
  service. No Node installation on Windows is required.
- `/api/session` bypasses bearer middleware so a browser can bootstrap, but
  the handler still validates the JSON-body token and origin. The stale unit
  assertion that required this route to be private has been corrected.
- `docker compose run --rm build bash -c 'bash scripts/verify.sh'` passed all
  nine steps, exit 0, 111 seconds: release build, headless target check,
  library, audio protocol, corpus, HTTP, CLI contract, self-test and benchmarks.
  The gate suppresses successful test details, so no per-suite test counts
  are inferred from this run. All mutable test data used a temporary root.
- An initial invocation with `bash -lc` failed six Rust steps because the
  Debian login shell removed Cargo from PATH. The toolchain was present;
  rerunning with the documented non-login shell fixed the invocation.
- `docker build --target runtime -t ultron-server:local .` completed, exit 0,
  in 181 seconds. The browser check against that freshly built image passed
  13/13 assertions, exit 0: bundle serving, same-origin assets, usable session
  cookie, four tabs, status/model availability, dashboard, empty recall and
  cookie recovery after refresh. The probe used a RAM-backed `/data`, a new
  ephemeral token, and loopback port 14760; no user database/models mounted.
  These assertions do not establish populated result parity or live search.

Still open: populated CLI/Web result parity, a shared contract without manual
type drift, live search/cancellation under network contention, playback
control, the complete P5 error/reconnect matrix, and P2 launcher acceptance.
Recall over HTTP currently uses lexical retrieval; full hybrid acceptance is
not established. Real clap, English ASR quality and audibility remain
Unverified. No SAC settings or user data were changed.

## Search response contract follow-up (2026-12-11)

- Found and fixed two populated-response defects: the HTTP projection dropped
  `comparisons`, and Rust serialized relation names as PascalCase while the Web
  adapter expects snake_case. The shared HTTP/voice projection now preserves
  comparisons. Deserialization still accepts legacy PascalCase names.
- Added `search_response_contract` to the existing P1 verification step. Its
  regressions cover a nonempty comparison payload and all five relation names,
  including legacy reads. This is a projection/serialization test, not browser
  or live-network acceptance.
- `docker compose run --rm build bash -c 'bash scripts/verify.sh'` passed all
  nine steps, exit 0, 63 seconds, using temporary mutable data. The first focused
  test exposed the relation-name defect; it was fixed before the full gate.
- P1-1 remains open: generated/shared types and populated CLI/Web acceptance
  have not been established. P2 and device acceptance remain open as above.

## P2 launcher work (2026-12-11)

Implemented and locally exercised, not yet accepted on hardware:

- Added `rusty-ultron.cmd` at the repository root. With no arguments (or only
  launcher options) it runs `scripts/ultron_launcher.py`; with a known CLI
  sub-command it runs `scripts/ultron_cli.py`. It uses `py -3`/`python`, so no
  unsigned compiled shim is introduced under SAC.
- Added the missing bridge process entry point `scripts/ultron_bridge_main.py`.
  `ultron_bridge_control.py` had always named this file, but it did not exist, so
  `start_bridge` could only fail after spawning a process. The new entry point
  takes the bridge lock, wires the wake event to the browser opener and writes
  only counters to the metrics file.
- The launcher now waits for `GET /api/ready` to answer instead of trusting
  `docker compose ps`. Observed against the real packaged service: readiness
  returned `voice.ready: true` with ASR and TTS ready.
- A port owned by an unrelated process is diagnosed and reported; the launcher
  never kills it. An existing Ultron service, or a live launcher lock, is reused
  without starting a second capture stream. A stale lock is an explicit error.
- Bridge imports (`sounddevice`, `websockets`) are checked with the same
  interpreter before spawning, naming the exact `pip install -r` command.
- Fixed `image_name()`: `compose config --images` lists the builder first and the
  runtime image last, but the old code returned the first line and could report
  the build image as the runtime one.
- `scripts/test_launcher.py` covers entry-point routing, bridge command wiring,
  wake → browser, tab reuse, port conflict, reuse-vs-stale lock, the
  up → container → ready → bridge ordering, the readiness timeout, dependency
  detection and the image-name fix. It is step 8 of `scripts/verify.sh`.

Evidence: full offline gate passed all ten steps. A real local `rusty-ultron`
run reached the bridge step and stopped there with the named missing imports on
this host (the system Python has neither package; only the throw-away
`data/audio-probe` venv has `sounddevice`). The server container was started for
the probe and then stopped; no user database was modified.

Still **Unverified**: daily startup with Docker Desktop initially closed, actual
microphone capture, double-clap wake, ten voice cycles, and audibility. These
require the user and hardware and remain P2/P3/P7 gates.

## Populated consumer behavior follow-up (2026-12-11)

- Added CLI behavioral tests executing search/recall commands with populated
  mocked service responses; JSON output preserves evidence, comparisons and
  corpus metadata. These do not exercise HTTP transport or a live server.
- Added `npm run test:contract` to test the real compiled Web normalizer with
  populated flat/nested answers, source comparisons and recall hits. The first
  run failed on nested answers; the adapter now preserves their content and
  supporting fields, including answers wrapped in `data`.
- Docker's Web stage now runs the contract check before bundling. Both the
  standalone Web check/build and `docker build --target web` passed. This is
  not a fresh full runtime-image or browser acceptance run.
- Full offline gate passed all nine steps, exit 0, 54 seconds. Follow-up focused
  execution passed 18 HTTP tests and 9 Python CLI tests, including populated
  recall through the real router and isolated SQLite database. No user data
  was modified. Existing compiler warnings remain.
- P1-1 remains open: no generated shared wire types or populated end-to-end
  CLI/browser parity evidence yet. Network, playback and device checks remain
  Unverified; these consumer tests must not be counted as release acceptance.

## P1 consumer integration follow-up (2026-12-13)

Work in progress; this section does not yet close P1-1.

- Baseline `docker compose run --rm build bash -c 'bash scripts/verify.sh'`
  passed all ten steps, exit 0, 92 seconds, using temporary mutable data.
- Corrected a false-positive storage assertion: the offline-search test queried
  nonexistent `units` and converted SQL errors to zero. It now queries `unit`,
  fails on SQL errors, and checks that offline search does not append query
  history. Populated offline search and recall must return identical hits.
- The strengthened HTTP suite passed 18/18 tests, then ten consecutive runs of
  18/18 with no failures.
- Added CLI `search --offline` so the actual search route can be exercised
  without external network access. CLI JSON errors now retain the service's
  stable error code and request id; fourteen CLI tests and eighteen launcher
  tests passed locally.
- Fixed wrapped recall normalization: `data`/`result` envelopes now preserve hits
  and offline state, as already required for wrapped search answers.
  `docker build --target web -t ultron-web:p1-contract .` passed its populated
  normalization checks and TypeScript/Vite build.

- The populated acceptance implementation reports 49/49 assertions passing
  against a dedicated runtime image, real HTTP, Python CLI and headless Edge.
  This result has not yet been independently rerun by the integrating session
  and does not cover the final combined changes. Offline search returns recall
  hits; online answer/citation/evidence/comparison rendering was not exercised.
- Integration review corrected two harness defects: Docker command output now
  redacts the ephemeral token, and each run uses a unique container name without
  removing an existing fixed-name container before startup. A mocked invocation
  confirmed command-output redaction; final packaged acceptance remains pending.

- Canonical wire artifacts are now present and imported by the Web/Python
  request consumers. The contract implementation reports scoped Docker passes:
  12 serialization/drift tests, 183 library tests, 18 HTTP tests, 10 L2 tests,
  14 CLI tests, and generator `--check`. These are reported component results,
  not a final combined acceptance gate. Independent local integration reruns
  passed 14 CLI tests and 18 launcher tests, with no scoped whitespace errors.
- Generator review tightened read-only handling: `--write` may accept an
  unchanged read-only artifact, but returns failure if that artifact is stale.
  This follow-up Rust change still requires Docker verification.

Final integration evidence (2026-12-13): Docker engine recovered and answered
`docker version`. The full combined `scripts/verify.sh` gate passed 11/11 steps
in 111 seconds, including serialization/drift, launcher, self-test and benchmarks.
The final runtime image built successfully in 170 seconds, including Web contract
tests and TypeScript/Vite production build. Independently seeded temporary data
through production ingestion and reran `check_consumer_parity.py` against this
image: 49 passed, 0 failed, 0 errors in 6 seconds with real HTTP, CLI and Edge.
The isolated container was removed. Voice models were absent in this fixture;
real voice acceptance and online answer rendering remain Unverified. Earlier
Docker failures were resolved before the final integration run. Real audio,
public-engine network contention and later phase gates remain Unverified.

## Automatic browser session follow-up (2026-12-13)

In progress, not accepted: replace manual token entry during wake-driven browser
opening with a short-lived, single-use sign-in code. The long-lived local service
token stays in the bridge; the browser removes the code from the URL fragment
before redeeming it for the existing HttpOnly cookie. The bridge requests a fresh
code only when it actually opens a tab, off the audio event loop. Local launcher
checks passed 20 tests and CLI compatibility passed 14 tests. The initial Web
contract/build check passed.

Final packaged service/browser acceptance passed on 2026-12-14: the runtime
image was rebuilt with the same-document handoff reload and
`check_consumer_parity.py` reported 50 passed, 0 failed, 0 errors against
real HTTP, Python CLI and headless Edge. The one-use link cleared its URL
fragment, the refreshed tab kept its session cookie, and the populated
offline search/corpus parity held. Online answer rendering, voice paths and
device acceptance were not exercised.

### Crash recovery follow-up (2026-12-14)

- The launcher no longer treats abandoned launcher-lock metadata as a fatal
  manual-cleanup error. After a hard launcher exit the OS lock is released,
  but the file can still name the dead pid. A relaunch now verifies that the
  recorded owner is dead and that the metadata role is this launcher, then
  replaces the file through an exclusive `.recovery` swap. An unknown owner,
  a different role, a live owner, or a competing recovery file leaves the
  lock untouched and reports the conflict. This closes the automatic-recovery
  half of P2-11; the full crash scenario still needs a real-service run.
- `scripts/test_launcher.py` now covers the abandoned-owner recovery, the
  unknown-owner refusal, the on-disk exclusive swap and the failed-swap
  guard. 23 launcher tests pass locally.

## Dashboard filtering and export follow-up (2026-12-14)

The P6 read model now applies the same filters to unit totals, evidence
counts, kind/source breakdowns and evidence exports. `/api/dashboard` and
`/api/pipeline/export` accept `kind`, `source`, `query_id` and `since`;
exports add `format=csv|json`. CSV uses RFC 4180 quoting, and the dashboard
reports query latency as `p50_ms`/`p95_ms` with a distinct `no_data` status
instead of fabricating zero from an empty corpus. The generated Web/Python
wire types now include `DashboardQuery`.

### Independent review of that change (2026-12-15)

The change could not be trusted as delivered: the committed gate was not the
state of the tree. Three defects were found and fixed before it was recorded
as evidence.

| # | Defect | Observed | Fix |
|---|---|---|---|
| 1 | The tree did not compile | `error: character literal may only contain one codepoint` at `pipeline.rs:1424`, because `csv_field` tested `'\r\n'` | the test is `'\n'` or `'\r'` again, and rows still end in CRLF |
| 2 | Every line in `pipeline.rs` changed | 1565 LF-only lines against 1399 CRLF lines in `HEAD`, so the diff claimed 1565/1399 instead of ~200 | the file was renormalised back to CRLF; `-w` diff is 185/17 |
| 3 | The CSV filter test could not fail | it read an export with *no* rows and asserted a URL was absent, so it passed on an empty file | the test now seeds two captures through `ingest_with_raw` and asserts the unfiltered export contains both pages, the filtered CSV and the filtered JSON contain only the matching one |
| 4 | The source breakdown dropped the empty-source exclusion when a source filter was set | `by_source` would have listed `''` for a `source` filter that matched an unlabelled unit | the `u.source <> ''` guard is applied whenever the caller did not filter by source |
| 5 | A P1 doc comment had drifted onto the new P6 test | the token-length test lost its own description | the comment was moved back to `the_token_length_rule_refuses_short_tokens` |
| 6 | The WHERE-clause builder was duplicated | the dashboard and the export each built the placeholders by hand | one `filter_clause` / `where_from` pair is now shared; `ensure_tables` joins migrations with `"\n"` again |

Verified in Docker this session (`docker compose run --rm build`, temporary
data root, no user database or model mutation):

| Check | Observed | Outcome |
|---|---|---|
| Full offline gate | `GATE PASSED`, 11/11 steps, 57 s | Passed |
| L1 library | 183 passed, 0 failed | Passed |
| P1 service HTTP | 24 passed, 0 failed | Passed |
| Search response contract | 12 passed, 0 failed | Passed |
| L2 corpus behaviour | 10 passed, 0 failed | Passed |
| Audio protocol | 3 passed, 0 failed, 1 ignored (model-backed) | Passed |
| Generated wire drift | `--check` clean | Passed |
| CLI contract / launcher | 14 CLI tests `OK`; 23 launcher tests `OK` | Passed |

Still **Unverified** (and not claimed here): the Web UI has no filter
controls yet, so nobody has filtered the dashboard in a browser; the CLI
`export` command still requests JSON with no filter flags; populated
cross-consumer filtering, a live engine under contention, and every hardware
gate (real clap, speech accuracy, audibility) remain open.

## Byte-level lineage follow-up (2026-12-15)

The P6 lineage model existed but nothing wrote to it in production. The read
path was `search -> ingest_answer -> ingest_search -> ingest_pages_with_embeddings`,
and none of those steps called `capture_raw` or `record_evidence`. In real use
`raw_capture` and `evidence_lineage` stayed at 0 rows, so quality was 0.0 %,
coverage was 0.0 %, and every evidence export was an empty header row. The
dashboard was truthful about a corpus that had never been traced.

The fix is at the one place where fetched bytes become corpus text:
`ingest_pages_with_embeddings` now captures each page once through
`pipeline::capture_raw` and routes the chunk loop through `ingest_text_traced`,
which writes a `CleanedEvidence` row per chunk carrying `raw_id`, `query_id`
and the engine that returned it. Typed notes and memos stay untraced on
purpose: a lineage row that points at no capture would be a fabricated audit
trail. `evidence_hash` is now `sha256(raw_id, text)` so identical boilerplate on
two different pages stays distinguishable.

| # | Defect | Observed | Fix |
|---|---|---|---|
| 1 | Search ingestion wrote no lineage | `raw_capture`, `evidence_lineage` at 0 rows after a real search; coverage 0.0 % | capture and evidence recording wired into `ingest_pages_with_embeddings` |
| 2 | Two pages sharing boilerplate collided | the chunk-only hash gave both pages the same `evidence_hash` | the hash includes `raw_id` |
| 3 | Duplicate ingestion could duplicate lineage | unverified before this change | `record_evidence` is keyed on `evidence_hash`; the L2 test asserts the second pass adds no rows |

Verified in Docker this session (`docker compose run --rm build`, temporary data
root, no user database or model mutation):

| Check | Observed | Outcome |
|---|---|---|
| Full offline gate | `GATE PASSED`, 11/11 steps, 84 s | Passed |
| L2 corpus behaviour | 13 passed, 0 failed | Passed |
| L1 library | passed | Passed |
| P1 service HTTP / search contract | 24 / 12 passed | Passed |
| Generated wire drift, CLI, launcher, self-test, benchmarks | clean | Passed |

The three new L2 tests assert the contract rather than a count: a fetched page
becomes traced evidence whose lineage rows name both the capture and the query;
a typed note stays untraced instead of inventing a capture; re-ingesting the
same answer adds no second lineage row.

A live run into a throwaway data root (`docker run -v <tmp>:/data
ultron-server:local --search "kubernetes pod eviction"`, real network, no
user database touched) produced one `raw_capture` and 33 `evidence_lineage`
rows for 33 units, with 0 untraced units, 0 rows pointing at a missing
capture and 0 rows missing a query. Repeating the identical search left the
row counts unchanged and reported 33 duplicates, so the idempotency holds
outside the test harness. The pre-existing 879-unit corpus in the mounted
`./data` still reads coverage 0.0 % because those units were written before
this fix and nothing backfills them; that is a real gap, not a passing state.
Still **Unverified**: no browser session has opened the dashboard against a
corpus built by a live engine run, so the quality percentage on screen has not
been seen by a human; the Web UI and the CLI `export` still lack filter
controls; real clap, speech accuracy, audibility and populated contention runs
remain open.

## Local test procedure

Run from the repository root with Docker Desktop running. The Python virtual
environment is under `data/audio-probe/venv` (excluded from Git).

1. Build and test the worker:
   `docker compose run --rm build bash -c 'bash scripts/build.sh --release && cargo test --release --locked --example audio_worker && cargo build --release --locked --example audio_worker'`
2. Start the one-request worker (the host port is loopback-only):
   `docker compose run --rm -p 127.0.0.1:4758:4758 build ./target/release/examples/audio_worker 0.0.0.0:4758`
3. Wait for `READY`, then run from another PowerShell terminal:
   `& .\data\audio-probe\venv\Scripts\python.exe .\scripts\audio_bridge.py --seconds 6 --report .\data\audio-probe\bridge-report.json`
4. Speak English during the recording window. Python prints the Rust JSON response.
   `--list-devices` lists inputs; `--device <index>` selects an input.

The worker exits after one request. Recording stops after the requested duration.
Audio stays in memory; the optional report saves transcription and measurements,
not raw audio. This test port has no authentication and must remain loopback-only.

## Results

Observed on 2026-12-04: six seconds captured at 44,100 Hz (264,600 input
samples), received by Rust and resampled to 16,000 Hz (96,000 samples).
ASR processing: 510 ms; Python send-to-response interval: about 520 ms,
excluding capture and model startup. RMS: 0.0000147649; low_signal=true;
transcript empty. This confirms transport and inference execution, not speech
recognition accuracy. No known phrase was supplied for comparison.

All 3 protocol tests, 110 existing unit tests and 10 corpus integration tests
passed. Existing compiler warnings remain. Compose also reports pre-existing
unset `base`/`tts` interpolation warnings in the unused models service; this
run used already installed models and did not execute that service.

The one-shot worker and capture process exited after the test. No listener or
continuous microphone capture is intentionally left running. No SAC settings
were changed. Changes have not been committed or pushed.
