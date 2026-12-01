#!/usr/bin/env bash
# Check that the corpus can be recalled, domain by domain.
#
# Each query below is drawn from a seed domain. The corpus should answer
# every one of them with material from that domain.
set -u
BIN=${BIN:-/build/target/release/ultron}
DATA=${DATA:-/build/data}

QUERIES=(
  "quantum error correction"
  "qubit decoherence"
  "inflation measurement methodology"
  "momentum factor backtest"
  "kubernetes eviction"
  "terraform drift"
  "volatility surface"
  "central bank monetary policy"
)

for q in "${QUERIES[@]}"; do
  echo "--- $q ---"
  "$BIN" --data-dir "$DATA" --recall "$q" 2>&1 | head -10
  echo
done
