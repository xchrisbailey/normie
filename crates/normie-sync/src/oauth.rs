//! Google Desktop OAuth2 PKCE loopback sign-in, token exchange, and refresh-token rotation.

use crate::imap_provider::TokenProvider;
use crate::provider::SyncError;
use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use normie_core::credentials::{CredentialStore, account_service_name};
use normie_core::current_epoch_ms;
use normie_core::safe_storage::{AccountSecretPayload, parse_account_secret};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fmt;
use std::net::TcpListener as StdTcpListener;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener as TokioTcpListener;
use tokio::sync::Mutex;
use url::Url;

/// Required Gmail IMAP/profile OAuth2 scope.
pub const GMAIL_SCOPE: &str = "https://mail.google.com/";
/// Default Google OAuth2 authorization endpoint.
pub const DEFAULT_AUTH_URI: &str = "https://accounts.google.com/o/oauth2/auth";
/// Default Google OAuth2 token endpoint.
pub const DEFAULT_TOKEN_URI: &str = "https://oauth2.googleapis.com/token";
/// Default Gmail profile endpoint (covered by `GMAIL_SCOPE`).
pub const DEFAULT_PROFILE_URI: &str = "https://gmail.googleapis.com/gmail/v1/users/me/profile";
/// Environment variable overriding the Google Desktop OAuth client JSON (inline JSON or file path).
pub const GOOGLE_CLIENT_ENV: &str = "NORMIE_GOOGLE_CLIENT";
/// Refresh tokens this long before expiry (5 minutes).
pub const DEFAULT_REFRESH_MARGIN_MS: i64 = 5 * 60 * 1000;

/// Errors produced during Google OAuth2 configuration, PKCE loopback, exchange, or refresh.
#[derive(Debug, Error)]
pub enum OAuthError {
    #[error("Google OAuth client configuration error: {0}")]
    Config(String),
    #[error("Sign-in required: {0}")]
    SignInRequired(String),
    #[error("Google sign-in timed out")]
    Timeout,
    #[error("failed to open browser for sign-in: {0}")]
    OpenUrl(String),
    #[error("{0}")]
    RedirectError(String),
    #[error("HTTP request failed: {0}")]
    Http(String),
    #[error("invalid OAuth response: {0}")]
    InvalidResponse(String),
    #[error("loopback I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Google Desktop / iOS OAuth2 client credentials and endpoints.
#[derive(Clone)]
pub struct GoogleClientConfig {
    pub client_id: String,
    pub client_secret: Option<String>,
    pub auth_uri: String,
    pub token_uri: String,
    pub profile_uri: String,
    pub redirect_scheme: Option<String>,
}

impl fmt::Debug for GoogleClientConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GoogleClientConfig")
            .field("client_id", &self.client_id)
            .field(
                "client_secret",
                &self.client_secret.as_ref().map(|_| "<redacted>"),
            )
            .field("auth_uri", &self.auth_uri)
            .field("token_uri", &self.token_uri)
            .field("profile_uri", &self.profile_uri)
            .field("redirect_scheme", &self.redirect_scheme)
            .finish()
    }
}

fn validate_ios_scheme(raw: &str) -> Result<String, OAuthError> {
    let scheme = raw.trim();
    if scheme
        .to_ascii_lowercase()
        .contains("normie-ios-placeholder")
    {
        return Err(OAuthError::Config(
            "GOOGLE_OAUTH_REVERSED_CLIENT_ID is not configured (placeholder scheme); set it in Xcode build settings".to_string(),
        ));
    }
    if scheme.is_empty()
        || scheme.contains("$(")
        || scheme.chars().any(char::is_whitespace)
        || scheme.contains(':')
        || scheme.contains('/')
    {
        return Err(OAuthError::Config(format!(
            "invalid iOS Google OAuth callback URL scheme `{raw}`"
        )));
    }
    Ok(scheme.to_string())
}

fn reverse_dot_segments(input: &str) -> Option<String> {
    let parts: Vec<&str> = input.split('.').collect();
    if parts.len() < 2 || parts.iter().any(|p| p.is_empty()) {
        return None;
    }
    Some(parts.into_iter().rev().collect::<Vec<_>>().join("."))
}

