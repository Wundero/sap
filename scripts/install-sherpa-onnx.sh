#!/usr/bin/env bash
# Download, checksum-verify, and extract sherpa-onnx shared libraries for this CPU arch.
# Usage: install-sherpa-onnx.sh [--print] <destination>
# Set SHERPA_ONNX_ARCH to amd64/x86_64 or arm64/aarch64 (defaults to uname -m).
set -euo pipefail

SHERPA_ONNX_VERSION="2.0.4"

usage() {
  echo "usage: $0 [--print] <destination>" >&2
}

print_only=0
if [ "${1:-}" = "--print" ]; then
  print_only=1
  shift
fi
if [ "$print_only" -eq 0 ] && [ "$#" -ne 1 ]; then
  usage
  exit 2
fi

arch="${SHERPA_ONNX_ARCH:-$(uname -m)}"
case "$arch" in
  amd64|x86_64)
    asset="sherpa-onnx-v${SHERPA_ONNX_VERSION}-linux-x64-shared-lib.tar.bz2"
    sha256="aa6c181dc00285bb56ad0c9d7dcce77e536d44e265f96cb87da29cc8761ab242"
    ;;
  arm64|aarch64)
    asset="sherpa-onnx-v${SHERPA_ONNX_VERSION}-linux-aarch64-shared-cpu-lib.tar.bz2"
    sha256="1d2aa0aa974438cca101bb7cbf54995bf305ac0f6992d058f2b3fe29b5c2008c"
    ;;
  *)
    echo "unsupported architecture: $arch" >&2
    exit 1
    ;;
esac

url="https://github.com/k2-fsa/sherpa-onnx/releases/download/v${SHERPA_ONNX_VERSION}/${asset}"
if [ "$print_only" -eq 1 ]; then
  printf '%s\n%s\n' "$url" "$sha256"
  exit 0
fi

dest="$1"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
archive="$tmp/$asset"
curl -fsSL -o "$archive" "$url"
printf '%s  %s\n' "$sha256" "$archive" | sha256sum -c -
mkdir -p "$dest"
tar -xjf "$archive" -C "$dest" --strip-components=1
