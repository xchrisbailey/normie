//! Markdown -> HTML conversion, RFC 5322 MIME construction (`mail-builder`),
//! and `rustls` SMTP delivery (`mail-send` `0.7`).
//!
//! CRITICAL: `Bcc:` headers are NEVER passed to `mail-builder`. Instead, `Bcc:` recipients
//! are supplied only in the explicit SMTP `RCPT TO` envelope so they never leak into headers.

use crate::imap_provider::{TokenProvider, default_tls_config};
use async_trait::async_trait;
use base64::Engine as _;
use mail_builder::MessageBuilder;
use mail_builder::headers::address::Address as MbAddress;
use mail_builder::headers::date::Date as MbDate;
use mail_builder::headers::message_id::MessageId as MbMessageId;
use mail_builder::headers::text::Text as MbText;
use mail_send::smtp::message::{Address as SmtpAddress, Message as SmtpMessage};
use mail_send::{Credentials as SmtpCredentials, SmtpClientBuilder};
use normie_core::domain::{Address, OutgoingMessage};
use pulldown_cmark::{Event, Options, Parser, html::push_html};
use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;
use thiserror::Error;
use tokio_rustls::TlsConnector;

const DEFAULT_SMTP_TIMEOUT: Duration = Duration::from_secs(30);

/// Errors returned while building or sending an outgoing message over SMTP.
#[derive(Debug, Error)]
pub enum SmtpError {
    #[error("SMTP permanent rejection ({code}): {message}")]
    Rejected { code: u16, message: String },
    #[error("SMTP transient error ({code:?}): {message}")]
    Transient { code: Option<u16>, message: String },
    #[error("SMTP authentication failed: {0}")]
    Auth(String),
    #[error("MIME build error: {0}")]
    Build(String),
}

impl SmtpError {
    /// Returns `true` for permanent `5xx` server rejections (or permanent auth/build failures).
    pub fn is_permanent(&self) -> bool {
        match self {
            Self::Rejected { .. } => true,
            Self::Transient { .. } => false,
            Self::Auth(_) => true,
            Self::Build(_) => true,
        }
    }
}

/// Transport security mode for [`SmtpConfig`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SmtpSecurity {
    #[default]
    Tls,
    StartTls,
    Plaintext,
}

/// Authentication mechanism for [`SmtpConfig`].
#[derive(Debug, Clone)]
pub enum SmtpAuth {
    XOauth2 {
        user: String,
        token_provider: Arc<dyn TokenProvider>,
    },
    Password {
        user: String,
        password: String,
    },
    None,
}

/// Connection configuration for [`MailSendTransport`].
#[derive(Debug, Clone)]
pub struct SmtpConfig {
    pub host: String,
    pub port: u16,
    pub security: SmtpSecurity,
    pub auth: SmtpAuth,
    pub tls_config: Option<Arc<rustls::ClientConfig>>,
    pub timeout: Duration,
}

impl SmtpConfig {
    /// Standard Gmail SMTP configuration (`smtp.gmail.com:465`, implicit TLS, fresh `XOAUTH2`).
    pub fn gmail(user: impl Into<String>, token_provider: Arc<dyn TokenProvider>) -> Self {
        Self {
            host: "smtp.gmail.com".to_string(),
            port: 465,
            security: SmtpSecurity::Tls,
            auth: SmtpAuth::XOauth2 {
                user: user.into(),
                token_provider,
            },
            tls_config: None,
            timeout: DEFAULT_SMTP_TIMEOUT,
        }
    }
}

/// Raw RFC 5322 bytes plus explicit SMTP envelope (`MAIL FROM` and `RCPT TO` list).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuiltMessage {
    pub raw: Vec<u8>,
    pub envelope_from: String,
    pub envelope_to: Vec<String>,
}

/// Converts Composer Markdown into clean HTML for the `text/html` MIME part.
///
/// Mirrors `markdownToHtml` in `src/core/compose.ts`: enables GFM tables/strikethrough/tasklists,
/// renders soft line breaks as `<br />`, and escapes raw HTML blocks/tags instead of passing them through.
pub fn markdown_to_html(markdown: &str) -> String {
    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_TABLES);
    opts.insert(Options::ENABLE_STRIKETHROUGH);
    opts.insert(Options::ENABLE_TASKLISTS);

    let events = Parser::new_ext(markdown, opts).map(|ev| match ev {
        Event::SoftBreak => Event::HardBreak,
        Event::Html(raw) | Event::InlineHtml(raw) => Event::Text(raw),
        other => other,
    });

    let mut body = String::new();
    push_html(&mut body, events);
    format!(
        "<!doctype html><html><body style=\"font-family: -apple-system, Helvetica, Arial, sans-serif; font-size: 14px; line-height: 1.5;\">{body}</body></html>"
    )
}

