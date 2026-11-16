//! Encrypted secret storage for connector credentials (passwords, app
//! passwords, …).
//!
//! Two-tier design:
//!
//! 1. **OS keychain** via the `keyring` crate — Windows Credential Manager,
//!    macOS Keychain, Linux Secret Service (D-Bus). This is the strongest
//!    option: the secret never touches Boom's own files.
//! 2. **Fallback: AES-256-GCM encrypted file** under
//!    `$BOOM_HOME/connectors/.secrets/`. The 256-bit key is derived
//!    (SHA-256) from machine-specific material plus a per-install random
//!    salt, so the file is opaque to anyone who cannot read the user's
//!    `$BOOM_HOME` (files are created `0600` from the start).
//!
//! Honest limits: the file fallback protects against other local users and
//! casual snooping — not against an attacker who exfiltrates the entire
//! `$BOOM_HOME` (the salt lives there too). The keychain path has no such
//! weakness and is always tried first.
//!
//! Secrets are never logged and never returned by API routes; the only
//! consumers are the in-process connectors that need them for auth.

use std::path::PathBuf;

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use sha2::{Digest, Sha256};

use super::connectors_dir;

/// Prefix for keychain service names: `boom-<service>`.
fn keyring_service(service: &str) -> String {
    format!("boom-{service}")
}

/// Keep only filename-safe characters; anything else becomes `_`.
fn safe_component(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Directory for the AES-GCM fallback files.
fn fallback_dir() -> PathBuf {
    connectors_dir().join(".secrets")
}

fn fallback_path(service: &str, account: &str) -> PathBuf {
    fallback_dir().join(format!(
        "{}__{}.enc",
        safe_component(service),
        safe_component(account)
    ))
}

/// Machine-specific bytes for key derivation: `/etc/machine-id` on Linux,
/// empty elsewhere (the per-install salt below still guarantees uniqueness).
fn machine_id_bytes() -> Vec<u8> {
    std::fs::read("/etc/machine-id")
        .or_else(|_| std::fs::read("/var/lib/dbus/machine-id"))
        .unwrap_or_default()
}

/// Per-install 32-byte salt, created once (`0600`) and reused afterwards.
fn install_salt() -> Result<[u8; 32], String> {
    let path = connectors_dir().join(".secret_salt");
    if let Ok(bytes) = std::fs::read(&path) {
        if bytes.len() == 32 {
            let mut salt = [0u8; 32];
            salt.copy_from_slice(&bytes);
            return Ok(salt);
        }
    }
    let mut salt = [0u8; 32];
    getrandom::getrandom(&mut salt).map_err(|e| format!("cannot generate salt: {e}"))?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create connectors dir: {e}"))?;
    }
    super::write_secret_file_public(&path, &salt)
        .map_err(|e| format!("cannot persist salt: {e}"))?;
    Ok(salt)
}

/// Derive the AES-256 key: `SHA256("boom-secret-store-v1" || 0x00 ||
/// machine_id || 0x00 || install_salt || 0x00 || service)`.
fn derive_key(service: &str) -> Result<[u8; 32], String> {
    let salt = install_salt()?;
    let mut h = Sha256::new();
    h.update(b"boom-secret-store-v1");
    h.update([0u8]);
    h.update(machine_id_bytes());
    h.update([0u8]);
    h.update(salt);
    h.update([0u8]);
    h.update(service.as_bytes());
    Ok(h.finalize().into())
}

const FILE_MAGIC: &[u8; 8] = b"BOOMSEC1";

/// Encrypt `secret` for the fallback file. Layout:
/// `b"BOOMSEC1" || nonce(12) || ciphertext`.
fn encrypt_secret(service: &str, secret: &str) -> Result<Vec<u8>, String> {
    let key_bytes = derive_key(service)?;
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&key_bytes));
    let mut nonce_bytes = [0u8; 12];
    getrandom::getrandom(&mut nonce_bytes).map_err(|e| format!("cannot generate nonce: {e}"))?;
    let nonce = Nonce::from_slice(&nonce_bytes);
    let ct = cipher
        .encrypt(nonce, secret.as_bytes())
        .map_err(|e| format!("encryption failed: {e}"))?;
    let mut out = Vec::with_capacity(8 + 12 + ct.len());
    out.extend_from_slice(FILE_MAGIC);
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ct);
    // Best-effort: wipe the derived key from the stack copy.
    let mut kb = key_bytes;
    for b in kb.iter_mut() {
        *b = 0;
    }
    Ok(out)
}

