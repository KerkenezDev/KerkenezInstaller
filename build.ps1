param(
    [string]$OutDir = (Join-Path $env:LOCALAPPDATA 'Programs\Kerkenez\KerkenezInstaller')
)
$ErrorActionPreference = 'Stop'

Push-Location $PSScriptRoot
try {
    $hasMsvc = $false
    try {
        $toolchains = rustup toolchain list 2>$null
        if ($toolchains -match 'stable-x86_64-pc-windows-msvc') { $hasMsvc = $true }
    } catch {}

    if ($hasMsvc) {
        cargo +stable-x86_64-pc-windows-msvc build --release
    } else {
        cargo build --release
    }
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

    New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
    Copy-Item 'target\release\KerkenezInstaller.exe' -Destination (Join-Path $OutDir 'KerkenezInstaller.exe') -Force
} finally {
    Pop-Location
}
