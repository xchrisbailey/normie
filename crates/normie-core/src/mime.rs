//! RFC 5322 / MIME parsing: `cid:` inline image resolution, attachment metadata,
//! and attachment byte extraction using `mail-parser`.

use crate::domain::AttachmentInfo;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use mail_parser::{Message, MessageParser, MessagePart, PartKind};
use std::collections::HashMap;

/// Maximum total inline image bytes embedded as `data:` URIs per message (8 MiB).
pub const INLINE_IMAGE_BUDGET_BYTES: usize = 8 * 1024 * 1024;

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

/// Parses raw RFC 5322 message bytes into text, HTML (with `cid:` -> `data:` resolution),
/// and non-inline attachment metadata.
pub fn parse_message_body(raw: &[u8]) -> ParsedBody {
    if raw.is_empty() {
        return ParsedBody::default();
    }
    let Some(message) = MessageParser::default().parse(raw) else {
        return ParsedBody::default();
    };

    let text = message
        .text_body()
        .filter(|p| matches!(p.kind(), PartKind::Text))
        .filter_map(|p| p.text())
        .map(|s| s.replace("\r\n", "\n"))
        .map(|s| s.trim().to_string())
        .find(|s| !s.is_empty());

    let html_parts: Vec<String> = message
        .html_body()
        .filter(|p| matches!(p.kind(), PartKind::Html))
        .filter_map(|p| p.text().map(|t| t.into_owned()))
        .collect();
    let raw_html = if html_parts.is_empty() {
        None
    } else {
        Some(html_parts.join("\n"))
    };

    let attachments = message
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
        .collect();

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

fn contains_cid_scheme(html: &str) -> bool {
    let bytes = html.as_bytes();
    bytes.windows(4).any(|w| w.eq_ignore_ascii_case(b"cid:"))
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

    let mut exact_map: HashMap<String, usize> = HashMap::new();
    let mut lower_map: HashMap<String, usize> = HashMap::new();
    let mut inline_parts: Vec<(String, MessagePart<'_>)> = Vec::new();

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
        let slot = inline_parts.len();
        inline_parts.push((ctype, part));
        exact_map.entry(cid.clone()).or_insert(slot);
        lower_map.entry(cid.to_ascii_lowercase()).or_insert(slot);
    }

    if inline_parts.is_empty() {
        return html.to_string();
    }

    let mut remaining_budget = budget;
    let mut encoded_cache: Vec<Option<Option<String>>> = vec![None; inline_parts.len()];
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
                let (ref ctype, part) = inline_parts[idx];
                let decoded = part.decoded();
                if !decoded.is_empty() && decoded.len() <= remaining_budget {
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
