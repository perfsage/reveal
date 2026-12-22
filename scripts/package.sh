#!/usr/bin/env bash
# Packs the release build as reveal-<version>-<platform>.tar.gz (.zip on Windows) plus a
# .sha256 file, the layout the GitHub Action and the GitLab template download.
# Usage: scripts/package.sh <version> [platform] [out-dir]
#   platform: linux-x86_64, linux-aarch64, macos-aarch64, macos-x86_64 or windows-x86_64
#             (default: this machine)
set -euo pipefail

fail() { echo "package: $*" >&2; exit 1; }

version="${1:?usage: scripts/package.sh <version> [platform] [out-dir]}"
version="${version#v}"
platform="${2:-}"
out="${3:-dist}"
if [ -z "$platform" ]; then
  case "$(uname -s)/$(uname -m)" in
    Linux/x86_64) platform=linux-x86_64 ;;
    Linux/aarch64 | Linux/arm64) platform=linux-aarch64 ;;
    Darwin/arm64) platform=macos-aarch64 ;;
    Darwin/x86_64) platform=macos-x86_64 ;;
    MINGW*/x86_64 | MSYS*/x86_64 | CYGWIN*/x86_64) platform=windows-x86_64 ;;
    *) fail "no release platform for $(uname -s)/$(uname -m); pass one explicitly" ;;
  esac
fi
case "$platform" in
  windows-*) exe=".exe" ;;
  linux-* | macos-*) exe="" ;;
  *) fail "unknown platform $platform; expected linux-x86_64, linux-aarch64, macos-aarch64, macos-x86_64 or windows-x86_64" ;;
esac

target="${CARGO_TARGET_DIR:-target}"
bin="$target/release/reveal$exe"
[ -x "$bin" ] || fail "$bin not found; run cargo build --release --locked -p reveal-cli first"
built="$("$bin" --version)"
[ "$built" = "reveal $version" ] || fail "$bin reports \"$built\", expected \"reveal $version\""

name="reveal-$version-$platform"
mkdir -p "$out"
stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT
mkdir "$stage/$name"
cp "$bin" README.md LICENSE CHANGELOG.md "$stage/$name/"
cp -R integrations "$stage/$name/"

if [ -n "$exe" ]; then
  archive="$name.zip"
  if command -v 7z >/dev/null; then
    (cd "$stage" && 7z a -tzip "$archive" "$name" >/dev/null)
  else
    (cd "$stage" && zip -qr "$archive" "$name")
  fi
else
  archive="$name.tar.gz"
  tar -C "$stage" -czf "$stage/$archive" "$name"
fi
mv "$stage/$archive" "$out/$archive"
(
  cd "$out"
  if command -v sha256sum >/dev/null; then sha256sum "$archive"; else shasum -a 256 "$archive"; fi
) >"$out/$archive.sha256"
echo "$out/$archive"
