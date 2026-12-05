#!/usr/bin/env bash
# Build the crate so that `piper-phonemize` can find the espeak-ng data.
#
# # Why this is not just `cargo build`
#
# `piper-phonemize` 1.6.1 bakes the espeak-ng data into the binary:
#
#     const ESPEAK_NG_DATA_BZ2: &[u8] = include_bytes!(env!("ESPEAK_NG_DATA_PATH"));
#
# `env!()` is resolved when the crate is compiled. The crate's own build
# script does export the variable — but only if the archive already exists,
# and the archive is downloaded by `piper-phonemize-sys`, which cargo is
# free to compile *after* the parent crate. On a cold build the parent then
# fails with:
#
#     error: environment variable `ESPEAK_NG_DATA_PATH` not defined at compile time
#
# # The fix
#
# Build once. The build fails at `piper-phonemize`, but in doing so it has
# already built `piper-phonemize-sys`, which downloaded the archive into its
# `OUT_DIR`. Locate that archive, export `ESPEAK_NG_DATA_PATH` at it, and
# build again — the second pass reuses every artefact from the first, so it
# only has to compile `piper-phonemize` and the crates above it.
#
# The retry only happens when the first pass actually failed on this
# specific error, so a genuine compile error is still reported as such.
#
# Usage:
#
#     scripts/build.sh              # release build
#     scripts/build.sh --debug      # debug build
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# The container mounts the crate's `src/` directly into /build/src, so the
# project root is not always $ROOT/ultron. `ULTRON_PROJECT_DIR` overrides it.
PROJECT="${ULTRON_PROJECT_DIR:-$ROOT/ultron}"
cd "$PROJECT"

PROFILE="release"
case "${1:-}" in
    --debug)   PROFILE="debug" ;;
    --release) PROFILE="release" ;;
    "")        PROFILE="release" ;;
    *)         echo "unknown option: $1" >&2; exit 2 ;;
esac
if [ "$#" -gt 0 ]; then shift; fi

export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PROJECT/target}"

LOG="$(mktemp)"
trap 'rm -f "$LOG"' EXIT

echo "── pass 1: build (may fail at piper-phonemize) ──"
if cargo build --locked --profile "$PROFILE" "$@" 2>&1 | tee "$LOG"; then
    echo "── build succeeded on the first pass ──"
    exit 0
fi

if ! grep -q 'ESPEAK_NG_DATA_PATH' "$LOG"; then
    echo
    echo "── the build failed for a different reason; see the log above ──" >&2
    exit 1
fi

echo
echo "── pass 2: retry with ESPEAK_NG_DATA_PATH ──"

# The archive is written by `piper-phonemize-sys` into its own OUT_DIR.
ARCHIVE="$(bash "$ROOT/scripts/espeak-env.sh")"
echo "   espeak-ng data: $ARCHIVE"

export ESPEAK_NG_DATA_PATH="$ARCHIVE"
cargo build --locked --profile "$PROFILE" "$@"

echo
echo "── built: $CARGO_TARGET_DIR/$PROFILE/ultron ──"
