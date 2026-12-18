//! Chromium/Electron macOS `safeStorage` v10 decryption and `accounts.json` / `secrets/` helpers.

use crate::domain::{Account, AccountId, AccountKind, AccountStatus, Identity};
#[cfg(not(target_os = "ios"))]
use aes::Aes128;
#[cfg(not(target_os = "ios"))]
use base64::Engine as _;
#[cfg(not(target_os = "ios"))]
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
#[cfg(not(target_os = "ios"))]
use cbc::cipher::{BlockModeDecrypt, BlockModeEncrypt, KeyIvInit, block_padding::Pkcs7};
#[cfg(not(target_os = "ios"))]
use pbkdf2::pbkdf2_hmac;
use serde::{Deserialize, Serialize};
#[cfg(not(target_os = "ios"))]
use sha1::Sha1;
use std::fmt;
use std::path::{Path, PathBuf};
use thiserror::Error;
#[cfg(not(target_os = "ios"))]
use zeroize::Zeroizing;

#[cfg(not(target_os = "ios"))]
type Aes128CbcDec = cbc::Decryptor<Aes128>;
#[cfg(not(target_os = "ios"))]
type Aes128CbcEnc = cbc::Encryptor<Aes128>;

/// macOS `login.keychain-db` service name used by Electron `safeStorage` for Normie.
#[cfg(not(target_os = "ios"))]
pub const ELECTRON_SAFE_STORAGE_SERVICE: &str = "normie Safe Storage";
/// Packaged-product variant of the macOS `safeStorage` service name.
#[cfg(not(target_os = "ios"))]
pub const ELECTRON_SAFE_STORAGE_ALT_SERVICE: &str = "Normie Safe Storage";
/// Legacy/short macOS `login.keychain-db` account name for Normie `safeStorage`.
#[cfg(not(target_os = "ios"))]
pub const ELECTRON_SAFE_STORAGE_ACCOUNT: &str = "normie";
/// Standard Chromium/Electron `os_crypt` macOS Keychain account name (`<app> Key`).
#[cfg(not(target_os = "ios"))]
pub const ELECTRON_SAFE_STORAGE_KEY_ACCOUNT: &str = "normie Key";

/// Returns whether `account` matches Electron's `os_crypt` Keychain account name on macOS
/// (`"normie Key"`, `"Normie Key"`, or `"normie"`).
#[cfg(not(target_os = "ios"))]
pub fn is_valid_electron_safe_storage_account(account: &str) -> bool {
    let trimmed = account.trim();
    trimmed.eq_ignore_ascii_case(ELECTRON_SAFE_STORAGE_KEY_ACCOUNT)
        || trimmed.eq_ignore_ascii_case(ELECTRON_SAFE_STORAGE_ACCOUNT)
}
/// Ciphertext version prefix produced by Chromium/Electron `os_crypt` on macOS.
#[cfg(not(target_os = "ios"))]
pub const V10_PREFIX: &[u8] = b"v10";
/// Fixed PBKDF2 salt used by Chromium `os_crypt` on macOS.
#[cfg(not(target_os = "ios"))]
pub const V10_SALT: &[u8] = b"saltysalt";
/// Fixed PBKDF2 iteration count used by Chromium `os_crypt` on macOS.
#[cfg(not(target_os = "ios"))]
pub const V10_ITERATIONS: u32 = 1003;
/// Fixed AES-128-CBC IV (`0x20` * 16) used by Chromium `os_crypt` on macOS.
#[cfg(not(target_os = "ios"))]
pub const V10_IV: [u8; 16] = [0x20; 16];
/// Derived AES-128 key length in bytes.
#[cfg(not(target_os = "ios"))]
pub const V10_KEY_LEN: usize = 16;

/// Errors returned while decrypting Electron `safeStorage` blobs or reading `accounts.json`.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum SafeStorageError {
    #[error("missing v10 safeStorage prefix")]
    InvalidPrefix,
    #[error("invalid safeStorage ciphertext length")]
    InvalidCiphertextLength,
    #[error("invalid PKCS#7 padding in decrypted safeStorage blob")]
    InvalidPadding,
    #[error("decrypted safeStorage payload is not valid UTF-8")]
    InvalidUtf8,
    #[error("invalid account secret payload: {0}")]
    InvalidSecretPayload(String),
    #[error("io error: {0}")]
    Io(String),
    #[error("json error: {0}")]
    Json(String),
}

