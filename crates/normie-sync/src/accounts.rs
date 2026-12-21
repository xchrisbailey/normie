//! `Account` onboarding, credential verification (iCloud/IMAP+SMTP), `needs-sign-in` re-auth,
//! `accounts.json` persistence, and `Account` removal cleanup.

use crate::imap_provider::{
    DEFAULT_IDLE_TIMEOUT, ImapAuth, ImapConfig, ImapProvider, ImapSecurity, StaticTokenProvider,
    TokenProvider, default_tls_config,
};
use crate::oauth::{
    GoogleClientConfig, GoogleTokenProvider, OAuthTokenSet, SignInRequiredCallback,
};
use crate::provider::{AsyncMailProvider, ServerQuery, SyncError};
use crate::scheduler::{MapSmtpRouter, SentAppender};
use crate::smtp::{MailSendTransport, SmtpAuth, SmtpConfig, SmtpSecurity};
use crate::sync_engine::{SyncEngine, SyncEngineConfig, SyncEngineHandle, SyncObserver};
use async_trait::async_trait;
use mail_send::SmtpClientBuilder;
use normie_core::credentials::{
    CredentialStore, CredentialStoreError, MigrationReport, account_service_name,
    load_and_migrate_accounts,
};
use normie_core::domain::{Account, AccountId, AccountKind, MailboxRole};
use normie_core::safe_storage::{
    AccountRecord, AccountSecretPayload, ElectronAccountStatus, SafeStorageError,
    accounts_file_path, parse_account_secret, write_accounts_file,
};
use normie_core::store::{Store, StoreError};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
use thiserror::Error;
use tokio_rustls::TlsConnector;

const VERIFY_TIMEOUT: Duration = Duration::from_secs(20);

/// Transport security mode for password-based IMAP/SMTP `Account`s.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SecurityMode {
    Tls,
    StartTls,
    None,
}

impl From<SecurityMode> for ImapSecurity {
    fn from(value: SecurityMode) -> Self {
        match value {
            SecurityMode::Tls => Self::Tls,
            SecurityMode::StartTls => Self::StartTls,
            SecurityMode::None => Self::Plaintext,
        }
    }
}

/// Password-based provider kind (`icloud` or generic `imap`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PasswordProvider {
    Icloud,
    Imap,
}

impl PasswordProvider {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Icloud => "icloud",
            Self::Imap => "imap",
        }
    }
}

/// Validated IMAP or SMTP server endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerEndpoint {
    pub host: String,
    pub port: u16,
    pub security: SecurityMode,
}

/// Raw IMAP or SMTP server endpoint input from the Add Account form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerEndpointInput {
    pub host: String,
    pub port: u16,
    pub security: SecurityMode,
}

/// Validated settings persisted under `AccountRecord.settings` for iCloud/IMAP `Account`s.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PasswordAccountSettings {
    pub provider: PasswordProvider,
    pub email: String,
    pub user: String,
    pub imap: ServerEndpoint,
    pub smtp: ServerEndpoint,
    pub saves_sent: bool,
}

/// Form input for onboarding or re-authenticating an iCloud or generic IMAP+SMTP `Account`.
#[derive(Clone, PartialEq, Eq)]
pub struct PasswordAccountInput {
    pub provider: PasswordProvider,
    pub email: String,
    pub user: Option<String>,
    pub password: String,
    pub imap: Option<ServerEndpointInput>,
    pub smtp: Option<ServerEndpointInput>,
    pub saves_sent: bool,
}

impl fmt::Debug for PasswordAccountInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PasswordAccountInput")
            .field("provider", &self.provider)
            .field("email", &self.email)
            .field("user", &self.user)
            .field("password", &"<redacted>")
            .field("imap", &self.imap)
            .field("smtp", &self.smtp)
            .field("saves_sent", &self.saves_sent)
            .finish()
    }
}

/// Default iCloud IMAP endpoint (`imap.mail.me.com:993`, TLS).
pub fn icloud_imap_endpoint() -> ServerEndpoint {
    ServerEndpoint {
        host: "imap.mail.me.com".to_string(),
        port: 993,
        security: SecurityMode::Tls,
    }
}

/// Default iCloud SMTP endpoint (`smtp.mail.me.com:587`, STARTTLS).
pub fn icloud_smtp_endpoint() -> ServerEndpoint {
    ServerEndpoint {
        host: "smtp.mail.me.com".to_string(),
        port: 587,
        security: SecurityMode::StartTls,
    }
}

/// Errors produced when validating or verifying a password-based `Account`.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AccountSetupError {
    #[error("{message}")]
    Field { field: String, message: String },
    #[error("{0}")]
    Verify(String),
    #[error("account persistence failed: {0}")]
    Storage(String),
}

