use crate::importer::{Bookmark, BrowserSource, VaultEntry};
use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use argon2::{Algorithm, Argon2, Params, Version};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

const VAULT_MAGIC: &[u8; 8] = b"NIHVLT01";
const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 12;
const MAX_VAULT_FILE_BYTES: usize = 16 * 1024 * 1024;

pub fn default_vault_path() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    let base = std::env::var_os("APPDATA").map(PathBuf::from);
    #[cfg(not(target_os = "windows"))]
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")));
    base.map(|dir| dir.join("Nihility").join("vault.nih"))
}

fn derive_key(passphrase: &[u8], salt: &[u8; SALT_LEN]) -> Result<Zeroizing<[u8; 32]>, String> {
    if passphrase.is_empty() {
        return Err("Master passphrase cannot be empty".to_string());
    }
    let params = Params::new(19_456, 2, 1, Some(32))
        .map_err(|e| format!("Argon2id parameter error: {e}"))?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut key = Zeroizing::new([0u8; 32]);
    argon2
        .hash_password_into(passphrase, salt, key.as_mut())
        .map_err(|e| format!("Argon2id KDF failed: {e}"))?;
    Ok(key)
}

fn source_to_str(s: BrowserSource) -> &'static str {
    match s {
        BrowserSource::Chrome => "chrome",
        BrowserSource::Brave => "brave",
        BrowserSource::Edge => "edge",
        BrowserSource::Bitwarden => "bitwarden",
        BrowserSource::KeePassXC => "keepassxc",
    }
}

fn source_from_str(s: &str) -> BrowserSource {
    if s.eq_ignore_ascii_case("brave") {
        BrowserSource::Brave
    } else if s.eq_ignore_ascii_case("edge") {
        BrowserSource::Edge
    } else if s.eq_ignore_ascii_case("bitwarden") {
        BrowserSource::Bitwarden
    } else if s.eq_ignore_ascii_case("keepassxc") {
        BrowserSource::KeePassXC
    } else {
        BrowserSource::Chrome
    }
}

pub fn encrypt_vault_payload(
    passphrase: &str,
    bookmarks: &[Bookmark],
    logins: &[VaultEntry],
) -> Result<Vec<u8>, String> {
    let mut salt = [0u8; SALT_LEN];
    let mut nonce_bytes = [0u8; NONCE_LEN];
    getrandom::fill(&mut salt).map_err(|e| format!("RNG salt failed: {e}"))?;
    getrandom::fill(&mut nonce_bytes).map_err(|e| format!("RNG nonce failed: {e}"))?;

    let key = derive_key(passphrase.as_bytes(), &salt)?;
    let cipher = Aes256Gcm::new_from_slice(key.as_ref())
        .map_err(|e| format!("Cipher init failed: {e}"))?;

    let bms: Vec<Value> = bookmarks
        .iter()
        .map(|b| {
            json!({
                "title": b.title,
                "url": b.url,
                "folder": b.folder,
                "source": source_to_str(b.source),
            })
        })
        .collect();
    let mut entries: Vec<Value> = logins
        .iter()
        .map(|e| {
            json!({
                "name": e.name,
                "url": e.url,
                "username": e.username,
                "password": e.password,
                "note": e.note,
                "source": source_to_str(e.source),
            })
        })
        .collect();
    let plaintext = Zeroizing::new(
        serde_json::to_vec(&json!({ "bookmarks": bms, "logins": entries }))
            .map_err(|e| format!("Vault encode failed: {e}"))?,
    );
    for entry in &mut entries {
        if let Some(obj) = entry.as_object_mut() {
            if let Some(Value::String(pw)) = obj.get_mut("password") {
                zeroize::Zeroize::zeroize(pw);
            }
        }
    }

    let ciphertext = cipher
        .encrypt(Nonce::from_slice(&nonce_bytes), plaintext.as_slice())
        .map_err(|_| "AES-256-GCM encryption failed".to_string())?;

    let mut blob = Vec::with_capacity(VAULT_MAGIC.len() + SALT_LEN + NONCE_LEN + ciphertext.len());
    blob.extend_from_slice(VAULT_MAGIC);
    blob.extend_from_slice(&salt);
    blob.extend_from_slice(&nonce_bytes);
    blob.extend_from_slice(&ciphertext);
    Ok(blob)
}