/// Reverse of [`encrypt_secret`]; `None` when the blob is not ours.
fn decrypt_secret(service: &str, blob: &[u8]) -> Result<Option<String>, String> {
    if blob.len() < 8 + 12 + 16 || &blob[..8] != FILE_MAGIC {
        return Ok(None);
    }
    let key_bytes = derive_key(service)?;
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&key_bytes));
    let nonce = Nonce::from_slice(&blob[8..20]);
    let pt = cipher
        .decrypt(nonce, &blob[20..])
        .map_err(|_| "failed to decrypt stored secret (wrong key or corrupt file)".to_string())?;
    let mut kb = key_bytes;
    for b in kb.iter_mut() {
        *b = 0;
    }
    String::from_utf8(pt)
        .map(Some)
        .map_err(|_| "stored secret is not valid UTF-8".to_string())
}

fn keyring_entry(service: &str, account: &str) -> Result<keyring::Entry, String> {
    keyring::Entry::new(&keyring_service(service), account)
        .map_err(|e| format!("keyring backend unavailable: {e}"))
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Store `secret` for (`service`, `account`).
///
/// Tries the OS keychain first; when no keychain backend is usable, falls
/// back to the AES-256-GCM encrypted file. The secret value is never logged.
pub fn store_secret(service: &str, account: &str, secret: &str) -> Result<(), String> {
    if service.is_empty() || account.is_empty() {
        return Err("service and account must not be empty".to_string());
    }
    if secret.is_empty() {
        return Err("secret must not be empty".to_string());
    }
    match keyring_entry(service, account).and_then(|e| {
        e.set_password(secret)
            .map_err(|e| format!("keyring store failed: {e}"))
    }) {
        Ok(()) => {
            // Keychain won: remove any stale fallback file so only one copy exists.
            let _ = std::fs::remove_file(fallback_path(service, account));
            Ok(())
        }
        Err(_) => store_secret_file(service, account, secret),
    }
}

fn store_secret_file(service: &str, account: &str, secret: &str) -> Result<(), String> {
    let dir = fallback_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create secrets dir: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    let blob = encrypt_secret(service, secret)?;
    let path = fallback_path(service, account);
    super::write_secret_file_public(&path, &blob)
        .map_err(|e| format!("cannot write secret file: {e}"))?;
    Ok(())
}

/// Load the secret for (`service`, `account`); `None` when never stored.
///
/// Keychain first; when the keychain has no entry (or no usable backend),
/// the encrypted fallback file is tried.
pub fn load_secret(service: &str, account: &str) -> Result<Option<String>, String> {
    if service.is_empty() || account.is_empty() {
        return Ok(None);
    }
    match keyring_entry(service, account).and_then(|e| {
        e.get_password()
            .map_err(|e| format!("keyring load failed: {e}"))
    }) {
        Ok(pw) => Ok(Some(pw)),
        Err(e) if e.contains("NoEntry") || e.contains("not found") => load_secret_file(service, account),
        Err(_) => {
            // Backend broken/unavailable — the fallback file may still have it.
            load_secret_file(service, account)
        }
    }
}

fn load_secret_file(service: &str, account: &str) -> Result<Option<String>, String> {
    let path = fallback_path(service, account);
    let blob = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("cannot read secret file: {e}")),
    };
    decrypt_secret(service, &blob)
}

