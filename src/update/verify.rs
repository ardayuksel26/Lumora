//! Download verification for the self-updater: URL policy, checksum parsing, size-limited
//! streaming with hashing, and a temp file that deletes itself unless handed over.

use std::fs::{self, File, OpenOptions};
use std::hash::{BuildHasher, Hasher, RandomState};
use std::io::Write;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

pub(super) type Sha256Sum = [u8; 32];

/// The installer is well under 100 MB; anything near this is not ours.
pub(super) const MAX_INSTALLER_BYTES: u64 = 250 * 1024 * 1024;
pub(super) const MAX_CHECKSUM_BYTES: u64 = 4 * 1024;
const DIR_PREFIX: &str = "lumora-update-";

/// Only `https://github.com/<repo>/releases/download/...` is ever requested.
pub(super) fn checked_url(repo: &str, url: &str) -> Result<reqwest::Url, String> {
    let bad = || "güncelleme adresi güvenilir değil".to_string();
    let parsed = reqwest::Url::parse(url).map_err(|_| bad())?;
    let prefix = format!("/{repo}/releases/download/").to_ascii_lowercase();
    let ok = parsed.scheme() == "https"
        && parsed.host_str() == Some("github.com")
        && parsed.port().is_none()
        && parsed.username().is_empty()
        && parsed.password().is_none()
        // `Url` has already resolved any `..` segments at this point.
        && parsed.path().to_ascii_lowercase().starts_with(&prefix);
    if ok { Ok(parsed) } else { Err(bad()) }
}