#[derive(Deserialize)]
struct RawGoogleClientFile {
    installed: Option<RawInstalledClient>,
}

#[derive(Deserialize)]
struct RawInstalledClient {
    client_id: Option<String>,
    client_secret: Option<String>,
    auth_uri: Option<String>,
    token_uri: Option<String>,
    profile_uri: Option<String>,
}

impl GoogleClientConfig {
    /// Parses a Google Cloud Desktop OAuth client JSON string (`{ "installed": { ... } }`).
    pub fn from_json_str(json: &str) -> Result<Self, OAuthError> {
        let parsed: RawGoogleClientFile = serde_json::from_str(json)
            .map_err(|e| OAuthError::Config(format!("invalid JSON: {e}")))?;
        let installed = parsed.installed.ok_or_else(|| {
            OAuthError::Config("missing `installed` Desktop client object".to_string())
        })?;
        let client_id = installed
            .client_id
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| OAuthError::Config("missing `installed.client_id`".to_string()))?;
        let client_secret = installed
            .client_secret
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        Ok(Self {
            client_id,
            client_secret,
            auth_uri: installed
                .auth_uri
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| DEFAULT_AUTH_URI.to_string()),
            token_uri: installed
                .token_uri
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| DEFAULT_TOKEN_URI.to_string()),
            profile_uri: installed
                .profile_uri
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| DEFAULT_PROFILE_URI.to_string()),
            redirect_scheme: None,
        })
    }

    /// Creates a public (secretless) iOS Google OAuth client from `client_id` and an optional
    /// reversed-client-ID `callback_scheme`.
    pub fn ios_public(
        client_id: impl Into<String>,
        callback_scheme: Option<impl Into<String>>,
    ) -> Result<Self, OAuthError> {
        let client_id = client_id.into().trim().to_string();
        if client_id.is_empty()
            || client_id.contains("$(")
            || client_id
                .to_ascii_lowercase()
                .contains("normie-ios-placeholder")
        {
            return Err(OAuthError::Config(
                "missing or invalid iOS Google OAuth client_id".to_string(),
            ));
        }
        let redirect_scheme = match callback_scheme {
            Some(raw) => {
                let raw = raw.into();
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    reverse_dot_segments(&client_id)
                } else {
                    Some(validate_ios_scheme(trimmed)?)
                }
            }
            None => reverse_dot_segments(&client_id),
        };
        Ok(Self {
            client_id,
            client_secret: None,
            auth_uri: DEFAULT_AUTH_URI.to_string(),
            token_uri: DEFAULT_TOKEN_URI.to_string(),
            profile_uri: DEFAULT_PROFILE_URI.to_string(),
            redirect_scheme,
        })
    }

    /// Creates a public iOS Google OAuth client from a reversed-client-ID custom URL scheme
    /// (e.g. `com.googleusercontent.apps.<id>` -> `<id>.apps.googleusercontent.com`).
    pub fn from_ios_reversed_scheme(scheme: impl Into<String>) -> Result<Self, OAuthError> {
        let raw_scheme = scheme.into();
        let validated = validate_ios_scheme(&raw_scheme)?;
        let client_id = reverse_dot_segments(&validated).unwrap_or_else(|| validated.clone());
        Ok(Self {
            client_id,
            client_secret: None,
            auth_uri: DEFAULT_AUTH_URI.to_string(),
            token_uri: DEFAULT_TOKEN_URI.to_string(),
            profile_uri: DEFAULT_PROFILE_URI.to_string(),
            redirect_scheme: Some(validated),
        })
    }

    /// Overrides the custom URL callback scheme used on iOS.
    pub fn with_redirect_scheme(mut self, scheme: impl Into<String>) -> Self {
        self.redirect_scheme = Some(scheme.into());
        self
    }

    /// Returns the iOS custom URL callback scheme (reversed client ID).
    pub fn ios_callback_scheme(&self) -> Result<String, OAuthError> {
        if let Some(ref scheme) = self.redirect_scheme {
            return validate_ios_scheme(scheme);
        }
        reverse_dot_segments(&self.client_id).ok_or_else(|| {
            OAuthError::Config(format!(
                "cannot derive reversed-client-ID callback scheme from `{}`",
                self.client_id
            ))
        })
    }

    /// Returns the iOS OAuth2 redirect URI (`<reversed-client-id>:/oauthredirect`).
    pub fn ios_redirect_uri(&self) -> Result<String, OAuthError> {
        let scheme = self.ios_callback_scheme()?;
        Ok(format!("{scheme}:/oauthredirect"))
    }

    /// Loads Google Desktop OAuth client JSON from `path`.
    pub fn load_from_path(path: &Path) -> Result<Self, OAuthError> {
        let raw = std::fs::read_to_string(path)
            .map_err(|e| OAuthError::Config(format!("could not read {}: {e}", path.display())))?;
        Self::from_json_str(&raw)
    }

    /// Parses `NORMIE_GOOGLE_CLIENT` either as inline JSON (starting with `{`) or as a file path.
    pub fn from_env_value(value: &str) -> Result<Self, OAuthError> {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return Err(OAuthError::Config(format!("{GOOGLE_CLIENT_ENV} is empty")));
        }
        if trimmed.starts_with('{') {
            Self::from_json_str(trimmed)
        } else {
            Self::load_from_path(Path::new(trimmed))
        }
    }

    /// Returns `~/.config/normie/google-oauth-client.json` when `HOME` is set.
    pub fn default_client_path() -> Option<PathBuf> {
        let home = std::env::var_os("HOME").filter(|h| !h.is_empty())?;
        Some(
            PathBuf::from(home)
                .join(".config")
                .join("normie")
                .join("google-oauth-client.json"),
        )
    }

    /// Loads Google Desktop OAuth client config from `NORMIE_GOOGLE_CLIENT` or `~/.config/normie/google-oauth-client.json`.
    pub fn load_default() -> Result<Self, OAuthError> {
        if let Ok(val) = std::env::var(GOOGLE_CLIENT_ENV)
            && !val.trim().is_empty()
        {
            return Self::from_env_value(&val);
        }
        let path = Self::default_client_path().ok_or_else(|| {
            OAuthError::Config(
                "HOME is unset and NORMIE_GOOGLE_CLIENT is not configured".to_string(),
            )
        })?;
        Self::load_from_path(&path)
    }

    /// Overrides the OAuth2 and Gmail profile endpoints with a base URL (for mock HTTP OAuth testing).
    pub fn with_base_url(mut self, base_url: &str) -> Self {
        let base = base_url.trim_end_matches('/');
        self.auth_uri = format!("{base}/o/oauth2/auth");
        self.token_uri = format!("{base}/token");
        self.profile_uri = format!("{base}/gmail/v1/users/me/profile");
        self
    }

    /// Overrides the OAuth2 authorization, token, and Gmail profile endpoints explicitly.
    pub fn with_endpoints(
        mut self,
        auth_uri: impl Into<String>,
        token_uri: impl Into<String>,
        profile_uri: impl Into<String>,
    ) -> Self {
        self.auth_uri = auth_uri.into();
        self.token_uri = token_uri.into();
        self.profile_uri = profile_uri.into();
        self
    }
}

