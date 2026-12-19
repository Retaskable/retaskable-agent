#!/usr/bin/env bash
# Builds Retaskable-x86_64.AppImage with the window, the Chat Agent and the app's web export beside the agent
# (docs/specs/one-install.md section 4b). Run on linux-x64; needs squashfs-tools, and libwebkit2gtk-4.1-dev and libgtk-3-dev to build.
#   scripts/linux-app.sh --app <the app's web export, app/dist> [--environment production|staging]
set -euo pipefail
cd "$(dirname "$0")/.."

app="" environment="production"
while [ $# -gt 0 ]; do
  case "$1" in
    --app) app="$2"; shift 2 ;;
    --environment) environment="$2"; shift 2 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done
[ -f "$app/index.html" ] || { echo "--app must be the app's web export (a folder with index.html), not '$app'" >&2; exit 2; }
[ "$(uname -s)-$(uname -m)" = "Linux-x86_64" ] || { echo "this builds the linux-x64 AppImage: run it on linux-x64" >&2; exit 2; }

cargo run --release --bin bundle -- --target linux-x64 --environment "$environment"
cargo build --release --features window --bin retaskable-window --bin retaskable-chat-agent

bundle="dist/agent/$environment-linux-x64"
cp target/release/retaskable-window target/release/retaskable-chat-agent "$bundle/"
rm -rf "$bundle/app"
cp -R "$app" "$bundle/app"

cargo run --release --bin package -- --target linux-x64 --environment "$environment"
