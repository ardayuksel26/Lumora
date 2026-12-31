//! Local persistence for profile, friends and direct-message history.
//!
//! Layout (`<config>/lumora/`): `profile.json`, `friends.json`, `dm/<peer id>.json`.
//! All writes are atomic (temp file + rename). With `dir == None` (ephemeral nodes)
//! nothing touches the disk.
//!
//! Friends and DM history change with every message, so their writes are batched: a
//! background thread writes the latest version of each changed file [`FLUSH_DELAY`] after
//! the first change. [`flush_all`] writes whatever is still pending (app exit); a crash
//! loses at most about [`FLUSH_DELAY`] of changes.

use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
};

mod write_behind;

pub use write_behind::flush_all;
#[cfg(test)]
use write_behind::FLUSH_DELAY;
use write_behind::{Doc, Inner};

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
    /// `None` = in memory only. Shared by clones; the last one to drop flushes.
    inner: Option<Arc<Inner>>,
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
    let mut f = fs::File::create(&tmp)?;
    f.write_all(bytes)?;
    // Data must be on disk before the rename, or a power cut can leave an empty file.
    f.sync_all()?;
    drop(f);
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
        Self { inner: dir.map(Inner::new) }
    }

    fn dir(&self) -> Option<&Path> {
        self.inner.as_deref().map(|i| i.dir.as_path())
    }

    /// Writes every pending change now.
    pub fn flush(&self) {
        if let Some(i) = &self.inner {
            i.flush();
        }
    }

    /// The pending version of `rel` if there is one, else the file.
    fn load<T: for<'de> Deserialize<'de>>(&self, rel: &str) -> Option<T> {
        let inner = self.inner.as_deref()?;
        match inner.pending(rel) {
            Some(bytes) => serde_json::from_slice(&bytes).ok(),
            None => read_json(&inner.dir.join(rel)),
        }
    }

    /// Immediate write, for rare user actions (profile, avatar).
    fn save<T: Serialize>(&self, rel: &str, v: &T) {
        let Some(dir) = self.dir() else { return };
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
        self.load::<Profile>("profile.json").map(|p| p.name).unwrap_or_default()
    }

    pub fn save_profile(&self, name: &str) {
        self.save("profile.json", &Profile { name: name.to_string() });
    }

    /// Reads `<dir>/avatar.jpg` if present. `None` when ephemeral (`dir == None`) or the
    /// file does not exist. Raw bytes: never decoded/validated as an image here.
    pub fn load_avatar(&self) -> Option<Vec<u8>> {
        let dir = self.dir()?;
        fs::read(dir.join("avatar.jpg")).ok()
    }

    /// `Some(bytes)` writes `<dir>/avatar.jpg` atomically (same pattern as the JSON
    /// stores); `None` removes it. No-op when ephemeral.
    pub fn save_avatar(&self, data: Option<&[u8]>) {
        let Some(dir) = self.dir() else { return };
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
        self.load("friends.json").unwrap_or_default()
    }

    pub fn save_friends(&self, f: Vec<StoredFriend>) {
        if let Some(i) = &self.inner {
            i.defer("friends.json".into(), Doc::Friends(f));
        }
    }

    pub fn load_dm(&self, id: &str) -> Vec<StoredDm> {
        self.load(&dm_path(id)).unwrap_or_default()
    }

    pub fn save_dm(&self, id: &str, msgs: &[StoredDm]) {
        if let Some(i) = &self.inner {
            i.defer(dm_path(id), Doc::Dm(msgs.to_vec()));
        }
    }
}

fn dm_path(id: &str) -> String {
    format!("dm/{id}.json")
}

#[cfg(test)]
mod tests;