fn strip_angle_brackets(id: &str) -> &str {
    id.trim().trim_start_matches('<').trim_end_matches('>')
}

fn to_mb_address<'a>(addr: &'a Address) -> MbAddress<'a> {
    match &addr.name {
        Some(name) if !name.trim().is_empty() => {
            MbAddress::new_address(Some(name.trim()), addr.address.as_str())
        }
        _ => MbAddress::new_address(None::<&str>, addr.address.as_str()),
    }
}

fn to_mb_address_list<'a>(addrs: &'a [Address]) -> MbAddress<'a> {
    MbAddress::new_list(addrs.iter().map(to_mb_address).collect())
}

/// Builds an RFC 5322 MIME message without any `Bcc:` header, returning raw bytes and full
/// SMTP envelope recipients (`To` + `Cc` + `Bcc`).
pub fn build_mime(
    message: &OutgoingMessage,
    message_id: &str,
    date_secs: Option<i64>,
) -> Result<BuiltMessage, SmtpError> {
    build_mime_inner(message, message_id, date_secs, true)
}

/// Builds an RFC 5322 MIME message for a draft (`APPEND` to Drafts), allowing empty recipients.
pub fn build_draft_mime(
    message: &OutgoingMessage,
    message_id: &str,
    date_secs: Option<i64>,
) -> Result<BuiltMessage, SmtpError> {
    build_mime_inner(message, message_id, date_secs, false)
}

fn attachment_bytes(att: &normie_core::domain::AttachmentPayload) -> Result<Vec<u8>, SmtpError> {
    if !att.content_base64.trim().is_empty() {
        return base64::engine::general_purpose::STANDARD
            .decode(att.content_base64.trim())
            .map_err(|e| {
                SmtpError::Build(format!("invalid base64 attachment {}: {e}", att.filename))
            });
    }
    if let Some(ref path) = att.path {
        return std::fs::read(path).map_err(|e| {
            SmtpError::Build(format!(
                "failed to read attachment {} ({path}): {e}",
                att.filename
            ))
        });
    }
    Ok(Vec::new())
}

fn build_mime_inner(
    message: &OutgoingMessage,
    message_id: &str,
    date_secs: Option<i64>,
    require_recipients: bool,
) -> Result<BuiltMessage, SmtpError> {
    let from_addr = message.from.address.trim();
    if from_addr.is_empty() {
        return Err(SmtpError::Build("sender address is empty".to_string()));
    }

    let mut seen = HashSet::new();
    let mut envelope_to = Vec::new();
    for addr in message
        .to
        .iter()
        .chain(message.cc.iter())
        .chain(message.bcc.iter())
    {
        let trimmed = addr.address.trim();
        if trimmed.is_empty() {
            continue;
        }
        if seen.insert(trimmed.to_ascii_lowercase()) {
            envelope_to.push(trimmed.to_string());
        }
    }
    if require_recipients && envelope_to.is_empty() {
        return Err(SmtpError::Build("no recipients specified".to_string()));
    }

    let mut builder = MessageBuilder::new()
        .from(to_mb_address(&message.from))
        .subject(message.subject.as_str())
        .message_id(strip_angle_brackets(message_id))
        .header("X-Mailer", MbText::new("Normie"));

    if !message.to.is_empty() {
        builder = builder.to(to_mb_address_list(&message.to));
    }
    if !message.cc.is_empty() {
        builder = builder.cc(to_mb_address_list(&message.cc));
    }
    // IMPORTANT: Never call `.bcc(...)` on `MessageBuilder` — `Bcc` stays strictly in `envelope_to`.

    if let Some(secs) = date_secs {
        builder = builder.date(MbDate::new(secs));
    } else {
        builder = builder.date(MbDate::now());
    }

    if let Some(ref reply_to) = message.in_reply_to {
        let stripped = strip_angle_brackets(reply_to);
        if !stripped.is_empty() {
            builder = builder.in_reply_to(stripped);
        }
    }
    if let Some(ref refs) = message.references {
        let stripped: Vec<&str> = refs
            .iter()
            .map(|r| strip_angle_brackets(r))
            .filter(|r| !r.is_empty())
            .collect();
        if !stripped.is_empty() {
            builder = builder.references(MbMessageId::new_list(stripped.into_iter()));
        }
    }

    let html = markdown_to_html(&message.body);
    builder = builder.text_body(message.body.as_str()).html_body(html);

    for att in &message.attachments {
        let bytes = attachment_bytes(att)?;
        builder = builder.attachment(att.content_type.as_str(), att.filename.as_str(), bytes);
    }

    let raw = builder
        .write_to_vec()
        .map_err(|e| SmtpError::Build(e.to_string()))?;

    Ok(BuiltMessage {
        raw,
        envelope_from: from_addr.to_string(),
        envelope_to,
    })
}

