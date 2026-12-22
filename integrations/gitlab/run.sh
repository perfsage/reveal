#!/usr/bin/env bash
# Runs `reveal analyze` for the PerfSage Reveal GitLab CI template: writes the summary, JUnit
# and dotenv artifacts, upserts the merge-request note and exits with the gate's status.
#
# Environment (variables of the .perfsage-reveal job):
#   REVEAL_BIN, REVEAL_RESULTS, REVEAL_CONFIG, REVEAL_BASELINE, REVEAL_URL, REVEAL_UPLOAD,
#   REVEAL_FAIL_ON_BREACH, REVEAL_FAIL_ON_REGRESSION, REVEAL_MR_COMMENT, REVEAL_GITLAB_TOKEN,
#   REVEAL_ARGS, REVEAL_OUT; REVEAL_TOKEN is read by reveal itself. reveal runs without the GitLab
#   token and the job's CI credentials.
set -euo pipefail

MARKER='<!-- perfsage-reveal -->'

fail() {
  echo "PerfSage Reveal: $*" >&2
  exit 1
}
flag() { # variable-name value -> 0 for true, 1 for false
  case "$(printf '%s' "$2" | tr 'A-Z' 'a-z')" in
    true | yes | 1) return 0 ;;
    false | no | 0 | "") return 1 ;;
    *) fail "$1 must be true or false, got \"$2\"" ;;
  esac
}
command -v jq >/dev/null || fail "jq is needed to read the analysis; install it in the job image"
command -v curl >/dev/null || fail "curl is needed; install it in the job image"

bin="${REVEAL_BIN:-reveal}"
results="${REVEAL_RESULTS:-}"
[ -n "$results" ] || fail "set REVEAL_RESULTS to the load-test results file"
[ -f "$results" ] || fail "REVEAL_RESULTS file \"$results\" does not exist (working directory $(pwd))"
out="${REVEAL_OUT:-reveal}"
mkdir -p "$out"
json="$out/analysis.json"
md="$out/summary.md"
junit="$out/junit.xml"
bundle="$out/report.rvl"
dotenv="$out/reveal.env"
rm -f "$json" "$md" "$junit" "$dotenv"

args=(analyze "$results" -o "$bundle" --json --markdown "$md" --junit "$junit")
[ -z "${REVEAL_CONFIG:-}" ] || args+=(--config "$REVEAL_CONFIG")
[ -z "${REVEAL_BASELINE:-}" ] || args+=(--baseline "$REVEAL_BASELINE")
[ -z "${REVEAL_URL:-}" ] || args+=(--reveal-url "$REVEAL_URL")
if flag REVEAL_UPLOAD "${REVEAL_UPLOAD:-false}"; then args+=(--upload); fi
if flag REVEAL_FAIL_ON_BREACH "${REVEAL_FAIL_ON_BREACH:-true}"; then args+=(--fail-on-breach); fi
if flag REVEAL_FAIL_ON_REGRESSION "${REVEAL_FAIL_ON_REGRESSION:-false}"; then args+=(--fail-on-regression); fi
want_note=false
if flag REVEAL_MR_COMMENT "${REVEAL_MR_COMMENT:-true}"; then want_note=true; fi
if [ -n "${REVEAL_ARGS:-}" ]; then
  read -r -a extra <<<"$REVEAL_ARGS"
  [ "${#extra[@]}" -eq 0 ] || args+=("${extra[@]}")
fi

echo "reveal ${args[*]}"
set +e
env -u REVEAL_GITLAB_TOKEN -u CI_JOB_TOKEN -u CI_JOB_JWT -u CI_JOB_JWT_V1 -u CI_JOB_JWT_V2 -u GH_TOKEN -u GITHUB_TOKEN \
  "$bin" "${args[@]}" >"$json"
code=$?
set -e
case "$code" in
  0 | 2 | 3) ;;
  *) fail "reveal analyze failed with exit code $code; see the log above" ;;
esac

if [ "$(jq -r '.gate.passed' "$json")" != true ]; then
  verdict=breached
elif [ "$(jq -r '(.baseline.comparison.summary.regressions // 0) > 0' "$json")" = true ]; then
  verdict=regressed
else
  verdict=passed
fi
report_url="$(jq -r '.upload.report_url // empty' "$json")"
{
  echo "REVEAL_VERDICT=$verdict"
  echo "REVEAL_EXIT_CODE=$code"
  echo "REVEAL_REPORT_URL=$report_url"
} >"$dotenv"
cat "$md"

api() { # method path [curl args...]
  local method="$1" path="$2"
  shift 2
  curl -fsS -X "$method" -H "PRIVATE-TOKEN: $REVEAL_GITLAB_TOKEN" "$@" "$CI_API_V4_URL/projects/$CI_PROJECT_ID/$path"
}
note() {
  local iid="${CI_MERGE_REQUEST_IID:-}" me page notes id=""
  # Only a note this token wrote is ours: anyone can post one that starts with the marker.
  me="$(curl -fsS -H "PRIVATE-TOKEN: $REVEAL_GITLAB_TOKEN" "$CI_API_V4_URL/user" | jq -er '.id')" || {
    echo "PerfSage Reveal: could not read the user of REVEAL_GITLAB_TOKEN (GET /user); no note posted" >&2
    return 0
  }
  if [ -z "$iid" ]; then
    [ -n "${CI_COMMIT_REF_NAME:-}" ] || return 0
    # A fork's merge request can come from a branch with the same name.
    iid="$(api GET "merge_requests?state=opened" -G --data-urlencode "source_branch=$CI_COMMIT_REF_NAME" |
      jq -r --arg p "$CI_PROJECT_ID" '[.[] | select((.source_project_id | tostring) == $p)][0].iid // empty')" || {
      echo "PerfSage Reveal: could not look up the merge request of branch ${CI_COMMIT_REF_NAME:-}; no note posted" >&2
      return 0
    }
    [ -n "$iid" ] || return 0
  fi
  for page in $(seq 1 20); do
    notes="$(api GET "merge_requests/$iid/notes?per_page=100&sort=asc&page=$page")" || {
      echo "PerfSage Reveal: could not read the notes of merge request !$iid; REVEAL_GITLAB_TOKEN needs the api scope" >&2
      return 0
    }
    [ "$(jq 'length' <<<"$notes")" -gt 0 ] || break
    id="$(jq -r --arg m "$MARKER" --argjson me "$me" \
      '[.[] | select(.author.id == $me and (.body | startswith($m)))][0].id // empty' <<<"$notes")"
    [ -z "$id" ] || break
  done
  if [ -n "$id" ]; then
    api PUT "merge_requests/$iid/notes/$id" --data-urlencode "body@$md" >/dev/null &&
      echo "updated the note on merge request !$iid" && return 0
  else
    api POST "merge_requests/$iid/notes" --data-urlencode "body@$md" >/dev/null &&
      echo "commented on merge request !$iid" && return 0
  fi
  echo "PerfSage Reveal: could not write the note on merge request !$iid; REVEAL_GITLAB_TOKEN needs the api scope" >&2
}
if [ "$want_note" = true ]; then
  if [ -z "${REVEAL_GITLAB_TOKEN:-}" ]; then
    echo "PerfSage Reveal: set REVEAL_GITLAB_TOKEN (a project access token with the api scope) to post the verdict on merge requests, or REVEAL_MR_COMMENT=false"
  elif [ -n "${CI_API_V4_URL:-}" ] && [ -n "${CI_PROJECT_ID:-}" ]; then
    note
  fi
fi

echo "verdict: $verdict (exit code $code)"
exit "$code"
