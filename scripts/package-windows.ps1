<#
.SYNOPSIS
  Builds Bytesprawl for Windows and packs it into dist\Bytesprawl-<version>-windows-x64.zip.

.DESCRIPTION
  The release exe is built with the C runtime linked in (+crt-static), so it runs
  on PCs without the Visual C++ Redistributable. That build uses its own target
  folder (target\package), so everyday builds aren't rebuilt.

  The exe is the Rune app (crates/bytesprawl-rune), the one the releases ship,
  renamed Bytesprawl.exe.

  The zip holds Bytesprawl.exe, a short README.txt, LICENSE.txt and
  THIRD-PARTY-LICENSES.txt. Run from anywhere:
    powershell -ExecutionPolicy Bypass -File scripts\package-windows.ps1

.PARAMETER SkipBuild
  Pack the exe from the last packaging build instead of building again.
#>
param([switch]$SkipBuild)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root
# rustup's default location, for shells opened before Rust was installed.
if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) { $env:Path = "$env:USERPROFILE\.cargo\bin;$env:Path" }

$meta = cargo metadata --format-version 1 --no-deps | ConvertFrom-Json
$version = ($meta.packages | Where-Object name -eq 'bytesprawl').version
$target = Join-Path $root 'target\package'
$exe = Join-Path $target 'release\bytesprawl-rune.exe'

if (-not $SkipBuild) {
    $env:RUSTFLAGS = '-C target-feature=+crt-static'
    try {
        cargo build --locked --release -p bytesprawl-rune --target-dir $target
        if ($LASTEXITCODE -ne 0) { throw "cargo build failed ($LASTEXITCODE)" }
    } finally {
        Remove-Item Env:RUSTFLAGS
    }
}
if (-not (Test-Path $exe)) { throw "no build at $exe; run without -SkipBuild" }

# The exe must not need the Visual C++ runtime.
$dumpbin = Get-ChildItem "${env:ProgramFiles}\Microsoft Visual Studio" -Recurse -Filter dumpbin.exe -ErrorAction SilentlyContinue |
    Where-Object FullName -match 'Hostx64\\x64' | Select-Object -First 1 -ExpandProperty FullName
if ($dumpbin) {
    $deps = & $dumpbin /nologo /dependents $exe | Select-String -Pattern 'vcruntime|msvcp|api-ms-win-crt'
    if ($deps) { throw "the exe still depends on the C runtime: $($deps -join ', ')" }
}

$name = "Bytesprawl-$version-windows-x64"
$stage = Join-Path $root "dist\$name"
Remove-Item -Recurse -Force $stage -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $stage | Out-Null
Copy-Item $exe (Join-Path $stage 'Bytesprawl.exe')
Copy-Item (Join-Path $root 'LICENSE') (Join-Path $stage 'LICENSE.txt')
Copy-Item (Join-Path $root 'THIRD-PARTY-LICENSES.txt') $stage
# README.txt: scripts/windows-readme.txt (shared with release-local.sh) with the version filled in.
(Get-Content -Raw (Join-Path $PSScriptRoot 'windows-readme.txt')).Replace('@VERSION@', $version) |
    Set-Content -Encoding utf8 -NoNewline (Join-Path $stage 'README.txt')

$zip = Join-Path $root "dist\$name.zip"
Remove-Item -Force $zip -ErrorAction SilentlyContinue
Compress-Archive -Path "$stage\*" -DestinationPath $zip
$hash = (Get-FileHash -Algorithm SHA256 $zip).Hash.ToLower()
$size = [math]::Round((Get-Item $zip).Length / 1MB, 1)
"Packed $zip ($size MB)"
"SHA-256 $hash"
