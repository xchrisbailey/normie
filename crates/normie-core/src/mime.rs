//! RFC 5322 / MIME parsing: text/HTML extraction, `cid:` inline image resolution,
//! attachment metadata, and attachment byte extraction using `mail-parser`.

use crate::domain::{Address, AttachmentInfo, AttachmentPayload, parse_addresses};
use crate::reply::Original;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use mail_parser::{
    HeaderName, Mailbox as MpMailbox, Message, MessageParser, MessagePart, PartKind,
};
use std::collections::HashMap;

/// Maximum total inline image bytes embedded as `data:` URIs per message (8 MiB).
pub const INLINE_IMAGE_BUDGET_BYTES: usize = 8 * 1024 * 1024;

/// An inline `cid:` image asset extracted from a MIME message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineAsset {
    pub content_id: String,
    pub content_type: String,
    pub data: Vec<u8>,
}

/// Decoded attachment payload extracted from a raw RFC 5322 message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachmentContent {
    pub filename: String,
    pub content_type: String,
    pub content: Vec<u8>,
}

/// Extracted text, HTML (with inline `cid:` images embedded as safe `data:` URIs),
/// and non-inline attachments from a raw RFC 5322 message.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedBody {
    pub text: Option<String>,
    pub html: Option<String>,
    pub attachments: Vec<AttachmentInfo>,
}

/// Returns whether `mime` is a safe raster image MIME type eligible for `data:` embedding.
pub fn is_safe_inline_image_mime(mime: &str) -> bool {
    let lower = mime.trim().to_ascii_lowercase();
    let Some(sub) = lower.strip_prefix("image/") else {
        return false;
    };
    matches!(
        sub,
        "png"
            | "jpeg"
            | "jpg"
            | "gif"
            | "webp"
            | "bmp"
            | "x-icon"
            | "vnd.microsoft.icon"
            | "ico"
            | "avif"
            | "tiff"
    )
}

fn normalize_cid(raw: &str) -> String {
    raw.trim()
        .trim_start_matches('<')
        .trim_end_matches('>')
        .trim()
        .to_string()
}

fn part_content_type(part: &MessagePart<'_>) -> String {
    match part.content_type() {
        Some(ct) => match ct.subtype() {
            Some(sub) => format!(
                "{}/{}",
                ct.ctype().to_ascii_lowercase(),
                sub.to_ascii_lowercase()
            ),
            None => ct.ctype().to_ascii_lowercase(),
        },
        None => "application/octet-stream".to_string(),
    }
}

fn part_filename(part: &MessagePart<'_>, index: usize) -> String {
    let raw_name = part
        .attachment_name()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            part.nested()
                .and_then(|nested| nested.subject())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|subject| format!("{subject}.eml"))
        });
    raw_name.unwrap_or_else(|| format!("attachment-{}", index + 1))
}

fn is_inline_cid_image(part: &MessagePart<'_>, content_type: &str) -> bool {
    part.is_inline()
        && part
            .content_id()
            .is_some_and(|c| !normalize_cid(c).is_empty())
        && content_type.starts_with("image/")
}

/// Extracts the plain-text body (actual `text/plain` parts only) from a parsed message.
pub fn extract_plain_text_from_message(message: &Message<'_>) -> Option<String> {
    message
        .text_body()
        .filter(|p| matches!(p.kind(), PartKind::Text))
        .filter_map(|p| p.text())
        .map(|s| s.replace("\r\n", "\n"))
        .map(|s| s.trim().to_string())
        .find(|s| !s.is_empty())
}

