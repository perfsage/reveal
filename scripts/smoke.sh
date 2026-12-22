#!/usr/bin/env bash
# End-to-end smoke test against a built binary: upload, analysis, charts, pages, exports, compare.
# Usage: scripts/smoke.sh [path/to/reveal]   (default: target/release/reveal)
set -euo pipefail

BIN="${1:-target/release/reveal}"
case "$BIN" in /*) ;; *) BIN="$PWD/$BIN" ;; esac
PORT="${SMOKE_PORT:-18765}"
BASE="http://127.0.0.1:${PORT}"
WORK="$(mktemp -d)"
trap 'for pid in "${SERVER_PID:-}" "${AUTH_PID:-}"; do [ -z "$pid" ] || kill "$pid" 2>/dev/null || true; done; rm -rf "$WORK"' EXIT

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
[ "$(curl -fs "$BASE/api/reports/$A/charts/fig-rt-scatter" | json "d['status']")" = ok ] || fail "scatter chart not ok"

body_has "$BASE/reports/$A" "smoke-a" || fail "report page does not show the report name"
body_has "$BASE/reports?per_page=25" "smoke-b" || fail "report list does not show uploads"
[ "$(curl -fs "$BASE/api/compare?a=$A&b=$B" | json "len(d['overall'])")" = 7 ] || fail "compare returned the wrong metric count"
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

# A DNS-rebinding page reaches loopback under its own name.
rebound="$(curl -s -o /dev/null -w '%{http_code}' -H 'Host: evil.example' "$BASE/api/reports")"
[ "$rebound" = 421 ] || fail "foreign Host returned $rebound, expected 421"

# Run metadata survives the round trip.
curl -fs -X PATCH -H 'content-type: application/json' -d '{"release_version":"9.9"}' "$BASE/api/reports/$A/metadata" >/dev/null \
  || fail "metadata PATCH failed"
[ "$(curl -fs "$BASE/api/reports/$A/metadata" | json "d['release_version']")" = 9.9 ] || fail "metadata was not stored"

# perfsage.ingest/0 records are detected and analysed.
"$BIN" gen --format perfsage-ingest --rows 3000 -o "$WORK/run.ndjson" 2>/dev/null
I="$(upload "$WORK/run.ndjson" smoke-ingest)"
curl -fs "$BASE/api/reports/$I/analysis" | json "d['verdict']" >/dev/null || fail "perfsage.ingest report analysis failed"

# reveal analyze with perfsage.yaml uploads with a Run Context and the gate; the next run gets a baseline.
mkdir "$WORK/proj"
cat >"$WORK/proj/perfsage.yaml" <<YAML
version: 0.1
project: smoke
scenarios:
  - name: peak
environments:
  - name: lab
slos:
  - {name: errors, label: "*", metric: error_rate_pct, threshold: 50, comparison: lte}
  - {name: p95, label: "*", metric: p95, threshold: 600000, comparison: lte, percentile_method: nearest-rank}
YAML
(cd "$WORK/proj" && "$BIN" analyze "$WORK/a.jtl" -o "$WORK/proj/1.rvl" --reveal-url "$BASE" --json >"$WORK/up1.json" 2>"$WORK/up1.log") \
  || { cat "$WORK/up1.log" >&2; fail "analyze --reveal-url (first run) failed"; }
(cd "$WORK/proj" && "$BIN" analyze "$WORK/b.jtl" -o "$WORK/proj/2.rvl" --reveal-url "$BASE" --json --markdown "$WORK/up2.md" >"$WORK/up2.json" 2>"$WORK/up2.log") \
  || { cat "$WORK/up2.log" >&2; fail "analyze --reveal-url (second run) failed"; }
U1="$(json "d['upload']['report_id']" <"$WORK/up1.json")"
U2="$(json "d['upload']['report_id']" <"$WORK/up2.json")"
[ "$(json "d['upload']['baseline']['id']" <"$WORK/up2.json")" = "$U1" ] || fail "the second upload did not get the first as its baseline"
[ "$(curl -fs "$BASE/api/reports/$U2/baseline" | json "d['baseline']['id']")" = "$U1" ] || fail "GET baseline does not name the first run"
[ "$(curl -fs "$BASE/api/reports/$U2" | json "d['gate']['source']")" = perfsage.yaml ] || fail "the uploaded gate was not stored"
[ "$(curl -fs "$BASE/api/reports/$U2/metadata" | json "json.loads(d['run_context_json'])['schema']")" = perfsage.run-context/1.0 ] \
  || fail "the Run Context was not stored"
grep -qF "$BASE/compare?a=$U1&b=$U2" "$WORK/up2.md" || fail "the Markdown summary does not link the comparison"
body_has "$BASE/reports/$U2/baseline" "Compare with baseline" || fail "the report page has no baseline card"

# Share links: read-only, expiring, revocable.
share="$(curl -fs -H 'content-type: application/json' -d '{"expires_in_hours":1}' "$BASE/api/reports/$A/shares")" \
  || fail "creating a share link failed"
SHARE_PATH="$(echo "$share" | json "d['path']")"
SHARE_ID="$(echo "$share" | json "d['id']")"
headers="$(curl -fs -D - -o "$WORK/shared.html" "$BASE$SHARE_PATH")" || fail "the share link does not open"
grep -qF 'class="export-footer"' "$WORK/shared.html" || fail "the share link does not serve the report"
grep -qi '^cache-control: no-store' <<<"$headers" || fail "the shared page may be cached"
curl -fs -X DELETE "$BASE/api/reports/$A/shares/$SHARE_ID" >/dev/null || fail "revoking the share link failed"
[ "$(curl -s -o /dev/null -w '%{http_code}' "$BASE$SHARE_PATH")" = 410 ] || fail "a revoked share link still opens"

# A second server with authentication: refusal, password login and token scopes.
AUTH_PORT=$((PORT + 1))
AUTH="http://127.0.0.1:${AUTH_PORT}"
AUTH_DB="$WORK/auth/perfsage.db"
if PERFSAGE_SECRET=smoke-secret DATA_DIR="$WORK/auth" DATABASE_URL="$AUTH_DB" PERFSAGE_ADMIN_PASSWORD= \
  "$BIN" serve --host 0.0.0.0 --port "$AUTH_PORT" >"$WORK/refused.log" 2>&1; then
  fail "server started on 0.0.0.0 without authentication"
fi
grep -qF -- "--insecure-no-auth" "$WORK/refused.log" || fail "refusal does not explain how to proceed"

READ="$("$BIN" token create --name smoke-read --scope read --database "$AUTH_DB" 2>/dev/null)"
INGEST="$("$BIN" token create --name smoke-ingest --scope ingest --database "$AUTH_DB" 2>/dev/null)"
PERFSAGE_SECRET=smoke-secret DATA_DIR="$WORK/auth" DATABASE_URL="$AUTH_DB" PERFSAGE_ADMIN_PASSWORD=smoke-pass \
  "$BIN" serve --host 0.0.0.0 --port "$AUTH_PORT" >"$WORK/auth.log" 2>&1 &
AUTH_PID=$!
for _ in $(seq 1 100); do
  curl -fs "$AUTH/healthz" >/dev/null 2>&1 && break
  kill -0 "$AUTH_PID" 2>/dev/null || { cat "$WORK/auth.log" >&2; fail "authenticated server exited during startup"; }
  sleep 0.1
done

status() { curl -s -o /dev/null -w '%{http_code}' "$@"; }
[ "$(status "$AUTH/api/reports")" = 401 ] || fail "anonymous request was not rejected"
[ "$(status -H "Authorization: Bearer $READ" "$AUTH/api/reports")" = 200 ] || fail "read token cannot list"
[ "$(status -H "Authorization: Bearer $READ" -F "file=@$WORK/a.jtl" "$AUTH/api/uploads/upload")" = 403 ] || fail "read token could upload"
[ "$(status -H "Authorization: Bearer $INGEST" -F "file=@$WORK/a.jtl" "$AUTH/api/uploads/upload")" = 202 ] || fail "ingest token cannot upload"
[ "$(status -c "$WORK/jar" -d password=smoke-pass "$AUTH/login")" = 303 ] || fail "password login failed"
[ "$(status -b "$WORK/jar" "$AUTH/reports")" = 200 ] || fail "session cookie does not open the UI"

# With authentication on, uploads need the token and share links open without one.
WRITE="$("$BIN" token create --name smoke-write --scope write --database "$AUTH_DB" 2>/dev/null)"
if "$BIN" analyze "$WORK/a.jtl" -o "$WORK/anon.rvl" --reveal-url "$AUTH" --project smoke >/dev/null 2>"$WORK/anon.log"; then
  fail "analyze uploaded without a token"
fi
grep -qF REVEAL_TOKEN "$WORK/anon.log" || fail "the refused upload does not name REVEAL_TOKEN"
REVEAL_TOKEN="$INGEST" "$BIN" analyze "$WORK/a.jtl" -o "$WORK/auth.rvl" --reveal-url "$AUTH" --project smoke --json >"$WORK/auth-up.json" 2>"$WORK/auth-up.log" \
  || { cat "$WORK/auth-up.log" >&2; fail "analyze --reveal-url with an ingest token failed"; }
AR="$(json "d['upload']['report_id']" <"$WORK/auth-up.json")"
[ "$(status -H "Authorization: Bearer $INGEST" -H 'content-type: application/json' -d '{}' "$AUTH/api/reports/$AR/shares")" = 403 ] \
  || fail "an ingest token could create a share link"
share="$(curl -fs -H "Authorization: Bearer $WRITE" -H 'content-type: application/json' -d '{}' "$AUTH/api/reports/$AR/shares")" \
  || fail "a write token cannot create a share link"
SHARE_PATH="$(echo "$share" | json "d['path']")"
[ "$(status "$AUTH$SHARE_PATH")" = 200 ] || fail "the share link does not open without signing in"
[ "$(status "$AUTH/reports/$AR")" = 401 ] || [ "$(status "$AUTH/reports/$AR")" = 303 ] || fail "the share link opened more than its report"

echo "smoke: OK (uploads incl. perfsage.ingest, analysis, charts, pages, compare, exports, metadata, perfsage.yaml upload and baseline, share links, auth)"
