# Build the Windows installer with the Explorer shell extensions in it.
#
# Two artifacts have to exist before the bundler runs, and neither is
# something Tauri knows about:
#
#   hephaestus_explorer.dll   the thumbnail and preview handlers
#   (the installer hook)      packaging/installer-hooks.nsh, which regsvr32s it
#
# `packaging/bundle-windows.conf.json` maps the DLL into the install directory
# and points NSIS at the hook. It is passed to the bundler here rather than
# named `tauri.windows.conf.json`, which Tauri would merge into *every* Windows
# build: declaring a resource that does not exist yet is a hard error, so that
# spelling made `cargo build` fail until the DLL had been built. The DLL has to
# be built for the same architecture as the Explorer that will load it.
#
#   .\package-windows.ps1
#
# Only x86_64-pc-windows-msvc is accepted for -Target; anything else is an error.
#
# UNTESTED. Nobody has run a Windows build; this is written from the config
# schema. See ../hephaestus-explorer/AGENTS.md.

param(
    [string]$Target = "x86_64-pc-windows-msvc",
    [string]$Bundles = "nsis"
)

$ErrorActionPreference = "Stop"
Set-Location $PSScriptRoot

# The NSIS hook registers the x64 DLL through the 64-bit regsvr32.
if ($Target -ne "x86_64-pc-windows-msvc") {
    throw "-Target $Target is not supported: the installer registers the x86_64 shell extension DLL. Only x86_64-pc-windows-msvc is."
}

# `$ErrorActionPreference` does not cover native commands on PS 5.1.
function Assert-Native([string]$What) {
    if ($LASTEXITCODE -ne 0) {
        throw "$What failed with exit code $LASTEXITCODE"
    }
}

Write-Host "==> building the shell extensions ($Target)"
Push-Location ../hephaestus-explorer
try {
    cargo build --release --target $Target
    Assert-Native "cargo build (hephaestus-explorer)"
} finally {
    Pop-Location
}

Write-Host "==> cargo tauri build --bundles $Bundles --target $Target"
cargo tauri build --bundles $Bundles --target $Target --config packaging/bundle-windows.conf.json
Assert-Native "cargo tauri build"

Write-Host @"

==> after installing:

  The installer runs regsvr32 itself (see packaging/installer-hooks.nsh), but
  Explorer caches handlers hard. To see thumbnails and the preview pane:

    taskkill /f /im explorer.exe ; start explorer.exe
    # thumbnails additionally cache per file:
    del /q %LocalAppData%\Microsoft\Windows\Explorer\thumbcache_*.db

  Alt+P toggles the preview pane. If nothing appears, work through
  "What to check first" in ../hephaestus-explorer/AGENTS.md.
"@