/// OAuth2 token set persisted per Gmail `Account` (`expires_at` in ms since epoch).
#[derive(Clone, PartialEq, Eq)]
pub struct OAuthTokenSet {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at: i64,
}

impl OAuthTokenSet {
    /// Converts this token set into [`AccountSecretPayload::OAuthTokenSet`].
    pub fn to_secret_payload(&self) -> AccountSecretPayload {
        AccountSecretPayload::OAuthTokenSet {
            access_token: self.access_token.clone(),
            refresh_token: self.refresh_token.clone(),
            expires_at: self.expires_at,
        }
    }
}

impl fmt::Debug for OAuthTokenSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OAuthTokenSet")
            .field("access_token", &"<redacted>")
            .field("refresh_token", &"<redacted>")
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// PKCE verifier + S256 challenge pair.
#[derive(Clone, PartialEq, Eq)]
pub struct PkceChallenge {
    pub verifier: String,
    pub challenge: String,
}

impl fmt::Debug for PkceChallenge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PkceChallenge")
            .field("verifier", &"<redacted>")
            .field("challenge", &self.challenge)
            .finish()
    }
}

/// Computes the RFC 7636 `S256` code challenge for `verifier`.
pub fn pkce_challenge(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(digest)
}

/// Generates a random 48-byte PKCE verifier and its `S256` challenge.
pub fn generate_pkce() -> PkceChallenge {
    let mut bytes = [0u8; 48];
    getrandom::fill(&mut bytes).expect("OS RNG unavailable for PKCE verifier");
    let verifier = URL_SAFE_NO_PAD.encode(bytes);
    let challenge = pkce_challenge(&verifier);
    PkceChallenge {
        verifier,
        challenge,
    }
}

