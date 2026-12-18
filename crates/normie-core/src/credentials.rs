//! Native credential store trait and silent migration from Electron `safeStorage`.

use crate::domain::{AccountId, AccountKind};
use crate::safe_storage::{
    AccountRecord, ElectronAccountStatus, SafeStorageError, accounts_file_path, read_accounts_file,
    write_accounts_file,
};
#[cfg(not(target_os = "ios"))]
use crate::safe_storage::{
    AccountSecretPayload, ELECTRON_SAFE_STORAGE_ALT_SERVICE, ELECTRON_SAFE_STORAGE_SERVICE,
    decrypt_v10_string, is_valid_electron_safe_storage_account, parse_account_secret,
    secret_file_path, secrets_dir,
};
use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;
use std::sync::Mutex;
use thiserror::Error;
use zeroize::Zeroizing;

/// Service prefix for per-`Account` native Keychain items (`dev.normie.app.account.<accountId>`).
pub const ACCOUNT_SERVICE_PREFIX: &str = "dev.normie.app.account.";

/// Returns the native Keychain service name for `account_id`.
pub fn account_service_name(account_id: &str) -> String {
    format!("{ACCOUNT_SERVICE_PREFIX}{account_id}")
}

/// Errors returned by a [`CredentialStore`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CredentialStoreError {
    #[error("invalid credential parameters: {0}")]
    Invalid(String),
    #[error("credential store unsupported on this platform")]
    Unsupported,
    #[error("credential store access denied")]
    Denied,
    #[error("credential store failed: {0}")]
    Failed(String),
}

/// A credential stored under a service name. `Debug` never prints `secret`.
#[derive(Clone, PartialEq, Eq)]
pub struct StoredCredential {
    pub account: String,
    secret: Zeroizing<Vec<u8>>,
}

impl StoredCredential {
    /// Creates a new [`StoredCredential`].
    pub fn new(account: impl Into<String>, secret: Vec<u8>) -> Self {
        Self {
            account: account.into(),
            secret: Zeroizing::new(secret),
        }
    }

    /// Returns the raw secret bytes.
    pub fn secret(&self) -> &[u8] {
        &self.secret
    }
}

impl fmt::Debug for StoredCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredCredential")
            .field("account", &self.account)
            .field("secret", &"<redacted>")
            .finish()
    }
}

/// Platform credential store abstraction (macOS Keychain in production, in-memory in tests).
pub trait CredentialStore: Send + Sync {
    fn read(&self, service: &str) -> Result<Option<StoredCredential>, CredentialStoreError>;
    fn write(
        &self,
        service: &str,
        account: &str,
        secret: &[u8],
    ) -> Result<(), CredentialStoreError>;
    fn delete(&self, service: &str) -> Result<(), CredentialStoreError>;
}

/// Thread-safe in-memory [`CredentialStore`] for unit and headless tests.
#[derive(Default, Debug)]
pub struct InMemoryCredentialStore {
    entries: Mutex<BTreeMap<String, StoredCredential>>,
}

impl InMemoryCredentialStore {
    pub fn new() -> Self {
        Self::default()
    }
}

impl CredentialStore for InMemoryCredentialStore {
    fn read(&self, service: &str) -> Result<Option<StoredCredential>, CredentialStoreError> {
        let guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(guard.get(service).cloned())
    }

    fn write(
        &self,
        service: &str,
        account: &str,
        secret: &[u8],
    ) -> Result<(), CredentialStoreError> {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(
            service.to_string(),
            StoredCredential::new(account.to_string(), secret.to_vec()),
        );
        Ok(())
    }

    fn delete(&self, service: &str) -> Result<(), CredentialStoreError> {
        let mut guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.remove(service);
        Ok(())
    }
}

/// Outcome of migrating one [`AccountRecord`] from Electron `safeStorage` into the native store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccountMigrationOutcome {
    AlreadyPresent,
    Migrated,
    SkippedFake,
    TransientlyLocked,
    AlreadyNeedsSignIn,
    NeedsSignIn { reason: String },
}

/// Per-`Account` entry inside a [`MigrationReport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountMigrationEntry {
    pub account_id: AccountId,
    pub outcome: AccountMigrationOutcome,
}

/// Summary of a silent first-launch credential migration pass.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MigrationReport {
    pub entries: Vec<AccountMigrationEntry>,
    pub accounts_updated: bool,
}