/// Extracts plain text from a parsed message, falling back to HTML-to-text for HTML-only mail.
pub fn extract_text_with_html_fallback(message: &Message<'_>) -> String {
    let mut parts = Vec::new();
    for i in 0..message.text_body().len() {
        if let Some(chunk) = message.body_text(i) {
            let normalized = chunk.replace("\r\n", "\n");
            if !normalized.trim().is_empty() {
                parts.push(normalized);
            }
        }
    }
    if parts.is_empty() {
        for i in 0..message.html_body().len() {
            if let Some(html) = message.body_html(i) {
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

/// Extracts the raw HTML body (actual `text/html` parts only) from a parsed message.
pub fn extract_html_from_message(message: &Message<'_>) -> Option<String> {
    let html_parts: Vec<String> = message
        .html_body()
        .filter(|p| matches!(p.kind(), PartKind::Html))
        .filter_map(|p| p.text().map(|t| t.into_owned()))
        .collect();
    (!html_parts.is_empty()).then(|| html_parts.join("\n"))
}

/// Extracts inline `cid:` image assets from a parsed message.
pub fn extract_inline_assets_from_message(message: &Message<'_>) -> Vec<InlineAsset> {
    let mut out = Vec::new();
    for part in message.parts() {
        let content_type = part_content_type(&part);
        if is_inline_cid_image(&part, &content_type)
            && let Some(cid) = part.content_id()
        {
            let clean_cid = normalize_cid(cid);
            if !clean_cid.is_empty() {
                out.push(InlineAsset {
                    content_id: clean_cid,
                    content_type,
                    data: part.decoded().into_owned(),
                });
            }
        }
    }
    out
}

/// Extracts non-inline attachment metadata (`index`, `filename`, `content_type`, `size`, `part_id`, `content_id`).
pub fn extract_attachments_from_message(message: &Message<'_>) -> Vec<AttachmentInfo> {
    message
        .attachments()
        .enumerate()
        .filter_map(|(index, part)| {
            let content_type = part_content_type(&part);
            if is_inline_cid_image(&part, &content_type) {
                return None;
            }
            let filename = part_filename(&part, index);
            let size = part.decoded_len() as u64;
            let part_id = Some(part.id().to_string());
            let content_id = part
                .content_id()
                .map(normalize_cid)
                .filter(|c| !c.is_empty());
            Some(AttachmentInfo {
                index,
                filename,
                content_type,
                size,
                part_id,
                content_id,
            })
        })
        .collect()
}

/// Parses raw RFC 5322 message bytes into non-inline attachment metadata without HTML extraction.
pub fn extract_attachments(raw: &[u8]) -> Vec<AttachmentInfo> {
    if raw.is_empty() {
        return Vec::new();
    }
    let Some(message) = MessageParser::default().parse(raw) else {
        return Vec::new();
    };
    extract_attachments_from_message(&message)
}

/// Parses raw RFC 5322 message bytes into text, HTML (with `cid:` -> `data:` resolution),
/// and non-inline attachment metadata.
pub fn parse_message_body(raw: &[u8]) -> ParsedBody {
    if raw.is_empty() {
        return ParsedBody::default();
    }
    let Some(message) = MessageParser::default().parse(raw) else {
        return ParsedBody::default();
    };

    let text = extract_plain_text_from_message(&message);
    let raw_html = extract_html_from_message(&message);
    let attachments = extract_attachments_from_message(&message);
    let html =
        raw_html.map(|h| resolve_cid_images_in_message(&h, &message, INLINE_IMAGE_BUDGET_BYTES));

    ParsedBody {
        text,
        html,
        attachments,
    }
}

/// Resolves `cid:` image references in `html` against inline image parts in `raw`,
/// returning updated HTML with safe raster `data:image/*;base64,...` URIs up to
/// [`INLINE_IMAGE_BUDGET_BYTES`].
pub fn resolve_cid_images(html: &str, raw: &[u8]) -> String {
    if raw.is_empty() || !contains_cid_scheme(html) {
        return html.to_string();
    }
    let Some(message) = MessageParser::default().parse(raw) else {
        return html.to_string();
    };
    resolve_cid_images_in_message(html, &message, INLINE_IMAGE_BUDGET_BYTES)
}

/// Rewrites `cid:` references in `html` to self-contained `data:` URLs using pre-extracted
/// [`InlineAsset`]s up to `budget_bytes`.
pub fn embed_inline_cid_images(
    html: &str,
    inline_assets: &[InlineAsset],
    budget_bytes: usize,
) -> String {
    if inline_assets.is_empty() || !contains_cid_scheme(html) {
        return html.to_string();
    }
    let entries: Vec<(&str, &str, usize)> = inline_assets
        .iter()
        .filter(|a| is_safe_inline_image_mime(&a.content_type))
        .map(|a| (a.content_id.as_str(), a.content_type.as_str(), a.data.len()))
        .collect();
    replace_cid_tokens(html, &entries, budget_bytes, |idx| {
        let asset = inline_assets
            .iter()
            .filter(|a| is_safe_inline_image_mime(&a.content_type))
            .nth(idx)?;
        Some(asset.data.as_slice().into())
    })
}

/// Extracts decoded attachment bytes for attachment `index` from a raw RFC 5322 message.
pub fn extract_attachment_content(raw: &[u8], index: usize) -> Option<AttachmentContent> {
    if raw.is_empty() {
        return None;
    }
    let message = MessageParser::default().parse(raw)?;
    let part = message.attachments().nth(index)?;
    let content_type = part_content_type(&part);
    let filename = part_filename(&part, index);
    let content = part.decoded().into_owned();
    Some(AttachmentContent {
        filename,
        content_type,
        content,
    })
}

fn format_message_id_header(raw: &str) -> String {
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

fn extract_delivered_to(message: &Message<'_>) -> Vec<Address> {
    let mut out = Vec::new();
    for hdr in message
        .headers()
        .all(HeaderName::Other("Delivered-To".into()))
    {
        if let Some(addr_list) = hdr.value().as_address() {
            out.extend(addr_list.mailboxes().filter_map(map_mp_mailbox));
        } else if let Some(text) = hdr.value().as_text() {
            out.extend(parse_addresses(text).addresses);
        }
    }
    out
}

/// Parses raw RFC 5322 bytes into an [`Original`] context for Reply / Reply All / Forward.
pub fn parse_original_from_raw(raw: &[u8], with_attachments: bool) -> Option<Original> {
    if raw.is_empty() {
        return None;
    }
    let msg = MessageParser::default().parse(raw)?;
    let message_id = msg
        .message_id()
        .map(format_message_id_header)
        .filter(|s| !s.is_empty() && s != "<>");
    let mut references: Vec<String> = msg
        .references()
        .map(|list| list.iter().map(format_message_id_header).collect())
        .unwrap_or_default();
    if references.is_empty()
        && let Some(in_reply) = msg
            .in_reply_to()
            .and_then(|list| list.iter().next())
            .map(format_message_id_header)
    {
        references.push(in_reply);
    }

    let from = map_address_list(msg.from()).into_iter().next();
    let reply_to = map_address_list(msg.reply_to());
    let to = map_address_list(msg.to());
    let cc = map_address_list(msg.cc());
    let delivered_to = extract_delivered_to(&msg);
    let subject = msg.subject().unwrap_or_default().to_string();
    let date_ms = msg.date().map_or(0, |dt| dt.to_timestamp() * 1000);
    let text = extract_text_with_html_fallback(&msg);

    let attachments = if with_attachments {
        msg.attachments()
            .enumerate()
            .filter_map(|(index, part)| {
                let content_type = part_content_type(&part);
                if is_inline_cid_image(&part, &content_type) {
                    return None;
                }
                let filename = part_filename(&part, index);
                let decoded = part.decoded();
                let size_bytes = Some(decoded.len() as u64);
                let content_base64 = STANDARD.encode(decoded.as_ref());
                Some(AttachmentPayload {
                    filename,
                    content_type,
                    content_base64,
                    path: None,
                    size_bytes,
                })
            })
            .collect()
    } else {
        Vec::new()
    };

    Some(Original {
        message_id,
        references,
        from,
        reply_to,
        to,
        cc,
        delivered_to,
        subject,
        date_ms,
        text,
        attachments,
    })
}

fn contains_cid_scheme(html: &str) -> bool {
    html.as_bytes()
        .windows(4)
        .any(|w| w.eq_ignore_ascii_case(b"cid:"))
}

fn decode_percent_cid(input: &str) -> Option<String> {
    if !input.contains('%') {
        return None;
    }
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            )
        {
            out.push(((hi << 4) | lo) as u8);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).ok()
}

fn is_cid_delimiter(b: u8) -> bool {
    b.is_ascii_whitespace() || matches!(b, b'"' | b'\'' | b')' | b'>' | b'<' | b',' | b';')
}

fn resolve_cid_images_in_message(html: &str, message: &Message<'_>, budget: usize) -> String {
    if !contains_cid_scheme(html) {
        return html.to_string();
    }

    let mut inline_parts: Vec<(String, String, MessagePart<'_>)> = Vec::new();
    for part in message.parts() {
        let Some(raw_cid) = part.content_id() else {
            continue;
        };
        let ctype = part_content_type(&part);
        if !is_safe_inline_image_mime(&ctype) {
            continue;
        }
        let cid = normalize_cid(raw_cid);
        if cid.is_empty() {
            continue;
        }
        inline_parts.push((cid, ctype, part));
    }

    let entries: Vec<(&str, &str, usize)> = inline_parts
        .iter()
        .map(|(cid, ctype, part)| (cid.as_str(), ctype.as_str(), part.decoded_len()))
        .collect();

    replace_cid_tokens(html, &entries, budget, |idx| {
        Some(inline_parts[idx].2.decoded())
    })
}

fn replace_cid_tokens<'a>(
    html: &str,
    entries: &[(&str, &str, usize)],
    budget: usize,
    decode_bytes: impl Fn(usize) -> Option<std::borrow::Cow<'a, [u8]>>,
) -> String {
    if entries.is_empty() || !contains_cid_scheme(html) {
        return html.to_string();
    }

    let mut exact_map: HashMap<String, usize> = HashMap::new();
    let mut lower_map: HashMap<String, usize> = HashMap::new();
    for (slot, (raw_cid, _, _)) in entries.iter().enumerate() {
        let cid = normalize_cid(raw_cid);
        if !cid.is_empty() {
            exact_map.entry(cid.clone()).or_insert(slot);
            lower_map.entry(cid.to_ascii_lowercase()).or_insert(slot);
        }
    }
    if exact_map.is_empty() {
        return html.to_string();
    }

    let mut remaining_budget = budget;
    let mut encoded_cache: Vec<Option<Option<String>>> = vec![None; entries.len()];
    let bytes = html.as_bytes();
    let mut out = String::with_capacity(html.len());
    let mut cursor = 0;

    while cursor < bytes.len() {
        let Some(rel) = bytes[cursor..]
            .windows(4)
            .position(|w| w.eq_ignore_ascii_case(b"cid:"))
        else {
            out.push_str(&html[cursor..]);
            break;
        };
        let cid_start = cursor + rel;
        out.push_str(&html[cursor..cid_start]);

        let token_start = cid_start + 4;
        let mut token_end = token_start;
        while token_end < bytes.len() && !is_cid_delimiter(bytes[token_end]) {
            token_end += 1;
        }
        let token = &html[token_start..token_end];
        let trimmed = normalize_cid(token);

        let slot = exact_map
            .get(&trimmed)
            .copied()
            .or_else(|| lower_map.get(&trimmed.to_ascii_lowercase()).copied())
            .or_else(|| {
                decode_percent_cid(&trimmed).and_then(|decoded| {
                    let norm = normalize_cid(&decoded);
                    exact_map
                        .get(&norm)
                        .copied()
                        .or_else(|| lower_map.get(&norm.to_ascii_lowercase()).copied())
                })
            });

        if let Some(idx) = slot {
            if encoded_cache[idx].is_none() {
                let ctype = entries[idx].1;
                if let Some(decoded) = decode_bytes(idx)
                    && !decoded.is_empty()
                    && decoded.len() <= remaining_budget
                {
                    remaining_budget -= decoded.len();
                    let b64 = STANDARD.encode(&*decoded);
                    encoded_cache[idx] = Some(Some(format!("data:{ctype};base64,{b64}")));
                } else {
                    encoded_cache[idx] = Some(None);
                }
            }
            if let Some(Some(ref data_uri)) = encoded_cache[idx] {
                out.push_str(data_uri);
                cursor = token_end;
                continue;
            }
        }

        out.push_str(&html[cid_start..token_end]);
        cursor = token_end;
    }

    out
}