pub fn decrypt_vault_payload(
    passphrase: &str,
    blob: &[u8],
) -> Result<(Vec<Bookmark>, Vec<VaultEntry>), String> {
    let header_len = VAULT_MAGIC.len() + SALT_LEN + NONCE_LEN;
    if blob.len() < header_len + 16 || blob.len() > MAX_VAULT_FILE_BYTES {
        return Err("Invalid or corrupt encrypted vault size".to_string());
    }
    if &blob[..8] != VAULT_MAGIC {
        return Err("Unsupported encrypted vault format".to_string());
    }
    let mut salt = [0u8; SALT_LEN];
    salt.copy_from_slice(&blob[8..24]);
    let nonce = Nonce::from_slice(&blob[24..36]);
    let key = derive_key(passphrase.as_bytes(), &salt)?;
    let cipher = Aes256Gcm::new_from_slice(key.as_ref())
        .map_err(|e| format!("Cipher init failed: {e}"))?;

    let plaintext = Zeroizing::new(
        cipher
            .decrypt(nonce, &blob[36..])
            .map_err(|_| "Wrong passphrase or tampered vault file".to_string())?,
    );
    let mut doc: Value = serde_json::from_slice(plaintext.as_slice())
        .map_err(|e| format!("Vault JSON parse failed: {e}"))?;

    let mut bookmarks = Vec::new();
    if let Some(arr) = doc.get("bookmarks").and_then(|v| v.as_array()) {
        for item in arr {
            bookmarks.push(Bookmark {
                title: item.get("title").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                url: item.get("url").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                folder: item.get("folder").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                source: source_from_str(item.get("source").and_then(|v| v.as_str()).unwrap_or("")),
            });
        }
    }

    let mut logins = Vec::new();
    if let Some(Value::Array(arr)) = doc.get_mut("logins") {
        for item in arr.iter_mut() {
            let name = item.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let url = item.get("url").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let username = item.get("username").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let password = item.get("password").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let note = item.get("note").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let source = source_from_str(item.get("source").and_then(|v| v.as_str()).unwrap_or(""));
            if let Value::Object(map) = item {
                if let Some(Value::String(pw)) = map.get_mut("password") {
                    zeroize::Zeroize::zeroize(pw);
                }
            }
            logins.push(VaultEntry {
                name,
                url,
                username,
                password,
                note,
                source,
            });
        }
    }

    Ok((bookmarks, logins))
}

pub fn write_encrypted_vault(
    path: &Path,
    passphrase: &str,
    bookmarks: &[Bookmark],
    logins: &[VaultEntry],
) -> Result<(), String> {
    use std::io::Write;
    let blob = Zeroizing::new(encrypt_vault_payload(passphrase, bookmarks, logins)?);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Failed creating vault dir {}: {e}", parent.display()))?;
    }
    let tmp = path.with_extension("nih.tmp");
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts
        .open(&tmp)
        .map_err(|e| format!("Failed creating {}: {e}", tmp.display()))?;
    file.write_all(blob.as_slice())
        .map_err(|e| format!("Failed writing {}: {e}", tmp.display()))?;
    drop(file);
    std::fs::rename(&tmp, path)
        .map_err(|e| format!("Failed committing vault {}: {e}", path.display()))
}

pub fn read_encrypted_vault(
    path: &Path,
    passphrase: &str,
) -> Result<(Vec<Bookmark>, Vec<VaultEntry>), String> {
    let meta = std::fs::metadata(path)
        .map_err(|e| format!("Vault file not accessible ({}): {e}", path.display()))?;
    if meta.len() > MAX_VAULT_FILE_BYTES as u64 {
        return Err("Encrypted vault exceeds 16 MiB cap".to_string());
    }
    let blob = std::fs::read(path)
        .map_err(|e| format!("Failed reading vault {}: {e}", path.display()))?;
    decrypt_vault_payload(passphrase, &blob)
}

pub fn wipe_encrypted_vault(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Ok(());
    }
    if let Ok(meta) = std::fs::metadata(path) {
        let len = (meta.len() as usize).min(MAX_VAULT_FILE_BYTES);
        if len > 0 {
            let _ = std::fs::write(path, vec![0u8; len]);
        }
    }
    std::fs::remove_file(path).map_err(|e| format!("Failed deleting vault {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encrypts_decrypts_rejects_tamper_and_wipes_cleanly() {
        let dir = std::env::temp_dir().join(format!("nih_vault_test_{}", std::process::id()));
        let path = dir.join("vault.nih");
        let bms = vec![Bookmark {
            title: "GitHub".to_string(),
            url: "https://github.com".to_string(),
            folder: "Dev".to_string(),
            source: BrowserSource::Brave,
        }];
        let logins = vec![VaultEntry {
            name: "GitHub".to_string(),
            url: "https://github.com/login".to_string(),
            username: "cat".to_string(),
            password: "correct-horse-battery".to_string(),
            note: "2fa".to_string(),
            source: BrowserSource::Chrome,
        }];

        write_encrypted_vault(&path, "hunter2-secret", &bms, &logins).unwrap();
        let raw = std::fs::read(&path).unwrap();
        assert!(raw.starts_with(VAULT_MAGIC));
        assert!(read_encrypted_vault(&path, "wrong-pass").is_err());

        let (dec_bm, dec_logins) = read_encrypted_vault(&path, "hunter2-secret").unwrap();
        assert_eq!(dec_bm, bms);
        assert_eq!(dec_logins, logins);

        let mut tampered = raw;
        let last = tampered.len() - 1;
        tampered[last] ^= 0xAA;
        assert!(decrypt_vault_payload("hunter2-secret", &tampered).is_err());

        wipe_encrypted_vault(&path).unwrap();
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