impl MigrationReport {
    pub fn migrated_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|e| matches!(e.outcome, AccountMigrationOutcome::Migrated))
            .count()
    }

    pub fn needs_sign_in_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|e| {
                matches!(
                    e.outcome,
                    AccountMigrationOutcome::NeedsSignIn { .. }
                        | AccountMigrationOutcome::AlreadyNeedsSignIn
                )
            })
            .count()
    }

    pub fn error_for(&self, account_id: &str) -> Option<&str> {
        self.entries.iter().find_map(|e| {
            if e.account_id == account_id
                && let AccountMigrationOutcome::NeedsSignIn { reason } = &e.outcome
            {
                Some(reason.as_str())
            } else {
                None
            }
        })
    }
}

#[cfg(not(target_os = "ios"))]
fn read_electron_master_password(
    store: &dyn CredentialStore,
    cached: &mut Option<Result<Zeroizing<Vec<u8>>, String>>,
) -> Result<Zeroizing<Vec<u8>>, String> {
    if let Some(result) = cached {
        return result.clone();
    }
    let result = match store.read(ELECTRON_SAFE_STORAGE_SERVICE) {
        Ok(Some(cred)) if is_valid_electron_safe_storage_account(&cred.account) => {
            Ok(Zeroizing::new(cred.secret().to_vec()))
        }
        Ok(Some(cred)) => Err(format!(
            "unexpected Keychain account `{}` for `{ELECTRON_SAFE_STORAGE_SERVICE}`",
            cred.account
        )),
        Ok(None) => match store.read(ELECTRON_SAFE_STORAGE_ALT_SERVICE) {
            Ok(Some(cred)) if is_valid_electron_safe_storage_account(&cred.account) => {
                Ok(Zeroizing::new(cred.secret().to_vec()))
            }
            Ok(Some(cred)) => Err(format!(
                "unexpected Keychain account `{}` for `{ELECTRON_SAFE_STORAGE_ALT_SERVICE}`",
                cred.account
            )),
            Ok(None) => Err(format!(
                "missing `{ELECTRON_SAFE_STORAGE_SERVICE}` Keychain item"
            )),
            Err(err) => Err(err.to_string()),
        },
        Err(err) => Err(err.to_string()),
    };
    *cached = Some(result.clone());
    result
}

#[cfg(not(target_os = "ios"))]
fn validate_payload_for_kind(
    kind: AccountKind,
    payload: &AccountSecretPayload,
) -> Result<(), String> {
    match (kind, payload) {
        (AccountKind::Gmail, AccountSecretPayload::OAuthTokenSet { .. })
        | (AccountKind::Imap, AccountSecretPayload::Password { .. }) => Ok(()),
        (AccountKind::Gmail, AccountSecretPayload::Password { .. }) => {
            Err("decrypted secret is a password payload for a Gmail account".to_string())
        }
        (AccountKind::Imap, AccountSecretPayload::OAuthTokenSet { .. }) => {
            Err("decrypted secret is an OAuth payload for an IMAP account".to_string())
        }
        (AccountKind::Fake, _) => Ok(()),
    }
}

fn check_native_credential_presence(
    account: &AccountRecord,
    store: &dyn CredentialStore,
) -> Result<Option<AccountMigrationOutcome>, ()> {
    if account.kind == AccountKind::Fake {
        return Ok(Some(AccountMigrationOutcome::SkippedFake));
    }

    let service = account_service_name(&account.id);
    match store.read(&service) {
        Ok(Some(_)) => Ok(Some(AccountMigrationOutcome::AlreadyPresent)),
        Ok(None) => {
            if account.status == ElectronAccountStatus::NeedsSignIn {
                Ok(Some(AccountMigrationOutcome::AlreadyNeedsSignIn))
            } else {
                Ok(None)
            }
        }
        Err(CredentialStoreError::Denied) => Ok(Some(AccountMigrationOutcome::TransientlyLocked)),
        Err(err) => Ok(Some(AccountMigrationOutcome::NeedsSignIn {
            reason: format!("native credential check failed: {err}"),
        })),
    }
}