/// Async SMTP transport abstraction used by the `Outbox` scheduler.
#[async_trait]
pub trait SmtpSender: Send + Sync {
    async fn send(&self, built: &BuiltMessage) -> Result<(), SmtpError>;
}

/// Production SMTP transport backed by `mail-send` `0.7` and `rustls`.
#[derive(Debug, Clone)]
pub struct MailSendTransport {
    config: SmtpConfig,
}

impl MailSendTransport {
    pub fn new(config: SmtpConfig) -> Self {
        Self { config }
    }
}

fn classify_mail_send_error(err: mail_send::Error) -> SmtpError {
    match err {
        mail_send::Error::UnexpectedReply(resp) => {
            let code = resp.code();
            let msg = format!("{code} {}", resp.message());
            if (500..600).contains(&code) {
                SmtpError::Rejected { code, message: msg }
            } else {
                SmtpError::Transient {
                    code: Some(code),
                    message: msg,
                }
            }
        }
        mail_send::Error::AuthenticationFailed(resp) => {
            let code = resp.code();
            let msg = format!("{code} {}", resp.message());
            if (500..600).contains(&code) {
                SmtpError::Auth(msg)
            } else {
                SmtpError::Transient {
                    code: Some(code),
                    message: msg,
                }
            }
        }
        mail_send::Error::MissingCredentials
        | mail_send::Error::UnsupportedAuthMechanism
        | mail_send::Error::MissingMailFrom
        | mail_send::Error::MissingRcptTo
        | mail_send::Error::InvalidTLSName => SmtpError::Build(err.to_string()),
        other => SmtpError::Transient {
            code: None,
            message: other.to_string(),
        },
    }
}

#[async_trait]
impl SmtpSender for MailSendTransport {
    async fn send(&self, built: &BuiltMessage) -> Result<(), SmtpError> {
        let tls_cfg = match &self.config.tls_config {
            Some(cfg) => Arc::clone(cfg),
            None => default_tls_config().map_err(|e| SmtpError::Transient {
                code: None,
                message: e.to_string(),
            })?,
        };
        let mut builder = SmtpClientBuilder::new_with_tls_connector(
            self.config.host.clone(),
            self.config.port,
            TlsConnector::from(tls_cfg),
        )
        .timeout(self.config.timeout);

        match &self.config.auth {
            SmtpAuth::XOauth2 {
                user,
                token_provider,
            } => {
                let token =
                    token_provider
                        .access_token()
                        .await
                        .map_err(|e| SmtpError::Transient {
                            code: None,
                            message: format!("failed to obtain OAuth2 token: {e}"),
                        })?;
                builder = builder.credentials(SmtpCredentials::new_xoauth2(user.clone(), token));
            }
            SmtpAuth::Password { user, password } => {
                builder = builder.credentials(SmtpCredentials::new(user.clone(), password.clone()));
            }
            SmtpAuth::None => {}
        }

        let smtp_message = SmtpMessage {
            mail_from: SmtpAddress {
                email: Cow::Borrowed(&built.envelope_from),
                parameters: Default::default(),
            },
            rcpt_to: built
                .envelope_to
                .iter()
                .map(|addr| SmtpAddress {
                    email: Cow::Borrowed(addr.as_str()),
                    parameters: Default::default(),
                })
                .collect(),
            body: Cow::Borrowed(&built.raw),
        };

        match self.config.security {
            SmtpSecurity::Tls | SmtpSecurity::StartTls => {
                let implicit = matches!(self.config.security, SmtpSecurity::Tls);
                let mut client = builder
                    .implicit_tls(implicit)
                    .connect()
                    .await
                    .map_err(classify_mail_send_error)?;
                client
                    .send(smtp_message)
                    .await
                    .map_err(classify_mail_send_error)?;
                let _ = client.quit().await;
            }
            SmtpSecurity::Plaintext => {
                let mut client = builder
                    .connect_plain()
                    .await
                    .map_err(classify_mail_send_error)?;
                client
                    .send(smtp_message)
                    .await
                    .map_err(classify_mail_send_error)?;
                let _ = client.quit().await;
            }
        }

        Ok(())
    }
}
