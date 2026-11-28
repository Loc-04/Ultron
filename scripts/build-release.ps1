<#
.SYNOPSIS
    Build the Windows release and assemble a distributable bundle.

.DESCRIPTION
    Produces `dist/Ultron-<version>-win64/` containing:

        ultron.exe            the GUI + CLI binary
        models/               the offline ASR / TTS models (444 MB)
        scripts/fetch-models.ps1
        README.md
        LICENSE

    The folder can be zipped and uploaded as a GitHub Release asset.

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File scripts\build-release.ps1
#>
[CmdletBinding()]
param(
    # Skip the model download (models must already be present).
    [switch]$SkipModels
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$proj = Join-Path $root 'ultron'
$dist = Join-Path $root 'dist'

$version = (Select-String -Path (Join-Path $proj 'Cargo.toml') -Pattern '^version\s*=\s*"(.+?)"').Matches[0].Groups[1].Value
$stage = Join-Path $dist "Ultron-$version-win64"

Write-Host ''
Write-Host "ULTRON — building $version" -ForegroundColor Cyan
Write-Host ''

Write-Host '[1/4] cargo build --release'
Push-Location $proj
try {
    $env:Path = "$env:USERPROFILE\.cargo\bin;$env:Path"
    & cargo build --release
    if ($LASTEXITCODE -ne 0) { throw 'cargo build failed' }
} finally {
    Pop-Location
}

Write-Host '[2/4] staging files'
if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }
New-Item -ItemType Directory -Path $stage -Force | Out-Null

Copy-Item (Join-Path $proj 'target\release\ultron.exe') $stage -Force
New-Item -ItemType Directory -Path (Join-Path $stage 'scripts') -Force | Out-Null
Copy-Item (Join-Path $root 'scripts\fetch-models.ps1') (Join-Path $stage 'scripts') -Force
foreach ($f in @('README.md', 'LICENSE')) {
    $p = Join-Path $root $f
    if (Test-Path $p) { Copy-Item $p $stage -Force }
}

Write-Host '[3/4] models'
if (-not $SkipModels) {
    & (Join-Path $root 'scripts\fetch-models.ps1')
} elseif (-not (Test-Path (Join-Path $root 'models'))) {
    throw 'SkipModels was given but models/ does not exist'
}
if (Test-Path (Join-Path $root 'models')) {
    Copy-Item (Join-Path $root 'models') $stage -Recurse -Force
}

Write-Host '[4/4] checksums'
$exe = Get-Item (Join-Path $stage 'ultron.exe')
$hash = (Get-FileHash $exe.FullName -Algorithm SHA256).Hash.ToLower()
$hash | Set-Content (Join-Path $stage 'ultron.exe.sha256') -Encoding ascii
$sizeMb = [math]::Round($exe.Length / 1MB, 1)
Write-Host ("  ultron.exe  {0} MB  sha256={1}" -f $sizeMb, $hash)

$zip = Join-Path $dist "Ultron-$version-win64.zip"
if (Test-Path $zip) { Remove-Item $zip -Force }
Compress-Archive -Path $stage -DestinationPath $zip -CompressionLevel Optimal
$zipMb = [math]::Round((Get-Item $zip).Length / 1MB, 1)
Write-Host ("  bundle      {0} MB  -> {1}" -f $zipMb, $zip)

Write-Host ''
Write-Host ("Ready: {0}" -f $zip) -ForegroundColor Green
Write-Host ''
