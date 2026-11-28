//! Persistent endpoint identity (secret key stored in the user config dir).

use iroh::SecretKey;
use std::path::PathBuf;

fn key_path() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("lumora").join("secret.key"))
}

fn try_load_or_create(path: &PathBuf) -> anyhow::Result<SecretKey> {
    if let Ok(bytes) = std::fs::read(path) {
        if let Ok(arr) = <[u8; 32]>::try_from(bytes.as_slice()) {
            return Ok(SecretKey::from_bytes(&arr));
        }
        tracing::warn!("secret key file is corrupt, generating a new one");
    }
    let key = SecretKey::generate();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, key.to_bytes())?;
    Ok(key)
}

/// Loads the persisted key, or creates one. Falls back to a random key on any failure.
pub fn load_or_create() -> SecretKey {
    let Some(path) = key_path() else {
        tracing::warn!("no config dir, using an ephemeral identity");
        return SecretKey::generate();
    };
    match try_load_or_create(&path) {
        Ok(k) => k,
        Err(e) => {
            tracing::warn!("could not persist secret key ({e}), using an ephemeral identity");
            SecretKey::generate()
        }
    }
}
