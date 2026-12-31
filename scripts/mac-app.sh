#!/usr/bin/env bash
# Builds Retaskable.app for this Mac (docs/specs/one-install.md section 4a): the agent, the window, the Chat Agent, the tray helper
# and the app's web export in one bundle that lives in the menu bar.
#   scripts/mac-app.sh --app <the app's web export, app/dist> [--out <folder>] [--environment production|staging]
#   scripts/mac-app.sh --agent-only [--out <folder>] [--environment production|staging]
# The bundle is one install (one-install-again.md): the agent, the window with the app's own files, the Chat Agent and the
# tray helper. `--agent-only` builds the agent without a window and without the app (the tray's Open launches the installed
# app, or the website), for anyone who wants the two apart.
# Signed with CODESIGN_IDENTITY (a Developer ID Application identity to ship it); ad hoc ("-") when unset, which only
# runs on the Mac it was built on. With a "Developer ID Application" identity the app is signed with the hardened runtime and a
# timestamp, and with NOTARY_PROFILE too (a profile saved by `xcrun notarytool store-credentials`) it is notarized and stapled.
# Either way a .dmg is written beside the app.
set -euo pipefail
cd "$(dirname "$0")/.."

app="" agent_only="" out="dist/mac-app" environment="production"
while [ $# -gt 0 ]; do
  case "$1" in
    --app) app="$2"; shift 2 ;;
    --agent-only) agent_only=1; shift ;;
    --out) out="$2"; shift 2 ;;
    --environment) environment="$2"; shift 2 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done
[ -n "$app" ] || [ -n "$agent_only" ] || { echo "pass --app <the app's web export, app/dist> (one install) or --agent-only" >&2; exit 2; }
[ -z "$app" ] || [ -f "$app/index.html" ] || { echo "--app must be the app's web export (a folder with index.html), not '$app'" >&2; exit 2; }

target=mac-arm64; [ "$(uname -m)" = "x86_64" ] && target=mac-x64
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

cargo run --release --bin bundle -- --target "$target" --environment "$environment" --out "$work/bundle"
if [ -n "$app" ]; then
  cargo build --release --features window --bin retaskable-window --bin retaskable-chat-agent
else
  cargo build --release --bin retaskable-chat-agent
fi

name="Retaskable"; [ "$environment" = "staging" ] && name="Retaskable Staging"
bundle_id="com.retaskable.agent"; [ "$environment" = "staging" ] && bundle_id="com.retaskable.agent.staging"
dest="$out/$name.app"
rm -rf "$dest"
mkdir -p "$dest/Contents/MacOS" "$dest/Contents/Resources"
cp "$work/bundle/retaskable" "$dest/Contents/MacOS/retaskable"
cp target/release/retaskable-chat-agent "$dest/Contents/MacOS/"
[ -z "$app" ] || cp target/release/retaskable-window "$dest/Contents/MacOS/"
cp "$work/bundle/build.json" "$work/bundle/tray_darwin_release" "$dest/Contents/Resources/"
# The npm package's helper is Intel-only: replace it with a universal build.
"$(dirname "$0")/mac-tray-helper.sh" "$dest/Contents/Resources/tray_darwin_release"
cp -R "$work/bundle/icons" "$dest/Contents/Resources/icons"
[ -z "$app" ] || cp -R "$app" "$dest/Contents/Resources/app"
version="$(python3 -I -c "import json,sys; print(json.load(open(sys.argv[1]))['version'])" "$dest/Contents/Resources/build.json")"

cat > "$dest/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>$name</string>
  <key>CFBundleDisplayName</key><string>$name</string>
  <key>CFBundleIdentifier</key><string>$bundle_id</string>
  <key>CFBundleExecutable</key><string>retaskable</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>CFBundleVersion</key><string>$version</string>
  <key>LSMinimumSystemVersion</key><string>12.0</string>
  <key>LSUIElement</key><true/>
</dict>
</plist>
PLIST

# A stable signature keeps the keychain's "Always Allow" across rebuilds (an ad hoc one changes with every build, so macOS asks
# again each time): with no CODESIGN_IDENTITY, use this Mac's "Apple Development" certificate when there is one.
if [ -z "${CODESIGN_IDENTITY:-}" ]; then
  CODESIGN_IDENTITY="$(security find-identity -v -p codesigning 2>/dev/null | sed -n 's/.*"\(Apple Development: [^"]*\)".*/\1/p' | head -1)"
fi
identity="${CODESIGN_IDENTITY:--}"
flags=()
case "$identity" in "Developer ID Application"*) flags=(--options runtime --timestamp) ;; esac
for f in "$dest/Contents/Resources/tray_darwin_release" "$dest/Contents/MacOS/retaskable-window" "$dest/Contents/MacOS/retaskable-chat-agent" "$dest/Contents/MacOS/retaskable"; do
  [ -f "$f" ] || continue
  codesign --force ${flags[@]+"${flags[@]}"} --sign "$identity" "$f"
done
codesign --force ${flags[@]+"${flags[@]}"} --sign "$identity" "$dest"
codesign --verify --deep --strict "$dest"

dmg="$out/${name// /-}.dmg"
if [ -n "${NOTARY_PROFILE:-}" ]; then
  case "$identity" in "Developer ID Application"*) ;; *) echo "NOTARY_PROFILE needs a Developer ID Application identity in CODESIGN_IDENTITY" >&2; exit 2 ;; esac
  zip="$work/notarize.zip"
  ditto -c -k --keepParent "$dest" "$zip"
  xcrun notarytool submit "$zip" --keychain-profile "$NOTARY_PROFILE" --wait
  xcrun stapler staple "$dest"
fi
rm -f "$dmg"
hdiutil create -quiet -volname "$name" -srcfolder "$dest" -ov -format UDZO "$dmg"
case "$identity" in "Developer ID Application"*) codesign --force --timestamp --sign "$identity" "$dmg" ;; esac
if [ -n "${NOTARY_PROFILE:-}" ]; then
  xcrun notarytool submit "$dmg" --keychain-profile "$NOTARY_PROFILE" --wait
  xcrun stapler staple "$dmg"
fi
echo "Built $dest ($version, signed with ${CODESIGN_IDENTITY:-an ad hoc signature})"
