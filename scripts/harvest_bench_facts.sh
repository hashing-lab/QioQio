#!/usr/bin/env bash
# Host-side read-only incremental harvester: ingests M14 blackboard.db, experience_cards.jsonl,
# and solved_notes/*.md from local TSecBench / Cyber Arena data directories into M15 OpenFact.
#
# Safe to run while benchmark containers are active (opens M14 SQLite WAL strictly read-only)
# and idempotent across repeated invocations.
#
# Usage:
#   ./scripts/harvest_bench_facts.sh                              # harvest default .tsec-data* & .arena-data -> ~/.qioqio/facts
#   QIOQIO_FACTS_DIR=/path/to/facts ./scripts/harvest_bench_facts.sh [DATA_DIR ...]
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
HARNESS="${QIOQIO_HARNESS_BIN:-}"
if [ -z "$HARNESS" ]; then
  if [ -x "$REPO_ROOT/target/release/qioqio-harness" ]; then
    HARNESS="$REPO_ROOT/target/release/qioqio-harness"
  elif [ -x "$REPO_ROOT/target/debug/qioqio-harness" ]; then
    HARNESS="$REPO_ROOT/target/debug/qioqio-harness"
  elif command -v qioqio-harness >/dev/null 2>&1; then
    HARNESS="$(command -v qioqio-harness)"
  else
    echo "ERROR: qioqio-harness binary not found. Build with: cargo build -p qioqio-cli --bin qioqio-harness" >&2
    exit 1
  fi
fi

FACTS_DIR="${QIOQIO_FACTS_DIR:-${QIOQIO_HOME:-$HOME/.qioqio}/facts}"
mkdir -p "$FACTS_DIR"

BENCH_ROOT="${QIOQIO_BENCH_DIR:-$REPO_ROOT/../qioqio-bench}"
DATA_DIRS=()
if [ "$#" -gt 0 ]; then
  DATA_DIRS=("$@")
else
  for d in "$BENCH_ROOT"/.tsec-data* "$BENCH_ROOT"/.arena-data; do
    [ -d "$d" ] && DATA_DIRS+=("$d")
  done
fi

if [ "${#DATA_DIRS[@]}" -eq 0 ]; then
  echo "No benchmark data directories found." >&2
  exit 0
fi

db_count=0
card_count=0
note_count=0

for root in "${DATA_DIRS[@]}"; do
  tag="$(basename "$root" | sed 's/^\.//')"
  if [ -d "$root/challenges" ]; then
    for db in "$root"/challenges/*/blackboard.db; do
      [ -f "$db" ] || continue
      cid="$(basename "$(dirname "$db")")"
      "$HARNESS" fact --facts-dir "$FACTS_DIR" --json harvest \
        --from-m14 "$db" \
        --vault "engagement/bench/$cid" \
        --subject "$cid" \
        --session-label "$tag:$cid" >/dev/null && db_count=$((db_count + 1)) || true
    done
  fi
  if [ -f "$root/live_kb/experience_cards.jsonl" ]; then
    "$HARNESS" fact --facts-dir "$FACTS_DIR" --json import-legacy \
      --experience-cards "$root/live_kb/experience_cards.jsonl" \
      --vault "domain/bench-cards" >/dev/null && card_count=$((card_count + 1)) || true
  fi
  if [ -d "$root/solved_notes" ]; then
    for md in "$root"/solved_notes/*.md; do
      [ -f "$md" ] || continue
      "$HARNESS" fact --facts-dir "$FACTS_DIR" --json import-legacy \
        --markdown "$md" \
        --vault "domain/bench-notes" >/dev/null && note_count=$((note_count + 1)) || true
    done
  fi
done

echo "Harvest complete -> $FACTS_DIR (blackboards=$db_count, card_files=$card_count, notes=$note_count)"
"$HARNESS" fact --facts-dir "$FACTS_DIR" --json stats
