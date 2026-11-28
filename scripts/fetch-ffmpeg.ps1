# Downloads the BtbN LGPL shared FFmpeg 9.1 build into third_party/ffmpeg (idempotent).
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$dest = Join-Path $root 'third_party/ffmpeg'
$ver  = '9.1'
$name = "ffmpeg-n$ver-latest-win64-lgpl-shared-$ver"
if (Test-Path (Join-Path $dest 'include/libavcodec/avcodec.h')) { Write-Host "FFmpeg already present in $dest"; exit 0 }
$tmp = Join-Path $root 'third_party/_ffmpeg_dl'
if (Test-Path $tmp) { Remove-Item -Recurse -Force $tmp }
New-Item -ItemType Directory -Force $tmp | Out-Null
$zip = Join-Path $tmp "$name.zip"
$url = "https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/$name.zip"
Write-Host "Downloading $url"
$ProgressPreference = 'SilentlyContinue'
Invoke-WebRequest -Uri $url -OutFile $zip
Expand-Archive -Path $zip -DestinationPath $tmp -Force
if (Test-Path $dest) { Remove-Item -Recurse -Force $dest }
Move-Item (Join-Path $tmp $name) $dest
Remove-Item -Recurse -Force $tmp
Write-Host "FFmpeg installed in $dest"