/// Account status persisted in Electron `accounts.json` (`"ok"` or `"needs-sign-in"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ElectronAccountStatus {
    #[serde(rename = "ok", alias = "connected")]
    Ok,
    #[serde(rename = "needs-sign-in")]
    NeedsSignIn,
}

impl From<ElectronAccountStatus> for AccountStatus {
    fn from(value: ElectronAccountStatus) -> Self {
        match value {
            ElectronAccountStatus::Ok => Self::Connected,
            ElectronAccountStatus::NeedsSignIn => Self::NeedsSignIn,
        }
    }
}

impl From<AccountStatus> for ElectronAccountStatus {
    fn from(value: AccountStatus) -> Self {
        match value {
            AccountStatus::Connected => Self::Ok,
            AccountStatus::NeedsSignIn => Self::NeedsSignIn,
        }
    }
}

/// Identity entry persisted inside an `accounts.json` record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountIdentityRecord {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub address: String,
}

/// Record format stored in `accounts.json` by Electron `v0.1.x` and preserved for downgrade safety.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountRecord {
    pub id: AccountId,
    pub kind: AccountKind,
    pub email: String,
    pub status: ElectronAccountStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identities: Option<Vec<AccountIdentityRecord>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings: Option<serde_json::Value>,
}

impl AccountRecord {
    /// Converts this persisted `accounts.json` record into the domain [`Account`].
    pub fn to_account(&self) -> Account {
        Account {
            id: self.id.clone(),
            kind: self.kind,
            email: self.email.clone(),
            status: self.status.into(),
            identities: self
                .identities
                .as_deref()
                .unwrap_or(&[])
                .iter()
                .map(|ident| Identity {
                    account_id: self.id.clone(),
                    address: ident.address.clone(),
                    name: ident.name.clone(),
                })
                .collect(),
        }
    }
}

/// Decrypted secret payload stored by Electron in `secrets/<base64url(id)>.bin`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum AccountSecretPayload {
    OAuthTokenSet {
        #[serde(rename = "accessToken")]
        access_token: String,
        #[serde(rename = "refreshToken")]
        refresh_token: String,
        #[serde(rename = "expiresAt")]
        expires_at: i64,
    },
    Password {
        password: String,
    },
}

impl fmt::Debug for AccountSecretPayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OAuthTokenSet { expires_at, .. } => f
                .debug_struct("OAuthTokenSet")
                .field("access_token", &"<redacted>")
                .field("refresh_token", &"<redacted>")
                .field("expires_at", expires_at)
                .finish(),
            Self::Password { .. } => f
                .debug_struct("Password")
                .field("password", &"<redacted>")
                .finish(),
        }
    }
}

/// Derives the 16-byte AES-128 key from the Keychain password using `PBKDF2-HMAC-SHA1`.
#[cfg(not(target_os = "ios"))]
pub fn derive_v10_key(password: &[u8]) -> Zeroizing<[u8; V10_KEY_LEN]> {
    let mut key = Zeroizing::new([0u8; V10_KEY_LEN]);
    pbkdf2_hmac::<Sha1>(password, V10_SALT, V10_ITERATIONS, &mut *key);
    key
}

/// Encrypts `plaintext` in Electron/Chromium `v10` format (`"v10" || AES-128-CBC-PKCS7(plaintext)`).
#[cfg(not(target_os = "ios"))]
pub fn encrypt_v10(password: &[u8], plaintext: &[u8]) -> Vec<u8> {
    let key = derive_v10_key(password);
    let block_size = 16;
    let padded_len = plaintext.len() + (block_size - (plaintext.len() % block_size));
    let mut buf = Zeroizing::new(vec![0u8; padded_len]);
    buf[..plaintext.len()].copy_from_slice(plaintext);
    let ct_len = Aes128CbcEnc::new(&(*key).into(), &V10_IV.into())
        .encrypt_padded::<Pkcs7>(&mut buf, plaintext.len())
        .expect("buffer pre-sized for PKCS#7 padding")
        .len();
    let mut out = Vec::with_capacity(V10_PREFIX.len() + ct_len);
    out.extend_from_slice(V10_PREFIX);
    out.extend_from_slice(&buf[..ct_len]);
    out
}