/// Generates a random 16-byte OAuth2 `state` parameter.
pub fn generate_state() -> String {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("OS RNG unavailable for OAuth state");
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Builds the full Google authorization URL for PKCE sign-in using any `redirect_uri`
/// (desktop `http://127.0.0.1:<port>` loopback or iOS `<reversed-client-id>:/oauthredirect`).
pub fn build_authorization_url(
    client: &GoogleClientConfig,
    redirect_uri: &str,
    challenge: &str,
    state: &str,
    login_hint: Option<&str>,
) -> Result<String, OAuthError> {
    let mut url = Url::parse(&client.auth_uri)
        .map_err(|e| OAuthError::Config(format!("invalid auth_uri `{}`: {e}", client.auth_uri)))?;
    {
        let mut pairs = url.query_pairs_mut();
        pairs.append_pair("client_id", &client.client_id);
        pairs.append_pair("redirect_uri", redirect_uri);
        pairs.append_pair("response_type", "code");
        pairs.append_pair("scope", GMAIL_SCOPE);
        pairs.append_pair("code_challenge", challenge);
        pairs.append_pair("code_challenge_method", "S256");
        pairs.append_pair("state", state);
        pairs.append_pair("access_type", "offline");
        pairs.append_pair("prompt", "consent");
        if let Some(hint) = login_hint.map(str::trim).filter(|s| !s.is_empty()) {
            pairs.append_pair("login_hint", hint);
        }
    }
    Ok(url.to_string())
}

/// Validates an OAuth2 redirect callback URL and extracts the authorization `code`,
/// verifying `state` matches `expected_state`.
pub fn parse_callback_url(callback_url: &str, expected_state: &str) -> Result<String, OAuthError> {
    let parsed = Url::parse(callback_url).map_err(|e| {
        OAuthError::RedirectError(format!(
            "Google sign-in returned an invalid redirect URL: {e}"
        ))
    })?;
    let params: HashMap<String, String> = parsed.query_pairs().into_owned().collect();
    if let Some(err) = params.get("error") {
        return Err(OAuthError::RedirectError(format!(
            "Google sign-in failed: {err}"
        )));
    }
    let state_ok = params.get("state").map(String::as_str) == Some(expected_state);
    if !state_ok {
        return Err(OAuthError::RedirectError(
            "Google sign-in returned an unexpected response".to_string(),
        ));
    }
    params
        .get("code")
        .cloned()
        .filter(|c| !c.is_empty())
        .ok_or_else(|| {
            OAuthError::RedirectError("Google sign-in returned an unexpected response".to_string())
        })
}

/// Ephemeral loopback HTTP server (`127.0.0.1:0`) receiving Google's OAuth2 redirect.
pub struct LoopbackAuthSession {
    listener: StdTcpListener,
    port: u16,
}

impl LoopbackAuthSession {
    /// Binds an ephemeral `127.0.0.1:0` TCP listener ready to accept the OAuth2 redirect.
    pub fn bind() -> Result<Self, OAuthError> {
        let listener = StdTcpListener::bind(("127.0.0.1", 0))?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        Ok(Self { listener, port })
    }

    /// Returns the loopback redirect URI (`http://127.0.0.1:<port>`).
    pub fn redirect_uri(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// Builds the full Google authorization URL for PKCE sign-in.
    pub fn authorization_url(
        &self,
        client: &GoogleClientConfig,
        challenge: &str,
        state: &str,
        login_hint: Option<&str>,
    ) -> Result<String, OAuthError> {
        build_authorization_url(client, &self.redirect_uri(), challenge, state, login_hint)
    }

    /// Waits up to `timeout` for the browser redirect on `/` and validates `state`.
    pub async fn wait_for_code(
        self,
        expected_state: &str,
        timeout: Duration,
    ) -> Result<String, OAuthError> {
        let listener = TokioTcpListener::from_std(self.listener)?;
        let expected_state = expected_state.to_string();

        tokio::time::timeout(timeout, async move {
            loop {
                let (mut stream, _) = listener.accept().await?;
                let (reader_half, mut writer_half) = stream.split();
                let mut buf_reader = BufReader::new(reader_half);
                let mut request_line = String::new();
                if buf_reader.read_line(&mut request_line).await? == 0 {
                    continue;
                }
                // Drain HTTP headers before replying.
                let mut hdr = String::new();
                loop {
                    hdr.clear();
                    let n = buf_reader.read_line(&mut hdr).await?;
                    if n == 0 || hdr == "\r\n" || hdr == "\n" {
                        break;
                    }
                }

                let target = request_line.split_whitespace().nth(1).unwrap_or("/");
                let full_url = Url::parse(&format!("http://127.0.0.1{target}"))
                    .unwrap_or_else(|_| Url::parse("http://127.0.0.1/").expect("valid base URL"));
                if full_url.path() != "/" {
                    let resp = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let _ = writer_half.write_all(resp.as_bytes()).await;
                    let _ = writer_half.flush().await;
                    continue;
                }

                let parsed = parse_callback_url(full_url.as_str(), &expected_state);
                let body_msg = if parsed.is_ok() {
                    "Signed in to Normie. You can close this tab."
                } else {
                    "Sign-in did not complete. You can close this tab and try again from Normie."
                };
                let html = format!(
                    "<!doctype html><meta charset=\"utf-8\"><title>Normie</title><body style=\"font:15px system-ui;padding:3em\">{body_msg}</body>"
                );
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html}",
                    html.len()
                );
                let _ = writer_half.write_all(resp.as_bytes()).await;
                let _ = writer_half.flush().await;

                return parsed;
            }
        })
        .await
        .map_err(|_| OAuthError::Timeout)?
    }
}

