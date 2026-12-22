#!/usr/bin/env bash
# Downloads the Reveal release archive for this runner, checks it against its published
# sha256 and puts `reveal` on the PATH. Used by the PerfSage Reveal GitHub Action.
#
# Environment:
#   REVEAL_VERSION       x.y.z, "latest", or empty for the tag the action is pinned to
#   REVEAL_ACTION_REF    the ref the action was used at (github.action_ref)
#   REVEAL_REPOSITORY    owner/repo of the releases (default perfsage/reveal)
#   REVEAL_DOWNLOAD_URL  base URL holding the archives instead of GitHub Releases
set -euo pipefail

fail() {
  echo "::error title=PerfSage Reveal::$*" >&2
  exit 1
}

repo="${REVEAL_REPOSITORY:-perfsage/reveal}"
version="${REVEAL_VERSION:-}"
version="${version#v}"
if [ -z "$version" ]; then
  ref="${REVEAL_ACTION_REF:-}"
  if [[ "$ref" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]]; then version="${ref#v}"; else version=latest; fi
fi
if [ "$version" = latest ]; then
  [ -z "${REVEAL_DOWNLOAD_URL:-}" ] || fail "version \"latest\" cannot be resolved from download-url $REVEAL_DOWNLOAD_URL; set version"
  final="$(curl -fsSL --retry 3 -o /dev/null -w '%{url_effective}' "https://github.com/$repo/releases/latest")" ||
    fail "could not resolve the latest release of $repo from https://github.com/$repo/releases/latest"
  tag="${final##*/}"
  [[ "$tag" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || fail "the latest release of $repo resolved to $final, which is not a vX.Y.Z tag"
  version="${tag#v}"
fi
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+([-+][0-9A-Za-z.-]+)?$ ]] || fail "version must look like 2.1.0, got \"$version\""

os="${RUNNER_OS:-$(uname -s)}"
arch="${RUNNER_ARCH:-$(uname -m)}"
case "$os/$arch" in
  Linux/X64 | Linux/x86_64) platform=linux-x86_64 ;;
  Linux/ARM64 | Linux/aarch64 | Linux/arm64) platform=linux-aarch64 ;;
  macOS/ARM64 | Darwin/arm64) platform=macos-aarch64 ;;
  macOS/X64 | Darwin/x86_64) platform=macos-x86_64 ;;
  Windows/X64 | MINGW*/x86_64 | MSYS*/x86_64) platform=windows-x86_64 ;;
  *) fail "no Reveal binary for $os/$arch; releases cover Linux X64/ARM64, macOS X64/ARM64 and Windows X64" ;;
esac
case "$platform" in
  windows-*) ext=zip exe=.exe ;;
  *) ext=tar.gz exe= ;;
esac

name="reveal-$version-$platform"
base="${REVEAL_DOWNLOAD_URL:-https://github.com/$repo/releases/download/v$version}"
base="${base%/}"
work="${RUNNER_TEMP:-$(mktemp -d)}/perfsage-reveal-$version"
rm -rf "$work"
mkdir -p "$work"
archive="$work/$name.$ext"
for file in "$name.$ext" "$name.$ext.sha256"; do
  curl -fsSL --retry 3 -o "$work/$file" "$base/$file" || fail "could not download $base/$file"
done

expected="$(awk '{print $1; exit}' "$archive.sha256" | tr 'A-F' 'a-f')"
[[ "$expected" =~ ^[0-9a-f]{64}$ ]] || fail "$base/$name.$ext.sha256 does not hold a sha256 (read \"$expected\")"
# From stdin: GNU sha256sum marks a line with "\" when the path has a backslash (D:\a\_temp).
if command -v sha256sum >/dev/null; then
  actual="$(sha256sum <"$archive" | awk '{print $1}')"
else
  actual="$(shasum -a 256 <"$archive" | awk '{print $1}')"
fi
[ "$actual" = "$expected" ] ||
  fail "checksum mismatch for $base/$name.$ext: expected $expected (from $name.$ext.sha256), got $actual; refusing to run it"

if [ "$ext" = zip ]; then
  if command -v unzip >/dev/null; then
    unzip -q "$archive" -d "$work"
  elif command -v 7z >/dev/null; then
    7z x -y -o"$work" "$archive" >/dev/null
  else
    fail "neither unzip nor 7z is available to extract $archive"
  fi
else
  tar -xzf "$archive" -C "$work"
fi
dir="$work/$name"
bin="$dir/reveal$exe"
[ -f "$bin" ] || fail "$name.$ext does not contain reveal$exe"
chmod +x "$bin"
got="$("$bin" --version)" || fail "$bin does not run on this runner"
[ "$got" = "reveal $version" ] || fail "$bin reports \"$got\", expected \"reveal $version\""

echo "installed $got ($platform, sha256 $actual)"
if [ -n "${GITHUB_PATH:-}" ]; then echo "$dir" >>"$GITHUB_PATH"; fi
if [ -n "${GITHUB_OUTPUT:-}" ]; then
  {
    echo "path=$bin"
    echo "version=$version"
  } >>"$GITHUB_OUTPUT"
fi
