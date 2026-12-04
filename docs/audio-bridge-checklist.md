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

## Execution boundaries

The assistant installs/runs Python dependencies, implements the sender and worker,
builds/tests in Docker, and records the observed results. The user supplies a
known spoken phrase for an accuracy check. Empty recognition of near-silent audio
is not a passing speech-quality result.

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
