# SPDX-License-Identifier: Apache-2.0
#
# Builds the Windows release archive (docs/ALPHA_PLAN.md, slice 3):
# dist\release\a-vm-<version>-windows-x86_64.zip and its .sha256 file.
# The archive holds dist\a-vm\ from scripts\build-desktop.ps1 plus LICENSE,
# NOTICE, THIRD_PARTY_NOTICES.md, THIRD_PARTY_LICENSES.txt and INSTALL.md,
# under a-vm-<version>\.
#
# Needs Python 3 as `py -3` besides the tools of build-desktop.ps1.
# Usage: powershell -ExecutionPolicy Bypass -File scripts\package-release.ps1

$ErrorActionPreference = 'Stop'

$repo = Split-Path -Parent $PSScriptRoot
Push-Location $repo
try {
    $status = & git status --porcelain
    if ($LASTEXITCODE -ne 0) { throw "git status failed with exit code $LASTEXITCODE" }
    if ($status) { throw 'the working tree has changes; release archives are built from a clean commit' }
    $version = (Select-String -Path 'Cargo.toml' -Pattern '^version = "(.*)"$' | Select-Object -First 1).Matches[0].Groups[1].Value

    # The check reads the installed npm packages, which a fresh clone lacks.
    Push-Location desktop
    try {
        & npm ci --ignore-scripts --no-fund
        if ($LASTEXITCODE -ne 0) { throw "npm ci failed with exit code $LASTEXITCODE" }
    } finally {
        Pop-Location
    }
    & py -3 -I scripts\third_party.py check
    if ($LASTEXITCODE -ne 0) { throw "third_party.py check failed with exit code $LASTEXITCODE" }

    # rustc writes source paths into the programs (panic messages). They get
    # neutral prefixes, so the archive does not name the builder's profile.
    $cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
    $sysroot = & rustc --print sysroot
    if ($LASTEXITCODE -ne 0) { throw "rustc --print sysroot failed with exit code $LASTEXITCODE" }
    $env:CARGO_ENCODED_RUSTFLAGS = @(
        "--remap-path-prefix=$cargoHome=/cargo",
        "--remap-path-prefix=$sysroot=/rust",
        "--remap-path-prefix=$repo=/a-vm"
    ) -join [char]0x1f
    & powershell -ExecutionPolicy Bypass -File scripts\build-desktop.ps1
    if ($LASTEXITCODE -ne 0) { throw "build-desktop.ps1 failed with exit code $LASTEXITCODE" }

    $name = "a-vm-$version"
    $release = Join-Path $repo 'dist\release'
    $stage = Join-Path $release $name
    if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
    New-Item -ItemType Directory -Force $stage | Out-Null
    Copy-Item -Recurse (Join-Path $repo 'dist\a-vm\*') $stage
    foreach ($f in @('LICENSE', 'NOTICE', 'THIRD_PARTY_NOTICES.md')) { Copy-Item $f $stage }
    Copy-Item 'docs\INSTALL.md' (Join-Path $stage 'INSTALL.md')
    $novncVersion = (Get-Content 'poc\novnc.json' -Raw | ConvertFrom-Json).version
    & py -3 -I scripts\third_party.py licenses (Join-Path $stage 'THIRD_PARTY_LICENSES.txt') (Join-Path $stage "novnc\$novncVersion")
    if ($LASTEXITCODE -ne 0) { throw "third_party.py licenses failed with exit code $LASTEXITCODE" }
    $commit = & git rev-parse HEAD
    Set-Content -Path (Join-Path $stage 'COMMIT') -Value $commit -Encoding ascii
    & py -3 -I scripts\check_release.py $stage $cargoHome $sysroot
    if ($LASTEXITCODE -ne 0) { throw 'the archive would name a directory of this machine' }

    $archive = "$name-windows-x86_64.zip"
    $zip = Join-Path $release $archive
    if (Test-Path $zip) { Remove-Item -Force $zip }
    # Not Compress-Archive: under Windows PowerShell 5.1 it writes "\" into
    # the entry names, which the zip format forbids and some tools take
    # literally.
    & py -3 -I -m zipfile -c $zip $stage
    if ($LASTEXITCODE -ne 0) { throw "writing the zip failed with exit code $LASTEXITCODE" }
    Remove-Item -Recurse -Force $stage
    $hash = (Get-FileHash -Algorithm SHA256 $zip).Hash.ToLowerInvariant()
    # The sha256sum format, so `sha256sum -c` checks it on any host.
    [System.IO.File]::WriteAllText("$zip.sha256", "$hash  $archive`n")
    Write-Output $zip
    Write-Output "$hash  $archive"
} finally {
    Pop-Location
}
