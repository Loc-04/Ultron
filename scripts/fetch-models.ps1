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

# Ask the server for the expected size of the remote object. Hugging Face
# answers a HEAD on `resolve/main/<file>` with a redirect to the CDN; the
# final response carries `content-length`, and the redirect itself carries
# `x-linked-size`. Both are followed, so the value is the true payload size.
# Returns $null when the server does not expose a usable size.
function Get-RemoteSize {
    param([string]$Url)

    $headers = & curl.exe -sSIL --max-time 60 $Url 2>&1 | Out-String
    if ($LASTEXITCODE -ne 0) {
        Write-Host ("         ! HEAD failed for {0} — size unknown" -f $Url) -ForegroundColor Yellow
        return $null
    }

    $linked = [regex]::Matches($headers, '(?im)^x-linked-size:\s*(\d+)\s*$')
    if ($linked.Count -gt 0) {
        return [int64]$linked[$linked.Count - 1].Groups[1].Value
    }

    $length = [regex]::Matches($headers, '(?im)^content-length:\s*(\d+)\s*$')
    if ($length.Count -gt 0) {
        return [int64]$length[$length.Count - 1].Groups[1].Value
    }

    return $null
}

function Get-File {
    param(
        [string]$Url,
        [string]$Dest,
        [switch]$Force
    )

    $leaf = Split-Path $Dest -Leaf

    if ((Test-Path $Dest) -and -not $Force) {
        $local = (Get-Item $Dest).Length
        $remote = Get-RemoteSize -Url $Url
        if ($null -ne $remote -and $local -eq $remote) {
            $size = [math]::Round($local / 1MB, 1)
            Write-Host ("  [skip] {0} ({1} MB) — already present" -f $leaf, $size)
            return
        }
        if ($null -eq $remote) {
            Write-Host ("         ! {0}: remote size unknown — re-downloading" -f $leaf) -ForegroundColor Yellow
        }
        else {
            Write-Host ("         ! {0}: size mismatch (local {1} B, remote {2} B) — re-downloading" -f $leaf, $local, $remote) -ForegroundColor Yellow
        }
    }

    Write-Host ("  [get ] {0}" -f $leaf)
    $partial = "$Dest.partial"
    if (Test-Path $partial) { Remove-Item -LiteralPath $partial -Force }
    & curl.exe -sS -L --retry 3 --fail -o $partial $Url
    if ($LASTEXITCODE -ne 0 -or -not (Test-Path $partial) -or (Get-Item $partial).Length -eq 0) {
        throw "download failed: $Url (incomplete file: $partial)"
    }

    # Fail loudly when the payload is shorter than the server promised: a
    # truncated download must never be promoted to the final destination.
    $remote = Get-RemoteSize -Url $Url
    if ($null -ne $remote) {
        $actual = (Get-Item $partial).Length
        if ($actual -ne $remote) {
            Remove-Item -LiteralPath $partial -Force -ErrorAction SilentlyContinue
            throw "download failed: $Url (truncated: got $actual bytes, expected $remote bytes)"
        }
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
