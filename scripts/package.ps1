#Requires -Version 7
<#
.SYNOPSIS
Build MUTHUR and package it as muthur-<commit>.zip.

.DESCRIPTION
The package holds only what MUTHUR needs to run: mu-app.exe, workspace\AGENTS.md,
workspace\skills\ (including mu.exe next to SKILL.md), VERSION.txt and THIRD-PARTY-NOTICES.txt.
It contains no projects.yaml or state\; installation is by extracting the zip.
This script writes only under crates\target. CI uses -NoBuild after building and testing.

.PARAMETER NoBuild
Skip cargo build --release; use the exes already in crates\target\release.

.EXAMPLE
pwsh -File scripts\package.ps1
#>
param(
    [switch]$NoBuild
)
$ErrorActionPreference = 'Stop'

$repo = Split-Path -Parent $PSScriptRoot
$runtime = Join-Path $repo 'runtime'
$release = Join-Path $repo 'crates\target\release'
if (-not $NoBuild) {
    $w64 = Join-Path $env:LOCALAPPDATA 'w64devkit\w64devkit\bin'
    if (Test-Path $w64) { $env:PATH = "$w64;$env:PATH" }
    Push-Location (Join-Path $repo 'crates')
    try {
        cargo build --release
        if ($LASTEXITCODE -ne 0) { throw "cargo build --release failed (exit $LASTEXITCODE). No package was produced." }
    } finally { Pop-Location }
}

foreach ($exe in 'mu.exe', 'mu-app.exe') {
    if (-not (Test-Path (Join-Path $release $exe))) { throw "$release\$exe is missing: build first (drop -NoBuild)." }
}

# stage the package: exactly the files MUTHUR needs to run
$head = (git -C $repo rev-parse --short HEAD 2>$null)
if (-not $head) { $head = 'unknown' }
if (git -C $repo status --porcelain 2>$null) { $head = "$head-dirty" }
$pkgRoot = Join-Path $repo 'crates\target\package'
$stage = Join-Path $pkgRoot "muthur-$head"
if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
$sws = Join-Path $stage 'workspace'
New-Item -ItemType Directory -Force -Path $sws | Out-Null
Copy-Item (Join-Path $release 'mu-app.exe') (Join-Path $stage 'mu-app.exe')
Copy-Item (Join-Path $runtime 'AGENTS.md') (Join-Path $sws 'AGENTS.md')
Copy-Item -Recurse (Join-Path $runtime 'skills') (Join-Path $sws 'skills')
Copy-Item (Join-Path $release 'mu.exe') (Join-Path $sws 'skills\mu\mu.exe')
Set-Content -Path (Join-Path $stage 'VERSION.txt') -Value "MUTHUR $head built $(Get-Date -Format s)" -Encoding utf8NoBOM
& (Join-Path $PSScriptRoot 'notices.ps1') -Path (Join-Path $stage 'THIRD-PARTY-NOTICES.txt')

$zipPath = Join-Path $pkgRoot "muthur-$head.zip"
if (Test-Path $zipPath) { Remove-Item -Force $zipPath }
Compress-Archive -Path (Join-Path $stage '*') -DestinationPath $zipPath -CompressionLevel Optimal
Write-Host "Packaged MUTHUR $head"
Write-Host "  zip: $zipPath"
Write-Output $zipPath
