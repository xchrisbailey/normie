//! MIME parsing, text/HTML extraction, inline `cid:` asset embedding, and attachment metadata
//! powered by [`mail_parser`].

use base64::Engine as _;
use mail_parser::{HeaderName, Mailbox as MpMailbox, MessageParser, PartKind};
use normie_core::domain::{Address, AttachmentInfo};

/// Inline `cid:` image embedding budget (8 MiB), matching `src/core/mime.ts`.
pub const INLINE_IMAGE_LIMIT_BYTES: usize = 8 * 1024 * 1024;

/// An inline `cid:` image extracted from a MIME message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineAsset {
    pub content_id: String,
    pub content_type: String,
    pub data: Vec<u8>,
}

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

fn content_type_string(part: &mail_parser::MessagePart<'_>) -> String {
    match part.content_type() {
        Some(ct) => match ct.subtype() {
            Some(sub) => format!("{}/{}", ct.ctype(), sub).to_ascii_lowercase(),
            None => ct.ctype().to_ascii_lowercase(),
        },
        None => "application/octet-stream".to_string(),
    }
}

fn is_inline_image(part: &mail_parser::MessagePart<'_>) -> bool {
    let is_image = part
        .content_type()
        .is_some_and(|ct| ct.ctype().eq_ignore_ascii_case("image"));
    is_image && part.content_id().is_some() && part.is_inline()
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

    let text = extract_text_from_message(&msg);

    let html_parts: Vec<String> = msg
        .html_body()
        .filter(|p| matches!(p.kind(), PartKind::Html))
        .filter_map(|p| p.text().map(|t| t.into_owned()))
        .collect();
    let html = (!html_parts.is_empty()).then(|| html_parts.join("\n"));

    let mut inline_assets = Vec::new();
    for part in msg.parts() {
        if is_inline_image(&part)
            && let Some(cid) = part.content_id()
        {
            let clean_cid = cid.trim_matches(|c| c == '<' || c == '>').to_string();
            inline_assets.push(InlineAsset {
                content_id: clean_cid,
                content_type: content_type_string(&part),
                data: part.decoded().into_owned(),
            });
        }
    }

    let mut attachments = Vec::new();
    for (index, part) in msg.attachments().enumerate() {
        if is_inline_image(&part) {
            continue;
        }
        let filename = part
            .attachment_name()
            .filter(|n| !n.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("attachment-{}", index + 1));
        attachments.push(AttachmentInfo {
            index,
            filename,
            content_type: content_type_string(&part),
            size: part.decoded_len() as u64,
        });
    }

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

fn extract_text_from_message(msg: &mail_parser::Message<'_>) -> String {
    let mut parts = Vec::new();
    for i in 0..msg.text_body().len() {
        if let Some(chunk) = msg.body_text(i) {
            let trimmed = chunk.replace("\r\n", "\n");
            if !trimmed.trim().is_empty() {
                parts.push(trimmed);
            }
        }
    }
    if parts.is_empty() {
        for i in 0..msg.html_body().len() {
            if let Some(html) = msg.body_html(i) {
                let converted = mail_parser::html_to_text(&html);
                let normalized = converted.replace("\r\n", "\n");
                if !normalized.trim().is_empty() {
                    parts.push(normalized);
                }
            }
        }
    }
    parts.join("\n").trim().to_string()
}

/// Extracts plain text from raw RFC 5322 bytes (with HTML-to-text fallback for HTML-only mail).
pub fn extract_text(raw: &[u8]) -> String {
    if raw.is_empty() {
        return String::new();
    }
    let Some(msg) = MessageParser::default().parse(raw) else {
        return String::new();
    };
    extract_text_from_message(&msg)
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

/// Rewrites `cid:` references in `html` to self-contained `data:` URLs up to `budget_bytes`.
pub fn embed_inline_cid_images(
    html: &str,
    inline_assets: &[InlineAsset],
    mut budget_bytes: usize,
) -> String {
    let mut out = html.to_string();
    for asset in inline_assets {
        if asset.data.len() > budget_bytes || !asset.content_type.starts_with("image/") {
            continue;
        }
        let target = format!("cid:{}", asset.content_id);
        if !out.contains(&target) {
            continue;
        }
        let encoded = base64::engine::general_purpose::STANDARD.encode(&asset.data);
        let data_url = format!("data:{};base64,{encoded}", asset.content_type);
        out = out.replace(&target, &data_url);
        budget_bytes -= asset.data.len();
    }
    out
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
