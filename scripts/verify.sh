#!/usr/bin/env bash
# The verification gate.
#
# # What this is for
#
# One command that answers the question "is this build good?". Everything
# that can be checked automatically is checked here, in the order that
# fails fastest:
#
#   1. the crate compiles            (a broken build is not worth testing)
#   2. the unit tests pass            (L1 — each function does its job)
#   3. the behaviour tests pass       (L2 — the round trip works)
#   4. the self-test passes           (the binary runs on a real database)
#   5. the benchmarks run             (the numbers are still measurable)
#
# The gate is deliberately split in two:
#
#   * **offline** — everything above except the network. It always runs,
#     everywhere, and its result is the one that matters for a commit.
#   * **online**  — the corpus seeding and the live recall check. It needs
#     the internet, and the search engines throttle, so its result is
#     *reported* rather than *asserted*.
#
# Usage:
#
#     scripts/verify.sh              # the offline gate
#     scripts/verify.sh --online     # the offline gate plus the network
#     scripts/verify.sh --quick      # skip the release build and the self-test
#
# Exit code 0 means the gate passed.
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# The container mounts the crate's `src/` directly into /build/src, so the
# project root is not always $ROOT/ultron. `ULTRON_PROJECT_DIR` overrides it.
PROJECT="${ULTRON_PROJECT_DIR:-$ROOT/ultron}"
MODEL_HOME="${ULTRON_HOME:-$ROOT/data}"
# Verification never writes corpus/settings into the user's data directory.
DATA="$(mktemp -d)"
trap 'rm -rf "$DATA"' EXIT
if [ -d "$MODEL_HOME/models" ]; then
  ln -s "$MODEL_HOME/models" "$DATA/models"
fi
export ULTRON_HOME="$DATA"

ONLINE=0
QUICK=0
for arg in "$@"; do
  case "$arg" in
    --online) ONLINE=1 ;;
    --quick)  QUICK=1 ;;
    -h|--help) sed -n '2,30p' "$0"; exit 0 ;;
    *) echo "unknown option: $arg" >&2; exit 2 ;;
  esac
done

cd "$PROJECT"

FAILURES=0
STEP=0

# Run a step and report it. The step's output is shown only when it fails,
# so the gate stays readable.
step() {
  local name="$1"; shift
  STEP=$((STEP + 1))
  printf '\n[%d] %s\n' "$STEP" "$name"
  local log
  log="$(mktemp)"
  if "$@" >"$log" 2>&1; then
    echo "    PASS"
  else
    echo "    FAIL"
    sed 's/^/    | /' "$log" | tail -40
    FAILURES=$((FAILURES + 1))
  fi
  rm -f "$log"
}

echo "==========================================================="
echo " ULTRON — verification gate"
echo " project : $PROJECT"
echo " data    : $DATA"
echo "==========================================================="

# --- 1. The build -------------------------------------------------------
if [ "$QUICK" -eq 1 ]; then
  echo "SKIPPED: release build (--quick); not full release acceptance"
else
  step "release build" bash "$ROOT/scripts/build.sh" --release --no-default-features
fi

# --- 2. The unit tests --------------------------------------------------
step "headless target check" cargo check --locked --no-default-features --all-targets
step "L1 unit tests" cargo test --locked --no-default-features --lib
step "audio protocol tests" cargo test --locked --no-default-features --example audio_worker

# --- 3. The behaviour tests ---------------------------------------------
step "L2 behaviour tests" cargo test --locked --no-default-features --test l2_corpus_pipeline
step "P1 service HTTP tests" cargo test --locked --no-default-features --test p1_service_http --test search_response_contract
step "generated wire contract drift" cargo run --locked --no-default-features --example api_contract -- --check
step "CLI and API contract" python3 scripts/test_cli_contract.py
step "launcher and entry point" python3 scripts/test_launcher.py

# --- 4. The self-test ---------------------------------------------------
# The self-test opens a real database, runs the real machinery and reports
# what it observed. It is the closest thing to "the application starts".
if [ "$QUICK" -eq 1 ]; then
  echo "SKIPPED: self-test (--quick)"
else
  step "self-test" ./target/release/ultron --data-dir "$DATA" --self-test
fi

# --- 5. The benchmarks --------------------------------------------------
if [ "$QUICK" -eq 1 ]; then
  echo "SKIPPED: benchmarks (--quick)"
else
  step "benchmarks" ./target/release/ultron --data-dir "$DATA" --bench
fi

# --- 6. The online part -------------------------------------------------
if [ "$ONLINE" -eq 1 ]; then
  # The network is reported, never asserted: the engines throttle, the
  # pages change, and a gate that fails because Bing rate-limited the
  # runner is a gate people start ignoring.
  echo ""
  echo "--- online (reported, not asserted) ---"
  ./target/release/ultron --data-dir "$DATA" --seed-corpus "$PROJECT/examples/seed_queries.json" \
    2>&1 | tail -12
  echo ""
  bash "$ROOT/scripts/check_recall.sh" 2>&1 | grep -E '^---|^\[|nothing found' | head -40
else
  echo ""
  echo "(run with --online to also seed the corpus and check the recall)"
fi

echo ""
echo "==========================================================="
if [ "$FAILURES" -eq 0 ]; then
  echo " GATE PASSED"
else
  echo " GATE FAILED — $FAILURES step(s) failed"
fi
echo "==========================================================="
exit "$FAILURES"
