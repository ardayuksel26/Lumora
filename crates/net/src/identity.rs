//! Persistent endpoint identity (secret key stored in the user config dir).
//!
//! Storage:
//! * Windows: the key is encrypted with DPAPI (current-user scope) and stored in
//!   `secret.key.dpapi`. A legacy plain `secret.key` is migrated and wiped.
//! * Other platforms: plain 32-byte `secret.key`, created with mode 0o600 and
//!   written atomically (temp file + rename).

use iroh::SecretKey;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

#[cfg(any(windows, test))]
const PROTECTED_FILE: &str = "secret.key.dpapi";
#[cfg(any(windows, test))]
const BAD_PREFIX: &str = "secret.key.dpapi.bad-";
const LEGACY_FILE: &str = "secret.key";

/// Returns a path `<dir>/<prefix><unix_ms>` that does not exist yet.
fn unique_bad_path(dir: &Path, prefix: &str) -> PathBuf {
    let mut ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    loop {
        let p = dir.join(format!("{prefix}{ms}"));
        if !p.exists() {
            return p;
        }
        ms += 1;
    }
}

fn key_dir() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("lumora"))
}

/// Writes `data` to `path` atomically (temp file in the same dir + rename).
/// On unix the temp file is created with mode 0o600.
fn write_atomic(path: &Path, data: &[u8]) -> anyhow::Result<()> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(dir)?;
    let (tmp, file) = create_temp(dir, path)?;
    let res = (|| -> anyhow::Result<()> {
        let mut f = file;
        f.write_all(data)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)?;
        Ok(())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

/// Creates `<file>.tmp` (replacing a leftover one). If that name is still taken, e.g. because
/// Windows has not released it yet (reported as "exists" or "access denied"), falls back to
/// `<file>.tmp1`, `.tmp2`, ...
fn create_temp(dir: &Path, path: &Path) -> std::io::Result<(PathBuf, std::fs::File)> {
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut n = 0;
    loop {
        let mut name = path.file_name().unwrap_or_default().to_os_string();
        name.push(".tmp");
        if n > 0 {
            name.push(n.to_string());
        }
        let tmp = dir.join(name);
        let _ = std::fs::remove_file(&tmp);
        match opts.open(&tmp) {
            Ok(f) => return Ok((tmp, f)),
            Err(e) if n < 9 && matches!(e.kind(), ErrorKind::AlreadyExists | ErrorKind::PermissionDenied) => n += 1,
            Err(e) => return Err(e),
        }
    }
}

// ---------------------------------------------------------------------------
// Platform-independent logic (protected storage), driven by a Protector so it
// can be unit-tested on any OS with a fake cipher.
// ---------------------------------------------------------------------------

/// Encrypt/decrypt pair (DPAPI on Windows, a fake in tests).
#[cfg(any(windows, test))]
struct Protector {
    protect: fn(&[u8]) -> anyhow::Result<Vec<u8>>,
    unprotect: fn(&[u8]) -> anyhow::Result<Vec<u8>>,
}

/// Overwrites a file with zeros and removes it (best effort on wear-levelled disks).
#[cfg(any(windows, test))]
fn wipe_and_remove(path: &Path) -> anyhow::Result<()> {
    let len = std::fs::metadata(path)?.len() as usize;
    let wiped = (|| -> anyhow::Result<()> {
        let mut f = std::fs::OpenOptions::new().write(true).open(path)?;
        f.write_all(&vec![0u8; len])?;
        f.sync_all()?;
        Ok(())
    })();
    // Always try to remove, even if the overwrite failed.
    let removed = std::fs::remove_file(path);
    removed?;
    wiped
}

#[cfg(any(windows, test))]
fn store_protected(path: &Path, key: &SecretKey, p: &Protector) -> anyhow::Result<()> {
    let mut plain = key.to_bytes();
    let blob = (p.protect)(&plain);
    plain.fill(0);
    write_atomic(path, &blob?)
}

/// Reads the protected file back and checks it decrypts to exactly `key`.
#[cfg(any(windows, test))]
fn protected_roundtrips(path: &Path, key: &SecretKey, p: &Protector) -> bool {
    let Ok(blob) = std::fs::read(path) else {
        return false;
    };
    match (p.unprotect)(&blob) {
        Ok(mut plain) => {
            let ok = plain.as_slice() == key.to_bytes().as_slice();
            plain.fill(0);
            ok
        }
        Err(_) => false,
    }
}

/// Decision logic:
/// 1. `secret.key.dpapi` exists -> decrypt and use it. If it cannot be
///    decrypted (e.g. the profile was copied to another machine/user, or the
///    file is damaged) we NEVER overwrite it silently: it is renamed to
///    `secret.key.dpapi.bad-<unix_ms>` (kept for recovery, never deleted), a warning is logged and a
///    brand new identity is generated and stored.
/// 2. Else legacy plain `secret.key` (exactly 32 bytes) exists -> load it,
///    write the protected file, then zero-overwrite and delete the legacy file.
/// 3. Else generate a new key and write the protected file.
#[cfg(any(windows, test))]
fn load_or_create_protected(dir: &Path, p: &Protector) -> anyhow::Result<SecretKey> {
    let prot_path = dir.join(PROTECTED_FILE);
    let legacy_path = dir.join(LEGACY_FILE);

    if prot_path.exists() {
        let decoded = std::fs::read(&prot_path)
            .map_err(anyhow::Error::from)
            .and_then(|blob| (p.unprotect)(&blob))
            .and_then(|plain| {
                <[u8; 32]>::try_from(plain.as_slice())
                    .map_err(|_| anyhow::anyhow!("decrypted key has wrong length"))
            });
        match decoded {
            Ok(mut arr) => {
                let key = SecretKey::from_bytes(&arr);
                arr.fill(0);
                // Leftover legacy plain key from an interrupted migration: best-effort wipe.
                if legacy_path.exists() {
                    if let Err(e) = wipe_and_remove(&legacy_path) {
                        tracing::warn!("could not remove leftover legacy secret key: {e}");
                    }
                }
                return Ok(key);
            }
            Err(e) => {
                let bad = unique_bad_path(dir, BAD_PREFIX);
                tracing::warn!(
                    "protected identity file could not be decrypted ({e}); \
                     keeping the original as {} and generating a NEW identity",
                    bad.display()
                );
                std::fs::rename(&prot_path, &bad)?;
                let key = SecretKey::generate();
                store_protected(&prot_path, &key, p)?;
                return Ok(key);
            }
        }
    }

    if let Ok(bytes) = std::fs::read(&legacy_path) {
        if let Ok(mut arr) = <[u8; 32]>::try_from(bytes.as_slice()) {
            let key = SecretKey::from_bytes(&arr);
            arr.fill(0);
            // Only touch the legacy file once the protected copy is safely on disk
            // and verified to decrypt back to the same key.
            store_protected(&prot_path, &key, p)?;
            if !protected_roundtrips(&prot_path, &key, p) {
                tracing::error!(
                    "protected copy of the legacy key failed verification; \
                     keeping the legacy plain secret.key"
                );
                return Ok(key);
            }
            if let Err(e) = wipe_and_remove(&legacy_path) {
                tracing::warn!("could not remove legacy plain secret key: {e}");
            }
            return Ok(key);
        }
        tracing::warn!("legacy secret key file is corrupt, generating a new identity");
        let bad = unique_bad_path(dir, "secret.key.bad-");
        let _ = std::fs::rename(&legacy_path, &bad);
    }

    let key = SecretKey::generate();
    store_protected(&prot_path, &key, p)?;
    Ok(key)
}

// ---------------------------------------------------------------------------
// Windows: DPAPI
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod dpapi {
    use std::ffi::c_void;
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    };
    use windows::core::w;

    const ENTROPY: &[u8] = b"lumora-identity-v1";

    fn blob(data: &[u8]) -> CRYPT_INTEGER_BLOB {
        CRYPT_INTEGER_BLOB {
            cbData: data.len() as u32,
            pbData: data.as_ptr() as *mut u8,
        }
    }

    /// Copies the OS-allocated output buffer, zeroes it and releases it.
    unsafe fn take_output(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
        if out.pbData.is_null() {
            return Vec::new();
        }
        let slice = unsafe { std::slice::from_raw_parts_mut(out.pbData, out.cbData as usize) };
        let v = slice.to_vec();
        slice.fill(0);
        unsafe { LocalFree(Some(HLOCAL(out.pbData as *mut c_void))) };
        v
    }

    pub fn protect(data: &[u8]) -> anyhow::Result<Vec<u8>> {
        let input = blob(data);
        let entropy = blob(ENTROPY);
        let mut out = CRYPT_INTEGER_BLOB::default();
        unsafe {
            CryptProtectData(
                &input as *const CRYPT_INTEGER_BLOB,
                w!("Lumora identity key"),
                Some(&entropy as *const CRYPT_INTEGER_BLOB),
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out as *mut CRYPT_INTEGER_BLOB,
            )?;
            Ok(take_output(out))
        }
    }

    pub fn unprotect(data: &[u8]) -> anyhow::Result<Vec<u8>> {
        let input = blob(data);
        let entropy = blob(ENTROPY);
        let mut out = CRYPT_INTEGER_BLOB::default();
        unsafe {
            CryptUnprotectData(
                &input as *const CRYPT_INTEGER_BLOB,
                None,
                Some(&entropy as *const CRYPT_INTEGER_BLOB),
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out as *mut CRYPT_INTEGER_BLOB,
            )?;
            Ok(take_output(out))
        }
    }
}

