//! Encryption for secrets kept on disk: database and SSH passwords,
//! key passphrases, and backup storage credentials.
//!
//! Secrets are sealed with AES-256-GCM and written as `enc:v1:<base64>`,
//! where the base64 holds a fresh 96-bit nonce followed by the ciphertext.
//! The 256-bit key is created on first use and kept:
//!
//! 1. in the operating system's credential store (macOS Keychain, Windows
//!    Credential Manager, or the Secret Service on Linux: GNOME Keyring,
//!    KWallet) when one is available, or
//! 2. otherwise in a `secret.key` file next to the connections file,
//!    readable by its owner only.
//!
//! Once a key file exists it is always used, so the key does not change
//! when a credential store comes and goes. Plain-text values written by
//! older versions are still read, and are encrypted the next time the
//! file is saved.

use std::path::PathBuf;
use std::sync::OnceLock;

use aes_gcm::aead::{Aead, AeadCore, KeyInit, OsRng};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use anyhow::{anyhow, bail, Context, Result};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;

const PREFIX: &str = "enc:v1:";
const KEYRING_SERVICE: &str = "TableRustin";
const KEYRING_USER: &str = "secrets-key";

/// Where the encryption key is kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyStore {
    /// The operating system's credential store.
    System,
    /// A key file, readable by its owner only.
    File(PathBuf),
}

impl KeyStore {
    pub fn describe(&self) -> String {
        match self {
            KeyStore::System => {
                "Passwords are encrypted; the key is in the system keychain.".into()
            }
            KeyStore::File(p) => format!(
                "Passwords are encrypted; the key is in {} (no system keychain was found).",
                p.display()
            ),
        }
    }
}

struct MasterKey {
    key: [u8; 32],
    store: KeyStore,
}

static MASTER: OnceLock<Result<MasterKey, String>> = OnceLock::new();

fn config_dir() -> PathBuf {
    // Unit tests never touch the real key.
    if cfg!(test) {
        return std::env::temp_dir().join(format!("tablerustin-test-key-{}", std::process::id()));
    }
    crate::config::ConnectionStore::default_path()
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."))
}

fn key_file() -> PathBuf {
    config_dir().join("secret.key")
}

/// The system credential store is skipped when the config directory is
/// overridden (tests, portable setups), so that such a directory carries
/// its own key, and when `TABLERUSTIN_KEYRING=off`.
fn use_system_store() -> bool {
    !cfg!(test)
        && std::env::var_os("TABLERUSTIN_CONFIG_DIR").is_none()
        && std::env::var("TABLERUSTIN_KEYRING").map_or(true, |v| v != "off")
}

fn decode_key(text: &str) -> Result<[u8; 32]> {
    let bytes = B64
        .decode(text.trim())
        .context("the stored key is not valid base64")?;
    bytes
        .try_into()
        .map_err(|_| anyhow!("the stored key does not have 32 bytes"))
}

fn load_or_create() -> Result<MasterKey> {
    let file = key_file();
    if file.exists() {
        let text = std::fs::read_to_string(&file)
            .with_context(|| format!("could not read {}", file.display()))?;
        return Ok(MasterKey {
            key: decode_key(&text)?,
            store: KeyStore::File(file),
        });
    }
    if use_system_store() {
        if let Ok(entry) = keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER) {
            match entry.get_password() {
                Ok(text) => {
                    return Ok(MasterKey {
                        key: decode_key(&text)?,
                        store: KeyStore::System,
                    })
                }
                Err(keyring::Error::NoEntry) => {
                    let key: [u8; 32] = Aes256Gcm::generate_key(OsRng).into();
                    let text = B64.encode(key);
                    // Only trust the store if the key reads back.
                    if entry.set_password(&text).is_ok()
                        && entry.get_password().ok().as_deref() == Some(text.as_str())
                    {
                        return Ok(MasterKey {
                            key,
                            store: KeyStore::System,
                        });
                    }
                }
                // No credential store running: fall back to a file.
                Err(_) => {}
            }
        }
    }
    let key: [u8; 32] = Aes256Gcm::generate_key(OsRng).into();
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    write_private(&file, B64.encode(key).as_bytes())
        .with_context(|| format!("could not write {}", file.display()))?;
    Ok(MasterKey {
        key,
        store: KeyStore::File(file),
    })
}

