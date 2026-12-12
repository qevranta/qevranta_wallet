# Builds the Tor client (arti) with cargo and stages it for the Windows build.
# Run from the repository root:  .\scripts\fetch-arti.ps1
param(
    [string]$Version = '2.8.0'
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$work = Join-Path $env:TEMP 'qevranta-arti'

cargo install arti --version $Version --locked --features static,onion-service-client --root $work
if ($LASTEXITCODE -ne 0) { throw 'cargo install arti failed' }

$bin  = Join-Path $work 'bin\arti.exe'
$hash = (Get-FileHash -Path $bin -Algorithm SHA256).Hash
Write-Host "arti $Version  SHA256 $hash"
Write-Host 'Record this hash in the release notes.'

$dest = Join-Path $root 'zecnero_wallet_app\windows\bin'
New-Item -ItemType Directory -Force -Path $dest | Out-Null
Copy-Item $bin (Join-Path $dest 'arti.exe') -Force
Write-Host "staged: $dest\arti.exe"