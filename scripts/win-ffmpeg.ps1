# Downloads and unpacks the FFmpeg that SharpCut for Windows is built with and prints its folder,
# the value for FFMPEG_DIR. A zip already in the folder is used. Usage: win-ffmpeg.ps1 <folder>
param([Parameter(Mandatory = $true)][string]$Folder)
$ErrorActionPreference = 'Stop'
# Another build: docs/OPERATIONS.md lists what else names it.
$Url = 'https://github.com/BtbN/FFmpeg-Builds/releases/download/autobuild-2026-12-14-12-45/ffmpeg-n8.1.4-24-ge1b5b997de-win64-gpl-shared-8.1.zip'
$Sha256 = '10952b81bb45c69772eae396f747cc707619a1009734e041f05f17d572efe473'

New-Item -ItemType Directory -Force $Folder | Out-Null
$Folder = (Resolve-Path -LiteralPath $Folder).Path
$zip = Join-Path $Folder ($Url -split '/')[-1]
if (-not (Test-Path -LiteralPath $zip)) {
    curl.exe -fsSL --retry 3 -o "$zip.part" $Url
    if ($LASTEXITCODE -ne 0) { throw "download failed: $Url" }
    Move-Item -LiteralPath "$zip.part" $zip
}
$hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $zip).Hash
if ($hash -ne $Sha256) { throw "checksum mismatch: $zip is $hash" }
$ffmpeg = Join-Path $Folder ([IO.Path]::GetFileNameWithoutExtension($zip))
if (Test-Path -LiteralPath $ffmpeg) { Remove-Item -Recurse -Force -LiteralPath $ffmpeg }
Expand-Archive -LiteralPath $zip -DestinationPath $Folder
$ffmpeg
