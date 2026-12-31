#!/bin/zsh
# Build the macOS release binary and wrap it in AppleNotes.app + zip + a styled dmg under dist/.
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
cp packaging/macos/AppIcon.icns "$app/Contents/Resources/AppIcon.icns"
printf 'APPL????' > "$app/Contents/PkgInfo"
codesign --force --deep --sign - "$app" >/dev/null

cd dist
rm -f AppleNotes-macOS-arm64.zip AppleNotes-macOS-arm64.dmg
ditto -c -k --keepParent AppleNotes.app AppleNotes-macOS-arm64.zip

# ── styled dmg: background picture, the app on the left, Applications on the right ──
stage="$root/dist/.dmg-stage"
rw="$root/dist/.rw.dmg"
rm -rf "$stage" "$rw"
mkdir -p "$stage/.background"
cp -R "$app" "$stage/"
ln -s /Applications "$stage/Applications"
cp "$root/packaging/macos/dmg-background.png" "$stage/.background/background.png"
cp "$root/packaging/macos/dmg-background@2x.png" "$stage/.background/background@2x.png"
cp "$root/packaging/macos/AppIcon.icns" "$stage/.VolumeIcon.icns"

hdiutil create -volname "Apple Notes" -srcfolder "$stage" -ov -format UDRW -fs HFS+ "$rw" >/dev/null 2>&1
# Mount under /Volumes (Finder only sees volumes there); the volume name must be unique.
mnt=$(hdiutil attach -readwrite -noverify -noautoopen "$rw" 2>/dev/null | grep -o '/Volumes/.*' | head -1)
if [ -z "$mnt" ] || [ ! -d "$mnt" ]; then echo "could not mount the dmg image" >&2; exit 1; fi
setfile=$(command -v SetFile || xcrun --find SetFile 2>/dev/null || true)
if [ -n "$setfile" ]; then "$setfile" -a C "$mnt" >/dev/null 2>&1 || true; fi
# Finder window layout (.DS_Store). Needs a GUI session; CI runners have one, and if the
# scripting is refused the dmg is still valid (default icon layout + background file present).
if ! osascript <<'APPLESCRIPT' >/dev/null 2>&1
tell application "Finder"
  tell disk "Apple Notes"
    open
    set current view of container window to icon view
    set toolbar visible of container window to false
    set statusbar visible of container window to false
    set the bounds of container window to {200, 200, 860, 620}
    set viewOptions to the icon view options of container window
    set arrangement of viewOptions to not arranged
    set icon size of viewOptions to 112
    set text size of viewOptions to 13
    set background picture of viewOptions to file ".background:background.png"
    set position of item "AppleNotes.app" of container window to {170, 190}
    set position of item "Applications" of container window to {490, 190}
    close
    open
    update without registering applications
    delay 1
    close
  end tell
end tell
APPLESCRIPT
then
  echo "note: Finder layout scripting unavailable; dmg keeps the default icon layout"
fi
sync
hdiutil detach "$mnt" -quiet 2>/dev/null || hdiutil detach "$mnt" -force -quiet 2>/dev/null || true
hdiutil convert "$rw" -format UDZO -imagekey zlib-level=9 -o "$root/dist/AppleNotes-macOS-arm64.dmg" >/dev/null 2>&1
rm -rf "$stage" "$rw"
echo "built dist/AppleNotes-macOS-arm64.zip and dist/AppleNotes-macOS-arm64.dmg"
