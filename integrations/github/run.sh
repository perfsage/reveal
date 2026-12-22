#!/usr/bin/env bash
# Runs `reveal analyze` for the PerfSage Reveal GitHub Action: writes the job summary,
# upserts the pull-request comment and exits with the gate's status.
#
# Environment (set by action.yml from its inputs):
#   REVEAL_BIN, INPUT_RESULTS, INPUT_CONFIG, INPUT_BASELINE, INPUT_REVEAL_URL, INPUT_REVEAL_TOKEN,
#   INPUT_UPLOAD, INPUT_FAIL_ON_BREACH, INPUT_FAIL_ON_REGRESSION, INPUT_COMMENT, INPUT_ARGS,
#   INPUT_GITHUB_TOKEN (only gh gets it; reveal runs without any GitHub credential)
set -euo pipefail

MARKER='<!-- perfsage-reveal -->'
# Whose comment is ours when the token cannot read its own user (the job's GITHUB_TOKEN).
BOT_LOGIN='github-actions[bot]'
gh_token="${INPUT_GITHUB_TOKEN:-${GH_TOKEN:-}}"

# Prints a workflow command; the message is escaped so it cannot end the line or start another.
annotate() { # level title message
  local msg="${3//%/%25}"
  msg="${msg//$'\r'/%0D}"
  msg="${msg//$'\n'/%0A}"
  echo "::$1 title=$2::$msg"
}
fail() {
  annotate error "PerfSage Reveal" "$*" >&2
  exit 1
}
flag() { # input-name value -> 0 for true, 1 for false
  case "$(printf '%s' "$2" | tr 'A-Z' 'a-z')" in
    true | yes | 1) return 0 ;;
    false | no | 0 | "") return 1 ;;
    *) fail "input $1 must be true or false, got \"$2\"" ;;
  esac
}
command -v jq >/dev/null || fail "jq is needed to read the analysis; install it on this runner"

bin="${REVEAL_BIN:-reveal}"
results="${INPUT_RESULTS:-}"
[ -n "$results" ] || fail "input results is required (the load-test results file)"
[ -f "$results" ] || fail "results file \"$results\" does not exist (working directory $(pwd))"
out="${RUNNER_TEMP:-$(mktemp -d)}/perfsage-reveal"
mkdir -p "$out"
json="$out/analysis.json"
md="$out/summary.md"
junit="$out/junit.xml"
bundle="$out/report.rvl"
rm -f "$json" "$md" "$junit"

args=(analyze "$results" -o "$bundle" --json --markdown "$md" --junit "$junit")
[ -z "${INPUT_CONFIG:-}" ] || args+=(--config "$INPUT_CONFIG")
[ -z "${INPUT_BASELINE:-}" ] || args+=(--baseline "$INPUT_BASELINE")
[ -z "${INPUT_REVEAL_URL:-}" ] || args+=(--reveal-url "$INPUT_REVEAL_URL")
if flag upload "${INPUT_UPLOAD:-false}"; then args+=(--upload); fi
if flag fail-on-breach "${INPUT_FAIL_ON_BREACH:-true}"; then args+=(--fail-on-breach); fi
if flag fail-on-regression "${INPUT_FAIL_ON_REGRESSION:-false}"; then args+=(--fail-on-regression); fi
want_comment=false
if flag comment "${INPUT_COMMENT:-true}"; then want_comment=true; fi
if [ -n "${INPUT_ARGS:-}" ]; then
  read -r -a extra <<<"$INPUT_ARGS"
  [ "${#extra[@]}" -eq 0 ] || args+=("${extra[@]}")
fi
if [ -n "${INPUT_REVEAL_TOKEN:-}" ]; then
  echo "::add-mask::$INPUT_REVEAL_TOKEN"
  export REVEAL_TOKEN="$INPUT_REVEAL_TOKEN"
fi

echo "reveal ${args[*]}"
set +e
env -u GH_TOKEN -u GITHUB_TOKEN -u INPUT_GITHUB_TOKEN "$bin" "${args[@]}" >"$json"
code=$?
set -e
case "$code" in
  0 | 2 | 3) ;;
  *) fail "reveal analyze failed with exit code $code; see the log above" ;;
esac

passed="$(jq -r '.gate.passed' "$json")"
regressed="$(jq -r '(.baseline.comparison.summary.regressions // 0) > 0' "$json")"
if [ "$passed" != true ]; then
  verdict=breached
  jq -j '.gate.breaches[] | ., "\u0000"' "$json" |
    while IFS= read -r -d '' line; do annotate error "SLO breached" "$line"; done
elif [ "$regressed" = true ]; then
  verdict=regressed
  annotate warning "PerfSage Reveal" "regressed against the baseline $(jq -r '.baseline.name' "$json")"
else
  verdict=passed
fi
report_url="$(jq -r '.upload.report_url // empty' "$json")"

if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then cat "$md" >>"$GITHUB_STEP_SUMMARY"; fi
if [ -n "${GITHUB_OUTPUT:-}" ]; then
  {
    echo "verdict=$verdict"
    echo "exit-code=$code"
    echo "report-url=$report_url"
    echo "summary=$md"
    echo "json=$json"
    echo "junit=$junit"
    echo "bundle=$bundle"
  } >>"$GITHUB_OUTPUT"
fi

gh_() { GH_TOKEN="$gh_token" gh "$@"; }
comment() {
  local pr="$1" repo="$GITHUB_REPOSITORY" me found id
  command -v gh >/dev/null || {
    annotate warning "PerfSage Reveal" "gh is not installed, so the pull-request comment was not posted"
    return 0
  }
  # Only a comment this token wrote is ours: anyone can post one that starts with the marker.
  me="$(gh_ api user --jq .login 2>/dev/null)" || me="$BOT_LOGIN"
  if ! found="$(gh_ api --paginate "repos/$repo/issues/$pr/comments" \
    --jq ".[] | select(.user.login == \"$me\" and (.body | startswith(\"$MARKER\"))) | .id")"; then
    annotate warning "PerfSage Reveal" "could not list the comments of pull request #$pr in $repo; the token needs pull-requests: write (forked pull requests only get a read-only token)"
    return 0
  fi
  id="${found%%$'\n'*}"
  if [ -n "$id" ]; then
    gh_ api -X PATCH "repos/$repo/issues/comments/$id" -F "body=@$md" >/dev/null &&
      echo "updated the comment on pull request #$pr" && return 0
  else
    gh_ api -X POST "repos/$repo/issues/$pr/comments" -F "body=@$md" >/dev/null &&
      echo "commented on pull request #$pr" && return 0
  fi
  annotate warning "PerfSage Reveal" "could not write the comment on pull request #$pr in $repo; the token needs pull-requests: write"
}
if [ "$want_comment" = true ] && [ -n "${GITHUB_EVENT_PATH:-}" ] && [ -f "$GITHUB_EVENT_PATH" ]; then
  pr="$(jq -r '.pull_request.number // empty' "$GITHUB_EVENT_PATH")"
  if [ -n "$pr" ]; then comment "$pr"; fi
fi

echo "verdict: $verdict (exit code $code)"
exit "$code"
