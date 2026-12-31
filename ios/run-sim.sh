#!/bin/zsh
# Build apple-notes for the iOS Simulator, wrap the binary in a .app bundle and launch it on a
# booted simulator (default: the first available iPad, for the desktop-width three-column UI).
#   ios/run-sim.sh [device-name]   e.g. ios/run-sim.sh "iPhone 17 Pro"
set -euo pipefail
here=${0:A:h}
root=${here:h}
device=${1:-"iPad Pro 13-inch (M5)"}
app="$root/target/ios-sim/AppleNotes.app"
(cd "$root" && cargo build -p apple-notes --target aarch64-apple-ios-sim)
rm -rf "$app"
mkdir -p "$app"
cp "$root/target/aarch64-apple-ios-sim/debug/apple-notes" "$app/apple-notes"
cp "$here/Info.plist" "$app/Info.plist"
codesign --force --sign - "$app" >/dev/null
udid=$(xcrun simctl list devices available | grep -F "$device (" | head -1 | sed -E 's/.*\(([0-9A-F-]{36})\).*/\1/')
[[ -n "$udid" ]] || { echo "no simulator named $device"; exit 1 }
xcrun simctl boot "$udid" 2>/dev/null || true
xcrun simctl bootstatus "$udid" -b >/dev/null
xcrun simctl install "$udid" "$app"
xcrun simctl launch "$udid" com.example.applenotepro