/// General errors produced by [`AccountManager`].
#[derive(Debug, Error)]
pub enum AccountManagerError {
    #[error("safeStorage/accounts.json error: {0}")]
    SafeStorage(#[from] SafeStorageError),
    #[error("credential store error: {0}")]
    Credential(#[from] CredentialStoreError),
    #[error("sqlite store error: {0}")]
    Store(#[from] StoreError),
    #[error("account `{0}` not found")]
    NotFound(String),
    #[error("invalid account settings for `{0}`: {1}")]
    InvalidSettings(String, String),
}

fn is_valid_email(email: &str) -> bool {
    let parts: Vec<&str> = email.split('@').collect();
    if parts.len() != 2 {
        return false;
    }
    let (local, domain) = (parts[0], parts[1]);
    !local.is_empty()
        && !local.chars().any(char::is_whitespace)
        && !domain.is_empty()
        && !domain.chars().any(char::is_whitespace)
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
}

fn is_icloud_login(email: &str) -> bool {
    let lower = email.to_ascii_lowercase();
    lower.ends_with("@icloud.com") || lower.ends_with("@me.com") || lower.ends_with("@mac.com")
}

fn is_loopback_host(host: &str) -> bool {
    host == "localhost" || host == "127.0.0.1"
}

fn is_valid_host(host: &str) -> bool {
    if host.is_empty() {
        return false;
    }
    if is_loopback_host(host) {
        return true;
    }
    let valid_chars = host
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-');
    if !valid_chars {
        return false;
    }
    let Some((_, tld)) = host.rsplit_once('.') else {
        return false;
    };
    tld.len() >= 2 && tld.bytes().all(|b| b.is_ascii_alphabetic())
}

fn validate_endpoint(
    input: Option<&ServerEndpointInput>,
    kind: &str,
    field: &str,
    default_port: u16,
    default_security: SecurityMode,
) -> Result<ServerEndpoint, AccountSetupError> {
    let raw_host = input.map(|s| s.host.as_str()).unwrap_or("");
    let host = raw_host.trim().to_ascii_lowercase();
    if !is_valid_host(&host) {
        let example = if kind == "IMAP" {
            "imap.example.com"
        } else {
            "smtp.example.com"
        };
        return Err(AccountSetupError::Field {
            field: format!("{field}.host"),
            message: format!("Enter the {kind} server, such as {example}."),
        });
    }
    let port = input.map(|s| s.port).unwrap_or(default_port);
    if port == 0 {
        return Err(AccountSetupError::Field {
            field: format!("{field}.port"),
            message: format!("The {kind} port is a number from 1 to 65535."),
        });
    }
    let security = input.map(|s| s.security).unwrap_or(default_security);
    if security == SecurityMode::None && !is_loopback_host(&host) {
        return Err(AccountSetupError::Field {
            field: format!("{field}.security"),
            message: format!(
                "Normie won’t send your password unencrypted. Use TLS or STARTTLS for {kind}."
            ),
        });
    }
    Ok(ServerEndpoint {
        host,
        port,
        security,
    })
}

/// Validates and normalizes an iCloud or generic IMAP+SMTP [`PasswordAccountInput`].
pub fn validate_password_account(
    input: &PasswordAccountInput,
) -> Result<PasswordAccountSettings, AccountSetupError> {
    let email = input.email.trim().to_string();
    if !is_valid_email(&email) {
        return Err(AccountSetupError::Field {
            field: "email".to_string(),
            message: "That doesn’t look like an email address.".to_string(),
        });
    }
    if input.password.is_empty() {
        return Err(AccountSetupError::Field {
            field: "password".to_string(),
            message: "Enter the password.".to_string(),
        });
    }

    match input.provider {
        PasswordProvider::Icloud => {
            if !is_icloud_login(&email) {
                return Err(AccountSetupError::Field {
                    field: "email".to_string(),
                    message: "iCloud needs your @icloud.com address to sign in, even if your Apple ID uses another domain. Sign in with it here; you can send from your own domain once the Account is added (as an Identity).".to_string(),
                });
            }
            Ok(PasswordAccountSettings {
                provider: PasswordProvider::Icloud,
                email: email.clone(),
                user: email,
                imap: icloud_imap_endpoint(),
                smtp: icloud_smtp_endpoint(),
                saves_sent: false,
            })
        }
        PasswordProvider::Imap => {
            let user = input
                .user
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| email.clone());
            let imap =
                validate_endpoint(input.imap.as_ref(), "IMAP", "imap", 993, SecurityMode::Tls)?;
            let smtp = validate_endpoint(
                input.smtp.as_ref(),
                "SMTP",
                "smtp",
                587,
                SecurityMode::StartTls,
            )?;
            Ok(PasswordAccountSettings {
                provider: PasswordProvider::Imap,
                email,
                user,
                imap,
                smtp,
                saves_sent: input.saves_sent,
            })
        }
    }
}

/// Returns the canonical `AccountId` for a Gmail `Account`.
pub fn account_id_for_gmail(email: &str) -> AccountId {
    format!("gmail:{}", email.trim().to_ascii_lowercase())
}

/// Returns the canonical `AccountId` for an iCloud or generic IMAP `Account`.
pub fn account_id_for_password(settings: &PasswordAccountSettings) -> AccountId {
    format!(
        "{}:{}@{}",
        settings.provider.as_str(),
        settings.user.to_ascii_lowercase(),
        settings.imap.host
    )
}

/// Translates an IMAP or SMTP connection/authentication error into plain language.
pub fn explain_failure(settings: &PasswordAccountSettings, stage: &str, detail: &str) -> String {
    let endpoint = if stage == "imap" {
        &settings.imap
    } else {
        &settings.smtp
    };
    let which = format!(
        "{} ({}:{})",
        stage.to_ascii_uppercase(),
        endpoint.host,
        endpoint.port
    );
    let lower = detail.to_ascii_lowercase();
    let is_auth = lower.contains("authenticationfailed")
        || lower.contains("authentication")
        || lower.contains("credentials")
        || lower.contains("password")
        || lower.contains("invalid login")
        || lower.contains("535");
    if is_auth {
        return if settings.provider == PasswordProvider::Icloud {
            "iCloud didn’t accept the sign-in. Use an app-specific password from account.apple.com (not your Apple ID password), with your @icloud.com address.".to_string()
        } else {
            format!("{which} didn’t accept the username or password.")
        };
    }
    if lower.contains("connection refused") {
        return format!("{which} refused the connection. Check the port.");
    }
    if lower.contains("timed out") || lower.contains("timeout") {
        return format!(
            "{which} didn’t answer. Check the port and security setting, or your connection."
        );
    }
    if lower.contains("certificate") || lower.contains("unknown issuer") {
        return format!("{which}’s certificate isn’t trusted, so Normie won’t connect.");
    }
    if lower.contains("tls") || lower.contains("ssl") || lower.contains("wrong version") {
        let alt = if endpoint.security == SecurityMode::Tls {
            "STARTTLS"
        } else {
            "TLS"
        };
        return format!("{which}: the security setting doesn’t match the server. Try {alt}.");
    }
    format!("{which}: {detail}")
}

/// Abstraction for verifying IMAP + SMTP credentials before persisting an `Account`.
#[async_trait]
pub trait AccountVerifier: Send + Sync {
    async fn verify_password(
        &self,
        settings: &PasswordAccountSettings,
        password: &str,
    ) -> Result<(), AccountSetupError>;
}

/// Verifies password-based accounts against real IMAP (`ImapProvider`) and SMTP (`mail-send`) servers.
#[derive(Debug, Clone)]
pub struct LiveAccountVerifier {
    pub timeout: Duration,
}

impl Default for LiveAccountVerifier {
    fn default() -> Self {
        Self {
            timeout: VERIFY_TIMEOUT,
        }
    }
}

#[async_trait]
impl AccountVerifier for LiveAccountVerifier {
    async fn verify_password(
        &self,
        settings: &PasswordAccountSettings,
        password: &str,
    ) -> Result<(), AccountSetupError> {
        let imap_cfg = ImapConfig {
            host: settings.imap.host.clone(),
            port: settings.imap.port,
            security: settings.imap.security.into(),
            user: settings.user.clone(),
            auth: ImapAuth::Password(password.to_string()),
            saves_sent: settings.saves_sent,
            tls_config: None,
            idle_timeout: Duration::from_secs(60),
        };
        let mut imap = ImapProvider::new(imap_cfg);
        let imap_res = tokio::time::timeout(self.timeout, imap.connect()).await;
        match imap_res {
            Ok(Ok(())) => {
                let _ = imap.close().await;
            }
            Ok(Err(err)) => {
                return Err(AccountSetupError::Verify(explain_failure(
                    settings,
                    "imap",
                    &err.to_string(),
                )));
            }
            Err(_) => {
                return Err(AccountSetupError::Verify(explain_failure(
                    settings,
                    "imap",
                    "timed out",
                )));
            }
        }

        let tls_cfg = default_tls_config().map_err(|e| {
            AccountSetupError::Verify(explain_failure(settings, "smtp", &e.to_string()))
        })?;
        let builder = SmtpClientBuilder::new_with_tls_connector(
            settings.smtp.host.as_str(),
            settings.smtp.port,
            TlsConnector::from(tls_cfg),
        )
        .credentials((settings.user.as_str(), password))
        .timeout(self.timeout);

        let smtp_err = match settings.smtp.security {
            SecurityMode::Tls => match builder.implicit_tls(true).connect().await {
                Ok(mut client) => {
                    let _ = client.cmd(b"QUIT\r\n").await;
                    None
                }
                Err(err) => Some(err.to_string()),
            },
            SecurityMode::StartTls => match builder.implicit_tls(false).connect().await {
                Ok(mut client) => {
                    let _ = client.cmd(b"QUIT\r\n").await;
                    None
                }
                Err(err) => Some(err.to_string()),
            },
            SecurityMode::None => match builder.connect_plain().await {
                Ok(mut client) => {
                    let _ = client.cmd(b"QUIT\r\n").await;
                    None
                }
                Err(err) => Some(err.to_string()),
            },
        };

        if let Some(detail) = smtp_err {
            return Err(AccountSetupError::Verify(explain_failure(
                settings, "smtp", &detail,
            )));
        }

        Ok(())
    }
}

/// Manages `Account` persistence (`accounts.json`, `CredentialStore`, SQLite `Store`) and active sync tasks.
#[derive(Clone)]
pub struct AccountManager {
    inner: Arc<AccountManagerInner>,
}

struct AccountManagerInner {
    user_data_dir: PathBuf,
    cred_store: Arc<dyn CredentialStore>,
    store: Store,
    records: StdMutex<Vec<AccountRecord>>,
    sync_handles: StdMutex<HashMap<AccountId, SyncEngineHandle>>,
    engines: StdMutex<HashMap<AccountId, Arc<SyncEngine>>>,
    smtp_router: StdMutex<Option<Arc<MapSmtpRouter>>>,
    google_client: StdMutex<Option<GoogleClientConfig>>,
}

impl fmt::Debug for AccountManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AccountManager")
            .field("user_data_dir", &self.inner.user_data_dir)
            .finish_non_exhaustive()
    }
}

