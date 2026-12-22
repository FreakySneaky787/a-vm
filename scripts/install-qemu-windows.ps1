# SPDX-License-Identifier: Apache-2.0
#
# Installs a pinned QEMU for Windows runtime described in poc/qemu-runtime.json
# into A-VM's managed runtime root (%LOCALAPPDATA%\a-vm\runtime\<install_dir_name>).
#
# Steps: download the installer from the manifest URL (https only), verify its
# SHA-512 against the manifest, run it silently (it requires elevation, so
# Windows shows a UAC prompt), then verify qemu-system-x86_64.exe against the
# manifest. avmd re-verifies the full code set before every use.
#
# Usage (Windows PowerShell 5.1 or later):
#   powershell -ExecutionPolicy Bypass -File scripts\install-qemu-windows.ps1
#   ... -Id <manifest id>     pick a specific entry (default: first windows-x86_64 entry)
#   ... -DownloadOnly         download and verify the installer, do not install

[CmdletBinding()]
param(
    [string]$Id,
    [switch]$DownloadOnly
)

$ErrorActionPreference = 'Stop'
# Windows PowerShell 5.1 redraws the Invoke-WebRequest progress bar per chunk,
# which stalls a ~200 MB download for many minutes. Silence it.
$ProgressPreference = 'SilentlyContinue'

$repoRoot = Split-Path -Parent $PSScriptRoot
$manifestPath = Join-Path $repoRoot 'poc\qemu-runtime.json'
$manifest = Get-Content -Raw -Encoding UTF8 $manifestPath | ConvertFrom-Json
if ($manifest.schema -ne 1) { throw "unsupported manifest schema $($manifest.schema)" }

$entries = @($manifest.runtimes | Where-Object { $_.platform -eq 'windows-x86_64' })
if ($Id) { $entries = @($entries | Where-Object { $_.id -eq $Id }) }
if ($entries.Count -eq 0) { throw "no windows-x86_64 manifest entry$(if ($Id) { " with id $Id" })" }
$entry = $entries[0]

$url = $entry.source.url
if (-not $url.StartsWith('https://')) { throw "refusing non-https source URL: $url" }
if ($entry.install_dir_name -notmatch '^[A-Za-z0-9][A-Za-z0-9._-]*$') { throw "invalid install_dir_name" }

$base = Join-Path $env:LOCALAPPDATA 'a-vm'
$downloadDir = Join-Path $base "downloads\$($entry.id)"
$target = Join-Path $base "runtime\$($entry.install_dir_name)"
$installer = Join-Path $downloadDir ([IO.Path]::GetFileName(([Uri]$url).AbsolutePath))

New-Item -ItemType Directory -Force $downloadDir | Out-Null
Write-Host "Runtime : $($entry.id) (QEMU $($entry.version))"
Write-Host "Source  : $url"
Write-Host "License : $($entry.license)"

function Get-Sha512([string]$path) { (Get-FileHash -Algorithm SHA512 $path).Hash.ToLowerInvariant() }

if ((Test-Path $installer) -and ((Get-Sha512 $installer) -eq $entry.source.installer_sha512)) {
    Write-Host "Installer already downloaded and verified: $installer"
} else {
    $partial = "$installer.part"
    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
    Write-Host "Downloading ..."
    Invoke-WebRequest -Uri $url -OutFile $partial -UseBasicParsing
    $actual = Get-Sha512 $partial
    if ($actual -ne $entry.source.installer_sha512) {
        Remove-Item $partial -Force
        throw "SHA-512 mismatch for the installer (got $actual); download discarded"
    }
    Move-Item -Force $partial $installer
    Write-Host "Installer SHA-512 verified."
}

if ($DownloadOnly) { Write-Host "Download only: not installing."; return }

if (Test-Path $target) {
    throw "$target already exists. Remove it first (or use another manifest entry); refusing to overwrite."
}

Write-Host "Installing to $target (confirm the UAC prompt) ..."
$proc = Start-Process -FilePath $installer -ArgumentList '/S', "/D=$target" -Verb RunAs -Wait -PassThru
if ($proc.ExitCode -ne 0) { throw "installer exited with code $($proc.ExitCode)" }

$exe = Join-Path $target 'qemu-system-x86_64.exe'
if (-not (Test-Path $exe)) { throw "installation did not produce $exe" }
$expected = $entry.executables.'qemu-system-x86_64.exe'
$actual = Get-Sha512 $exe
if ($actual -ne $expected) {
    throw "installed qemu-system-x86_64.exe does not match the manifest (got $actual). Do not use $target."
}
Write-Host "Installed and verified: $target"
Write-Host "Next: avm runtime list, then avm doctor"
