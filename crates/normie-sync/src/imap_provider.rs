//! Pure-`rustls` Tokio IMAP provider built on vendored `async-imap` `0.12`.

use crate::mime::{is_list_headers, references_from_headers};
use crate::provider::{AsyncMailProvider, ChangesOptions, IdleWatcher, ServerQuery, SyncError};
use async_imap::extensions::idle::IdleResponse;
use async_imap::imap_proto::{self, Response};
use async_imap::types::{Fetch, Flag, NameAttribute, ResponseData, UnsolicitedResponse};
use async_imap::{Authenticator, Client, Session};
use async_trait::async_trait;
use chrono::{DateTime, TimeZone, Utc};
use futures_util::TryStreamExt;
use normie_core::domain::{
    Address, Caps, ChangeSet, FlagChange, MailEvent, Mailbox, MailboxRole, MessageEdit, RawMessage,
    RemoteHeader, SyncState, decode_gmail_label, decode_imap_utf7_lossless, unescape_imap_quoted,
};
use normie_core::search::SearchField;
use rustls_platform_verifier::BuilderVerifierExt;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, watch};
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use utf7_imap::encode_utf7_imap;

const HEADER_CHUNK_SIZE: usize = 500;
/// Idle refresh interval (4 minutes) so NAT/sleep-dropped connections recover quickly.
pub const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(4 * 60);
const DEFAULT_COMMAND_TIMEOUT: Duration = Duration::from_secs(30);

async fn with_imap_timeout<T>(
    fut: impl std::future::Future<Output = Result<T, SyncError>>,
) -> Result<T, SyncError> {
    tokio::time::timeout(DEFAULT_COMMAND_TIMEOUT, fut)
        .await
        .map_err(|_| SyncError::Other("IMAP command timed out".to_string()))?
}

macro_rules! timed_session {
    ($self:ident, $fut:expr) => {{
        let res = tokio::time::timeout(DEFAULT_COMMAND_TIMEOUT, $fut).await;
        match res {
            Ok(val) => val,
            Err(_) => {
                $self.session = None;
                $self.selected_mailbox = None;
                Err(SyncError::Other("IMAP command timed out".to_string()))
            }
        }
    }};
}

/// Transport security mode for [`ImapConfig`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ImapSecurity {
    #[default]
    Tls,
    StartTls,
    Plaintext,
}

/// Supplies fresh OAuth2 access tokens on each new IMAP connection.
#[async_trait]
pub trait TokenProvider: Send + Sync + std::fmt::Debug {
    async fn access_token(&self) -> Result<String, SyncError>;
}

/// Simple constant [`TokenProvider`] for tests.
#[derive(Debug, Clone)]
pub struct StaticTokenProvider(pub String);

#[async_trait]
impl TokenProvider for StaticTokenProvider {
    async fn access_token(&self) -> Result<String, SyncError> {
        Ok(self.0.clone())
    }
}

/// Authentication mechanism for [`ImapConfig`].
#[derive(Debug, Clone)]
pub enum ImapAuth {
    XOAuth2(Arc<dyn TokenProvider>),
    Password(String),
}

/// Configuration for [`ImapProvider`].
#[derive(Debug, Clone)]
pub struct ImapConfig {
    pub host: String,
    pub port: u16,
    pub security: ImapSecurity,
    pub user: String,
    pub auth: ImapAuth,
    pub saves_sent: bool,
    pub tls_config: Option<Arc<rustls::ClientConfig>>,
    pub idle_timeout: Duration,
}

impl ImapConfig {
    /// Standard Gmail IMAP configuration (`imap.gmail.com:993`, implicit TLS, `XOAUTH2`).
    pub fn gmail(user: impl Into<String>, token_provider: Arc<dyn TokenProvider>) -> Self {
        Self {
            host: "imap.gmail.com".to_string(),
            port: 993,
            security: ImapSecurity::Tls,
            user: user.into(),
            auth: ImapAuth::XOAuth2(token_provider),
            saves_sent: true,
            tls_config: None,
            idle_timeout: DEFAULT_IDLE_TIMEOUT,
        }
    }
}

/// Builds a `rustls::ClientConfig` backed by `ring` and the OS certificate verifier
/// (`rustls-platform-verifier`).
pub fn default_tls_config() -> Result<Arc<rustls::ClientConfig>, SyncError> {
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| SyncError::Other(format!("TLS protocol config failed: {e}")))?;
    let cfg = builder
        .with_platform_verifier()
        .map_err(|e| SyncError::Other(format!("platform TLS verifier init failed: {e}")))?
        .with_no_client_auth();
    Ok(Arc::new(cfg))
}

/// Underlying TCP or pure-`rustls` TLS stream used by [`ImapProvider`].
#[derive(Debug)]
pub enum ImapStream {
    Plaintext(TcpStream),
    Tls(Box<TlsStream<TcpStream>>),
}

impl AsyncRead for ImapStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plaintext(s) => Pin::new(s).poll_read(cx, buf),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for ImapStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        match self.get_mut() {
            Self::Plaintext(s) => Pin::new(s).poll_write(cx, buf),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plaintext(s) => Pin::new(s).poll_flush(cx),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plaintext(s) => Pin::new(s).poll_shutdown(cx),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_shutdown(cx),
        }
    }
}

struct XOAuth2Authenticator {
    payload: String,
}

impl Authenticator for XOAuth2Authenticator {
    type Response = String;

    fn process(&mut self, _challenge: &[u8]) -> Self::Response {
        self.payload.clone()
    }
}

fn map_imap_err(err: async_imap::error::Error) -> SyncError {
    match err {
        async_imap::error::Error::No(msg) | async_imap::error::Error::Bad(msg) => {
            SyncError::Rejected(msg)
        }
        other => SyncError::Other(other.to_string()),
    }
}