impl AccountManager {
    /// Loads `accounts.json`, runs silent Electron `safeStorage` migration, and returns the manager.
    pub fn new(
        user_data_dir: impl AsRef<Path>,
        cred_store: Arc<dyn CredentialStore>,
        store: Store,
    ) -> Result<Self, AccountManagerError> {
        let (mgr, _) = Self::load_with_report(user_data_dir, cred_store, store)?;
        Ok(mgr)
    }

    /// Loads `accounts.json`, runs silent Electron `safeStorage` migration, and returns both
    /// the [`AccountManager`] and its [`MigrationReport`].
    pub fn load_with_report(
        user_data_dir: impl AsRef<Path>,
        cred_store: Arc<dyn CredentialStore>,
        store: Store,
    ) -> Result<(Self, MigrationReport), AccountManagerError> {
        let dir = user_data_dir.as_ref().to_path_buf();
        let (records, report) = load_and_migrate_accounts(&dir, cred_store.as_ref())?;
        let mgr = Self {
            inner: Arc::new(AccountManagerInner {
                user_data_dir: dir,
                cred_store,
                store,
                records: StdMutex::new(records),
                sync_handles: StdMutex::new(HashMap::new()),
                engines: StdMutex::new(HashMap::new()),
                smtp_router: StdMutex::new(None),
                google_client: StdMutex::new(None),
            }),
        };
        Ok((mgr, report))
    }

