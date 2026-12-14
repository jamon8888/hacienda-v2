#!/usr/bin/env bash
# Provision the xerj sidecar as a RELEASE ARTIFACT - no fork, no source
# patch, no git submodule. HAVEN depends on xerj's documented surfaces
# only (the ES-compatible API + CLI flags); this script pins an exact
# upstream release, verifies it against the official SHA256 published by
# the xerj repo, and installs the binary into ./bin.
#
# Upgrade path (still no fork): bump the version and re-run, then let the
# contract probe in xerj-serve.sh prove the upgrade before HAVEN uses it:
#
#   XERJ_VERSION=v1.0.0-rc.NNN ./launch/xerj-provision.sh
#
# Usage: ./launch/xerj-provision.sh [dest-dir]   (default dest: ./bin)
set -euo pipefail

XERJ_VERSION="${XERJ_VERSION:-v1.0.0-rc.106}"
DEST="${1:-./bin}"
mkdir -p "$DEST"

case "$(uname -m)" in
  x86_64) ARCH="x86_64" ;;
  aarch64 | arm64) ARCH="aarch64" ;;
  *) echo "unsupported arch: $(uname -m)" >&2; exit 1 ;;
esac
# musl = static binary, no glibc floor - runs on any distro/container
# (defaults to musl; set XERJ_LIBC=gnu for the dynamically linked build).
XERJ_LIBC="${XERJ_LIBC:-musl}"
TARGET="${ARCH}-unknown-linux-${XERJ_LIBC}"

ASSET="xerj-${XERJ_VERSION#v}-${TARGET}.tar.gz"
BASE="https://github.com/xerj-org/xerj/releases/download/${XERJ_VERSION}"

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

echo "downloading ${ASSET} (+ official sha256)..."
curl -fsSL -o "$WORK/$ASSET" "$BASE/$ASSET"
curl -fsSL -o "$WORK/$ASSET.sha256" "$BASE/$ASSET.sha256"

echo "verifying checksum..."
( cd "$WORK" && sha256sum -c "$ASSET.sha256" )

echo "extracting binary..."
tar xzf "$WORK/$ASSET" -C "$WORK"
BIN_PATH="$(find "$WORK" -type f -name xerj | head -1)"
if [ -z "$BIN_PATH" ]; then
  echo "no xerj binary found in the archive" >&2
  exit 1
fi
install -m 0755 "$BIN_PATH" "$DEST/xerj"

echo
echo "installed: $DEST/xerj ($("$DEST/xerj" --version 2>/dev/null || echo "$XERJ_VERSION"))"
echo "pinned to: ${XERJ_VERSION} (${TARGET})"
echo "next: ./launch/xerj-serve.sh  -  the startup contract probe will"
echo "prove this release still speaks the API HAVEN depends on."
