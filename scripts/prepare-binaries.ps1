$ErrorActionPreference = "Stop"
$PSNativeCommandUseErrorActionPreference = $true
# Download, verify SHA-256, and trim portable Windows x64 binaries
# (rife-ncnn-vulkan + rife-v4.25 + static ffmpeg/ffprobe) into src-tauri/resources/.
$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$AppRoot = Resolve-Path (Join-Path $ScriptDir "..")
$BinDir = Join-Path $AppRoot "src-tauri\resources\bin"
$ModelDir = Join-Path $AppRoot "src-tauri\resources\models\rife-v4.25"
$TmpDir = Join-Path $env:TEMP ("framefixer-dl-" + [guid]::NewGuid().ToString("N"))

$ExpectedFlownetBinSha256 = "10de487a095e61cb2971c39e3b5e17005a70fba6201c77fb96e063f4423b583f"
# Windows release zip stores flownet.param with CRLF line endings (LF variant is 6ba231fb...).
$ExpectedFlownetParamSha256 = "99d0f49866ff06f170c08e570e3e1b67b89019e3d11a87c8f0e7908fa50ab4c1"
$RifeUrl = if ($env:RIFE_WIN_URL) { $env:RIFE_WIN_URL } else { "https://github.com/TNTwise/rife-ncnn-vulkan/releases/download/20250112/windows.zip" }
$FfmpegAssetName = "ffmpeg-n8.1-latest-win64-gpl-8.1.zip"
$FfmpegUrl = if ($env:FFMPEG_WIN_URL) { $env:FFMPEG_WIN_URL } else { "https://github.com/FFmpeg-Builds/FFmpeg-Builds/releases/download/latest/$FfmpegAssetName" }
$FfmpegChecksumsUrl = "https://github.com/FFmpeg-Builds/FFmpeg-Builds/releases/download/latest/checksums.sha256"

function Assert-Sha256 {
    param([string]$FilePath, [string]$Expected)
    $Actual = (Get-FileHash -Path $FilePath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($Actual -ne $Expected.ToLowerInvariant()) {
        throw "SHA-256 mismatch for ${FilePath}: expected $Expected, got $Actual"
    }
}

New-Item -ItemType Directory -Force -Path $BinDir, $ModelDir, $TmpDir | Out-Null

try {
    $RifeZip = Join-Path $TmpDir "rife-windows.zip"
    $RifeExtract = Join-Path $TmpDir "rife"
    Write-Host "[1/2] Downloading rife-ncnn-vulkan (Windows x64) + rife-v4.25..."
    curl.exe -fL --retry 3 -o $RifeZip $RifeUrl
    Expand-Archive -Path $RifeZip -DestinationPath $RifeExtract -Force

    $RifeExe = Get-ChildItem -Path $RifeExtract -Recurse -Filter "rife-ncnn-vulkan.exe" | Select-Object -First 1
    if (-not $RifeExe) { throw "rife-ncnn-vulkan.exe not found in archive" }
    Copy-Item $RifeExe.FullName (Join-Path $BinDir "rife-ncnn-vulkan.exe") -Force

    Get-ChildItem -Path $RifeExe.DirectoryName -Filter "*.dll" | ForEach-Object {
        Copy-Item $_.FullName (Join-Path $BinDir $_.Name) -Force
    }

    $ModelSrc = Get-ChildItem -Path $RifeExtract -Recurse -Directory -Filter "rife-v4.25" | Select-Object -First 1
    if (-not $ModelSrc) { throw "rife-v4.25 model directory not found in archive" }
    $DstBin = Join-Path $ModelDir "flownet.bin"
    $DstParam = Join-Path $ModelDir "flownet.param"
    Copy-Item (Join-Path $ModelSrc.FullName "flownet.bin") $DstBin -Force
    Copy-Item (Join-Path $ModelSrc.FullName "flownet.param") $DstParam -Force
    Assert-Sha256 -FilePath $DstBin -Expected $ExpectedFlownetBinSha256
    Assert-Sha256 -FilePath $DstParam -Expected $ExpectedFlownetParamSha256

    $FfmpegZip = Join-Path $TmpDir "ffmpeg-win64.zip"
    $FfmpegChecksums = Join-Path $TmpDir "ffmpeg-checksums.sha256"
    $FfmpegExtract = Join-Path $TmpDir "ffmpeg"
    Write-Host "[2/2] Downloading static ffmpeg 8.1 + ffprobe (Windows x64)..."
    curl.exe -fL --retry 3 -o $FfmpegZip $FfmpegUrl
    if (-not $env:FFMPEG_WIN_URL) {
        curl.exe -fL --retry 3 -o $FfmpegChecksums $FfmpegChecksumsUrl
        $ChecksumLine = Select-String -Path $FfmpegChecksums -Pattern ("(^|\s)" + [regex]::Escape($FfmpegAssetName) + "\s*$") | Select-Object -First 1
        if (-not $ChecksumLine) { throw "SHA-256 entry for $FfmpegAssetName not found in checksums.sha256" }
        $ExpectedFfmpegSha256 = ($ChecksumLine.Line.Trim() -split "\s+")[0]
        Assert-Sha256 -FilePath $FfmpegZip -Expected $ExpectedFfmpegSha256
    }
    Expand-Archive -Path $FfmpegZip -DestinationPath $FfmpegExtract -Force
    $FfmpegExe = Get-ChildItem -Path $FfmpegExtract -Recurse -Filter "ffmpeg.exe" | Select-Object -First 1
    $FfprobeExe = Get-ChildItem -Path $FfmpegExtract -Recurse -Filter "ffprobe.exe" | Select-Object -First 1
    if (-not $FfmpegExe -or -not $FfprobeExe) { throw "ffmpeg.exe or ffprobe.exe not found" }
    Copy-Item $FfmpegExe.FullName (Join-Path $BinDir "ffmpeg.exe") -Force
    Copy-Item $FfprobeExe.FullName (Join-Path $BinDir "ffprobe.exe") -Force

    Get-ChildItem $BinDir, $ModelDir
} finally {
    Remove-Item -Recurse -Force $TmpDir -ErrorAction SilentlyContinue
}