    /// Injects a [`GoogleClientConfig`] (e.g., iOS public OAuth client) so sync, token refresh,
    /// and on-demand message operations do not fall back to desktop config files.
    pub fn with_google_client(self, client: GoogleClientConfig) -> Self {
        self.set_google_client(Some(client));
        self
    }

    /// Replaces or clears the injected [`GoogleClientConfig`].
    pub fn set_google_client(&self, client: Option<GoogleClientConfig>) {
        if let Ok(mut guard) = self.inner.google_client.lock() {
            *guard = client;
        }
    }

    /// Returns the injected [`GoogleClientConfig`], if configured.
    pub fn google_client(&self) -> Option<GoogleClientConfig> {
        self.inner
            .google_client
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn resolve_google_client(&self) -> Option<GoogleClientConfig> {
        if let Some(cfg) = self.google_client() {
            return Some(cfg);
        }
        #[cfg(not(target_os = "ios"))]
        {
            GoogleClientConfig::load_default().ok()
        }
        #[cfg(target_os = "ios")]
        {
            None
        }
    }

    /// Attaches an [`Arc<MapSmtpRouter>`] so starting/removing accounts updates SMTP routing automatically.
    pub fn set_smtp_router(&self, router: Arc<MapSmtpRouter>) {
        if let Ok(mut guard) = self.inner.smtp_router.lock() {
            *guard = Some(router);
        }
    }

    /// Returns a snapshot of all configured [`AccountRecord`]s.
    pub fn list_records(&self) -> Vec<AccountRecord> {
        self.inner
            .records
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Returns a snapshot of all configured domain [`Account`]s.
    pub fn list_accounts(&self) -> Vec<Account> {
        self.list_records()
            .iter()
            .map(AccountRecord::to_account)
            .collect()
    }

    /// Looks up a single [`AccountRecord`] by `account_id`.
    pub fn record(&self, account_id: &str) -> Option<AccountRecord> {
        self.inner
            .records
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .find(|r| r.id == account_id)
            .cloned()
    }

    fn persist_records(&self, records: &[AccountRecord]) -> Result<(), SafeStorageError> {
        write_accounts_file(&accounts_file_path(&self.inner.user_data_dir), records)
    }

    /// Saves (or re-authenticates) a Gmail `Account` using verified [`OAuthTokenSet`] credentials.
    pub fn upsert_gmail_tokens(
        &self,
        email: &str,
        tokens: OAuthTokenSet,
    ) -> Result<AccountRecord, AccountManagerError> {
        let clean_email = email.trim().to_string();
        let id = account_id_for_gmail(&clean_email);
        let payload_bytes = serde_json::to_vec(&tokens.to_secret_payload())
            .map_err(|e| SafeStorageError::Json(e.to_string()))?;
        self.inner
            .cred_store
            .write(&account_service_name(&id), &id, &payload_bytes)?;
        self.inner
            .store
            .upsert_account(&id, AccountKind::Gmail, &clean_email)?;

        let mut guard = self
            .inner
            .records
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let record = if let Some(existing) = guard.iter_mut().find(|r| r.id == id) {
            existing.email = clean_email;
            existing.status = ElectronAccountStatus::Ok;
            existing.clone()
        } else {
            let rec = AccountRecord {
                id,
                kind: AccountKind::Gmail,
                email: clean_email,
                status: ElectronAccountStatus::Ok,
                identities: None,
                settings: None,
            };
            guard.push(rec.clone());
            rec
        };
        self.persist_records(&guard)?;
        Ok(record)
    }

    /// Validates, verifies against IMAP+SMTP, and persists an iCloud or generic IMAP `Account`.
    pub async fn add_or_reauth_password(
        &self,
        input: PasswordAccountInput,
        verifier: &dyn AccountVerifier,
    ) -> Result<AccountRecord, AccountSetupError> {
        let settings = validate_password_account(&input)?;
        verifier.verify_password(&settings, &input.password).await?;

        let id = account_id_for_password(&settings);
        let secret_bytes = serde_json::to_vec(&AccountSecretPayload::Password {
            password: input.password,
        })
        .map_err(|e| AccountSetupError::Storage(e.to_string()))?;

        self.inner
            .cred_store
            .write(&account_service_name(&id), &id, &secret_bytes)
            .map_err(|e| AccountSetupError::Storage(e.to_string()))?;
        self.inner
            .store
            .upsert_account(&id, AccountKind::Imap, &settings.email)
            .map_err(|e| AccountSetupError::Storage(e.to_string()))?;

        let settings_val = serde_json::to_value(&settings)
            .map_err(|e| AccountSetupError::Storage(e.to_string()))?;

        let mut guard = self
            .inner
            .records
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let record = if let Some(existing) = guard.iter_mut().find(|r| r.id == id) {
            existing.email = settings.email.clone();
            existing.status = ElectronAccountStatus::Ok;
            existing.settings = Some(settings_val);
            existing.clone()
        } else {
            let rec = AccountRecord {
                id,
                kind: AccountKind::Imap,
                email: settings.email,
                status: ElectronAccountStatus::Ok,
                identities: None,
                settings: Some(settings_val),
            };
            guard.push(rec.clone());
            rec
        };
        self.persist_records(&guard)
            .map_err(|e| AccountSetupError::Storage(e.to_string()))?;
        Ok(record)
    }

    /// Re-authenticates an existing `needs-sign-in` password `Account` using its stored settings.
    pub async fn reauth_password(
        &self,
        account_id: &str,
        new_password: &str,
        verifier: &dyn AccountVerifier,
    ) -> Result<AccountRecord, AccountSetupError> {
        let existing = self.record(account_id).ok_or_else(|| {
            AccountSetupError::Verify(format!("Account `{account_id}` not found."))
        })?;
        let raw_settings = existing.settings.as_ref().ok_or_else(|| {
            AccountSetupError::Verify(format!(
                "Account `{account_id}` is missing IMAP/SMTP settings."
            ))
        })?;
        let parsed: PasswordAccountSettings = serde_json::from_value(raw_settings.clone())
            .map_err(|e| AccountSetupError::Verify(format!("Invalid Account settings: {e}")))?;

        let input = PasswordAccountInput {
            provider: parsed.provider,
            email: parsed.email,
            user: Some(parsed.user),
            password: new_password.to_string(),
            imap: Some(ServerEndpointInput {
                host: parsed.imap.host,
                port: parsed.imap.port,
                security: parsed.imap.security,
            }),
            smtp: Some(ServerEndpointInput {
                host: parsed.smtp.host,
                port: parsed.smtp.port,
                security: parsed.smtp.security,
            }),
            saves_sent: parsed.saves_sent,
        };
        self.add_or_reauth_password(input, verifier).await
    }

    /// Marks `account_id` as `needs-sign-in` in memory and in `accounts.json`.
    pub fn mark_needs_sign_in(&self, account_id: &str) -> Result<(), AccountManagerError> {
        let mut guard = self
            .inner
            .records
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(rec) = guard.iter_mut().find(|r| r.id == account_id) else {
            return Err(AccountManagerError::NotFound(account_id.to_string()));
        };
        rec.status = ElectronAccountStatus::NeedsSignIn;
        self.persist_records(&guard)?;
        Ok(())
    }

    fn gmail_token_provider(
        &self,
        record: &AccountRecord,
        access_token: String,
        refresh_token: &str,
        google_client: Option<GoogleClientConfig>,
        on_sign_in_required: Option<SignInRequiredCallback>,
    ) -> Result<Arc<dyn TokenProvider>, AccountManagerError> {
        match google_client {
            Some(client) => Ok(Arc::new(GoogleTokenProvider::new(
                record.id.clone(),
                client,
                Arc::clone(&self.inner.cred_store),
                on_sign_in_required.unwrap_or_else(|| Arc::new(|_, _| {})),
            ))),
            None if !refresh_token.trim().is_empty() => Err(AccountManagerError::InvalidSettings(
                record.id.clone(),
                "Google OAuth client is not configured (set GOOGLE_OAUTH_REVERSED_CLIENT_ID on iOS); cannot refresh Gmail token".to_string(),
            )),
            None => Ok(Arc::new(StaticTokenProvider(access_token))),
        }
    }

    /// Builds an [`ImapConfig`] for `record` using credentials stored in `CredentialStore`.
    pub fn imap_config_for_record(
        &self,
        record: &AccountRecord,
        google_client: Option<GoogleClientConfig>,
        on_sign_in_required: Option<SignInRequiredCallback>,
    ) -> Result<ImapConfig, AccountManagerError> {
        let cred = self
            .inner
            .cred_store
            .read(&account_service_name(&record.id))?
            .ok_or_else(|| {
                AccountManagerError::InvalidSettings(
                    record.id.clone(),
                    "missing stored credentials".to_string(),
                )
            })?;
        let payload = parse_account_secret(cred.secret())?;

        match (record.kind, payload) {
            (
                AccountKind::Gmail,
                AccountSecretPayload::OAuthTokenSet {
                    access_token,
                    refresh_token,
                    ..
                },
            ) => {
                let provider = self.gmail_token_provider(
                    record,
                    access_token,
                    &refresh_token,
                    google_client,
                    on_sign_in_required,
                )?;
                Ok(ImapConfig::gmail(record.email.clone(), provider))
            }
            (AccountKind::Imap, AccountSecretPayload::Password { password }) => {
                let raw = record.settings.as_ref().ok_or_else(|| {
                    AccountManagerError::InvalidSettings(
                        record.id.clone(),
                        "missing IMAP settings".to_string(),
                    )
                })?;
                let parsed: PasswordAccountSettings =
                    serde_json::from_value(raw.clone()).map_err(|e| {
                        AccountManagerError::InvalidSettings(record.id.clone(), e.to_string())
                    })?;
                Ok(ImapConfig {
                    host: parsed.imap.host,
                    port: parsed.imap.port,
                    security: parsed.imap.security.into(),
                    user: parsed.user,
                    auth: ImapAuth::Password(password),
                    saves_sent: parsed.saves_sent,
                    tls_config: None,
                    idle_timeout: DEFAULT_IDLE_TIMEOUT,
                })
            }
            _ => Err(AccountManagerError::InvalidSettings(
                record.id.clone(),
                "credential payload does not match account kind".to_string(),
            )),
        }
    }

    /// Builds an [`SmtpConfig`] for `record` using credentials stored in `CredentialStore`.
    pub fn smtp_config_for_record(
        &self,
        record: &AccountRecord,
        google_client: Option<GoogleClientConfig>,
        on_sign_in_required: Option<SignInRequiredCallback>,
    ) -> Result<SmtpConfig, AccountManagerError> {
        let cred = self
            .inner
            .cred_store
            .read(&account_service_name(&record.id))?
            .ok_or_else(|| {
                AccountManagerError::InvalidSettings(
                    record.id.clone(),
                    "missing stored credentials".to_string(),
                )
            })?;
        let payload = parse_account_secret(cred.secret())?;

        match (record.kind, payload) {
            (
                AccountKind::Gmail,
                AccountSecretPayload::OAuthTokenSet {
                    access_token,
                    refresh_token,
                    ..
                },
            ) => {
                let provider = self.gmail_token_provider(
                    record,
                    access_token,
                    &refresh_token,
                    google_client,
                    on_sign_in_required,
                )?;
                Ok(SmtpConfig::gmail(record.email.clone(), provider))
            }
            (AccountKind::Imap, AccountSecretPayload::Password { password }) => {
                let raw = record.settings.as_ref().ok_or_else(|| {
                    AccountManagerError::InvalidSettings(
                        record.id.clone(),
                        "missing SMTP settings".to_string(),
                    )
                })?;
                let parsed: PasswordAccountSettings =
                    serde_json::from_value(raw.clone()).map_err(|e| {
                        AccountManagerError::InvalidSettings(record.id.clone(), e.to_string())
                    })?;
                let security = match parsed.smtp.security {
                    SecurityMode::Tls => SmtpSecurity::Tls,
                    SecurityMode::StartTls => SmtpSecurity::StartTls,
                    SecurityMode::None => SmtpSecurity::Plaintext,
                };
                Ok(SmtpConfig {
                    host: parsed.smtp.host,
                    port: parsed.smtp.port,
                    security,
                    auth: SmtpAuth::Password {
                        user: parsed.user,
                        password,
                    },
                    tls_config: None,
                    timeout: Duration::from_secs(30),
                })
            }
            _ => Err(AccountManagerError::InvalidSettings(
                record.id.clone(),
                "credential payload does not match account kind".to_string(),
            )),
        }
    }

    /// Triggers an immediate replay pass of queued `pending_changes` for `account_id`, if running.
    pub fn trigger_replay(&self, account_id: &str) {
        if let Ok(guard) = self.inner.sync_handles.lock()
            && let Some(handle) = guard.get(account_id)
        {
            handle.trigger_replay();
        }
    }

    /// Triggers an immediate incremental sync pass on every running `Account`, returning the
    /// ids of the `Account`s that were asked.
    pub fn trigger_sync_all(&self) -> Vec<AccountId> {
        let Ok(guard) = self.inner.sync_handles.lock() else {
            return Vec::new();
        };
        guard
            .iter()
            .map(|(account_id, handle)| {
                handle.trigger_sync();
                account_id.clone()
            })
            .collect()
    }

    /// Triggers debounced server Drafts sync (`APPEND` + `UID EXPUNGE`) on `account_id`'s live engine.
    pub fn trigger_drafts(&self, account_id: &str) {
        if let Ok(guard) = self.inner.sync_handles.lock()
            && let Some(handle) = guard.get(account_id)
        {
            handle.trigger_drafts();
        }
    }

    /// Registers an externally spawned [`SyncEngineHandle`] for `account_id`.
    pub async fn register_sync_handle(&self, account_id: &str, handle: SyncEngineHandle) {
        let prev = {
            let mut guard = self
                .inner
                .sync_handles
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.insert(account_id.to_string(), handle)
        };
        if let Some(old) = prev {
            old.stop().await;
        }
    }

    /// Registers a live [`SyncEngine`] for `account_id` so server search and on-demand fetch
    /// can query it after startup.
    pub fn register_sync_engine(&self, account_id: &str, engine: Arc<SyncEngine>) {
        let mut guard = self
            .inner
            .engines
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(account_id.to_string(), engine);
    }

    /// Returns the registered live [`SyncEngine`] for `account_id`, if any.
    pub fn engine_for(&self, account_id: &str) -> Option<Arc<SyncEngine>> {
        self.inner
            .engines
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(account_id)
            .cloned()
    }

    /// Returns a snapshot of all currently registered live [`SyncEngine`]s.
    pub fn active_engines(&self) -> Vec<Arc<SyncEngine>> {
        self.inner
            .engines
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .cloned()
            .collect()
    }

    /// Queries all currently registered live [`SyncEngine`]s matching `account_filter`.
    pub async fn search_server(
        &self,
        query: &ServerQuery,
        account_filter: Option<&str>,
    ) -> Result<usize, String> {
        let engines = self.active_engines();
        let mut total = 0usize;
        let mut first_err: Option<String> = None;
        for engine in engines {
            if account_filter.is_some_and(|want| want != engine.account_id()) {
                continue;
            }
            match engine.search_server(query).await {
                Ok(n) => total += n,
                Err(err) => {
                    if first_err.is_none() {
                        first_err = Some(err.to_string());
                    }
                }
            }
        }
        match first_err {
            Some(err) if total == 0 => Err(err),
            _ => Ok(total),
        }
    }

    /// Fetches raw RFC 5322 bytes for `(account_id, mailbox, uid)` on demand via the active
    /// [`SyncEngine`] or a short-lived [`ImapProvider`] connection if sync is not running.
    pub async fn fetch_message_raw(
        &self,
        account_id: &str,
        mailbox: &str,
        uid: u32,
    ) -> Result<Option<Vec<u8>>, SyncError> {
        if let Some(engine) = self.engine_for(account_id) {
            return engine.fetch_message_raw(mailbox, uid).await;
        }
        let Some(record) = self.record(account_id) else {
            return Ok(None);
        };
        let google_client = self.resolve_google_client();
        let imap_cfg = self
            .imap_config_for_record(&record, google_client, None)
            .map_err(|e| SyncError::Other(e.to_string()))?;
        let mut prov = ImapProvider::new(imap_cfg);
        prov.connect().await?;
        let fetched = prov.fetch_bodies(mailbox, &[uid]).await;
        let _ = prov.close().await;
        Ok(fetched?.into_iter().find(|m| m.uid == uid).map(|m| m.raw))
    }

    /// Appends `raw` with `\Seen` to `account_id`'s `Sent` mailbox when `!caps.saves_sent`.
    pub async fn append_sent_if_needed(
        &self,
        account_id: &str,
        raw: &[u8],
    ) -> Result<bool, SyncError> {
        if let Some(engine) = self.engine_for(account_id) {
            return engine.append_sent_if_needed(raw).await;
        }
        let Some(record) = self.record(account_id) else {
            return Ok(false);
        };
        let google_client = self.resolve_google_client();
        let imap_cfg = self
            .imap_config_for_record(&record, google_client, None)
            .map_err(|e| SyncError::Other(e.to_string()))?;
        if imap_cfg.saves_sent || record.kind == AccountKind::Gmail {
            return Ok(false);
        }
        let mut prov = ImapProvider::new(imap_cfg);
        prov.connect().await?;
        let res = async {
            if prov.caps().saves_sent {
                return Ok(false);
            }
            let boxes = prov.list_mailboxes().await?;
            let Some(sent) = boxes
                .into_iter()
                .find(|m| m.role == Some(MailboxRole::Sent))
            else {
                return Ok(false);
            };
            let flags = vec!["\\Seen".to_string()];
            prov.append(&sent.path, raw, &flags).await?;
            Ok(true)
        }
        .await;
        let _ = prov.close().await;
        res
    }

    /// Returns the number of currently active live sync handles.
    pub fn active_sync_count(&self) -> usize {
        self.inner
            .sync_handles
            .lock()
            .map(|guard| guard.len())
            .unwrap_or(0)
    }

    /// Stops any active background sync task for `account_id`.
    pub async fn stop_sync(&self, account_id: &str) {
        if let Ok(mut guard) = self.inner.engines.lock() {
            guard.remove(account_id);
        }
        let handle = {
            let mut guard = self
                .inner
                .sync_handles
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.remove(account_id)
        };
        if let Some(h) = handle {
            h.stop().await;
        }
    }

    /// Stops all active background sync tasks managed by this [`AccountManager`].
    pub async fn stop_all_syncs(&self) {
        if let Ok(mut guard) = self.inner.engines.lock() {
            guard.clear();
        }
        let handles: Vec<SyncEngineHandle> = {
            let mut guard = self
                .inner
                .sync_handles
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.drain().map(|(_, h)| h).collect()
        };
        for h in handles {
            h.stop().await;
        }
    }

    /// Starts a live [`SyncEngine`] task for `record`, replacing any prior task for that `Account`.
    pub async fn start_sync_for_record(
        &self,
        record: &AccountRecord,
        eng_cfg: SyncEngineConfig,
        observer: SyncObserver,
        google_client: Option<GoogleClientConfig>,
    ) -> Result<Arc<SyncEngine>, AccountManagerError> {
        self.stop_sync(&record.id).await;
        let resolved_google_client = google_client.or_else(|| self.resolve_google_client());
        let mgr_cb = self.clone();
        let sign_in_cb: SignInRequiredCallback = Arc::new(move |acct_id, _detail| {
            let _ = mgr_cb.mark_needs_sign_in(acct_id);
        });
        let imap_cfg = self.imap_config_for_record(
            record,
            resolved_google_client.clone(),
            Some(Arc::clone(&sign_in_cb)),
        )?;
        if let Ok(guard) = self.inner.smtp_router.lock()
            && let Some(ref router) = *guard
            && let Ok(smtp_cfg) =
                self.smtp_config_for_record(record, resolved_google_client, Some(sign_in_cb))
        {
            router.insert(
                record.id.clone(),
                Arc::new(MailSendTransport::new(smtp_cfg)),
            );
        }
        let engine = Arc::new(SyncEngine::new(
            eng_cfg,
            Box::new(ImapProvider::new(imap_cfg)),
            self.inner.store.clone(),
            observer,
        ));
        let handle = Arc::clone(&engine).spawn_live();
        self.register_sync_engine(&record.id, Arc::clone(&engine));
        self.register_sync_handle(&record.id, handle).await;
        Ok(engine)
    }

    /// Removes `account_id`: stops its sync task, removes its SMTP route, deletes its Keychain
    /// credential, cleans all SQLite rows, and updates `accounts.json`.
    pub async fn remove_account(&self, account_id: &str) -> Result<(), AccountManagerError> {
        self.stop_sync(account_id).await;
        if let Ok(guard) = self.inner.smtp_router.lock()
            && let Some(ref router) = *guard
        {
            router.remove(account_id);
        }
        self.inner
            .cred_store
            .delete(&account_service_name(account_id))?;
        self.inner.store.remove_account(account_id)?;

        let mut guard = self
            .inner
            .records
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.retain(|r| r.id != account_id);
        self.persist_records(&guard)?;
        Ok(())
    }
}

#[async_trait]
impl SentAppender for AccountManager {
    async fn append_sent(&self, account_id: &str, raw: &[u8]) -> Result<(), String> {
        self.append_sent_if_needed(account_id, raw)
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}
