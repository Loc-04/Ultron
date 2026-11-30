#!/usr/bin/env bash
# Locate the espeak-ng data archive inside the cargo target directory.
#
# `piper-phonemize` 1.6.1 bakes the archive into the binary:
#
#     const ESPEAK_NG_DATA_BZ2: &[u8] = include_bytes!(env!("ESPEAK_NG_DATA_PATH"));
#
# Its own build script exports the variable, but only if the archive
# **already exists** — the archive is downloaded by `piper-phonemize-sys`,
# and cargo may compile the parent crate before the sys crate has finished.
# On a cold build the parent therefore fails with:
#
#     error: environment variable `ESPEAK_NG_DATA_PATH` not defined at compile time
#
# The archive is written by the sys crate into its own `OUT_DIR`, i.e.
# `target/<profile>/build/piper-phonemize-sys-*/out/`.
set -euo pipefail

TARGET_DIR="${CARGO_TARGET_DIR:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/ultron/target}"

path="$(find "$TARGET_DIR" -name 'espeak-ng-data.tar.bz2' -type f 2>/dev/null | head -1 || true)"
if [ -z "$path" ]; then
    echo "espeak-ng-data.tar.bz2 not found under $TARGET_DIR" >&2
    exit 1
fi

echo "$path"