fn parse_hex(s: &str) -> Option<Sha256Sum> {
    if s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

/// The API's `digest` field. Another algorithm counts as "no digest"; a broken sha256 one
/// is an error.
pub(super) fn parse_api_digest(s: &str) -> Result<Option<Sha256Sum>, String> {
    match s.strip_prefix("sha256:") {
        Some(hex) => parse_hex(hex).map(Some).ok_or_else(|| "güncelleme özeti (digest) bozuk".into()),
        None => Ok(None),
    }
}

/// `sha256sum` format: `<hex>` or `<hex>  <file name>`.
pub(super) fn parse_checksum_file(body: &[u8], name: &str) -> Result<Sha256Sum, String> {
    let bad = || "güncellemenin .sha256 dosyası bozuk".to_string();
    let text = std::str::from_utf8(body).map_err(|_| bad())?;
    let line = text.trim_start_matches('\u{feff}').lines().next().ok_or_else(bad)?;
    let mut tokens = line.split_whitespace();
    let sum = tokens.next().and_then(parse_hex).ok_or_else(bad)?;
    match tokens.next() {
        Some(n) if n.trim_start_matches('*') != name => Err(bad()),
        _ => Ok(sum),
    }
}

/// Combines the two published hashes: they must agree, and at least one must exist.
pub(super) fn reconcile(api: Option<Sha256Sum>, file: Option<Sha256Sum>) -> Result<Sha256Sum, String> {
    match (api, file) {
        (Some(a), Some(f)) if a != f => Err("yayınlanan SHA-256 değerleri birbiriyle uyuşmuyor, kurulmadı".into()),
        (Some(a), _) => Ok(a),
        (None, Some(f)) => Ok(f),
        (None, None) => Err("bu sürüm için SHA-256 özeti yayınlanmamış, güvenlik nedeniyle kurulmadı".into()),
    }
}

/// Reads a small response body, refusing anything over `limit`.
pub(super) async fn read_limited(mut resp: reqwest::Response, limit: u64) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| format!("indirme başarısız: {e}"))? {
        if out.len() as u64 + chunk.len() as u64 > limit {
            return Err("indirilen dosya beklenenden büyük".into());
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

/// Streams the body into `file` and returns the SHA-256 of what was written.
pub(super) async fn save_hashed(
    mut resp: reqwest::Response,
    file: &mut TempDownload,
    limit: u64,
) -> Result<Sha256Sum, String> {
    if resp.content_length().is_some_and(|n| n > limit) {
        return Err("indirilen dosya beklenenden büyük".into());
    }
    let mut sink = HashingSink::new(limit);
    while let Some(chunk) = resp.chunk().await.map_err(|e| format!("indirme başarısız: {e}"))? {
        sink.write(file, &chunk)?;
    }
    file.flush()?;
    Ok(sink.finish())
}

pub(super) struct HashingSink {
    hasher: Sha256,
    written: u64,
    limit: u64,
}

impl HashingSink {
    pub(super) fn new(limit: u64) -> Self {
        Self { hasher: Sha256::new(), written: 0, limit }
    }

    pub(super) fn write(&mut self, file: &mut TempDownload, chunk: &[u8]) -> Result<(), String> {
        self.written += chunk.len() as u64;
        if self.written > self.limit {
            return Err("indirilen dosya beklenenden büyük".into());
        }
        self.hasher.update(chunk);
        file.write_all(chunk)
    }

    pub(super) fn finish(self) -> Sha256Sum {
        self.hasher.finalize().into()
    }
}

/// A freshly created file in a freshly created, unpredictably named directory. The empty
/// directory also keeps a planted DLL in `%TEMP%` away from the installer. Deleted on drop
/// unless [`close`](Self::close)d.
pub(super) struct TempDownload {
    path: PathBuf,
    file: Option<File>,
    keep: bool,
}

impl TempDownload {
    pub(super) fn create(base: &Path, name: &str) -> Result<Self, String> {
        let fail = |e: std::io::Error| format!("geçici dosya oluşturulamadı: {e}");
        remove_old_downloads(base);
        // `RandomState` is seeded from the OS; enough to make the name unguessable.
        let mut h = RandomState::new().build_hasher();
        h.write_u32(std::process::id());
        let dir = base.join(format!("{DIR_PREFIX}{:016x}", h.finish()));
        fs::create_dir(&dir).map_err(fail)?;
        let path = dir.join(name);
        let file = OpenOptions::new().write(true).create_new(true).open(&path).map_err(fail);
        let file = match file {
            Ok(f) => f,
            Err(e) => {
                let _ = fs::remove_dir(&dir);
                return Err(e);
            }
        };
        Ok(Self { path, file: Some(file), keep: false })
    }

    fn write_all(&mut self, data: &[u8]) -> Result<(), String> {
        let file = self.file.as_mut().ok_or("geçici dosya kapalı")?;
        file.write_all(data).map_err(|e| format!("dosya yazılamadı: {e}"))
    }

    fn flush(&mut self) -> Result<(), String> {
        let file = self.file.as_mut().ok_or("geçici dosya kapalı")?;
        file.sync_all().map_err(|e| format!("dosya yazılamadı: {e}"))
    }

    /// Closes the file and keeps it on disk.
    pub(super) fn close(mut self) -> PathBuf {
        self.keep = true;
        self.file = None;
        self.path.clone()
    }
}

impl Drop for TempDownload {
    fn drop(&mut self) {
        if !self.keep {
            self.file = None;
            remove_download(&self.path);
        }
    }
}

pub(super) fn remove_download(path: &Path) {
    let _ = fs::remove_file(path);
    if let Some(dir) = path.parent() {
        let _ = fs::remove_dir(dir);
    }
}

/// Installers left behind by earlier updates. Only our own file names are removed.
fn remove_old_downloads(base: &Path) {
    let Ok(entries) = fs::read_dir(base) else { return };
    for dir in entries.flatten() {
        let is_ours = dir.file_name().to_string_lossy().starts_with(DIR_PREFIX)
            && dir.file_type().is_ok_and(|t| t.is_dir());
        if !is_ours {
            continue;
        }
        for file in fs::read_dir(dir.path()).into_iter().flatten().flatten() {
            let name = file.file_name().to_string_lossy().into_owned();
            if name.starts_with("LumoraSetup-") && name.ends_with(".exe") {
                let _ = fs::remove_file(file.path());
            }
        }
        let _ = fs::remove_dir(dir.path());
    }
}
