#!/bin/zsh
# Build the macOS release binary and wrap it in AppleNotes.app + zip + dmg under dist/.
#   packaging/package-macos.sh
set -euo pipefail
root=${0:A:h:h}
cd "$root"
cargo build --release
app="$root/dist/AppleNotes.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp target/release/apple-notes "$app/Contents/MacOS/apple-notes"
cp packaging/macos/Info.plist "$app/Contents/Info.plist"
# Icon: render an .icns from assets/qnote.png (the app's note icon).
tmp=$(mktemp -d)
mkdir -p "$tmp/AppIcon.iconset"
for sz in 16 32 128 256 512; do
  sips -z $sz $sz assets/qnote.png --out "$tmp/AppIcon.iconset/icon_${sz}x${sz}.png" >/dev/null
  sips -z $((sz*2)) $((sz*2)) assets/qnote.png --out "$tmp/AppIcon.iconset/icon_${sz}x${sz}@2x.png" >/dev/null
done
iconutil -c icns "$tmp/AppIcon.iconset" -o "$app/Contents/Resources/AppIcon.icns"
rm -rf "$tmp"
codesign --force --deep --sign - "$app" >/dev/null
cd dist
rm -f AppleNotes-macOS-arm64.zip AppleNotes-macOS-arm64.dmg
ditto -c -k --sequesterRsrc --keepParent AppleNotes.app AppleNotes-macOS-arm64.zip
hdiutil create -volname "Apple Notes" -srcfolder AppleNotes.app -ov -format UDZO AppleNotes-macOS-arm64.dmg >/dev/null
echo "built dist/AppleNotes-macOS-arm64.zip and dist/AppleNotes-macOS-arm64.dmg"
