# SPDX-License-Identifier: Apache-2.0
#
# Builds the A-VM desktop application and the programs it ships with
# (PHASE5_PLAN.md D12, D12b): the frontend in desktop\ with npm, then the
# release binaries with cargo, copied into dist\a-vm\ - the directory
# layout of the alpha archives, which the end-to-end tests also use.
#
# Needs Node 22 and npm, and Rust with the MSVC toolchain (see docs/DESKTOP.md).
# Usage: powershell -ExecutionPolicy Bypass -File scripts\build-desktop.ps1

$ErrorActionPreference = 'Stop'

$repo = Split-Path -Parent $PSScriptRoot
Push-Location (Join-Path $repo 'desktop')
try {
    & npm ci --ignore-scripts --no-fund
    if ($LASTEXITCODE -ne 0) { throw "npm ci failed with exit code $LASTEXITCODE" }
    & npm run build
    if ($LASTEXITCODE -ne 0) { throw "npm run build failed with exit code $LASTEXITCODE" }
} finally {
    Pop-Location
}

Push-Location $repo
try {
    & cargo build --release -p avm-desktop -p avmd -p avm-cli -p avm-mcp
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed with exit code $LASTEXITCODE" }
} finally {
    Pop-Location
}

$targetRoot = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $repo 'target' }
$target = Join-Path $targetRoot 'release'
$out = Join-Path $repo 'dist\a-vm'
if (Test-Path $out) { Remove-Item -Recurse -Force $out }
New-Item -ItemType Directory -Force $out | Out-Null
foreach ($bin in @('avm-desktop', 'avmd', 'avm', 'avm-mcp')) {
    Copy-Item (Join-Path $target "$bin.exe") $out
}

# noVNC (the console's VNC client, MPL-2.0, not A-VM's code) goes unmodified,
# with its license, into novnc\<version> next to avmd (PHASE5_PLAN.md D4).
# avmd verifies the files against the pinned digest before it serves them.
$version = (Get-Content (Join-Path $repo 'poc\novnc.json') -Raw | ConvertFrom-Json).version
$novnc = if ($env:AVM_NOVNC_DIR) { $env:AVM_NOVNC_DIR } else { Join-Path $env:LOCALAPPDATA "a-vm\novnc\$version" }
if (-not (Test-Path (Join-Path $novnc 'core\rfb.js'))) {
    throw "noVNC $version is not in $novnc; run scripts/fetch-novnc.sh in Git Bash first"
}
New-Item -ItemType Directory -Force (Join-Path $out 'novnc') | Out-Null
Copy-Item -Recurse $novnc (Join-Path $out "novnc\$version")
Write-Output $out
