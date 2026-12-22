#!/usr/bin/env bash
# Runs the GitHub Action and GitLab CI scripts against a fake gh and a fake GitLab API: which
# comment or note they update, which merge request they pick, how they escape workflow commands
# and which CI credentials reveal can read.
# Usage: scripts/test-integrations.sh [path/to/reveal]   (default: target/release/reveal)
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BIN="${1:-target/release/reveal}"
case "$BIN" in /*) ;; *) BIN="$PWD/$BIN" ;; esac
WORK="$(mktemp -d)"
trap '[ -z "${GL_PID:-}" ] || kill "$GL_PID" 2>/dev/null || true; [ -n "${KEEP:-}" ] || rm -rf "$WORK"' EXIT

fail() { echo "test-integrations: FAILED: $*" >&2; exit 1; }
show() { for f in "$@"; do echo "--- $f" >&2; cat "$f" >&2 || true; done; }

[ -x "$BIN" ] || fail "binary $BIN not found or not executable"
command -v jq >/dev/null || fail "jq is needed"
command -v python3 >/dev/null || fail "python3 is needed"

"$BIN" gen --rows 3000 --seed 1 -o "$WORK/run.jtl" 2>/dev/null
mkdir -p "$WORK/bin" "$WORK/gh/tmp" "$WORK/gl"
# A breached SLO whose name tries to end the annotation and start a workflow command.
for dir in "$WORK/gh" "$WORK/gl"; do
  cat >"$dir/perfsage.yaml" <<'YAML'
version: 0.1
project: ci
slos:
  - {name: "p95 100%\r\n::add-mask::leak", label: "*", metric: p95, threshold: 1, comparison: lte, percentile_method: nearest-rank}
YAML
done

# reveal, wrapped to record the credentials it could read.
cat >"$WORK/bin/reveal" <<EOF
#!/usr/bin/env bash
env | cut -d= -f1 | grep -E '^(GH_TOKEN|GITHUB_TOKEN|INPUT_GITHUB_TOKEN|CI_JOB_TOKEN|REVEAL_GITLAB_TOKEN)\$' >>"$WORK/reveal-env" || true
exec "$BIN" "\$@"
EOF
cat >"$WORK/bin/gh" <<'EOF'
#!/usr/bin/env bash
echo "gh $* GH_TOKEN=${GH_TOKEN:-}" >>"$GH_LOG"
case "$*" in
  "api user"*) echo 'gh: Resource not accessible by integration (HTTP 403)' >&2; exit 1 ;;
  "api --paginate repos/o/r/issues/7/comments --jq "*) jq -r "${@: -1}" "$GH_COMMENTS" ;;
  "api -X PATCH "* | "api -X POST "*) echo '{}' ;;
  *) echo "fake gh: unexpected call: $*" >&2; exit 1 ;;
esac
EOF
chmod +x "$WORK/bin/reveal" "$WORK/bin/gh"
touch "$WORK/reveal-env"

# GitHub: someone else's comment with the marker comes first; ours must be the one updated.
cat >"$WORK/gh/comments.json" <<'EOF'
[{"id": 1, "user": {"login": "mallory"}, "body": "<!-- perfsage-reveal -->\nspoofed"},
 {"id": 2, "user": {"login": "github-actions[bot]"}, "body": "<!-- perfsage-reveal -->\nours"}]
EOF
echo '{"pull_request": {"number": 7}}' >"$WORK/gh/event.json"
set +e
(cd "$WORK/gh" && env GITHUB_REPOSITORY=o/r GITHUB_EVENT_PATH="$WORK/gh/event.json" \
  GITHUB_OUTPUT="$WORK/gh/output" GITHUB_STEP_SUMMARY="$WORK/gh/summary" RUNNER_TEMP="$WORK/gh/tmp" \
  REVEAL_BIN="$WORK/bin/reveal" INPUT_RESULTS="$WORK/run.jtl" INPUT_GITHUB_TOKEN=ghs_job GH_TOKEN=ghs_job \
  GH_LOG="$WORK/gh/gh.log" GH_COMMENTS="$WORK/gh/comments.json" PATH="$WORK/bin:$PATH" \
  bash "$ROOT/integrations/github/run.sh" >"$WORK/gh/out" 2>"$WORK/gh/err")
code=$?
set -e
[ "$code" = 2 ] || { show "$WORK/gh/out" "$WORK/gh/err"; fail "the GitHub script exited $code, expected 2 (SLO breached)"; }
grep -qF "gh api -X PATCH repos/o/r/issues/comments/2 " "$WORK/gh/gh.log" ||
  { show "$WORK/gh/gh.log"; fail "the GitHub script did not update its own comment"; }
! grep -qF "comments/1 " "$WORK/gh/gh.log" || { show "$WORK/gh/gh.log"; fail "the GitHub script touched someone else's comment"; }
! grep -qE "GH_TOKEN=$" "$WORK/gh/gh.log" || { show "$WORK/gh/gh.log"; fail "gh ran without the token"; }
! grep -q $'\r' "$WORK/gh/out" "$WORK/gh/err" || fail "a carriage return reached a workflow command"
! grep -q '^::add-mask::' "$WORK/gh/out" "$WORK/gh/err" || fail "an SLO name started a workflow command"
grep -qF '::error title=SLO breached::p95 100%25%0D%0A::add-mask::leak' "$WORK/gh/out" ||
  { show "$WORK/gh/out"; fail "the breach annotation is not escaped"; }

# GitLab: a fork's merge request from the same branch name comes first, and someone else's note
# with the marker comes before ours.
cat >"$WORK/gl/api.py" <<'EOF'
import json, sys
from http.server import BaseHTTPRequestHandler, HTTPServer
from urllib.parse import urlparse, parse_qs

log = open(sys.argv[1], "a", buffering=1)

class Api(BaseHTTPRequestHandler):
    def reply(self, code, body):
        data = json.dumps(body).encode()
        self.send_response(code)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def handle_any(self):
        url = urlparse(self.path)
        q = parse_qs(url.query)
        length = int(self.headers.get("content-length") or 0)
        self.rfile.read(length)
        log.write(f"{self.command} {url.path} token={self.headers.get('PRIVATE-TOKEN')}\n")
        if self.headers.get("PRIVATE-TOKEN") != "glpat-test":
            return self.reply(401, {"message": "401 Unauthorized"})
        p = url.path
        if self.command == "GET" and p == "/api/v4/user":
            return self.reply(200, {"id": 5, "username": "project_42_bot"})
        if self.command == "GET" and p == "/api/v4/projects/42/merge_requests":
            assert q.get("source_branch") == ["feat"], q
            return self.reply(200, [{"iid": 1, "source_project_id": 77}, {"iid": 2, "source_project_id": 42}])
        if self.command == "GET" and p == "/api/v4/projects/42/merge_requests/2/notes":
            if q.get("page") != ["1"]:
                return self.reply(200, [])
            return self.reply(200, [
                {"id": 10, "author": {"id": 99}, "body": "<!-- perfsage-reveal -->\nspoofed"},
                {"id": 11, "author": {"id": 5}, "body": "<!-- perfsage-reveal -->\nours"},
            ])
        if self.command in ("PUT", "POST"):
            return self.reply(200, {})
        return self.reply(404, {"message": "404 Not Found"})

    do_GET = do_PUT = do_POST = handle_any

    def log_message(self, *args):
        pass

server = HTTPServer(("127.0.0.1", 0), Api)
with open(sys.argv[2], "w") as f:
    f.write(str(server.server_address[1]))
server.serve_forever()
EOF
python3 "$WORK/gl/api.py" "$WORK/gl/requests.log" "$WORK/gl/port" &
GL_PID=$!
for _ in $(seq 1 100); do [ -s "$WORK/gl/port" ] && break; sleep 0.1; done
[ -s "$WORK/gl/port" ] || fail "the fake GitLab API did not start"
set +e
(cd "$WORK/gl" && env REVEAL_BIN="$WORK/bin/reveal" REVEAL_RESULTS="$WORK/run.jtl" REVEAL_OUT="$WORK/gl/out" \
  REVEAL_GITLAB_TOKEN=glpat-test CI_JOB_TOKEN=job-token CI_API_V4_URL="http://127.0.0.1:$(cat "$WORK/gl/port")/api/v4" \
  CI_PROJECT_ID=42 CI_COMMIT_REF_NAME=feat PATH="$WORK/bin:$PATH" \
  bash "$ROOT/integrations/gitlab/run.sh" >"$WORK/gl/stdout" 2>"$WORK/gl/stderr")
code=$?
set -e
[ "$code" = 2 ] || { show "$WORK/gl/stdout" "$WORK/gl/stderr"; fail "the GitLab script exited $code, expected 2 (SLO breached)"; }
grep -qx "PUT /api/v4/projects/42/merge_requests/2/notes/11 token=glpat-test" "$WORK/gl/requests.log" ||
  { show "$WORK/gl/requests.log" "$WORK/gl/stderr"; fail "the GitLab script did not update its own note on the project's merge request"; }
! grep -qE "merge_requests/1/|notes/10" "$WORK/gl/requests.log" ||
  { show "$WORK/gl/requests.log"; fail "the GitLab script used a fork's merge request or someone else's note"; }

[ ! -s "$WORK/reveal-env" ] || { show "$WORK/reveal-env"; fail "reveal could read CI credentials"; }

# install.sh in a temporary directory whose path has a backslash, like D:\a\_temp on Windows
# runners: GNU sha256sum then marks its output line with a leading "\".
version="$("$BIN" --version)"
version="${version#reveal }"
mkdir -p "$WORK/target/release" "$WORK/temp\\dir"
cp "$BIN" "$WORK/target/release/reveal"
(cd "$ROOT" && CARGO_TARGET_DIR="$WORK/target" scripts/package.sh "$version" "" "$WORK/site" >/dev/null)
RUNNER_TEMP="$WORK/temp\\dir" GITHUB_OUTPUT="$WORK/install.out" GITHUB_PATH="$WORK/install.path" \
  REVEAL_VERSION="$version" REVEAL_DOWNLOAD_URL="file://$WORK/site" bash "$ROOT/integrations/github/install.sh" \
  >"$WORK/install.log" 2>&1 || { show "$WORK/install.log"; fail "install.sh failed in a directory with a backslash"; }
grep -qx "version=$version" "$WORK/install.out" || { show "$WORK/install.out"; fail "install.sh did not report the version"; }
echo "test-integrations: OK (own comment and note only, project's merge request, escaped annotations, no CI credentials for reveal, install with a backslash in the path)"