#[cfg(not(target_os = "ios"))]
fn migrate_single_account(
    secrets_path: &Path,
    account: &AccountRecord,
    store: &dyn CredentialStore,
    cached_master: &mut Option<Result<Zeroizing<Vec<u8>>, String>>,
) -> AccountMigrationOutcome {
    if let Ok(Some(outcome)) = check_native_credential_presence(account, store) {
        return outcome;
    }

    let service = account_service_name(&account.id);
    let bin_path = secret_file_path(secrets_path, &account.id);
    let ciphertext = match std::fs::read(&bin_path) {
        Ok(bytes) => bytes,
        Err(err) => {
            return AccountMigrationOutcome::NeedsSignIn {
                reason: format!("could not read {}: {err}", bin_path.display()),
            };
        }
    };

    let master_pw = match read_electron_master_password(store, cached_master) {
        Ok(pw) => pw,
        Err(reason) => return AccountMigrationOutcome::NeedsSignIn { reason },
    };

    let decrypted = match decrypt_v10_string(&master_pw, &ciphertext) {
        Ok(text) => text,
        Err(err) => {
            return AccountMigrationOutcome::NeedsSignIn {
                reason: format!("safeStorage decryption failed: {err}"),
            };
        }
    };

    let payload = match parse_account_secret(decrypted.as_bytes()) {
        Ok(p) => p,
        Err(err) => {
            return AccountMigrationOutcome::NeedsSignIn {
                reason: err.to_string(),
            };
        }
    };

    if let Err(reason) = validate_payload_for_kind(account.kind, &payload) {
        return AccountMigrationOutcome::NeedsSignIn { reason };
    }

    if let Err(err) = store.write(&service, &account.id, decrypted.as_bytes()) {
        return AccountMigrationOutcome::NeedsSignIn {
            reason: format!("could not store native credential: {err}"),
        };
    }

    AccountMigrationOutcome::Migrated
}

/// Reconciles `Account` statuses against the native credential store without falling back to
/// Electron `safeStorage` `.bin` files or Keychain master passwords (used on iOS).
pub fn reconcile_native_accounts(
    accounts: &mut [AccountRecord],
    store: &dyn CredentialStore,
) -> MigrationReport {
    let mut report = MigrationReport::default();

    for account in accounts.iter_mut() {
        let outcome = match check_native_credential_presence(account, store) {
            Ok(Some(outcome)) => outcome,
            Ok(None) | Err(()) => AccountMigrationOutcome::NeedsSignIn {
                reason: "native credential missing (sign in required)".to_string(),
            },
        };
        if matches!(outcome, AccountMigrationOutcome::NeedsSignIn { .. })
            && account.status != ElectronAccountStatus::NeedsSignIn
        {
            account.status = ElectronAccountStatus::NeedsSignIn;
            report.accounts_updated = true;
        }
        report.entries.push(AccountMigrationEntry {
            account_id: account.id.clone(),
            outcome,
        });
    }

    report
}

/// Silently migrates any `Account` missing a native credential from Electron `safeStorage` `.bin`
/// files, leaving `.bin` files untouched on disk for `v0.1.x` downgrade continuity.
///
/// On iOS, Electron `safeStorage` is not compiled or queried; missing native credentials
/// transition directly to `NeedsSignIn` via [`reconcile_native_accounts`].
pub fn migrate_electron_credentials(
    user_data_dir: &Path,
    accounts: &mut [AccountRecord],
    store: &dyn CredentialStore,
) -> MigrationReport {
    #[cfg(target_os = "ios")]
    {
        let _ = user_data_dir;
        reconcile_native_accounts(accounts, store)
    }

    #[cfg(not(target_os = "ios"))]
    {
        let secrets_path = secrets_dir(user_data_dir);
        let mut cached_master: Option<Result<Zeroizing<Vec<u8>>, String>> = None;
        let mut report = MigrationReport::default();

        for account in accounts.iter_mut() {
            let outcome = migrate_single_account(&secrets_path, account, store, &mut cached_master);
            if matches!(outcome, AccountMigrationOutcome::NeedsSignIn { .. })
                && account.status != ElectronAccountStatus::NeedsSignIn
            {
                account.status = ElectronAccountStatus::NeedsSignIn;
                report.accounts_updated = true;
            }
            report.entries.push(AccountMigrationEntry {
                account_id: account.id.clone(),
                outcome,
            });
        }

        report
    }
}

/// Loads `accounts.json`, runs [`migrate_electron_credentials`], and persists `accounts.json`
/// if any `Account` transitioned to `needs-sign-in`.
pub fn load_and_migrate_accounts(
    user_data_dir: &Path,
    store: &dyn CredentialStore,
) -> Result<(Vec<AccountRecord>, MigrationReport), SafeStorageError> {
    let path = accounts_file_path(user_data_dir);
    let mut accounts = read_accounts_file(&path)?;
    let report = migrate_electron_credentials(user_data_dir, &mut accounts, store);
    if report.accounts_updated {
        write_accounts_file(&path, &accounts)?;
    }
    Ok((accounts, report))
}
