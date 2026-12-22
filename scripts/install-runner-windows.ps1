# SPDX-License-Identifier: Apache-2.0
#
# Sets up GitHub's self-hosted runner for A-VM on a Windows host
# (ADR-0030, docs/GITHUB_ACTIONS.md). Run it yourself, as the account the
# runner will run as; it is not part of A-VM and nothing in A-VM runs it.
#
# Steps:
#   1. Refuse a public repository (ADR-0030 D2).
#   2. Download the pinned runner (https, github.com) and verify its SHA-256
#      against the value pinned here, which GitHub publishes in the release
#      notes. The runner later updates itself: that is GitHub's software,
#      outside A-VM's manifests.
#   3. Register it for the repository with labels self-hosted, Windows, X64
#      and a-vm. The registration token comes from `gh` and is never printed.
#   4. Give its jobs CI's own A-VM directories (D7) in the runner's .env:
#      AVM_DATA_DIR, AVM_RUNTIME_DIR, and AVM_CLI = <CiRoot>\bin\avm.exe
#      (put avm.exe and avmd.exe there), which A-VM's action uses.
#
# Usage (Windows PowerShell 5.1 or later, with `gh` logged in):
#   powershell -ExecutionPolicy Bypass -File scripts\install-runner-windows.ps1 -Repo owner/name -CiRoot D:\a-vm-ci
# Then start it with <CiRoot>\runner\run.cmd (see the documentation for
# starting it at logon).

[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$Repo,
    [string]$CiRoot = (Join-Path $env:USERPROFILE 'a-vm-ci'),
    [string]$Name = "$($env:COMPUTERNAME.ToLower())-windows",
    [string]$Version = '2.339.1',
    [string]$Sha256 = 'f9db00513c1fd98332b2a58c3a4ddc9598074e90f729f465c71a3057048ec54d'
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

if ($Repo -notmatch '^[A-Za-z0-9-]+/[A-Za-z0-9._-]+$') { throw "-Repo must be owner/name, got '$Repo'" }
if (-not (Get-Command gh -ErrorAction SilentlyContinue)) { throw 'gh (GitHub CLI) is not on PATH' }

# 1. Private repositories only.
$private = gh repo view $Repo --json isPrivate --jq .isPrivate
if ($LASTEXITCODE -ne 0) { throw "cannot read repository $Repo with gh" }
if ($private -ne 'true') {
    throw "$Repo is public. A-VM's runner is for private repositories only: a workflow's steps run on this host (docs/GITHUB_ACTIONS.md)."
}

$runnerDir = Join-Path $CiRoot 'runner'
$dataDir = Join-Path $CiRoot 'data'
$binDir = Join-Path $CiRoot 'bin'
# Short: AF_UNIX socket paths below it are limited to 100 bytes.
$runtimeDir = Join-Path $env:TEMP 'avm-ci'
foreach ($d in @($runnerDir, $dataDir, $binDir)) { New-Item -ItemType Directory -Force $d | Out-Null }

if (Test-Path (Join-Path $runnerDir '.runner')) {
    Write-Output "A runner is already configured in $runnerDir; only its environment is updated."
} else {
    # 2. Download and verify.
    $zipName = "actions-runner-win-x64-$Version.zip"
    $url = "https://github.com/actions/runner/releases/download/v$Version/$zipName"
    $zip = Join-Path $CiRoot $zipName
    Write-Output "Downloading $url"
    Invoke-WebRequest -UseBasicParsing -Uri $url -OutFile $zip
    $actual = (Get-FileHash -Algorithm SHA256 $zip).Hash.ToLower()
    if ($actual -ne $Sha256.ToLower()) {
        Remove-Item -Force $zip
        throw "SHA-256 mismatch for ${zipName}: expected $Sha256, got $actual. Nothing was installed."
    }
    Write-Output "SHA-256 ok: $actual"
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    [System.IO.Compression.ZipFile]::ExtractToDirectory($zip, $runnerDir)
    Remove-Item -Force $zip

    # 3. Register. The token is short-lived and never shown.
    $token = gh api -X POST "repos/$Repo/actions/runners/registration-token" --jq .token
    if ($LASTEXITCODE -ne 0 -or -not $token) { throw 'cannot get a registration token with gh (repository admin rights needed)' }
    Push-Location $runnerDir
    try {
        & .\config.cmd --unattended --url "https://github.com/$Repo" --token $token --name $Name --labels a-vm --work _work --replace
        if ($LASTEXITCODE -ne 0) { throw "config.cmd failed with exit code $LASTEXITCODE" }
    } finally {
        $token = $null
        Pop-Location
    }
}

# 4. CI's own A-VM directories for every job of this runner.
$utf8 = New-Object System.Text.UTF8Encoding $false
$envFile = Join-Path $runnerDir '.env'
$lines = @()
if (Test-Path $envFile) {
    $lines = @(Get-Content $envFile | Where-Object { $_ -notmatch '^(AVM_DATA_DIR|AVM_RUNTIME_DIR|AVM_CLI)=' })
}
$avmCli = Join-Path $binDir 'avm.exe'
$lines += @("AVM_DATA_DIR=$dataDir", "AVM_RUNTIME_DIR=$runtimeDir", "AVM_CLI=$avmCli")
[IO.File]::WriteAllText($envFile, (($lines -join "`r`n") + "`r`n"), $utf8)

Write-Output ''
Write-Output "Runner '$Name' for $Repo is set up in $runnerDir."
Write-Output "  AVM_DATA_DIR    = $dataDir"
Write-Output "  AVM_RUNTIME_DIR = $runtimeDir"
Write-Output "  AVM_CLI         = $avmCli (put avm.exe and avmd.exe in $binDir)"
Write-Output "Start it with: & '$runnerDir\run.cmd'"
