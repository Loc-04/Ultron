<#
.SYNOPSIS
    Download the offline ASR / TTS models required by Ultron.

.DESCRIPTION
    Speech inference runs offline after installation. Models are not stored
    in the repository. This script downloads them from Hugging Face into
    <DataDir>/models (ULTRON_HOME or repository data/ by default).
    Live web search still requires network access.

    Models
    ------
    ASR  sherpa-onnx streaming Zipformer (English only)
         csukuangfj/sherpa-onnx-streaming-zipformer-en-2023-06-26
    TTS  Piper VITS — English voice only
         csukuangfj/vits-piper-en_US-amy-low

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File scripts\fetch-models.ps1
#>
[CmdletBinding()]
param(
    # Force a re-download even when the file already exists.
    [switch]$Force,
    [string]$DataDir = $env:ULTRON_HOME
)

$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent $PSScriptRoot
if (-not $DataDir) { $DataDir = Join-Path $root 'data' }
$modelsDir = Join-Path $DataDir 'models'
$asrDir = Join-Path $modelsDir 'asr'
$ttsDir = Join-Path $modelsDir 'tts'

foreach ($d in @($modelsDir, $asrDir, $ttsDir)) {
    if (-not (Test-Path $d)) {
        New-Item -ItemType Directory -Path $d -Force | Out-Null
    }
}

$asrBase = 'https://huggingface.co/csukuangfj/sherpa-onnx-streaming-zipformer-en-2023-06-26/resolve/main'
$ttsEnBase = 'https://huggingface.co/csukuangfj/vits-piper-en_US-amy-low/resolve/main'

$downloads = @(
    @{ Kind = 'ASR'; Url = "$asrBase/encoder-epoch-99-avg-1-chunk-16-left-128.int8.onnx"; Dest = (Join-Path $asrDir 'encoder.onnx') }
    @{ Kind = 'ASR'; Url = "$asrBase/decoder-epoch-99-avg-1-chunk-16-left-128.int8.onnx"; Dest = (Join-Path $asrDir 'decoder.onnx') }
    @{ Kind = 'ASR'; Url = "$asrBase/joiner-epoch-99-avg-1-chunk-16-left-128.int8.onnx"; Dest = (Join-Path $asrDir 'joiner.onnx') }
    @{ Kind = 'ASR'; Url = "$asrBase/tokens.txt"; Dest = (Join-Path $asrDir 'tokens.txt') }
    @{ Kind = 'ASR'; Url = "$asrBase/bpe.model"; Dest = (Join-Path $asrDir 'bpe.model') }
    @{ Kind = 'TTS'; Url = "$ttsEnBase/en_US-amy-low.onnx"; Dest = (Join-Path $ttsDir 'en_US-amy-low.onnx') }
    @{ Kind = 'TTS'; Url = "$ttsEnBase/en_US-amy-low.onnx.json"; Dest = (Join-Path $ttsDir 'en_US-amy-low.onnx.json') }
    @{ Kind = 'TTS'; Url = "$ttsEnBase/tokens.txt"; Dest = (Join-Path $ttsDir 'en_tokens.txt') }
)

# `curl.exe` is used on purpose: `Invoke-WebRequest` buffers large files in
# memory and frequently stalls on multi-hundred-megabyte downloads.
function Get-File {
    param(
        [string]$Url,
        [string]$Dest,
        [switch]$Force
    )
    if ((Test-Path $Dest) -and (Get-Item $Dest).Length -gt 0 -and -not $Force) {
        $size = [math]::Round((Get-Item $Dest).Length / 1MB, 1)
        Write-Host ("  [skip] {0} ({1} MB) — already present" -f (Split-Path $Dest -Leaf), $size)
        return
    }
    Write-Host ("  [get ] {0}" -f (Split-Path $Dest -Leaf))
    $partial = "$Dest.partial"
    & curl.exe -sS -L --retry 3 --fail -o $partial $Url
    if ($LASTEXITCODE -ne 0 -or -not (Test-Path $partial) -or (Get-Item $partial).Length -eq 0) {
        throw "download failed: $Url (incomplete file: $partial)"
    }
    Move-Item -LiteralPath $partial -Destination $Dest -Force
    $size = [math]::Round((Get-Item $Dest).Length / 1MB, 1)
    Write-Host ("         -> {0} MB" -f $size)
}

Write-Host ''
Write-Host 'ULTRON — fetching offline models' -ForegroundColor Cyan
Write-Host ''

Write-Host '[ASR] streaming Zipformer (English only)'
foreach ($d in $downloads | Where-Object { $_.Kind -eq 'ASR' }) {
    Get-File -Url $d.Url -Dest $d.Dest -Force:$Force
}

Write-Host ''
Write-Host '[TTS] Piper VITS — English'
foreach ($d in $downloads | Where-Object { $_.Kind -eq 'TTS' }) {
    Get-File -Url $d.Url -Dest $d.Dest -Force:$Force
}

$total = [math]::Round((Get-ChildItem $modelsDir -Recurse -File | Measure-Object Length -Sum).Sum / 1MB, 1)
Write-Host ''
Write-Host ("Done. {0} MB of models in {1}" -f $total, $modelsDir) -ForegroundColor Green
Write-Host 'Run `ultron.exe --self-test` to verify the installation.' -ForegroundColor Green
Write-Host ''
