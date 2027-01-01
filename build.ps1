$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent $MyInvocation.MyCommand.Path
$rustDir = Join-Path $root 'qr-hub'
$distDir = Join-Path $root 'dist'
$outExe = Join-Path $distDir 'PostalAce.exe'

$cargoBin = Join-Path $env:USERPROFILE '.cargo\bin'
$mingwBin = Join-Path $env:LOCALAPPDATA 'llvm-mingw\bin'
if (Test-Path $cargoBin) { $env:PATH = "$cargoBin;$env:PATH" }
if (Test-Path $mingwBin) { $env:PATH = "$mingwBin;$env:PATH" }

if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    throw "Rust cargo toolchain not found on PATH."
}

New-Item -ItemType Directory -Force -Path $distDir | Out-Null

Push-Location $rustDir
try {
    Write-Host "Running PostalAce unit tests..."
    & cargo test
    if ($LASTEXITCODE -ne 0) {
        throw "cargo test failed with exit code $LASTEXITCODE"
    }

    Write-Host "Building PostalAce.exe (release)..."
    & cargo build --release
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build --release failed with exit code $LASTEXITCODE"
    }

    $builtExe = Join-Path $rustDir 'target\release\PostalAce.exe'
    Copy-Item -Force $builtExe $outExe
}
finally {
    Pop-Location
}

$fi = Get-Item $outExe
Write-Host "Built: $($fi.FullName) ($($fi.Length) bytes)"