async fn connect_session(
    cfg: &ImapConfig,
) -> Result<(Session<ImapStream>, async_imap::types::Capabilities, bool), SyncError> {
    with_imap_timeout(async {
        let addr = format!("{}:{}", cfg.host, cfg.port);
        let tcp = TcpStream::connect(&addr)
            .await
            .map_err(|e| SyncError::Other(format!("connect {addr}: {e}")))?;

        let stream = match cfg.security {
            ImapSecurity::Tls => {
                let tls_cfg = match &cfg.tls_config {
                    Some(c) => Arc::clone(c),
                    None => default_tls_config()?,
                };
                let connector = TlsConnector::from(tls_cfg);
                let server_name = rustls::pki_types::ServerName::try_from(cfg.host.clone())
                    .map_err(|e| SyncError::Other(format!("invalid TLS server name: {e}")))?;
                let tls = connector
                    .connect(server_name, tcp)
                    .await
                    .map_err(|e| SyncError::Other(format!("TLS handshake failed: {e}")))?;
                ImapStream::Tls(Box::new(tls))
            }
            ImapSecurity::StartTls | ImapSecurity::Plaintext => ImapStream::Plaintext(tcp),
        };

        let mut client = Client::new(stream);
        // Always consume the initial server greeting before sending AUTH/LOGIN/STARTTLS.
        let _greeting = client
            .read_response()
            .await
            .map_err(|e| SyncError::Other(format!("read greeting: {e}")))?
            .ok_or_else(|| {
                SyncError::Other("unexpected EOF waiting for IMAP greeting".to_string())
            })?;

        if cfg.security == ImapSecurity::StartTls {
            client
                .run_command_and_check_ok("STARTTLS", None)
                .await
                .map_err(map_imap_err)?;
            let ImapStream::Plaintext(tcp) = client.into_inner() else {
                return Err(SyncError::Other(
                    "expected plaintext stream for STARTTLS".to_string(),
                ));
            };
            let tls_cfg = match &cfg.tls_config {
                Some(c) => Arc::clone(c),
                None => default_tls_config()?,
            };
            let connector = TlsConnector::from(tls_cfg);
            let server_name = rustls::pki_types::ServerName::try_from(cfg.host.clone())
                .map_err(|e| SyncError::Other(format!("invalid TLS server name: {e}")))?;
            let tls = connector
                .connect(server_name, tcp)
                .await
                .map_err(|e| SyncError::Other(format!("STARTTLS handshake failed: {e}")))?;
            client = Client::new(ImapStream::Tls(Box::new(tls)));
        }

        let mut session = match &cfg.auth {
            ImapAuth::XOAuth2(provider) => {
                let token = provider.access_token().await?;
                let auth = XOAuth2Authenticator {
                    payload: format!("user={}\x01auth=Bearer {token}\x01\x01", cfg.user),
                };
                client
                    .authenticate("XOAUTH2", auth)
                    .await
                    .map_err(|(err, _)| map_imap_err(err))?
            }
            ImapAuth::Password(pass) => client
                .login(&cfg.user, pass)
                .await
                .map_err(|(err, _)| map_imap_err(err))?,
        };

        let server_caps = session.capabilities().await.map_err(map_imap_err)?;
        let mut qresync_enabled = false;
        if server_caps.has_str("QRESYNC")
            && let Ok(enabled) = session.enable("QRESYNC").await
        {
            qresync_enabled = enabled.has_str("QRESYNC");
        }

        Ok((session, server_caps, qresync_enabled))
    })
    .await
}

/// Pure-`rustls` Tokio IMAP [`AsyncMailProvider`].
pub struct ImapProvider {
    config: ImapConfig,
    session: Option<Session<ImapStream>>,
    caps: Caps,
    has_special_use: bool,
    has_uidplus: bool,
    selected_mailbox: Option<String>,
}

impl ImapProvider {
    pub fn new(config: ImapConfig) -> Self {
        Self {
            config,
            session: None,
            caps: Caps {
                saves_sent: false,
                ..Caps::default()
            },
            has_special_use: false,
            has_uidplus: false,
            selected_mailbox: None,
        }
    }

    fn session_mut(&mut self) -> Result<&mut Session<ImapStream>, SyncError> {
        self.session.as_mut().ok_or(SyncError::NotConnected)
    }

    async fn open_mailbox(
        &mut self,
        mailbox: &str,
        read_write: bool,
    ) -> Result<SyncState, SyncError> {
        let encoded = encode_utf7_imap(mailbox.to_string());
        let condstore = self.caps.condstore;
        let mbox = timed_session!(self, async {
            let session = self.session_mut()?;
            if read_write || condstore {
                if condstore {
                    session
                        .select_condstore(&encoded)
                        .await
                        .map_err(map_imap_err)
                } else {
                    session.select(&encoded).await.map_err(map_imap_err)
                }
            } else {
                session.examine(&encoded).await.map_err(map_imap_err)
            }
        })?;
        self.selected_mailbox = Some(mailbox.to_string());
        Ok(SyncState {
            uid_validity: mbox.uid_validity.unwrap_or(1).to_string(),
            uid_next: mbox.uid_next.unwrap_or(1),
            highest_modseq: mbox.highest_modseq.map(|m| m.to_string()),
        })
    }

    async fn search_window(
        &mut self,
        window_start_ms: i64,
        extra: Option<&str>,
    ) -> Result<Vec<u32>, SyncError> {
        let date_str = format_imap_search_date(window_start_ms);
        let query = match extra {
            Some(ex) if !ex.is_empty() => format!("{ex} SINCE {date_str}"),
            _ => format!("SINCE {date_str}"),
        };
        let set = timed_session!(self, async {
            let session = self.session_mut()?;
            session.uid_search(&query).await.map_err(map_imap_err)
        })?;
        let mut uids: Vec<u32> = set.into_iter().collect();
        uids.sort_unstable();
        Ok(uids)
    }