#[derive(Deserialize)]
struct RawTokenResponse {
    access_token: Option<String>,
    refresh_token: Option<String>,
    expires_in: Option<i64>,
    error: Option<String>,
    error_description: Option<String>,
}

async fn token_request(
    http: &reqwest::Client,
    client: &GoogleClientConfig,
    params: &[(&str, &str)],
    now_ms: i64,
) -> Result<(String, Option<String>, i64), OAuthError> {
    let mut form: Vec<(&str, &str)> = vec![("client_id", &client.client_id)];
    if let Some(secret) = client
        .client_secret
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        form.push(("client_secret", secret));
    }
    form.extend_from_slice(params);

    let res = http
        .post(&client.token_uri)
        .form(&form)
        .send()
        .await
        .map_err(|e| OAuthError::Http(e.to_string()))?;

    let status = res.status();
    let raw = res
        .json::<RawTokenResponse>()
        .await
        .map_err(|e| OAuthError::InvalidResponse(e.to_string()))?;

    let Some(access_token) = raw.access_token.filter(|s| !s.is_empty()) else {
        if raw.error.as_deref() == Some("invalid_grant") {
            return Err(OAuthError::SignInRequired(
                raw.error_description
                    .unwrap_or_else(|| "refresh token no longer valid".to_string()),
            ));
        }
        return Err(OAuthError::InvalidResponse(format!(
            "Google token request failed: {}",
            raw.error.unwrap_or_else(|| status.as_u16().to_string())
        )));
    };
    if !status.is_success() {
        return Err(OAuthError::InvalidResponse(format!(
            "Google token request failed ({status})"
        )));
    }

    let expires_in_secs = raw.expires_in.unwrap_or(3600).max(0);
    let expires_at = now_ms.saturating_add(expires_in_secs.saturating_mul(1000));
    let refresh_token = raw.refresh_token.filter(|s| !s.is_empty());
    Ok((access_token, refresh_token, expires_at))
}

