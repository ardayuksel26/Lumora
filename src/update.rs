//! Self-update: checks GitHub Releases for a newer build, downloads the Windows
//! installer, verifies its SHA-256 and runs it silently (it closes this process, replaces
//! `lumora.exe`, and relaunches it — see `installer/lumora.iss`).

use std::time::Duration;

use serde::Deserialize;

mod verify;

use verify::{Sha256Sum, TempDownload};

const REPO: &str = "ardayuksel26/Lumora";
const CURRENT: &str = env!("CARGO_PKG_VERSION");
const USER_AGENT: &str = "Lumora-Updater";

#[derive(Debug, Clone)]
pub struct Update {
    pub version: String,
    download_url: String,
    /// SHA-256 from the release API's per-asset `digest` field.
    api_digest: Option<Sha256Sum>,
    /// Download URL of the `<installer>.sha256` asset, if the release has one.
    checksum_url: Option<String>,
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
    /// `"sha256:<hex>"`, computed by GitHub at upload time (absent on old assets).
    #[serde(default)]
    digest: Option<String>,
}

fn client(timeout: Duration) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        // Also applies to redirects (release downloads redirect to GitHub's CDN).
        .https_only(true)
        .timeout(timeout)
        .connect_timeout(Duration::from_secs(8))
        .build()
        .map_err(|e| e.to_string())
}

/// `Ok(None)`: already up to date (or no release published yet). `Err`: the check itself failed (offline, rate-limited,
/// no release or installer asset yet) — the periodic background check ignores it, the
/// profile panel's manual check reports it.
pub async fn check() -> Result<Option<Update>, String> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let resp = client(Duration::from_secs(15))?.get(url).send().await.map_err(|e| e.to_string())?;
    // No release published yet: nothing to update to.
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    let release: Release = resp
        .error_for_status()
        .map_err(|e| e.to_string())?
        .json()
        .await
        .map_err(|e| e.to_string())?;
    pick_update(&release, CURRENT)
}

fn pick_update(release: &Release, current: &str) -> Result<Option<Update>, String> {
    let version = release.tag_name.trim_start_matches('v').to_string();
    if !is_valid_version(&version) {
        return Err("sürüm numarası geçersiz".into());
    }
    if !is_newer(&version, current) {
        return Ok(None);
    }
    let name = installer_name(&version);
    let asset = release.assets.iter().find(|a| a.name == name).ok_or("yükleyici bulunamadı")?;
    let checksum_name = format!("{name}.sha256");
    let checksum_url = release
        .assets
        .iter()
        .find(|a| a.name == checksum_name)
        .map(|a| a.browser_download_url.clone());
    let api_digest = match &asset.digest {
        Some(d) => verify::parse_api_digest(d)?,
        None => None,
    };
    Ok(Some(Update {
        version,
        download_url: asset.browser_download_url.clone(),
        api_digest,
        checksum_url,
    }))
}

/// Digits and dots only: the version ends up in a file name we execute.
fn is_valid_version(v: &str) -> bool {
    let parts: Vec<&str> = v.split('.').collect();
    parts.len() <= 4
        && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u32>().is_ok())
}

fn installer_name(version: &str) -> String {
    format!("LumoraSetup-{version}.exe")
}

fn is_newer(latest: &str, current: &str) -> bool {
    fn parts(s: &str) -> Vec<u32> {
        s.split('.').map(|p| p.parse().unwrap_or(0)).collect()
    }
    parts(latest) > parts(current)
}

/// Downloads the installer, verifies it and launches it silently; on success the caller
/// should exit immediately (the installer needs this process' lock on `lumora.exe` released).
///
/// What the SHA-256 check protects against: a truncated or corrupted download, and a file
/// altered between GitHub's upload and this machine (CDN, proxy, cache). What it does NOT
/// protect against: a compromised GitHub account or release token, which can replace the
/// installer, its API digest and the `.sha256` asset together. That needs a signature made
/// with a key kept off GitHub (not implemented).
pub async fn install(update: Update) -> Result<(), String> {
    let client = client(Duration::from_secs(300))?;
    let expected = expected_sum(&client, &update).await?;

    let mut file = TempDownload::create(&std::env::temp_dir(), &installer_name(&update.version))?;
    let url = verify::checked_url(REPO, &update.download_url)?;
    let resp = get(&client, url).await?;
    let actual = verify::save_hashed(resp, &mut file, verify::MAX_INSTALLER_BYTES).await?;
    // Returning early drops `file`, which deletes the download.
    if actual != expected {
        return Err("indirilen dosya doğrulanamadı (SHA-256 uyuşmuyor), kurulmadı".into());
    }
    // Closes the handle (Windows cannot execute a file that is open for writing).
    let path = file.close();
    let spawned = std::process::Command::new(&path)
        .args(["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART"])
        .spawn();
    if let Err(e) = spawned {
        verify::remove_download(&path);
        return Err(format!("yükleyici başlatılamadı: {e}"));
    }
    Ok(())
}

async fn get(client: &reqwest::Client, url: reqwest::Url) -> Result<reqwest::Response, String> {
    client
        .get(url)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("indirme başarısız: {e}"))
}

/// The hash the installer must have. A published `.sha256` asset is always fetched and must
/// agree with the API digest; with neither there is nothing to check against, so we refuse.
async fn expected_sum(client: &reqwest::Client, update: &Update) -> Result<Sha256Sum, String> {
    let from_file = match &update.checksum_url {
        Some(u) => {
            let resp = get(client, verify::checked_url(REPO, u)?).await?;
            let body = verify::read_limited(resp, verify::MAX_CHECKSUM_BYTES).await?;
            Some(verify::parse_checksum_file(&body, &installer_name(&update.version))?)
        }
        None => None,
    };
    verify::reconcile(update.api_digest, from_file)
}

#[cfg(test)]
mod tests;