#[cfg(windows)]
fn try_load_or_create(dir: &Path) -> anyhow::Result<SecretKey> {
    let p = Protector {
        protect: dpapi::protect,
        unprotect: dpapi::unprotect,
    };
    load_or_create_protected(dir, &p)
}

// ---------------------------------------------------------------------------
// Non-Windows: plain file, 0o600, atomic write
// ---------------------------------------------------------------------------

#[cfg(not(windows))]
fn try_load_or_create(dir: &Path) -> anyhow::Result<SecretKey> {
    let path = dir.join(LEGACY_FILE);
    if let Ok(bytes) = std::fs::read(&path) {
        if let Ok(arr) = <[u8; 32]>::try_from(bytes.as_slice()) {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
            }
            return Ok(SecretKey::from_bytes(&arr));
        }
        tracing::warn!("secret key file is corrupt, keeping it as .bad-<ms> and generating a new one");
        let bad = unique_bad_path(dir, "secret.key.bad-");
        let _ = std::fs::rename(&path, &bad);
    }
    let key = SecretKey::generate();
    write_atomic(&path, &key.to_bytes())?;
    Ok(key)
}

/// Loads the persisted key, or creates one. Falls back to a random key on any failure.
pub fn load_or_create() -> SecretKey {
    let Some(dir) = key_dir() else {
        tracing::warn!("no config dir, using an ephemeral identity");
        return SecretKey::generate();
    };
    match try_load_or_create(&dir) {
        Ok(k) => k,
        Err(e) => {
            tracing::warn!("could not persist secret key ({e}), using an ephemeral identity");
            SecretKey::generate()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_protect(d: &[u8]) -> anyhow::Result<Vec<u8>> {
        let mut v: Vec<u8> = d.iter().map(|b| b ^ 0x5a).collect();
        v.extend_from_slice(b"MAGIC");
        Ok(v)
    }
    fn fake_unprotect(d: &[u8]) -> anyhow::Result<Vec<u8>> {
        let body = d
            .strip_suffix(b"MAGIC")
            .ok_or_else(|| anyhow::anyhow!("bad blob"))?;
        Ok(body.iter().map(|b| b ^ 0x5a).collect())
    }
    const FAKE: Protector = Protector {
        protect: fake_protect,
        unprotect: fake_unprotect,
    };

    fn tmpdir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lumora-id-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn bad_files(d: &Path, prefix: &str) -> Vec<Vec<u8>> {
        let mut v: Vec<_> = std::fs::read_dir(d)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with(prefix))
            .map(|e| std::fs::read(e.path()).unwrap())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn fresh_create_then_reload() {
        let d = tmpdir("fresh");
        let k1 = load_or_create_protected(&d, &FAKE).unwrap();
        assert!(d.join(PROTECTED_FILE).exists());
        assert!(!d.join(LEGACY_FILE).exists());
        // stored bytes are not the raw key
        let raw = std::fs::read(d.join(PROTECTED_FILE)).unwrap();
        assert_ne!(&raw[..32], &k1.to_bytes()[..]);
        let k2 = load_or_create_protected(&d, &FAKE).unwrap();
        assert_eq!(k1.to_bytes(), k2.to_bytes());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn legacy_migration() {
        let d = tmpdir("legacy");
        let legacy = SecretKey::generate();
        std::fs::write(d.join(LEGACY_FILE), legacy.to_bytes()).unwrap();
        let k = load_or_create_protected(&d, &FAKE).unwrap();
        assert_eq!(k.to_bytes(), legacy.to_bytes());
        assert!(d.join(PROTECTED_FILE).exists());
        assert!(!d.join(LEGACY_FILE).exists());
        let again = load_or_create_protected(&d, &FAKE).unwrap();
        assert_eq!(again.to_bytes(), legacy.to_bytes());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn corrupt_protected_file_is_preserved() {
        let d = tmpdir("corrupt");
        std::fs::write(d.join(PROTECTED_FILE), b"garbage").unwrap();
        let k = load_or_create_protected(&d, &FAKE).unwrap();
        assert_eq!(bad_files(&d, BAD_PREFIX), vec![b"garbage".to_vec()]);
        let reloaded = load_or_create_protected(&d, &FAKE).unwrap();
        assert_eq!(k.to_bytes(), reloaded.to_bytes());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn consecutive_decrypt_failures_keep_both_backups() {
        let d = tmpdir("twofail");
        std::fs::write(d.join(PROTECTED_FILE), b"first-bad").unwrap();
        load_or_create_protected(&d, &FAKE).unwrap();
        std::fs::write(d.join(PROTECTED_FILE), b"second-bad").unwrap();
        load_or_create_protected(&d, &FAKE).unwrap();
        assert_eq!(
            bad_files(&d, BAD_PREFIX),
            vec![b"first-bad".to_vec(), b"second-bad".to_vec()]
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    fn broken_unprotect(_: &[u8]) -> anyhow::Result<Vec<u8>> {
        Ok(vec![1, 2, 3])
    }

    #[test]
    fn legacy_kept_when_roundtrip_fails() {
        let d = tmpdir("rtfail");
        let legacy = SecretKey::generate();
        std::fs::write(d.join(LEGACY_FILE), legacy.to_bytes()).unwrap();
        let bad = Protector {
            protect: fake_protect,
            unprotect: broken_unprotect,
        };
        let k = load_or_create_protected(&d, &bad).unwrap();
        assert_eq!(k.to_bytes(), legacy.to_bytes());
        assert_eq!(std::fs::read(d.join(LEGACY_FILE)).unwrap(), legacy.to_bytes());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn leftover_legacy_removed_when_protected_ok() {
        let d = tmpdir("leftover");
        let k1 = load_or_create_protected(&d, &FAKE).unwrap();
        std::fs::write(d.join(LEGACY_FILE), [7u8; 32]).unwrap();
        let k2 = load_or_create_protected(&d, &FAKE).unwrap();
        assert_eq!(k1.to_bytes(), k2.to_bytes());
        assert!(!d.join(LEGACY_FILE).exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn corrupt_legacy_is_renamed_protected_path() {
        let d = tmpdir("corruptlegacy");
        std::fs::write(d.join(LEGACY_FILE), b"short").unwrap();
        load_or_create_protected(&d, &FAKE).unwrap();
        assert_eq!(bad_files(&d, "secret.key.bad-"), vec![b"short".to_vec()]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(unix)]
    #[test]
    fn corrupt_plain_key_is_renamed_on_unix() {
        let d = tmpdir("corruptplain");
        std::fs::write(d.join(LEGACY_FILE), b"short").unwrap();
        let k = try_load_or_create(&d).unwrap();
        assert_eq!(bad_files(&d, "secret.key.bad-"), vec![b"short".to_vec()]);
        assert_eq!(try_load_or_create(&d).unwrap().to_bytes(), k.to_bytes());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_taken_temp_name_does_not_block_saving() {
        let d = tmpdir("tmptaken");
        // A directory can't be removed by `remove_file`, so the name stays taken.
        std::fs::create_dir(d.join(format!("{PROTECTED_FILE}.tmp"))).unwrap();
        let k = load_or_create_protected(&d, &FAKE).unwrap();
        assert_eq!(load_or_create_protected(&d, &FAKE).unwrap().to_bytes(), k.to_bytes());
        assert!(!d.join(format!("{PROTECTED_FILE}.tmp1")).exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn wipe_and_remove_removes_file() {
        let d = tmpdir("wipe");
        let f = d.join("x");
        std::fs::write(&f, [1u8; 32]).unwrap();
        wipe_and_remove(&f).unwrap();
        assert!(!f.exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[cfg(unix)]
    #[test]
    fn plain_file_is_0600() {
        use std::os::unix::fs::PermissionsExt;
        let d = tmpdir("perm");
        let k = try_load_or_create(&d).unwrap();
        let mode = std::fs::metadata(d.join(LEGACY_FILE)).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(try_load_or_create(&d).unwrap().to_bytes(), k.to_bytes());
        let _ = std::fs::remove_dir_all(&d);
    }
}
