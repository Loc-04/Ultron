#!/usr/bin/env bash
# Fast development loop: check / test the crate inside the Linux container.
#
# The Windows host runs Smart App Control in enforcement mode, which blocks
# every freshly compiled proc-macro DLL, so `cargo check` fails there with
# `error[E0463]: can't find crate for 'windows'`. Linux has no such policy,
# so all verification runs here. The source tree is bind-mounted, so the
# container sees the working tree directly and the cargo caches survive
# between runs.
#
#   scripts/dev.sh check          cargo check --all-targets
#   scripts/dev.sh test           cargo test
#   scripts/dev.sh test -- --nocapture
#   scripts/dev.sh build          cargo build --release
#   scripts/dev.sh run -- --stats run the built binary
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PROJECT="$ROOT/ultron"

cmd="${1:-check}"
shift || true

case "$cmd" in
  check)  args=(check --all-targets --locked) ;;
  test)   args=(test --locked) ;;
  build)  args=(build --release --locked) ;;
  run)    args=() ;;
  *)      echo "unknown command: $cmd" >&2; exit 2 ;;
esac

if [ "$cmd" = "run" ]; then
  # `run` forwards everything after `run` to the binary.
  docker compose run --rm --no-deps \
    -v "$PROJECT/src:/build/src" \
    -v "$PROJECT/tests:/build/tests" \
    -v "$PROJECT/examples:/build/examples" \
    -v "$ROOT/data:/data" \
    -e ULTRON_HOME=/data \
    build \
    bash -lc "cargo build --release --locked && ./target/release/ultron $*"
else
  docker compose run --rm --no-deps \
    -v "$PROJECT/src:/build/src" \
    -v "$PROJECT/tests:/build/tests" \
    -v "$PROJECT/examples:/build/examples" \
    build \
    bash -lc "cargo check --all-targets --locked && \
               cargo test --locked && \
               ./target/release/ultron --self-test"
fi
