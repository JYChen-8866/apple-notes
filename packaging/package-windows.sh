#!/bin/zsh
# Cross-compile the Windows x64 binary with cargo-xwin (MSVC toolchain + Windows SDK) and zip it.
# Needs: rustup target add x86_64-pc-windows-msvc, cargo-xwin (`cargo install cargo-xwin`).
#   packaging/package-windows.sh
set -euo pipefail
root=${0:A:h:h}
cd "$root"
# gpui embeds a Windows manifest with llvm-rc; use it when installed, otherwise the stub
# (empty resource archive, the app works the same minus the manifest).
if ! command -v llvm-rc >/dev/null 2>&1; then
  export RC="$root/packaging/llvm-rc-stub"
fi
cargo xwin build --release --target x86_64-pc-windows-msvc
mkdir -p dist/AppleNotes-Windows-x64
cp target/x86_64-pc-windows-msvc/release/apple-notes.exe dist/AppleNotes-Windows-x64/apple-notes.exe
cat > dist/AppleNotes-Windows-x64/README.txt <<'TXT'
Apple Notes (备忘录) — Windows x64
Run apple-notes.exe. Notes are plain .md files; the default library is under Documents/Apple Notes 原型库.
AI 助手 config lives in <library>/.conf/ai.json (provider / base_url / model / api_key).
TXT
(cd dist && rm -f AppleNotes-Windows-x64.zip && zip -qr AppleNotes-Windows-x64.zip AppleNotes-Windows-x64)
echo "built dist/AppleNotes-Windows-x64.zip"
