# Downloads the BtbN LGPL shared FFmpeg 9.1 build into third_party/ffmpeg (idempotent).
# The build is pinned: a dated (immutable) autobuild release plus the SHA-256 of its zip.
# To update the pin, pick a month-end release on https://github.com/BtbN/FFmpeg-Builds/releases
# (BtbN deletes daily builds after a while and keeps month-end ones longer), take the
# win64-lgpl-shared-9.1 zip name and its hash from that release's checksums.sha256 file,
# and change $tag, $name and $sha256 below.
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$dest = Join-Path $root 'third_party/ffmpeg'
$tag    = 'autobuild-2026-11-30-12-45'
$name   = 'ffmpeg-n9.1-7-gb19b76de55-win64-lgpl-shared-9.1'
$sha256 = '6a8af335105d39a89a4314b03d913e5e2d37a54301ba3c88e9d4a02b04fdced7'
if (Test-Path (Join-Path $dest 'include/libavcodec/avcodec.h')) { Write-Host "FFmpeg already present in $dest"; exit 0 }
$tmp = Join-Path $root 'third_party/_ffmpeg_dl'
if (Test-Path $tmp) { Remove-Item -Recurse -Force $tmp }
New-Item -ItemType Directory -Force $tmp | Out-Null
$zip = Join-Path $tmp "$name.zip"
$url = "https://github.com/BtbN/FFmpeg-Builds/releases/download/$tag/$name.zip"
Write-Host "Downloading $url"
$ProgressPreference = 'SilentlyContinue'
try {
    Invoke-WebRequest -Uri $url -OutFile $zip
} catch {
    throw "FFmpeg download failed ($_). If the release $tag was deleted, update the pin: see the comment at the top of scripts\fetch-ffmpeg.ps1."
}
$actual = (Get-FileHash -Algorithm SHA256 -Path $zip).Hash.ToLowerInvariant()
if ($actual -ne $sha256) {
    Remove-Item -Recurse -Force $tmp
    throw "FFmpeg SHA-256 mismatch (expected $sha256, got $actual). Nothing was installed. To move to another build on purpose, see the comment at the top of scripts\fetch-ffmpeg.ps1."
}
Expand-Archive -Path $zip -DestinationPath $tmp -Force
if (Test-Path $dest) { Remove-Item -Recurse -Force $dest }
Move-Item (Join-Path $tmp $name) $dest
Remove-Item -Recurse -Force $tmp
Write-Host "FFmpeg installed in $dest"
