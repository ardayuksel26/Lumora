# Builds the release binary and packages it into dist\LumoraSetup-<version>.exe.
# Requires Inno Setup 6 (winget install JRSoftware.InnoSetup).
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

$iscc = @(
    "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe",
    "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
    "$env:ProgramFiles\Inno Setup 6\ISCC.exe"
) | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $iscc) { throw "Inno Setup 6 not found. Install it with: winget install JRSoftware.InnoSetup" }

# Locate the x64 MSVC CRT redist folder (vcruntime140.dll etc.) via vswhere.
$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
$vsPath = & $vswhere -latest -products * -property installationPath
$crt = Get-ChildItem "$vsPath\VC\Redist\MSVC" -Directory |
    Sort-Object Name -Descending |
    ForEach-Object { Get-ChildItem "$($_.FullName)\x64" -Directory -Filter 'Microsoft.VC*.CRT' -ErrorAction SilentlyContinue } |
    Select-Object -First 1
if (-not $crt) { throw "MSVC x64 CRT redist folder not found under $vsPath" }

$version = (Select-String -Path Cargo.toml -Pattern '^version\s*=\s*"(.+)"' | Select-Object -First 1).Matches.Groups[1].Value

cargo build --release
if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }

& $iscc "/DAppVersion=$version" "/DVCRedistDir=$($crt.FullName)" installer\lumora.iss
if ($LASTEXITCODE -ne 0) { throw "ISCC failed" }
Write-Host "Installer: $root\dist\LumoraSetup-$version.exe"
