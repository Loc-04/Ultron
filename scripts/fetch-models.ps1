<#
.SYNOPSIS
    Download the offline ASR / TTS models required by Ultron.

.DESCRIPTION
    Ultron runs fully offline: the speech recogniser and the speech
    synthesiser are ONNX models that are *not* stored in the repository
    (444 MB). This script fetches them from Hugging Face into `models/`.

    Models
    ------
    ASR  sherpa-onnx streaming Zipformer (multilingual, vi + en)
         csukuangfj/sherpa-onnx-streaming-zipformer-ar_en_id_ja_ru_th_vi_zh-2025-02-10
    TTS  Piper VITS
         csukuangfj/vits-piper-vi_VN-vais1000-medium   (Vietnamese)
         csukuangfj/vits-piper-en_US-amy-low           (English)

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File scripts\fetch-models.ps1
#>
[CmdletBinding()]
param(
    # Force a re-download even when the file already exists.
    [switch]$Force
)

$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent $PSScriptRoot
$modelsDir = Join-Path $root 'models'
$asrDir = Join-Path $modelsDir 'asr'
$ttsDir = Join-Path $modelsDir 'tts'

foreach ($d in @($modelsDir, $asrDir, $ttsDir)) {
    if (-not (Test-Path $d)) {
        New-Item -ItemType Directory -Path $d -Force | Out-Null
    }
}

$asrBase = 'https://huggingface.co/csukuangfj/sherpa-onnx-streaming-zipformer-ar_en_id_ja_ru_th_vi_zh-2025-02-10/resolve/main'
$ttsViBase = 'https://huggingface.co/csukuangfj/vits-piper-vi_VN-vais1000-medium/resolve/main'
$ttsEnBase = 'https://huggingface.co/csukuangfj/vits-piper-en_US-amy-low/resolve/main'

$downloads = @(
    @{ Url = "$asrBase/encoder-epoch-75-avg-11-chunk-16-left-128.int8.onnx"; Dest = (Join-Path $asrDir 'encoder.onnx') }
    @{ Url = "$asrBase/decoder-epoch-75-avg-11-chunk-16-left-128.onnx"; Dest = (Join-Path $asrDir 'decoder.onnx') }
    @{ Url = "$asrBase/joiner-epoch-75-avg-11-chunk-16-left-128.int8.onnx"; Dest = (Join-Path $asrDir 'joiner.onnx') }
    @{ Url = "$asrBase/tokens.txt"; Dest = (Join-Path $asrDir 'tokens.txt') }
    @{ Url = "$asrBase/bpe.model"; Dest = (Join-Path $asrDir 'bpe.model') }
    @{ Url = "$ttsViBase/vi_VN-vais1000-medium.onnx"; Dest = (Join-Path $ttsDir 'vi_VN-vais1000-medium.onnx') }
    @{ Url = "$ttsViBase/vi_VN-vais1000-medium.onnx.json"; Dest = (Join-Path $ttsDir 'vi_VN-vais1000-medium.onnx.json') }
    @{ Url = "$ttsViBase/tokens.txt"; Dest = (Join-Path $ttsDir 'tokens.txt') }
    @{ Url = "$ttsEnBase/en_US-amy-low.onnx"; Dest = (Join-Path $ttsDir 'en_US-amy-low.onnx') }
    @{ Url = "$ttsEnBase/en_US-amy-low.onnx.json"; Dest = (Join-Path $ttsDir 'en_US-amy-low.onnx.json') }
    @{ Url = "$ttsEnBase/tokens.txt"; Dest = (Join-Path $ttsDir 'en_tokens.txt') }
)

# `curl.exe` is used on purpose: `Invoke-WebRequest` buffers large files in
# memory and frequently stalls on multi-hundred-megabyte downloads.
function Get-File {
    param(
        [string]$Url,
        [string]$Dest,
        [switch]$Force
    )
    if ((Test-Path $Dest) -and -not $Force) {
        $size = [math]::Round((Get-Item $Dest).Length / 1MB, 1)
        Write-Host ("  [skip] {0} ({1} MB) — already present" -f (Split-Path $Dest -Leaf), $size)
        return
    }
    Write-Host ("  [get ] {0}" -f (Split-Path $Dest -Leaf))
    & curl.exe -sS -L --retry 3 --fail -o $Dest $Url
    if ($LASTEXITCODE -ne 0) {
        throw "download failed: $Url"
    }
    $size = [math]::Round((Get-Item $Dest).Length / 1MB, 1)
    Write-Host ("         -> {0} MB" -f $size)
}

Write-Host ''
Write-Host 'ULTRON — fetching offline models' -ForegroundColor Cyan
Write-Host ''

Write-Host '[ASR] streaming Zipformer (Vietnamese + English)'
foreach ($d in $downloads | Where-Object { $_.Url -like "$asrBase*" }) {
    Get-File -Url $d.Url -Dest $d.Dest -Force:$Force
}

Write-Host ''
Write-Host '[TTS] Piper VITS'
foreach ($d in $downloads | Where-Object { $_.Url -notlike "$asrBase*" }) {
    Get-File -Url $d.Url -Dest $d.Dest -Force:$Force
}

$total = [math]::Round((Get-ChildItem $modelsDir -Recurse -File | Measure-Object Length -Sum).Sum / 1MB, 1)
Write-Host ''
Write-Host ("Done. {0} MB of models in {1}" -f $total, $modelsDir) -ForegroundColor Green
Write-Host 'Run `ultron.exe --self-test` to verify the installation.' -ForegroundColor Green
Write-Host ''
