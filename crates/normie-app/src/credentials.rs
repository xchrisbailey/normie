//! `rune::credentials` adapter implementing [`normie_core::credentials::CredentialStore`].

use normie_core::credentials::{
    CredentialStore, CredentialStoreError, MigrationReport, StoredCredential,
    load_and_migrate_accounts,
};
use normie_core::domain::{Account, AccountId};
use normie_core::safe_storage::AccountRecord;
use rune::credentials::{CredentialError, Credentials};
use std::collections::BTreeMap;
use std::path::Path;

/// [`CredentialStore`] backed by [`rune::credentials::Credentials`].
///
/// Uses macOS Keychain in GUI runs and Rune's isolated in-memory store in headless/test runs.
#[derive(Clone, Debug)]
pub struct RuneCredentialStore {
    inner: Credentials,
}

impl RuneCredentialStore {
    /// Returns the platform credential store (`Credentials::system()`).
    pub fn system() -> Self {
        Self {
            inner: Credentials::system(),
        }
    }

    /// Returns an isolated in-memory credential store (`Credentials::memory()`).
    pub fn memory() -> Self {
        Self {
            inner: Credentials::memory(),
        }
    }

    /// Returns `true` when backed by the OS credential store rather than memory.
    pub fn is_persistent(&self) -> bool {
        self.inner.is_persistent()
    }
}

fn map_error(err: CredentialError) -> CredentialStoreError {
    match err {
        CredentialError::Empty => CredentialStoreError::Invalid("empty service name".to_string()),
        CredentialError::Invalid => {
            CredentialStoreError::Invalid("credential contains NUL or exceeds limit".to_string())
        }
        CredentialError::Unsupported => CredentialStoreError::Unsupported,
        CredentialError::Denied => CredentialStoreError::Denied,
        CredentialError::Failed(msg) => CredentialStoreError::Failed(msg),
    }
}

impl CredentialStore for RuneCredentialStore {
    fn read(&self, service: &str) -> Result<Option<StoredCredential>, CredentialStoreError> {
        self.inner
            .read(service)
            .map(|opt| opt.map(|c| StoredCredential::new(c.account(), c.secret().to_vec())))
            .map_err(map_error)
    }

    fn write(
        &self,
        service: &str,
        account: &str,
        secret: &[u8],
    ) -> Result<(), CredentialStoreError> {
        self.inner
            .write(service, account, secret)
            .map_err(map_error)
    }

    fn delete(&self, service: &str) -> Result<(), CredentialStoreError> {
        self.inner.delete(service).map(|_| ()).map_err(map_error)
    }
}

/// Result of loading `accounts.json` and silently migrating any missing native credentials.
#[derive(Debug, Default)]
pub struct StartupAccounts {
    pub accounts: Vec<Account>,
    pub records: Vec<AccountRecord>,
    pub report: MigrationReport,
    pub sign_in_errors: BTreeMap<AccountId, String>,
}

/// Loads `accounts.json` from `user_data_dir`, migrates Electron `safeStorage` secrets silently
/// into `store`, and returns domain [`Account`]s plus any per-account `needs-sign-in` errors.
pub fn load_startup_accounts(user_data_dir: &Path, store: &dyn CredentialStore) -> StartupAccounts {
    match load_and_migrate_accounts(user_data_dir, store) {
        Ok((records, report)) => {
            let accounts = records.iter().map(AccountRecord::to_account).collect();
            let mut sign_in_errors = BTreeMap::new();
            for entry in &report.entries {
                if let Some(reason) = report.error_for(&entry.account_id) {
                    sign_in_errors.insert(entry.account_id.clone(), reason.to_string());
                }
            }
            StartupAccounts {
                accounts,
                records,
                report,
                sign_in_errors,
            }
        }
        Err(err) => {
            eprintln!("normie: failed to load accounts.json: {err}");
            StartupAccounts::default()
        }
    }
}
