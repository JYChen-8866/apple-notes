# Build + stage the Windows x64 release (portable zip + Inno Setup installer) under dist/.
# Run from a Visual Studio developer shell (rc.exe on PATH for the app icon/manifest) with
# Inno Setup 6 installed:   pwsh packaging\package-windows.ps1
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)
Set-Location $root

cargo build --release
if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }

New-Item -ItemType Directory -Force -Path dist/AppleNotes-Windows-x64 | Out-Null
Copy-Item target/release/apple-notes.exe dist/AppleNotes-Windows-x64/apple-notes.exe -Force
Copy-Item packaging/windows/README.txt dist/AppleNotes-Windows-x64/README.txt -Force
if (Test-Path dist/AppleNotes-Windows-x64.zip) { Remove-Item dist/AppleNotes-Windows-x64.zip }
Compress-Archive -Path dist/AppleNotes-Windows-x64 -DestinationPath dist/AppleNotes-Windows-x64.zip -Force

$v = (Select-String -Path Cargo.toml -Pattern '^version = "([^"]+)"').Matches[0].Groups[1].Value
$iscc = @("C:\Program Files (x86)\Inno Setup 6\ISCC.exe", "C:\Program Files\Inno Setup 6\ISCC.exe") |
    Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $iscc) { throw "Inno Setup 6 (ISCC.exe) not found" }
& $iscc "/DAppVersion=$v" packaging\windows\installer.iss
if ($LASTEXITCODE -ne 0) { throw "ISCC failed" }
Write-Host "built dist/AppleNotes-Windows-x64.zip and dist/AppleNotes-Setup-$v-x64.exe"
