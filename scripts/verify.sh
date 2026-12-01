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
DATA="${ULTRON_HOME:-$ROOT/data}"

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
  step "build (skipped — --quick)" true
else
  step "release build" cargo build --release --locked
fi

# --- 2. The unit tests --------------------------------------------------
step "L1 unit tests" cargo test --locked --lib

# --- 3. The behaviour tests ---------------------------------------------
step "L2 behaviour tests" cargo test --locked --test l2_corpus_pipeline

# --- 4. The self-test ---------------------------------------------------
# The self-test opens a real database, runs the real machinery and reports
# what it observed. It is the closest thing to "the application starts".
if [ "$QUICK" -eq 1 ]; then
  step "self-test (skipped — --quick)" true
else
  step "self-test" ./target/release/ultron --data-dir "$DATA" --self-test
fi

# --- 5. The benchmarks --------------------------------------------------
if [ "$QUICK" -eq 1 ]; then
  step "benchmarks (skipped — --quick)" true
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
