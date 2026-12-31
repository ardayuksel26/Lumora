# Builds the installer and publishes it as a GitHub release, so friends' apps pick it up
# automatically (see src/update.rs). Requires: `gh auth login` done once, and the repo set
# to public (the in-app update check calls the GitHub API with no token).
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

& "$PSScriptRoot\build-installer.ps1"
if ($LASTEXITCODE -ne 0) { throw "build-installer.ps1 failed" }

$version = (Select-String -Path Cargo.toml -Pattern '^version\s*=\s*"(.+)"' | Select-Object -First 1).Matches.Groups[1].Value
$tag = "v$version"
$installer = "dist\LumoraSetup-$version.exe"

# The in-app updater verifies the download against this file (and GitHub's own asset digest).
$checksum = "$installer.sha256"
$hash = (Get-FileHash -Algorithm SHA256 -Path $installer).Hash.ToLowerInvariant()
Set-Content -Path $checksum -Value "$hash  LumoraSetup-$version.exe" -Encoding ascii

git tag $tag
git push origin $tag
gh release create $tag $installer $checksum --title "Lumora $version" --generate-notes
if ($LASTEXITCODE -ne 0) { throw "gh release create failed" }
Write-Host "Published $tag. Friends still on an older version will see the in-app update banner within an hour (it checks hourly), or right away on their next launch."