/// Exchanges an authorization `code` + PKCE `verifier` for an [`OAuthTokenSet`].
pub async fn exchange_code(
    http: &reqwest::Client,
    client: &GoogleClientConfig,
    code: &str,
    redirect_uri: &str,
    verifier: &str,
    now_ms: i64,
) -> Result<OAuthTokenSet, OAuthError> {
    let (access_token, refresh_token, expires_at) = token_request(
        http,
        client,
        &[
            ("code", code),
            ("redirect_uri", redirect_uri),
            ("grant_type", "authorization_code"),
            ("code_verifier", verifier),
        ],
        now_ms,
    )
    .await?;

    let refresh_token = refresh_token.ok_or_else(|| {
        OAuthError::InvalidResponse("Google did not return a refresh token".to_string())
    })?;

    Ok(OAuthTokenSet {
        access_token,
        refresh_token,
        expires_at,
    })
}

/// Exchanges `refresh_token` for a fresh access token (and rotated refresh token if returned).
pub async fn refresh_access_token(
    http: &reqwest::Client,
    client: &GoogleClientConfig,
    refresh_token: &str,
    now_ms: i64,
) -> Result<OAuthTokenSet, OAuthError> {
    let (access_token, maybe_rotated, expires_at) = token_request(
        http,
        client,
        &[
            ("refresh_token", refresh_token),
            ("grant_type", "refresh_token"),
        ],
        now_ms,
    )
    .await?;

    Ok(OAuthTokenSet {
        access_token,
        refresh_token: maybe_rotated.unwrap_or_else(|| refresh_token.to_string()),
        expires_at,
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GmailProfileResponse {
    email_address: Option<String>,
}

/// Fetches the authenticated Gmail address from the Gmail API profile endpoint.
pub async fn fetch_gmail_address(
    http: &reqwest::Client,
    client: &GoogleClientConfig,
    access_token: &str,
) -> Result<String, OAuthError> {
    let res = http
        .get(&client.profile_uri)
        .bearer_auth(access_token)
        .send()
        .await
        .map_err(|e| OAuthError::Http(e.to_string()))?;

    if !res.status().is_success() {
        return Err(OAuthError::InvalidResponse(format!(
            "Could not read the Gmail address ({})",
            res.status().as_u16()
        )));
    }

    let profile = res
        .json::<GmailProfileResponse>()
        .await
        .map_err(|e| OAuthError::InvalidResponse(e.to_string()))?;
    profile
        .email_address
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            OAuthError::InvalidResponse(
                "Could not read the Gmail address (no address in the reply)".to_string(),
            )
        })
}

/// Runs the full Google Desktop OAuth2 PKCE loopback sign-in flow and fetches the Gmail address.
pub async fn sign_in_with_google<F>(
    client: &GoogleClientConfig,
    login_hint: Option<&str>,
    timeout: Duration,
    open_url: F,
) -> Result<(String, OAuthTokenSet), OAuthError>
where
    F: FnOnce(&str) -> Result<(), String>,
{
    let pkce = generate_pkce();
    let state = generate_state();
    let session = LoopbackAuthSession::bind()?;
    let redirect_uri = session.redirect_uri();
    let auth_url = session.authorization_url(client, &pkce.challenge, &state, login_hint)?;

    open_url(&auth_url).map_err(OAuthError::OpenUrl)?;
    let code = session.wait_for_code(&state, timeout).await?;

    let http = reqwest::Client::new();
    let tokens = exchange_code(
        &http,
        client,
        &code,
        &redirect_uri,
        &pkce.verifier,
        current_epoch_ms(),
    )
    .await?;
    let email = fetch_gmail_address(&http, client, &tokens.access_token).await?;
    Ok((email, tokens))
}

/// Callback invoked when a stored Google refresh token is revoked (`invalid_grant`).
pub type SignInRequiredCallback = Arc<dyn Fn(&str, &str) + Send + Sync>;

/// [`TokenProvider`] backed by `CredentialStore` and silent Google OAuth2 token refresh.
pub struct GoogleTokenProvider {
    account_id: String,
    client: GoogleClientConfig,
    cred_store: Arc<dyn CredentialStore>,
    http: reqwest::Client,
    refresh_margin_ms: i64,
    on_sign_in_required: SignInRequiredCallback,
    lock: Mutex<Option<OAuthTokenSet>>,
}

impl fmt::Debug for GoogleTokenProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GoogleTokenProvider")
            .field("account_id", &self.account_id)
            .field("client", &self.client)
            .finish_non_exhaustive()
    }
}

