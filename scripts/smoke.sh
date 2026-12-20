#!/usr/bin/env bash
# End-to-end smoke test against a built binary: upload, analysis, charts, pages, exports, compare.
# Usage: scripts/smoke.sh [path/to/reveal]   (default: target/release/reveal)
set -euo pipefail

BIN="${1:-target/release/reveal}"
PORT="${SMOKE_PORT:-18765}"
BASE="http://127.0.0.1:${PORT}"
WORK="$(mktemp -d)"
trap 'kill "${SERVER_PID:-0}" 2>/dev/null || true; rm -rf "$WORK"' EXIT

fail() { echo "smoke: FAILED: $*" >&2; exit 1; }
# Fetches a URL and checks that the body contains a fixed string (no early-close SIGPIPE under pipefail).
body_has() { local body; body="$(curl -fs "$1")" || fail "GET $1 failed"; grep -qF -- "$2" <<<"$body"; }
json() { python3 -c "import json,sys; d=json.load(sys.stdin); print($1)"; }

[ -x "$BIN" ] || fail "binary $BIN not found or not executable"

"$BIN" gen --rows 60000 --seed 1 -o "$WORK/a.jtl" 2>/dev/null
"$BIN" gen --rows 60000 --seed 2 -o "$WORK/b.jtl" 2>/dev/null
"$BIN" gen --format k6-json --rows 3000 -o "$WORK/k6.json" 2>/dev/null

PERFSAGE_SECRET=smoke-secret DATA_DIR="$WORK/data" DATABASE_URL="$WORK/data/perfsage.db" \
  "$BIN" serve --host 127.0.0.1 --port "$PORT" >"$WORK/server.log" 2>&1 &
SERVER_PID=$!

for _ in $(seq 1 100); do
  curl -fs "$BASE/healthz" >/dev/null 2>&1 && break
  kill -0 "$SERVER_PID" 2>/dev/null || { cat "$WORK/server.log" >&2; fail "server exited during startup"; }
  sleep 0.1
done
curl -fs "$BASE/healthz" >/dev/null || fail "server did not become healthy"

upload() { # file name -> report id
  local resp job report status
  resp="$(curl -fs -F "name=$2" -F "file=@$1" "$BASE/api/uploads/upload")" || fail "upload of $1 was rejected"
  job="$(echo "$resp" | json "d['job_id']")"
  report="$(echo "$resp" | json "d['report_id']")"
  for _ in $(seq 1 300); do
    status="$(curl -fs "$BASE/api/jobs/$job" | json "d['status']")"
    case "$status" in done) echo "$report"; return 0 ;; failed|cancelled) fail "job for $1 ended as $status" ;; esac
    sleep 0.1
  done
  fail "job for $1 did not finish"
}

A="$(upload "$WORK/a.jtl" smoke-a)"
B="$(upload "$WORK/b.jtl" smoke-b)"
K="$(upload "$WORK/k6.json" smoke-k6)"

verdict="$(curl -fs "$BASE/api/reports/$A/analysis" | json "d['verdict']")"
case "$verdict" in pass | warn | fail) ;; *) fail "unexpected verdict $verdict" ;; esac

n_ok="$(curl -fs "$BASE/api/reports/$A/charts" | json "sum(1 for c in d['charts'] if c['available'])")"
[ "$n_ok" -ge 20 ] || fail "only $n_ok charts available for a JMeter report"
curl -fs "$BASE/api/reports/$A/charts/fig-rt-scatter" | json "d['status']" | grep -qx ok || fail "scatter chart not ok"

body_has "$BASE/reports/$A" "smoke-a" || fail "report page does not show the report name"
body_has "$BASE/reports?per_page=25" "smoke-b" || fail "report list does not show uploads"
curl -fs "$BASE/api/compare?a=$A&b=$B" | json "len(d['overall'])" | grep -qx 7 || fail "compare returned the wrong metric count"
curl -fs "$BASE/api/reports/$K/analysis" >/dev/null || fail "k6 report analysis failed"

body_has "$BASE/api/exports/$A/html" 'class="export-footer"' || fail "HTML export is missing its footer"
if [ -x /usr/bin/chromium ] || [ -x /usr/bin/google-chrome ] || [ -d "/Applications/Google Chrome.app" ] || [ -n "${CHROME_BIN:-}" ]; then
  curl -fs -o "$WORK/a.pdf" "$BASE/api/exports/$A/pdf" || fail "PDF export request failed"
  [ "$(head -c 5 "$WORK/a.pdf")" = "%PDF-" ] || fail "PDF export is not a PDF"
else
  echo "smoke: no Chrome/Chromium found; skipping PDF export"
fi

code="$(curl -s -o /dev/null -w '%{http_code}' "$BASE/api/reports/does-not-exist")"
[ "$code" = 404 ] || fail "missing report returned $code, expected 404"

echo "smoke: OK (3 uploads, analysis, charts, pages, compare, exports)"
