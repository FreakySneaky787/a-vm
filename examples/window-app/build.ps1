# SPDX-License-Identifier: Apache-2.0
# Builds the program with the C# compiler of the .NET Framework that ships
# with Windows.
Set-Location -LiteralPath $PSScriptRoot
New-Item -ItemType Directory -Force -Path out | Out-Null
$csc = Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
& $csc /nologo /target:winexe /warnaserror+ /out:out\todo.exe src\Todo.cs
exit $LASTEXITCODE
