# SPDX-License-Identifier: Apache-2.0
# Builds and checks wordcount in a Windows guest with the C# compiler of the
# .NET Framework that ships with Windows; exits 0 only if the result matches
# data/expected.txt.
$ErrorActionPreference = 'Stop'
Set-Location -LiteralPath $PSScriptRoot
New-Item -ItemType Directory -Force -Path out | Out-Null
$csc = Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
& $csc /nologo /optimize+ /warnaserror+ /out:out\wordcount.exe src\WordCount.cs > out\build.log 2>&1
if ($LASTEXITCODE -ne 0) {
    [Console]::Error.WriteLine((Get-Content -Raw out\build.log))
    exit 1
}
# cmd.exe redirects the bytes unchanged; PowerShell's pipeline would not.
cmd.exe /d /c "out\wordcount.exe < data\input.txt > out\result.txt"
if ($LASTEXITCODE -ne 0) { exit 1 }
$got = (Get-FileHash -Algorithm SHA256 out\result.txt).Hash
$want = (Get-FileHash -Algorithm SHA256 data\expected.txt).Hash
if ($got -ne $want) {
    [Console]::Error.WriteLine('out\result.txt differs from data\expected.txt')
    exit 1
}
"wordcount: ok ($([Environment]::OSVersion.VersionString))"