impl GoogleTokenProvider {
    /// Creates a new [`GoogleTokenProvider`] for `account_id`.
    pub fn new(
        account_id: impl Into<String>,
        client: GoogleClientConfig,
        cred_store: Arc<dyn CredentialStore>,
        on_sign_in_required: SignInRequiredCallback,
    ) -> Self {
        Self {
            account_id: account_id.into(),
            client,
            cred_store,
            http: reqwest::Client::new(),
            refresh_margin_ms: DEFAULT_REFRESH_MARGIN_MS,
            on_sign_in_required,
            lock: Mutex::new(None),
        }
    }

    fn load_stored_tokens(&self) -> Result<OAuthTokenSet, SyncError> {
        let service = account_service_name(&self.account_id);
        let cred = self
            .cred_store
            .read(&service)
            .map_err(|e| SyncError::Other(e.to_string()))?
            .ok_or_else(|| {
                let msg = "no stored Google OAuth credentials".to_string();
                (self.on_sign_in_required)(&self.account_id, &msg);
                SyncError::Rejected(msg)
            })?;
        match parse_account_secret(cred.secret()) {
            Ok(AccountSecretPayload::OAuthTokenSet {
                access_token,
                refresh_token,
                expires_at,
            }) => Ok(OAuthTokenSet {
                access_token,
                refresh_token,
                expires_at,
            }),
            _ => {
                let msg = "stored credential is not a Google OAuth token set".to_string();
                (self.on_sign_in_required)(&self.account_id, &msg);
                Err(SyncError::Rejected(msg))
            }
        }
    }
}

#[async_trait]
impl TokenProvider for GoogleTokenProvider {
    async fn access_token(&self) -> Result<String, SyncError> {
        let mut guard = self.lock.lock().await;
        let current = match guard.clone() {
            Some(t) => t,
            None => {
                let loaded = self.load_stored_tokens()?;
                *guard = Some(loaded.clone());
                loaded
            }
        };

        let now = current_epoch_ms();
        if current.expires_at.saturating_sub(now) > self.refresh_margin_ms {
            return Ok(current.access_token);
        }

        match refresh_access_token(&self.http, &self.client, &current.refresh_token, now).await {
            Ok(fresh) => {
                let json = serde_json::to_vec(&fresh.to_secret_payload())
                    .map_err(|e| SyncError::Other(e.to_string()))?;
                self.cred_store
                    .write(
                        &account_service_name(&self.account_id),
                        &self.account_id,
                        &json,
                    )
                    .map_err(|e| SyncError::Other(e.to_string()))?;
                *guard = Some(fresh.clone());
                Ok(fresh.access_token)
            }
            Err(OAuthError::SignInRequired(detail)) => {
                *guard = None;
                (self.on_sign_in_required)(&self.account_id, &detail);
                Err(SyncError::Rejected(format!("Sign-in required: {detail}")))
            }
            Err(err) => Err(SyncError::Other(err.to_string())),
        }
    }
}
