#!/usr/bin/env bash
# Builds the Mac tray helper as a universal (arm64 + x86_64) binary. The helper in systray2's npm package is
# Intel-only, which macOS warns about on Apple silicon. Source: systray-portable (Go, 331 lines, no network or
# exec code), pinned to one commit; its one dependency is pinned by go.sum. Usage: mac-tray-helper.sh OUT_FILE
set -euo pipefail
out="${1:?usage: mac-tray-helper.sh OUT_FILE}"
commit=6eddc917bf39fcc0d95b57a0741d0c065fbd1e23
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
git clone -q https://github.com/felixhao28/systray-portable.git "$work/src"
git -C "$work/src" checkout -q "$commit"
cd "$work/src"
for arch in arm64 amd64; do
  GOFLAGS=-mod=mod CGO_ENABLED=1 GOARCH="$arch" go build -ldflags "-s -w" -o "$work/tray_$arch" .
done
lipo -create "$work/tray_arm64" "$work/tray_amd64" -output "$out"
chmod +x "$out"
