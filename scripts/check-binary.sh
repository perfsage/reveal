#!/usr/bin/env bash
# Release-binary sanity check: it must not depend on OpenSSL (which is absent on most
# user machines) and it must analyse a generated file end to end.
# Usage: scripts/check-binary.sh [path/to/reveal]
set -euo pipefail

case "$(uname -s)" in
  MINGW* | MSYS* | CYGWIN*) EXE=".exe" ;;
  *) EXE="" ;;
esac
BIN="${1:-target/release/reveal$EXE}"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

[ -x "$BIN" ] || { echo "check-binary: $BIN not found or not executable" >&2; exit 1; }

if [ "$(uname -s)" = "Darwin" ]; then libs="$(otool -L "$BIN")"; else libs="$(ldd "$BIN")"; fi
if grep -qiE 'libssl|libcrypto' <<<"$libs"; then
  echo "check-binary: $BIN links OpenSSL, which release users will not have:" >&2
  grep -iE 'libssl|libcrypto' <<<"$libs" >&2
  exit 1
fi

"$BIN" --version >/dev/null
"$BIN" gen --rows 5000 -o "$WORK/in.jtl" >/dev/null
"$BIN" analyze "$WORK/in.jtl" -o "$WORK/r.rvl" --json >"$WORK/out.json"
grep -q '"verdict"' "$WORK/out.json" || { echo "check-binary: analysis JSON has no verdict" >&2; exit 1; }
echo "check-binary: ok ($BIN)"