/// Writes a file that only its owner can read, without a window in which
/// it is readable by others.
fn write_private(path: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(path)?;
    f.write_all(data)?;
    f.sync_all()
}

fn master() -> Result<&'static MasterKey> {
    MASTER
        .get_or_init(|| load_or_create().map_err(|e| format!("{e:#}")))
        .as_ref()
        .map_err(|e| anyhow!("Could not unlock the encryption key: {e}"))
}

/// Where the key is kept, or why it could not be loaded.
pub fn key_store() -> Result<KeyStore> {
    master().map(|m| m.store.clone())
}

/// Encrypts `plain` to `enc:v1:...`. Empty stays empty.
pub fn encrypt(plain: &str) -> Result<String> {
    if plain.is_empty() {
        return Ok(String::new());
    }
    let m = master()?;
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&m.key));
    let nonce = Aes256Gcm::generate_nonce(&mut OsRng);
    let sealed = cipher
        .encrypt(&nonce, plain.as_bytes())
        .map_err(|_| anyhow!("encryption failed"))?;
    let mut out = nonce.to_vec();
    out.extend_from_slice(&sealed);
    Ok(format!("{PREFIX}{}", B64.encode(out)))
}

/// Decrypts a value written by [`encrypt`]; anything else is returned as
/// is (plain text from older versions).
pub fn decrypt(stored: &str) -> Result<String> {
    let Some(body) = stored.strip_prefix(PREFIX) else {
        return Ok(stored.to_string());
    };
    let m = master()?;
    let bytes = B64
        .decode(body)
        .context("an encrypted value is not valid base64")?;
    if bytes.len() < 12 + 16 {
        bail!("an encrypted value is too short");
    }
    let (nonce, sealed) = bytes.split_at(12);
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&m.key));
    let plain = cipher
        .decrypt(Nonce::from_slice(nonce), sealed)
        .map_err(|_| {
            anyhow!(
                "a saved password could not be decrypted: the encryption key has changed or the file was edited"
            )
        })?;
    String::from_utf8(plain).context("a decrypted value is not UTF-8")
}

pub fn is_encrypted(stored: &str) -> bool {
    stored.starts_with(PREFIX)
}

/// Field names that [`serde_secret`] protects in TableRustin's files.
const SECRET_FIELDS: [&str; 3] = ["password", "key_passphrase", "secret_key"];

/// True when a JSON document has a non-empty secret field in plain text.
pub fn has_plaintext(v: &serde_json::Value) -> bool {
    match v {
        serde_json::Value::Object(map) => map.iter().any(|(k, v)| {
            (SECRET_FIELDS.contains(&k.as_str())
                && v.as_str()
                    .is_some_and(|s| !s.is_empty() && !is_encrypted(s)))
                || has_plaintext(v)
        }),
        serde_json::Value::Array(items) => items.iter().any(has_plaintext),
        _ => false,
    }
}

/// `#[serde(with = "crate::secret::serde_secret")]` for `String` fields.
pub mod serde_secret {
    use serde::{de::Error as _, ser::Error as _, Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(value: &str, s: S) -> Result<S::Ok, S::Error> {
        let sealed = super::encrypt(value).map_err(|e| S::Error::custom(format!("{e:#}")))?;
        s.serialize_str(&sealed)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
        let raw = String::deserialize(d)?;
        super::decrypt(&raw).map_err(|e| D::Error::custom(format!("{e:#}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_plain_text_passthrough() {
        let sealed = encrypt("hunter2").unwrap();
        assert!(is_encrypted(&sealed));
        assert!(!sealed.contains("hunter2"));
        assert_ne!(sealed, encrypt("hunter2").unwrap(), "nonces must differ");
        assert_eq!(decrypt(&sealed).unwrap(), "hunter2");
        assert_eq!(decrypt("legacy plain").unwrap(), "legacy plain");
        assert_eq!(encrypt("").unwrap(), "");
        // Tampering is detected.
        let mut bad = sealed.clone();
        bad.pop();
        bad.push(if sealed.ends_with('A') { 'B' } else { 'A' });
        assert!(decrypt(&bad).is_err());
    }
}