/// Delete the secret from both the keychain and the fallback file.
/// Idempotent — `Ok` when nothing was stored.
pub fn delete_secret(service: &str, account: &str) -> Result<(), String> {
    if service.is_empty() || account.is_empty() {
        return Ok(());
    }
    if let Ok(entry) = keyring_entry(service, account) {
        match entry.delete_credential() {
            Ok(()) | Err(_) => {}
        }
    }
    match std::fs::remove_file(fallback_path(service, account)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("cannot delete secret file: {e}")),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn test_service(name: &str) -> String {
        format!("test_{name}_{}", std::process::id())
    }

    #[test]
    fn encrypt_decrypt_roundtrip() {
        let svc = test_service("roundtrip");
        let secret = "s3cr3t-p@ssw0rd!\"'# với unicode ✓";
        let blob = encrypt_secret(&svc, secret).expect("encrypt");
        assert!(blob.starts_with(FILE_MAGIC));
        // nonce(12) + tag(16) minimum overhead
        assert!(blob.len() >= 8 + 12 + secret.len() + 16);
        let back = decrypt_secret(&svc, &blob).expect("decrypt").expect("some");
        assert_eq!(back, secret);
    }

    #[test]
    fn encrypt_produces_different_ciphertexts() {
        // Random nonces: same plaintext must not encrypt to the same bytes.
        let svc = test_service("nonce");
        let a = encrypt_secret(&svc, "same").unwrap();
        let b = encrypt_secret(&svc, "same").unwrap();
        assert_ne!(a, b);
    }

    #[test]
    fn decrypt_rejects_tampered_blob() {
        let svc = test_service("tamper");
        let mut blob = encrypt_secret(&svc, "hello").unwrap();
        let last = blob.len() - 1;
        blob[last] ^= 0xff;
        assert!(decrypt_secret(&svc, &blob).is_err());
    }

    #[test]
    fn decrypt_rejects_foreign_magic() {
        let svc = test_service("magic");
        assert_eq!(decrypt_secret(&svc, b"NOTOURS!!....").unwrap(), None);
        assert_eq!(decrypt_secret(&svc, b"short").unwrap(), None);
    }

    #[test]
    fn key_derivation_is_stable_and_service_scoped() {
        let k1 = derive_key("svc-a").unwrap();
        let k2 = derive_key("svc-a").unwrap();
        let k3 = derive_key("svc-b").unwrap();
        assert_eq!(k1, k2);
        assert_ne!(k1, k3);
    }

    #[test]
    fn safe_component_sanitizes() {
        assert_eq!(safe_component("a/b\\c:d"), "a_b_c_d");
        assert_eq!(safe_component("user@example.com"), "user_example.com");
    }

    /// Full store → load → delete cycle. Works through the keychain when a
    /// backend exists, otherwise through the encrypted file fallback — the
    /// public contract is identical either way.
    #[test]
    fn store_load_delete_roundtrip() {
        let svc = test_service("cycle");
        let account = "user@example.com";
        let secret = "hunter2-hunter2";
        store_secret(&svc, account, secret).expect("store");
        let loaded = load_secret(&svc, account).expect("load").expect("present");
        assert_eq!(loaded, secret);
        delete_secret(&svc, account).expect("delete");
        assert_eq!(load_secret(&svc, account).expect("reload"), None);
        // Idempotent delete.
        delete_secret(&svc, account).expect("delete again");
    }

    #[test]
    fn store_rejects_empty() {
        assert!(store_secret("", "a", "s").is_err());
        assert!(store_secret("s", "", "s").is_err());
        assert!(store_secret("s", "a", "").is_err());
    }

    #[test]
    fn file_fallback_roundtrip_directly() {
        // Exercise the file path even when a keychain backend exists.
        let svc = test_service("fileonly");
        let account = "someone@example.com";
        let secret = "file-fallback-secret";
        store_secret_file(&svc, account, secret).expect("store file");
        // The raw file must not contain the plaintext secret.
        let raw = std::fs::read(fallback_path(&svc, account)).expect("read raw");
        assert!(!raw.windows(secret.len()).any(|w| w == secret.as_bytes()));
        let back = load_secret_file(&svc, account)
            .expect("load file")
            .expect("present");
        assert_eq!(back, secret);
        std::fs::remove_file(fallback_path(&svc, account)).ok();
    }
}
