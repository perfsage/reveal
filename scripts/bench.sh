#!/usr/bin/env bash
# Ingest and chart-build benchmark on synthetic data.
# Usage: scripts/bench.sh [SIZE] [FORMAT]     e.g. scripts/bench.sh 20GB jmeter-csv
# Needs SIZE of free disk space (the file is deleted afterwards).
set -euo pipefail

SIZE="${1:-2GB}"
FORMAT="${2:-jmeter-csv}"
BIN="${REVEAL_BIN:-target/release/reveal}"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

[ -x "$BIN" ] || { echo "bench: binary $BIN not found; run cargo build --release -p reveal-cli" >&2; exit 1; }

echo "== generating $SIZE of $FORMAT"
"$BIN" gen --format "$FORMAT" --size "$SIZE" -o "$WORK/input"

echo "== ingest + analyse"
if /usr/bin/time -l true >/dev/null 2>&1; then TIME=(/usr/bin/time -l); else TIME=(/usr/bin/time -v); fi # BSD or GNU
"${TIME[@]}" "$BIN" analyze "$WORK/input" -o "$WORK/report.rvl" 2>&1 | grep -iE "rows|maximum resident|elapsed|real" || true

echo "== all charts"
"$BIN" chart "$WORK/report.rvl" --stats