    async fn fetch_headers_internal(
        &mut self,
        mailbox: &str,
        uids: &[u32],
    ) -> Result<Vec<RemoteHeader>, SyncError> {
        if uids.is_empty() {
            return Ok(Vec::new());
        }
        let gmail = self.caps.labels;
        let query = if gmail {
            "(UID FLAGS ENVELOPE INTERNALDATE X-GM-LABELS X-GM-THRID X-GM-MSGID BODY.PEEK[HEADER.FIELDS (LIST-UNSUBSCRIBE LIST-ID PRECEDENCE)])"
        } else {
            "(UID FLAGS ENVELOPE INTERNALDATE BODY.PEEK[HEADER.FIELDS (REFERENCES LIST-UNSUBSCRIBE LIST-ID PRECEDENCE)])"
        };

        let mut out = Vec::with_capacity(uids.len());
        for chunk in uids.chunks(HEADER_CHUNK_SIZE) {
            let uid_set = join_uids(chunk);
            let fetches: Vec<Fetch> = timed_session!(self, async {
                let session = self.session_mut()?;
                let stream = session
                    .uid_fetch(&uid_set, query)
                    .await
                    .map_err(map_imap_err)?;
                stream.try_collect().await.map_err(map_imap_err)
            })?;
            for fetch in fetches {
                out.push(remote_header_from_fetch(&fetch, mailbox, gmail));
            }
        }
        Ok(out)
    }
}

#[async_trait]
impl AsyncMailProvider for ImapProvider {
    fn caps(&self) -> Caps {
        self.caps
    }

    async fn connect(&mut self) -> Result<(), SyncError> {
        let (session, server_caps, qresync_enabled) = connect_session(&self.config).await?;
        let gmail = server_caps.has_str("X-GM-EXT-1");
        self.caps = Caps {
            condstore: server_caps.has_str("CONDSTORE"),
            qresync: qresync_enabled,
            move_cap: server_caps.has_str("MOVE"),
            labels: gmail,
            server_threads: gmail,
            saves_sent: self.config.saves_sent,
        };
        self.has_special_use = server_caps.has_str("SPECIAL-USE") || server_caps.has_str("XLIST");
        self.has_uidplus = server_caps.has_str("UIDPLUS");
        self.selected_mailbox = None;
        self.session = Some(session);
        Ok(())
    }

    async fn close(&mut self) -> Result<(), SyncError> {
        self.selected_mailbox = None;
        if let Some(mut session) = self.session.take() {
            let _ = tokio::time::timeout(DEFAULT_COMMAND_TIMEOUT, session.logout()).await;
        }
        Ok(())
    }

    async fn list_mailboxes(&mut self) -> Result<Vec<Mailbox>, SyncError> {
        let has_special_use = self.has_special_use;
        let names: Vec<_> = timed_session!(self, async {
            let session = self.session_mut()?;
            let stream = session
                .list(Some(""), Some("*"))
                .await
                .map_err(map_imap_err)?;
            stream.try_collect().await.map_err(map_imap_err)
        })?;
        let mut out = Vec::new();
        for name in names {
            let attrs = name.attributes();
            if attrs.iter().any(|a| {
                matches!(a, NameAttribute::NoSelect)
                    || matches!(a, NameAttribute::Extension(ext) if ext.eq_ignore_ascii_case("\\NonExistent"))
            }) {
                continue;
            }
            let raw_name = if name.is_quoted_name() {
                unescape_imap_quoted(name.name())
            } else {
                name.name().to_string()
            };
            let decoded_path = decode_imap_utf7_lossless(&raw_name);
            let role = role_of(&decoded_path, attrs, has_special_use);
            out.push(Mailbox {
                path: decoded_path,
                role,
            });
        }
        Ok(out)
    }

