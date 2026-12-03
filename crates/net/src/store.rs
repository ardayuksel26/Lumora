//! Local persistence for profile, friends and direct-message history.
//!
//! Layout (`<config>/lumora/`): `profile.json`, `friends.json`, `dm/<peer id>.json`.
//! All writes are atomic (temp file + rename). With `dir == None` (ephemeral nodes)
//! nothing touches the disk.

use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
};

/// Maximum number of stored messages per conversation.
pub const MAX_HISTORY: usize = 2000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StoredStatus {
    Friend,
    Outgoing,
    Incoming,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredFriend {
    pub id: String,
    pub name: String,
    pub status: StoredStatus,
    #[serde(default)]
    pub unread: u32,
    /// Our local nickname for this friend.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nickname: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredDm {
    /// Random per-message id (dedupe + ack).
    pub id: u64,
    pub outgoing: bool,
    pub text: String,
    pub ts: u64,
    #[serde(default)]
    pub delivered: bool,
}

#[derive(Serialize, Deserialize, Default)]
struct Profile {
    name: String,
}

#[derive(Clone)]
pub struct Store {
    dir: Option<PathBuf>,
}

/// `<config>/lumora`, if a config dir exists.
pub fn default_dir() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("lumora"))
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(p) = path.parent() {
        fs::create_dir_all(p)?;
    }
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path)
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Option<T> {
    let bytes = fs::read(path).ok()?;
    match serde_json::from_slice(&bytes) {
        Ok(v) => Some(v),
        Err(e) => {
            tracing::warn!("corrupt {}: {e}", path.display());
            None
        }
    }
}

impl Store {
    pub fn new(dir: Option<PathBuf>) -> Self {
        Self { dir }
    }

    fn save<T: Serialize>(&self, rel: &str, v: &T) {
        let Some(dir) = &self.dir else { return };
        let path = dir.join(rel);
        match serde_json::to_vec_pretty(v) {
            Ok(b) => {
                if let Err(e) = write_atomic(&path, &b) {
                    tracing::warn!("could not write {}: {e}", path.display());
                }
            }
            Err(e) => tracing::warn!("serialize {rel}: {e}"),
        }
    }

    pub fn load_profile(&self) -> String {
        let Some(dir) = &self.dir else { return String::new() };
        read_json::<Profile>(&dir.join("profile.json")).map(|p| p.name).unwrap_or_default()
    }

    pub fn save_profile(&self, name: &str) {
        self.save("profile.json", &Profile { name: name.to_string() });
    }

    /// Reads `<dir>/avatar.jpg` if present. `None` when ephemeral (`dir == None`) or the
    /// file does not exist. Raw bytes: never decoded/validated as an image here.
    pub fn load_avatar(&self) -> Option<Vec<u8>> {
        let dir = self.dir.as_ref()?;
        fs::read(dir.join("avatar.jpg")).ok()
    }

    /// `Some(bytes)` writes `<dir>/avatar.jpg` atomically (same pattern as the JSON
    /// stores); `None` removes it. No-op when ephemeral.
    pub fn save_avatar(&self, data: Option<&[u8]>) {
        let Some(dir) = &self.dir else { return };
        let path = dir.join("avatar.jpg");
        match data {
            Some(bytes) => {
                if let Err(e) = write_atomic(&path, bytes) {
                    tracing::warn!("could not write {}: {e}", path.display());
                }
            }
            None => {
                if let Err(e) = fs::remove_file(&path)
                    && e.kind() != std::io::ErrorKind::NotFound
                {
                    tracing::warn!("could not remove {}: {e}", path.display());
                }
            }
        }
    }

    pub fn load_friends(&self) -> Vec<StoredFriend> {
        let Some(dir) = &self.dir else { return vec![] };
        read_json(&dir.join("friends.json")).unwrap_or_default()
    }

    pub fn save_friends(&self, f: &[StoredFriend]) {
        self.save("friends.json", &f);
    }

    pub fn load_dm(&self, id: &str) -> Vec<StoredDm> {
        let Some(dir) = &self.dir else { return vec![] };
        read_json(&dir.join("dm").join(format!("{id}.json"))).unwrap_or_default()
    }

    pub fn save_dm(&self, id: &str, msgs: &[StoredDm]) {
        self.save(&format!("dm/{id}.json"), &msgs);
    }
}
