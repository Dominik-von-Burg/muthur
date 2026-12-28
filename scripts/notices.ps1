#Requires -Version 7
<#
.SYNOPSIS
Write the licences of everything built into the two exes to one text file (package.ps1 puts it into the zip).

.DESCRIPTION
Reads the crates from cargo and their licence files from cargo's download folder. A crate that ships no licence file is
listed with its licence and address.
#>
param([Parameter(Mandatory)][string]$Path)
$ErrorActionPreference = 'Stop'
$target = 'x86_64-pc-windows-gnu'
Push-Location (Join-Path (Split-Path -Parent $PSScriptRoot) 'crates')
try {
    $used = cargo tree --locked -e normal --target $target --prefix none -f '{p}' -p mu -p mu-app
    if ($LASTEXITCODE -ne 0) { throw 'cargo tree failed: no licence notices were written.' }
    $meta = cargo metadata --locked --format-version 1 --filter-platform $target | ConvertFrom-Json -Depth 100
    if ($LASTEXITCODE -ne 0) { throw 'cargo metadata failed: no licence notices were written.' }
} finally { Pop-Location }

$names = $used | ForEach-Object { ($_ -split ' ')[0..1] -join ' ' } | Sort-Object -Unique
$texts = [ordered]@{}   # licence text -> crates that ship it
$without = @(); $count = 0
foreach ($p in $meta.packages | Where-Object { $_.source -and "$($_.name) v$($_.version)" -in $names } | Sort-Object name, version) {
    $count++; $crate = "$($p.name) $($p.version) ($($p.license))"
    $files = Get-ChildItem (Split-Path -Parent $p.manifest_path) -File -Recurse -Depth 2 | Where-Object Name -match '^(licen[cs]e|copying|notice|unlicense|ofl|ufl)'
    if (-not $files) { $without += "$crate $($p.repository)" }
    foreach ($f in $files) {
        $text = (Get-Content -Raw $f.FullName).Replace("`r`n", "`n").Trim()
        if (-not $texts.Contains($text)) { $texts[$text] = @() }
        if ($crate -notin $texts[$text]) { $texts[$text] += $crate }
    }
}
$line = '=' * 80
$out = @('MUTHUR contains the following software of others. Each is under its own licence.', 'It is built with Rust, whose standard library is under MIT or Apache-2.0 (https://www.rust-lang.org).')
foreach ($t in $texts.Keys) { $out += '', $line, ($texts[$t] -join "`n"), $line, '', $t }
if ($without) { $out += '', $line, 'Without a licence file of their own:', ($without -join "`n") }
Set-Content -Path $Path -Value ($out -join "`n") -Encoding utf8NoBOM
Write-Host "Licence notices: $count crates, $($texts.Count) texts, $($without.Count) without a file"
