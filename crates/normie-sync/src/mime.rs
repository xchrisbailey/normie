//! MIME parsing, text/HTML extraction, inline `cid:` asset embedding, and attachment metadata
//! delegating body/attachment/cid parsing to [`normie_core::mime`].

use mail_parser::{HeaderName, Mailbox as MpMailbox, MessageParser};
use normie_core::domain::{Address, AttachmentInfo};
use normie_core::mime::{
    extract_attachments_from_message, extract_html_from_message,
    extract_inline_assets_from_message, extract_text_with_html_fallback,
};

pub use normie_core::mime::{
    INLINE_IMAGE_BUDGET_BYTES as INLINE_IMAGE_LIMIT_BYTES, InlineAsset, embed_inline_cid_images,
};

/// Complete parsed representation of an RFC 5322/MIME message.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParsedMime {
    pub subject: String,
    pub from: Option<Address>,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub reply_to: Vec<Address>,
    pub message_id: Option<String>,
    pub in_reply_to: Option<String>,
    pub references: Vec<String>,
    pub date_ms: i64,
    pub text: String,
    pub html: Option<String>,
    pub inline_assets: Vec<InlineAsset>,
    pub attachments: Vec<AttachmentInfo>,
    pub is_list: bool,
    pub snippet: String,
}

fn format_message_id(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with('<') && trimmed.ends_with('>') {
        trimmed.to_string()
    } else {
        format!("<{trimmed}>")
    }
}

fn map_mp_mailbox(mbox: MpMailbox<'_>) -> Option<Address> {
    let address = mbox.address()?.trim();
    if address.is_empty() {
        return None;
    }
    let name = mbox
        .name()
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(ToString::to_string);
    Some(Address {
        name,
        address: address.to_string(),
    })
}

fn map_address_list(list: Option<mail_parser::AddressList<'_>>) -> Vec<Address> {
    let Some(list) = list else {
        return Vec::new();
    };
    list.mailboxes().filter_map(map_mp_mailbox).collect()
}

/// Parses a raw RFC 5322 message into headers, text/HTML bodies, inline assets, and attachments.
pub fn parse_raw_message(raw: &[u8]) -> ParsedMime {
    if raw.is_empty() {
        return ParsedMime::default();
    }
    let Some(msg) = MessageParser::default().parse(raw) else {
        return ParsedMime::default();
    };

    let subject = msg.subject().unwrap_or_default().to_string();
    let from = map_address_list(msg.from()).into_iter().next();
    let to = map_address_list(msg.to());
    let cc = map_address_list(msg.cc());
    let reply_to = map_address_list(msg.reply_to());
    let message_id = msg.message_id().map(format_message_id);
    let in_reply_to = msg
        .in_reply_to()
        .and_then(|list| list.iter().next())
        .map(format_message_id);
    let references = msg
        .references()
        .map(|list| list.iter().map(format_message_id).collect())
        .unwrap_or_default();
    let date_ms = msg.date().map_or(0, |dt| dt.to_timestamp() * 1000);

    let text = extract_text_with_html_fallback(&msg);
    let html = extract_html_from_message(&msg);
    let inline_assets = extract_inline_assets_from_message(&msg);
    let attachments = extract_attachments_from_message(&msg);

    let is_list = is_list_headers(msg.root_part().raw_headers());
    let snippet = snippet_of(&text);

    ParsedMime {
        subject,
        from,
        to,
        cc,
        reply_to,
        message_id,
        in_reply_to,
        references,
        date_ms,
        text,
        html,
        inline_assets,
        attachments,
        is_list,
        snippet,
    }
}

/// Extracts plain text from raw RFC 5322 bytes (with HTML-to-text fallback for HTML-only mail).
pub fn extract_text(raw: &[u8]) -> String {
    if raw.is_empty() {
        return String::new();
    }
    let Some(msg) = MessageParser::default().parse(raw) else {
        return String::new();
    };
    extract_text_with_html_fallback(&msg)
}

/// Builds a compact single-line preview snippet (max 200 chars), skipping quoted `>` lines.
pub fn snippet_of(text: &str) -> String {
    let joined = text
        .lines()
        .filter(|line| !line.starts_with('>'))
        .collect::<Vec<_>>()
        .join(" ");
    let collapsed = joined.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(200).collect()
}

/// Returns `true` if raw RFC 5322 headers indicate mailing-list or bulk mail.
pub fn is_list_headers(headers_bytes: &[u8]) -> bool {
    if headers_bytes.is_empty() {
        return false;
    }
    let Some(msg) = MessageParser::default().parse_headers(headers_bytes) else {
        return false;
    };
    let h = msg.headers();
    if h.get(HeaderName::ListUnsubscribe).is_some() || h.get(HeaderName::ListId).is_some() {
        return true;
    }
    h.all(HeaderName::Other("Precedence".into()))
        .filter_map(|hdr| hdr.value().as_text())
        .any(|val| {
            let lower = val.trim().to_ascii_lowercase();
            matches!(lower.as_str(), "bulk" | "list" | "junk")
        })
}

/// Extracts Message-IDs (`<...>`) from a `References` header in oldest-first order.
pub fn references_from_headers(headers_bytes: &[u8]) -> Vec<String> {
    if headers_bytes.is_empty() {
        return Vec::new();
    }
    let Some(msg) = MessageParser::default().parse_headers(headers_bytes) else {
        return Vec::new();
    };
    msg.references()
        .map(|list| list.iter().map(format_message_id).collect())
        .unwrap_or_default()
}