/// Decrypts an Electron/Chromium `v10` ciphertext blob into plaintext bytes.
#[cfg(not(target_os = "ios"))]
pub fn decrypt_v10(
    password: &[u8],
    ciphertext: &[u8],
) -> Result<Zeroizing<Vec<u8>>, SafeStorageError> {
    let body = ciphertext
        .strip_prefix(V10_PREFIX)
        .ok_or(SafeStorageError::InvalidPrefix)?;
    if body.is_empty() || !body.len().is_multiple_of(16) {
        return Err(SafeStorageError::InvalidCiphertextLength);
    }
    let key = derive_v10_key(password);
    let mut buf = Zeroizing::new(body.to_vec());
    let pt_len = Aes128CbcDec::new(&(*key).into(), &V10_IV.into())
        .decrypt_padded::<Pkcs7>(&mut buf)
        .map_err(|_| SafeStorageError::InvalidPadding)?
        .len();
    buf.truncate(pt_len);
    Ok(buf)
}

/// Decrypts an Electron/Chromium `v10` ciphertext blob into a UTF-8 string.
#[cfg(not(target_os = "ios"))]
pub fn decrypt_v10_string(
    password: &[u8],
    ciphertext: &[u8],
) -> Result<Zeroizing<String>, SafeStorageError> {
    let mut bytes = decrypt_v10(password, ciphertext)?;
    let raw = std::mem::take(&mut *bytes);
    String::from_utf8(raw).map(Zeroizing::new).map_err(|err| {
        let _ = Zeroizing::new(err.into_bytes());
        SafeStorageError::InvalidUtf8
    })
}

/// Resolves `<user_data_dir>/secrets`.
#[cfg(not(target_os = "ios"))]
pub fn secrets_dir(user_data_dir: &Path) -> PathBuf {
    user_data_dir.join("secrets")
}

/// Resolves `<secrets_dir>/<base64url(account_id)>.bin` without padding.
#[cfg(not(target_os = "ios"))]
pub fn secret_file_path(secrets_dir: &Path, account_id: &str) -> PathBuf {
    let encoded = URL_SAFE_NO_PAD.encode(account_id.as_bytes());
    secrets_dir.join(format!("{encoded}.bin"))
}

/// Resolves `<user_data_dir>/accounts.json`.
pub fn accounts_file_path(user_data_dir: &Path) -> PathBuf {
    user_data_dir.join("accounts.json")
}

/// Reads `accounts.json`, returning an empty list when the file does not exist.
pub fn read_accounts_file(path: &Path) -> Result<Vec<AccountRecord>, SafeStorageError> {
    let raw = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(SafeStorageError::Io(err.to_string())),
    };
    serde_json::from_str(&raw).map_err(|err| SafeStorageError::Json(err.to_string()))
}

/// Writes `accounts.json`, preserving Electron `v0.1.x`-compatible fields.
pub fn write_accounts_file(
    path: &Path,
    accounts: &[AccountRecord],
) -> Result<(), SafeStorageError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|err| SafeStorageError::Io(err.to_string()))?;
    }
    let json = serde_json::to_string_pretty(accounts)
        .map_err(|err| SafeStorageError::Json(err.to_string()))?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let tmp = parent.join(format!(
        ".accounts.json.tmp.{}.{}",
        std::process::id(),
        path.file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("accounts.json")
    ));
    std::fs::write(&tmp, &json).map_err(|err| SafeStorageError::Io(err.to_string()))?;
    std::fs::rename(&tmp, path).map_err(|err| {
        let _ = std::fs::remove_file(&tmp);
        SafeStorageError::Io(err.to_string())
    })
}

/// Updates or inserts `account`'s `identities` inside `accounts.json` atomically,
/// preserving existing `status` and `settings` fields.
pub fn save_account_identities(path: &Path, account: &Account) -> Result<(), SafeStorageError> {
    let mut records = read_accounts_file(path)?;
    let ident_records: Vec<AccountIdentityRecord> = account
        .identities
        .iter()
        .map(|ident| AccountIdentityRecord {
            name: ident.name.clone().filter(|n| !n.trim().is_empty()),
            address: ident.address.clone(),
        })
        .collect();
    if let Some(existing) = records.iter_mut().find(|r| r.id == account.id) {
        existing.identities = Some(ident_records);
    } else {
        records.push(AccountRecord {
            id: account.id.clone(),
            kind: account.kind,
            email: account.email.clone(),
            status: account.status.into(),
            identities: Some(ident_records),
            settings: None,
        });
    }
    write_accounts_file(path, &records)
}

/// Parses and validates a decrypted JSON secret payload (`TokenSet` or `{ password }`).
pub fn parse_account_secret(raw: &[u8]) -> Result<AccountSecretPayload, SafeStorageError> {
    serde_json::from_slice(raw)
        .map_err(|err| SafeStorageError::InvalidSecretPayload(err.to_string()))
}
