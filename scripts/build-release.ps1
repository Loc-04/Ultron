<#
.SYNOPSIS
    Build the Windows release and assemble a distributable bundle.

.DESCRIPTION
    Produces `dist/Ultron-<version>-win64/` containing:

        ultron.exe            the GUI + CLI binary
        models/               the offline ASR / TTS models (130 MB)
        README.md
        LICENSE

    The folder can be zipped and uploaded as a GitHub Release asset.

.PARAMETER SkipModels
    Do not run the model download; the models must already be present.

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

Write-Host '[1/5] cargo build --release'
Push-Location $proj
try {
    $env:Path = "$env:USERPROFILE\.cargo\bin;$env:Path"

    # `piper-phonemize` 1.6.1 bakes the espeak-ng data into the binary:
    #
    #     const ESPEAK_NG_DATA_BZ2: &[u8] = include_bytes!(env!("ESPEAK_NG_DATA_PATH"));
    #
    # `env!()` is resolved when the crate is compiled. The crate's own build
    # script exports the variable — but only if the archive already exists,
    # and the archive is downloaded by `piper-phonemize-sys`, which cargo may
    # compile *after* the parent crate. On a cold build the parent then fails:
    #
    #     error: environment variable `ESPEAK_NG_DATA_PATH` not defined at compile time
    #
    # So the build runs twice: the first pass compiles `piper-phonemize-sys`
    # (which downloads the archive into its OUT_DIR), the second pass points
    # `ESPEAK_NG_DATA_PATH` at that file and finishes the job. The second
    # pass reuses every artefact from the first.
    & cargo build --release --locked 2>&1 | Tee-Object -Variable buildLog
    if ($LASTEXITCODE -ne 0) {
        if ($buildLog -match 'ESPEAK_NG_DATA_PATH') {
            Write-Host '  the espeak-ng data was not ready yet; retrying with it' -ForegroundColor Yellow
            $archive = Get-ChildItem -Path (Join-Path $root 'ultron\target') `
                -Recurse -Filter 'espeak-ng-data.tar.bz2' -ErrorAction SilentlyContinue |
                Select-Object -First 1
            if (-not $archive) {
                throw 'the build needs the espeak-ng data archive, but it could not be found'
            }
            Write-Host ("  espeak-ng data: {0}" -f $archive.FullName)
            $env:ESPEAK_NG_DATA_PATH = $archive.FullName
            & cargo build --release --locked
            if ($LASTEXITCODE -ne 0) { throw 'cargo build failed' }
        } else {
            throw 'cargo build failed'
        }
    }
} finally {
    Pop-Location
}

Write-Host '[2/5] staging files'
if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }
New-Item -ItemType Directory -Path $stage -Force | Out-Null

Copy-Item (Join-Path $proj 'target\release\ultron.exe') $stage -Force
# The model-fetch script is deliberately *not* bundled. The bundle already
# contains the models themselves, and `fetch-models.ps1` needs network access
# to HuggingFace — which is unreachable or blocked on plenty of networks. A
# bundled script that cannot work is worse than no script at all.
foreach ($f in @('README.md', 'LICENSE')) {
    $p = Join-Path $root $f
    if (Test-Path $p) { Copy-Item $p $stage -Force }
}

Write-Host '[3/5] models'
if (-not $SkipModels) {
    & (Join-Path $root 'scripts\fetch-models.ps1')
} elseif (-not (Test-Path (Join-Path $root 'models'))) {
    throw 'SkipModels was given but models/ does not exist'
}
if (Test-Path (Join-Path $root 'models')) {
    Copy-Item (Join-Path $root 'models') $stage -Recurse -Force
}

Write-Host '[4/5] verifying the bundle'
# Fail the build here rather than shipping a bundle that a user cannot run.
# Every check below corresponds to a problem that has actually bitten this
# project at least once.
$required = @(
    'ultron.exe',
    'models\asr\encoder.onnx',
    'models\asr\decoder.onnx',
    'models\asr\joiner.onnx',
    'models\asr\tokens.txt',
    'models\tts\en_US-amy-low.onnx',
    'models\tts\en_US-amy-low.onnx.json',
    'models\tts\en_tokens.txt'
)
$missing = @()
foreach ($r in $required) {
    if (-not (Test-Path (Join-Path $stage $r))) { $missing += $r }
}
if ($missing.Count -gt 0) {
    throw "the bundle is incomplete, missing:`n  - $($missing -join "`n  - ")"
}
Write-Host '  all required files present'

# The MSVC runtime must be linked statically, otherwise a user without
# Visual Studio gets a missing-DLL error on launch.
$dumpbin = Get-ChildItem 'C:\Program Files*\Microsoft Visual Studio' -Recurse -Filter dumpbin.exe -ErrorAction SilentlyContinue |
    Select-Object -First 1
if ($dumpbin) {
    $imports = & $dumpbin.FullName /dependents (Join-Path $stage 'ultron.exe') 2>$null | Out-String
    $dynamic = @('VCRUNTIME140.dll', 'VCRUNTIME140_1.dll', 'MSVCP140.dll') |
        Where-Object { $imports -match [regex]::Escape($_) }
    if ($dynamic) {
        throw "the MSVC runtime is not linked statically; the executable still imports $($dynamic -join ', ')"
    }
    Write-Host '  the MSVC runtime is statically linked'
} else {
    Write-Warning 'dumpbin was not found, so the static-CRT check was skipped'
}

Write-Host '[5/5] checksums'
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
