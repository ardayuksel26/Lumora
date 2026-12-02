//! Self-update: checks GitHub Releases for a newer build, downloads the Windows
//! installer and runs it silently (it closes this process, replaces `lumora.exe`,
//! and relaunches it — see `installer/lumora.iss`).

use std::time::Duration;

use serde::Deserialize;

const REPO: &str = "ardayuksel26/Lumora";
const CURRENT: &str = env!("CARGO_PKG_VERSION");
const USER_AGENT: &str = "Lumora-Updater";

#[derive(Debug, Clone)]
pub struct Update {
    pub version: String,
    download_url: String,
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
}

/// `Ok(None)`: already up to date (or no release published yet). `Err`: the check itself failed (offline, rate-limited,
/// no release or installer asset yet) — the periodic background check ignores it, the
/// profile panel's manual check reports it.
pub async fn check() -> Result<Option<Update>, String> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let client = reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .timeout(Duration::from_secs(15))
        .connect_timeout(Duration::from_secs(8))
        .build()
        .map_err(|e| e.to_string())?;
    let resp = client.get(url).send().await.map_err(|e| e.to_string())?;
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
    let version = release.tag_name.trim_start_matches('v').to_string();
    if !is_newer(&version, CURRENT) {
        return Ok(None);
    }
    let asset = release
        .assets
        .iter()
        .find(|a| a.name.starts_with("LumoraSetup") && a.name.ends_with(".exe"))
        .ok_or("yükleyici bulunamadı")?;
    Ok(Some(Update { version, download_url: asset.browser_download_url.clone() }))
}

fn is_newer(latest: &str, current: &str) -> bool {
    fn parts(s: &str) -> Vec<u32> {
        s.split('.').map(|p| p.parse().unwrap_or(0)).collect()
    }
    parts(latest) > parts(current)
}

/// Downloads the installer and launches it silently; on success the caller should exit
/// immediately (the installer needs this process' lock on `lumora.exe` released).
pub async fn install(update: Update) -> Result<(), String> {
    let client = reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .timeout(Duration::from_secs(300))
        .connect_timeout(Duration::from_secs(8))
        .build()
        .map_err(|e| e.to_string())?;
    let bytes = client
        .get(&update.download_url)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| e.to_string())?
        .bytes()
        .await
        .map_err(|e| e.to_string())?;
    let path = std::env::temp_dir().join("LumoraUpdate.exe");
    tokio::fs::write(&path, &bytes).await.map_err(|e| e.to_string())?;
    std::process::Command::new(path)
        .args(["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART"])
        .spawn()
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newer_compares_numerically_not_lexically() {
        assert!(is_newer("0.2.0", "0.1.0"));
        assert!(is_newer("0.10.0", "0.9.0"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("0.1.0", "0.2.0"));
        assert!(is_newer("1.0", "0.9.9"));
    }
}