    async fn changes(
        &mut self,
        mailbox: &str,
        since: Option<&SyncState>,
        opts: ChangesOptions,
    ) -> Result<ChangeSet, SyncError> {
        let state = self.open_mailbox(mailbox, false).await?;
        let gmail = self.caps.labels;
        let condstore = self.caps.condstore;
        let qresync = self.caps.qresync;

        if since.is_none_or(|s| s.uid_validity != state.uid_validity) {
            let mut uids = self.search_window(opts.window_start, None).await?;
            uids.reverse();
            let headers = self.fetch_headers_internal(mailbox, &uids).await?;
            return Ok(ChangeSet {
                state,
                reset: true,
                headers,
                flag_changes: Vec::new(),
                vanished: Vec::new(),
            });
        }

        let since = since.expect("checked above");
        let mut new_uids = if since.uid_next < state.uid_next {
            let range = format!("UID {}:*", since.uid_next);
            self.search_window(opts.window_start, Some(&range))
                .await?
                .into_iter()
                .filter(|&u| u >= since.uid_next)
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        new_uids.reverse();
        let headers = self.fetch_headers_internal(mailbox, &new_uids).await?;

        let mut flag_changes = Vec::new();
        let mut vanished = Vec::new();
        let flag_items = if gmail {
            "(UID FLAGS X-GM-LABELS)"
        } else {
            "(UID FLAGS)"
        };

        if condstore
            && let Some(prev_modseq) = since.highest_modseq.as_deref()
            && state.highest_modseq.as_deref() != Some(prev_modseq)
            && since.uid_next > 1
        {
            let range = format!("1:{}", since.uid_next - 1);
            let modifier = if qresync {
                format!("(CHANGEDSINCE {prev_modseq} VANISHED)")
            } else {
                format!("(CHANGEDSINCE {prev_modseq})")
            };
            let fetch_query = format!("{flag_items} {modifier}");
            let (fetches, vanished_uids) = timed_session!(self, async {
                let session = self.session_mut()?;
                // Drain any stale unsolicited responses before running CHANGEDSINCE fetch.
                while session.unsolicited_responses.try_recv().is_ok() {}
                let stream = session
                    .uid_fetch(&range, &fetch_query)
                    .await
                    .map_err(map_imap_err)?;
                let fetches: Vec<Fetch> = stream.try_collect().await.map_err(map_imap_err)?;
                let mut v_uids = Vec::new();
                while let Ok(unsol) = session.unsolicited_responses.try_recv() {
                    if let UnsolicitedResponse::Other(resp) = unsol
                        && let Response::Vanished { uids, .. } = resp.parsed()
                    {
                        for range in uids {
                            v_uids.extend(range.clone());
                        }
                    }
                }
                Ok::<_, SyncError>((fetches, v_uids))
            })?;
            for f in fetches {
                flag_changes.push(flag_change_from_fetch(&f, gmail));
            }
            vanished.extend(vanished_uids);
        } else if !condstore && since.uid_next > 1 {
            let known: Vec<u32> = self
                .search_window(opts.window_start, None)
                .await?
                .into_iter()
                .filter(|&u| u < since.uid_next)
                .collect();
            for chunk in known.chunks(HEADER_CHUNK_SIZE) {
                let uid_set = join_uids(chunk);
                let fetches: Vec<Fetch> = timed_session!(self, async {
                    let session = self.session_mut()?;
                    let stream = session
                        .uid_fetch(&uid_set, flag_items)
                        .await
                        .map_err(map_imap_err)?;
                    stream.try_collect().await.map_err(map_imap_err)
                })?;
                for f in fetches {
                    flag_changes.push(flag_change_from_fetch(&f, gmail));
                }
            }
        }

        Ok(ChangeSet {
            state,
            reset: false,
            headers,
            flag_changes,
            vanished,
        })
    }

    async fn uids(&mut self, mailbox: &str, opts: ChangesOptions) -> Result<Vec<u32>, SyncError> {
        self.open_mailbox(mailbox, false).await?;
        self.search_window(opts.window_start, None).await
    }

    async fn uids_before(&mut self, mailbox: &str, before_ms: i64) -> Result<Vec<u32>, SyncError> {
        self.open_mailbox(mailbox, false).await?;
        let date_str = format_imap_search_date(before_ms);
        let set = timed_session!(self, async {
            let session = self.session_mut()?;
            session
                .uid_search(format!("BEFORE {date_str}"))
                .await
                .map_err(map_imap_err)
        })?;
        let mut uids: Vec<u32> = set.into_iter().collect();
        uids.sort_unstable();
        Ok(uids)
    }

    async fn headers(
        &mut self,
        mailbox: &str,
        uids: &[u32],
    ) -> Result<Vec<RemoteHeader>, SyncError> {
        if uids.is_empty() {
            return Ok(Vec::new());
        }
        self.open_mailbox(mailbox, false).await?;
        self.fetch_headers_internal(mailbox, uids).await
    }

    async fn fetch_bodies(
        &mut self,
        mailbox: &str,
        uids: &[u32],
    ) -> Result<Vec<RawMessage>, SyncError> {
        if uids.is_empty() {
            return Ok(Vec::new());
        }
        self.open_mailbox(mailbox, false).await?;
        let uid_set = join_uids(uids);
        let fetches: Vec<Fetch> = timed_session!(self, async {
            let session = self.session_mut()?;
            let stream = session
                .uid_fetch(&uid_set, "(UID BODY.PEEK[])")
                .await
                .map_err(map_imap_err)?;
            stream.try_collect().await.map_err(map_imap_err)
        })?;
        let mut out = Vec::new();
        for f in fetches {
            if let (Some(uid), Some(body)) = (f.uid, f.body()) {
                out.push(RawMessage {
                    uid,
                    raw: body.to_vec(),
                });
            }
        }
        Ok(out)
    }

    async fn edit(
        &mut self,
        mailbox: &str,
        uids: &[u32],
        edit: &MessageEdit,
    ) -> Result<(), SyncError> {
        if uids.is_empty() {
            return Ok(());
        }
        self.open_mailbox(mailbox, true).await?;
        let uid_set = join_uids(uids);
        let gmail = self.caps.labels;

        let mut ops: Vec<(&'static str, &[String], bool)> = Vec::new();
        if let Some(flags) = edit.add_flags.as_deref()
            && !flags.is_empty()
        {
            ops.push(("+FLAGS.SILENT", flags, false));
        }
        if let Some(flags) = edit.remove_flags.as_deref()
            && !flags.is_empty()
        {
            ops.push(("-FLAGS.SILENT", flags, false));
        }
        if gmail
            && let Some(labels) = edit.add_labels.as_deref()
            && !labels.is_empty()
        {
            ops.push(("+X-GM-LABELS.SILENT", labels, true));
        }
        if gmail
            && let Some(labels) = edit.remove_labels.as_deref()
            && !labels.is_empty()
        {
            ops.push(("-X-GM-LABELS.SILENT", labels, true));
        }

        for (op, items, is_label) in ops {
            let formatted = items
                .iter()
                .map(|i| {
                    if is_label {
                        format_imap_gmail_label(i)
                    } else {
                        format_imap_flag(i)
                    }
                })
                .collect::<Vec<_>>()
                .join(" ");
            timed_session!(self, async {
                let session = self.session_mut()?;
                session
                    .run_command_and_check_ok(format!("UID STORE {uid_set} {op} ({formatted})"))
                    .await
                    .map_err(map_imap_err)
            })?;
        }
        Ok(())
    }

    async fn search(&mut self, mailbox: &str, query: &ServerQuery) -> Result<Vec<u32>, SyncError> {
        let Some(imap_query) = build_imap_search_criteria(query, self.caps.labels) else {
            return Ok(Vec::new());
        };
        self.open_mailbox(mailbox, false).await?;
        let set = timed_session!(self, async {
            let session = self.session_mut()?;
            session.uid_search(&imap_query).await.map_err(map_imap_err)
        })?;
        let mut uids: Vec<u32> = set.into_iter().collect();
        uids.sort_unstable();
        Ok(uids)
    }

    async fn move_messages(
        &mut self,
        mailbox: &str,
        uids: &[u32],
        destination: &str,
    ) -> Result<Vec<u32>, SyncError> {
        if uids.is_empty() {
            return Ok(Vec::new());
        }
        self.open_mailbox(mailbox, true).await?;
        let uid_set = join_uids(uids);
        let encoded_dest = encode_utf7_imap(destination.to_string());
        let move_cap = self.caps.move_cap;
        let has_uidplus = self.has_uidplus;

        // Collect Message-IDs before moving so we can still resolve destination UIDs if COPYUID is absent.
        let mut msg_ids: std::collections::HashMap<u32, String> = std::collections::HashMap::new();
        {
            let fetches: Vec<Fetch> = timed_session!(self, async {
                let session = self.session_mut()?;
                let stream = session
                    .uid_fetch(&uid_set, "(UID ENVELOPE)")
                    .await
                    .map_err(map_imap_err)?;
                stream.try_collect().await.map_err(map_imap_err)
            })?;
            for f in fetches {
                if let Some(uid) = f.uid
                    && let Some(mid) = f
                        .envelope()
                        .and_then(|e| e.message_id.as_deref())
                        .and_then(|b| decode_env_str(&f, b))
                        .and_then(|s| normalize_envelope_message_ids(&s).into_iter().next())
                {
                    msg_ids.insert(uid, mid);
                }
            }
        }

        let copy_uid = timed_session!(self, async {
            let session = self.session_mut()?;
            if move_cap {
                session
                    .uid_mv(&uid_set, &encoded_dest)
                    .await
                    .map_err(map_imap_err)
            } else {
                let copied = session
                    .uid_copy(&uid_set, &encoded_dest)
                    .await
                    .map_err(map_imap_err)?;
                session
                    .run_command_and_check_ok(format!(
                        "UID STORE {uid_set} +FLAGS.SILENT (\\Deleted)"
                    ))
                    .await
                    .map_err(map_imap_err)?;
                if has_uidplus {
                    let exp = session.uid_expunge(&uid_set).await.map_err(map_imap_err)?;
                    let _: Vec<u32> = exp.try_collect().await.map_err(map_imap_err)?;
                } else {
                    let exp = session.expunge().await.map_err(map_imap_err)?;
                    let _: Vec<u32> = exp.try_collect().await.map_err(map_imap_err)?;
                }
                Ok(copied)
            }
        })?;

        let mut out = if let Some(cu) = copy_uid {
            let map: std::collections::HashMap<u32, u32> = cu.uid_map().into_iter().collect();
            uids.iter()
                .map(|u| map.get(u).copied().unwrap_or(0))
                .collect()
        } else {
            vec![0; uids.len()]
        };

        if out.contains(&0) && !msg_ids.is_empty() {
            self.open_mailbox(destination, false).await?;
            for (idx, &src_uid) in uids.iter().enumerate() {
                if out[idx] != 0 {
                    continue;
                }
                if let Some(mid) = msg_ids.get(&src_uid) {
                    let escaped = mid.replace('\\', "\\\\").replace('"', "\\\"");
                    let query = format!("HEADER Message-ID \"{escaped}\"");
                    if let Ok(found) = timed_session!(self, async {
                        let session = self.session_mut()?;
                        session.uid_search(&query).await.map_err(map_imap_err)
                    }) && let Some(max_uid) = found.into_iter().max()
                    {
                        out[idx] = max_uid;
                    }
                }
            }
        }

        Ok(out)
    }

    async fn append(
        &mut self,
        mailbox: &str,
        raw: &[u8],
        flags: &[String],
    ) -> Result<Option<u32>, SyncError> {
        let encoded = encode_utf7_imap(mailbox.to_string());
        let flags_str = if flags.is_empty() {
            None
        } else {
            Some(format!("({})", flags.join(" ")))
        };
        let res = timed_session!(self, async {
            let session = self.session_mut()?;
            session
                .append(&encoded, flags_str.as_deref(), None, raw)
                .await
                .map_err(map_imap_err)
        })?;
        Ok(res.and_then(|au| au.first_uid()))
    }

    async fn delete_messages(&mut self, mailbox: &str, uids: &[u32]) -> Result<(), SyncError> {
        if uids.is_empty() {
            return Ok(());
        }
        self.open_mailbox(mailbox, true).await?;
        let uid_set = join_uids(uids);
        let has_uidplus = self.has_uidplus;
        timed_session!(self, async {
            let session = self.session_mut()?;
            session
                .run_command_and_check_ok(format!("UID STORE {uid_set} +FLAGS.SILENT (\\Deleted)"))
                .await
                .map_err(map_imap_err)?;
            if has_uidplus {
                let exp = session.uid_expunge(&uid_set).await.map_err(map_imap_err)?;
                let _: Vec<u32> = exp.try_collect().await.map_err(map_imap_err)?;
            } else {
                let exp = session.expunge().await.map_err(map_imap_err)?;
                let _: Vec<u32> = exp.try_collect().await.map_err(map_imap_err)?;
            }
            Ok(())
        })
    }

    async fn create_mailbox(&mut self, mailbox: &str) -> Result<(), SyncError> {
        let encoded = encode_utf7_imap(mailbox.to_string());
        timed_session!(self, async {
            let session = self.session_mut()?;
            session.create(&encoded).await.map_err(map_imap_err)
        })
    }

    fn idle_watcher(&self) -> Arc<dyn IdleWatcher> {
        Arc::new(ImapIdleWatcher {
            config: self.config.clone(),
        })
    }
}

struct ImapIdleWatcher {
    config: ImapConfig,
}

#[async_trait]
impl IdleWatcher for ImapIdleWatcher {
    async fn watch_idle(
        &self,
        mailbox: &str,
        mut cancel: watch::Receiver<bool>,
        events: mpsc::UnboundedSender<MailEvent>,
    ) -> Result<(), SyncError> {
        let (mut session, _, _) = connect_session(&self.config).await?;
        let encoded = encode_utf7_imap(mailbox.to_string());
        with_imap_timeout(async { session.select(&encoded).await.map_err(map_imap_err) }).await?;

        let mut idle_handle = session.idle();
        with_imap_timeout(async { idle_handle.init().await.map_err(map_imap_err) }).await?;

        let idle_timeout = self.config.idle_timeout;
        let mut should_exit = *cancel.borrow();

        while !should_exit {
            let (wait_fut, stop_src) = idle_handle.wait_with_timeout(idle_timeout);
            let wait_res = tokio::select! {
                res = wait_fut => res,
                _ = cancel.changed() => {
                    drop(stop_src);
                    break;
                }
            };

            match wait_res {
                Ok(IdleResponse::NewData(resp)) => {
                    if let Some(ev) = mail_event_from_response(mailbox, &resp) {
                        let _ = events.send(ev);
                    }
                    let next_session =
                        with_imap_timeout(async { idle_handle.done().await.map_err(map_imap_err) })
                            .await?;
                    while let Ok(unsol) = next_session.unsolicited_responses.try_recv() {
                        if let Some(ev) = mail_event_from_unsolicited(mailbox, &unsol) {
                            let _ = events.send(ev);
                        }
                    }
                    idle_handle = next_session.idle();
                    with_imap_timeout(async { idle_handle.init().await.map_err(map_imap_err) })
                        .await?;
                }
                Ok(IdleResponse::Timeout) => {
                    let next_session =
                        with_imap_timeout(async { idle_handle.done().await.map_err(map_imap_err) })
                            .await?;
                    idle_handle = next_session.idle();
                    with_imap_timeout(async { idle_handle.init().await.map_err(map_imap_err) })
                        .await?;
                }
                Ok(IdleResponse::ManualInterrupt) => {
                    should_exit = true;
                }
                Err(err) => {
                    return Err(map_imap_err(err));
                }
            }
        }

        if let Ok(Ok(mut sess)) =
            tokio::time::timeout(DEFAULT_COMMAND_TIMEOUT, idle_handle.done()).await
        {
            let _ = tokio::time::timeout(DEFAULT_COMMAND_TIMEOUT, sess.logout()).await;
        }
        Ok(())
    }
}

fn join_uids(uids: &[u32]) -> String {
    uids.iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

fn is_imap_atom_char(b: u8) -> bool {
    b > 0x20 && b < 0x7f && !matches!(b, b'(' | b')' | b'{' | b'%' | b'*' | b'"' | b'\\' | b']')
}

fn format_imap_flag(s: &str) -> String {
    if s.starts_with('\\') || !s.contains(' ') {
        s.to_string()
    } else {
        format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

fn format_imap_gmail_label(s: &str) -> String {
    if let Some(rest) = s.strip_prefix('\\') {
        if !rest.is_empty() && rest.bytes().all(is_imap_atom_char) {
            return s.to_string();
        }
        return format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""));
    }
    let encoded = encode_utf7_imap(s.to_string());
    if !encoded.is_empty() && encoded.bytes().all(is_imap_atom_char) {
        encoded
    } else {
        format!("\"{}\"", encoded.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

fn quote_imap_search_str(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Builds an IMAP `UID SEARCH` criteria string from a [`ServerQuery`].
///
/// Uses `X-GM-RAW` on Gmail (`gmail == true`) and standard RFC 3501 keys (`FROM`, `TO`,
/// `SUBJECT`, `TEXT`, `UNSEEN`/`SEEN`, `FLAGGED`/`UNFLAGGED`, `SINCE`, `BEFORE`) elsewhere.
pub fn build_imap_search_criteria(query: &ServerQuery, gmail: bool) -> Option<String> {
    if query.is_empty() {
        return None;
    }
    if gmail {
        let raw = query.raw.trim();
        if raw.is_empty() {
            return None;
        }
        return Some(format!("X-GM-RAW {}", quote_imap_search_str(raw)));
    }

    let mut parts = Vec::new();
    for term in &query.terms {
        let q = quote_imap_search_str(&term.text);
        match term.field {
            Some(SearchField::From) => parts.push(format!("FROM {q}")),
            Some(SearchField::To) => parts.push(format!("TO {q}")),
            Some(SearchField::Subject) => parts.push(format!("SUBJECT {q}")),
            None => parts.push(format!("TEXT {q}")),
        }
    }
    match query.unread {
        Some(true) => parts.push("UNSEEN".to_string()),
        Some(false) => parts.push("SEEN".to_string()),
        None => {}
    }
    match query.starred {
        Some(true) => parts.push("FLAGGED".to_string()),
        Some(false) => parts.push("UNFLAGGED".to_string()),
        None => {}
    }
    if let Some(after_ms) = query.after_ms {
        parts.push(format!("SINCE {}", format_imap_search_date(after_ms)));
    }
    if let Some(before_ms) = query.before_ms {
        parts.push(format!("BEFORE {}", format_imap_search_date(before_ms)));
    }
    if parts.is_empty() {
        parts.push("ALL".to_string());
    }
    Some(parts.join(" "))
}

fn format_imap_search_date(ms: i64) -> String {
    let dt = DateTime::<Utc>::from_timestamp_millis(ms)
        .unwrap_or_else(|| Utc.timestamp_millis_opt(0).unwrap());
    dt.format("%d-%b-%Y").to_string()
}

fn role_of(path: &str, attrs: &[NameAttribute<'_>], has_special_use: bool) -> Option<MailboxRole> {
    if path.eq_ignore_ascii_case("INBOX") {
        return Some(MailboxRole::Inbox);
    }
    for attr in attrs {
        let role = match attr {
            NameAttribute::All => Some(MailboxRole::All),
            NameAttribute::Archive => Some(MailboxRole::Archive),
            NameAttribute::Drafts => Some(MailboxRole::Drafts),
            NameAttribute::Flagged => Some(MailboxRole::Flagged),
            NameAttribute::Junk => Some(MailboxRole::Junk),
            NameAttribute::Sent => Some(MailboxRole::Sent),
            NameAttribute::Trash => Some(MailboxRole::Trash),
            NameAttribute::Extension(ext) => {
                if ext.eq_ignore_ascii_case("\\All") {
                    Some(MailboxRole::All)
                } else if ext.eq_ignore_ascii_case("\\Archive") {
                    Some(MailboxRole::Archive)
                } else if ext.eq_ignore_ascii_case("\\Drafts") {
                    Some(MailboxRole::Drafts)
                } else if ext.eq_ignore_ascii_case("\\Flagged") {
                    Some(MailboxRole::Flagged)
                } else if ext.eq_ignore_ascii_case("\\Junk") {
                    Some(MailboxRole::Junk)
                } else if ext.eq_ignore_ascii_case("\\Sent") {
                    Some(MailboxRole::Sent)
                } else if ext.eq_ignore_ascii_case("\\Trash") {
                    Some(MailboxRole::Trash)
                } else {
                    None
                }
            }
            _ => None,
        };
        if role.is_some() {
            return role;
        }
    }
    if !has_special_use {
        let leaf = path
            .rsplit(['/', '.'])
            .next()
            .unwrap_or(path)
            .to_ascii_lowercase();
        let lower = path.to_ascii_lowercase();
        for name in [lower.as_str(), leaf.as_str()] {
            match name {
                "sent" | "sent messages" | "sent items" | "sent mail" => {
                    return Some(MailboxRole::Sent);
                }
                "drafts" => return Some(MailboxRole::Drafts),
                "archive" | "archives" => return Some(MailboxRole::Archive),
                "trash" | "deleted messages" | "deleted items" | "deleted" | "bin" => {
                    return Some(MailboxRole::Trash);
                }
                "junk" | "spam" => return Some(MailboxRole::Junk),
                _ => {}
            }
        }
    }
    None
}

fn flag_to_string(flag: &Flag<'_>) -> String {
    match flag {
        Flag::Seen => "\\Seen".to_string(),
        Flag::Answered => "\\Answered".to_string(),
        Flag::Flagged => "\\Flagged".to_string(),
        Flag::Deleted => "\\Deleted".to_string(),
        Flag::Draft => "\\Draft".to_string(),
        Flag::Recent => "\\Recent".to_string(),
        Flag::MayCreate => "\\*".to_string(),
        Flag::Custom(s) => s.to_string(),
    }
}

fn flag_change_from_fetch(fetch: &Fetch, gmail: bool) -> FlagChange {
    let flags: Vec<String> = fetch.flags().map(|f| flag_to_string(&f)).collect();
    let labels = if gmail {
        Some(
            fetch
                .gmail_labels()
                .map(|ls| ls.iter().map(|l| decode_gmail_label(l)).collect())
                .unwrap_or_default(),
        )
    } else {
        None
    };
    FlagChange {
        uid: fetch.uid.unwrap_or(0),
        flags,
        labels,
    }
}

fn decode_env_str(fetch: &Fetch, bytes: &[u8]) -> Option<String> {
    let s = std::str::from_utf8(bytes).ok()?;
    if fetch.is_quoted_slice(bytes) {
        Some(unescape_imap_quoted(s))
    } else {
        Some(s.to_string())
    }
}

fn map_env_addr(fetch: &Fetch, a: &imap_proto::Address<'_>) -> Option<Address> {
    let mailbox = a
        .mailbox
        .as_deref()
        .and_then(|b| decode_env_str(fetch, b))
        .unwrap_or_default();
    let host = a
        .host
        .as_deref()
        .and_then(|b| decode_env_str(fetch, b))
        .unwrap_or_default();
    if mailbox.is_empty() && host.is_empty() {
        return None;
    }
    let address = if host.is_empty() {
        mailbox
    } else {
        format!("{mailbox}@{host}")
    };
    let name = a
        .name
        .as_deref()
        .and_then(|b| decode_env_str(fetch, b))
        .map(|s| decode_rfc2047_if_needed(&s))
        .filter(|s| !s.is_empty());
    Some(Address { name, address })
}

fn decode_rfc2047_if_needed(raw: &str) -> String {
    let trimmed = raw.trim();
    if !trimmed.contains("=?") {
        return trimmed.to_string();
    }
    let synthetic = format!("Subject: {trimmed}\r\n\r\n");
    mail_parser::MessageParser::default()
        .parse_headers(synthetic.as_bytes())
        .and_then(|m| m.subject().map(ToString::to_string))
        .unwrap_or_else(|| trimmed.to_string())
}

fn parse_rfc2822_date_ms(bytes: &[u8]) -> Option<i64> {
    let s = std::str::from_utf8(bytes).ok()?.trim();
    if let Ok(dt) = DateTime::parse_from_rfc2822(s) {
        return Some(dt.timestamp_millis());
    }
    mail_parser::DateTime::parse_rfc822(s).map(|dt| dt.to_timestamp() * 1000)
}

fn normalize_envelope_message_ids(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut rest = trimmed;
    while let Some(start) = rest.find('<') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('>') else {
            break;
        };
        let inner = after[..end].trim();
        if !inner.is_empty() && !inner.chars().any(char::is_whitespace) {
            out.push(format!("<{inner}>"));
        }
        rest = &after[end + 1..];
    }
    if out.is_empty() {
        let bare = trimmed.trim_matches(|c| c == '<' || c == '>').trim();
        if !bare.is_empty() {
            out.push(format!("<{bare}>"));
        }
    }
    out
}

fn remote_header_from_fetch(fetch: &Fetch, mailbox: &str, gmail: bool) -> RemoteHeader {
    let uid = fetch.uid.unwrap_or(0);
    let remote_id = if gmail {
        fetch
            .gmail_msg_id()
            .map(|id| id.to_string())
            .unwrap_or_else(|| format!("{mailbox}:{uid}"))
    } else {
        format!("{mailbox}:{uid}")
    };
    let thread_id = if gmail {
        fetch.gmail_thr_id().map(|id| id.to_string())
    } else {
        None
    };

    let env = fetch.envelope();
    let subject = env
        .and_then(|e| e.subject.as_deref())
        .and_then(|b| decode_env_str(fetch, b))
        .map(|s| decode_rfc2047_if_needed(&s))
        .unwrap_or_default();
    let from = env
        .and_then(|e| e.from.as_deref())
        .and_then(|list| list.iter().find_map(|a| map_env_addr(fetch, a)));
    let to: Vec<Address> = env
        .and_then(|e| e.to.as_deref())
        .map(|list| list.iter().filter_map(|a| map_env_addr(fetch, a)).collect())
        .unwrap_or_default();
    let message_id = env
        .and_then(|e| e.message_id.as_deref())
        .and_then(|b| decode_env_str(fetch, b))
        .and_then(|s| normalize_envelope_message_ids(&s).into_iter().next());
    let in_reply_to_ids = env
        .and_then(|e| e.in_reply_to.as_deref())
        .and_then(|b| decode_env_str(fetch, b))
        .map(|s| normalize_envelope_message_ids(&s))
        .unwrap_or_default();
    let in_reply_to = in_reply_to_ids.first().cloned();
    let date = env
        .and_then(|e| e.date.as_deref())
        .and_then(parse_rfc2822_date_ms)
        .or_else(|| fetch.internal_date().map(|dt| dt.timestamp_millis()))
        .unwrap_or(0);

    let flags: Vec<String> = fetch.flags().map(|f| flag_to_string(&f)).collect();
    let labels: Vec<String> = if gmail {
        fetch
            .gmail_labels()
            .map(|ls| ls.iter().map(|l| decode_gmail_label(l)).collect())
            .unwrap_or_default()
    } else {
        vec![mailbox.to_string()]
    };

    let header_bytes = fetch.header();

    let references = if gmail {
        None
    } else {
        let mut refs = header_bytes
            .map(references_from_headers)
            .unwrap_or_default();
        for extra in in_reply_to_ids.into_iter().skip(1) {
            if !refs.contains(&extra) {
                refs.push(extra);
            }
        }
        if refs.is_empty() { None } else { Some(refs) }
    };
    let is_list = header_bytes.map(is_list_headers);

    RemoteHeader {
        uid,
        remote_id,
        thread_id,
        message_id,
        in_reply_to,
        references,
        subject,
        from,
        to,
        date,
        flags,
        labels,
        is_list,
    }
}

fn mail_event_from_response(mailbox: &str, resp: &ResponseData) -> Option<MailEvent> {
    match resp.parsed() {
        Response::MailboxData(imap_proto::MailboxDatum::Exists(_)) => Some(MailEvent::Exists {
            mailbox: mailbox.to_string(),
        }),
        Response::Expunge(_) => Some(MailEvent::Expunge {
            mailbox: mailbox.to_string(),
            uid: None,
        }),
        Response::Vanished { uids, .. } => Some(MailEvent::Expunge {
            mailbox: mailbox.to_string(),
            uid: uids.first().map(|r| *r.start()),
        }),
        Response::Fetch(_, attrs) => {
            let mut uid = 0u32;
            let mut flags = Vec::new();
            for attr in attrs {
                match attr {
                    imap_proto::AttributeValue::Uid(u) => uid = *u,
                    imap_proto::AttributeValue::Flags(fs) => {
                        flags = fs.iter().map(|f| f.to_string()).collect();
                    }
                    _ => {}
                }
            }
            Some(MailEvent::Flags {
                mailbox: mailbox.to_string(),
                uid,
                flags,
            })
        }
        _ => None,
    }
}

fn mail_event_from_unsolicited(mailbox: &str, unsol: &UnsolicitedResponse) -> Option<MailEvent> {
    match unsol {
        UnsolicitedResponse::Exists(_) => Some(MailEvent::Exists {
            mailbox: mailbox.to_string(),
        }),
        UnsolicitedResponse::Expunge(_) => Some(MailEvent::Expunge {
            mailbox: mailbox.to_string(),
            uid: None,
        }),
        UnsolicitedResponse::Other(resp) => mail_event_from_response(mailbox, resp),
        _ => None,
    }
}
