//! Reply, Reply All, and Forward context builders and `Identity` auto-selection.
//!
//! Mirrors `src/core/reply.ts`: recipient resolution, self-address exclusion, subject
//! prefixing, quoted/forwarded body formatting, `In-Reply-To`/`References` chains, and
//! automatic `Identity` matching against `To`/`Cc`/`Delivered-To`.

use crate::domain::{Address, AttachmentPayload};
use chrono::{DateTime, Local};

const MAX_REFERENCES: usize = 20;

/// The message being replied to or forwarded, merged from SQLite summary and raw RFC 5322 headers.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Original {
    pub message_id: Option<String>,
    pub references: Vec<String>,
    pub from: Option<Address>,
    pub reply_to: Vec<Address>,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub delivered_to: Vec<Address>,
    pub subject: String,
    pub date_ms: i64,
    pub text: String,
    pub attachments: Vec<AttachmentPayload>,
}

/// Kind of Composer reply/forward flow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyKind {
    Reply,
    ReplyAll,
    Forward,
}

/// Fields pre-populated on an outgoing reply or forward before Composer edits.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReplyPlan {
    pub from: Option<Address>,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub bcc: Vec<Address>,
    pub subject: String,
    pub body: String,
    pub in_reply_to: Option<String>,
    pub references: Option<Vec<String>>,
    pub attachments: Vec<AttachmentPayload>,
}

fn same_address(a: &Address, b: &Address) -> bool {
    a.address.trim().eq_ignore_ascii_case(b.address.trim())
}

fn dedupe_addresses(list: Vec<Address>) -> Vec<Address> {
    let mut out: Vec<Address> = Vec::new();
    for addr in list {
        if addr.address.trim().is_empty() {
            continue;
        }
        if !out.iter().any(|existing| same_address(existing, &addr)) {
            out.push(addr);
        }
    }
    out
}

fn without_addresses(list: &[Address], drop: &[Address]) -> Vec<Address> {
    list.iter()
        .filter(|a| !drop.iter().any(|d| same_address(a, d)))
        .cloned()
        .collect()
}

fn address_label(addr: &Address) -> String {
    match &addr.name {
        Some(name) if !name.trim().is_empty() => format!("{} <{}>", name.trim(), addr.address),
        _ => addr.address.clone(),
    }
}

fn sender_label(addr: Option<&Address>) -> String {
    addr.map(address_label)
        .unwrap_or_else(|| "someone".to_string())
}

fn join_labels(list: &[Address]) -> String {
    list.iter()
        .map(address_label)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Adds `Re: ` or `Fwd: ` prefix without duplicating an existing prefix.
pub fn prefixed(subject: &str, kind: ReplyKind) -> String {
    let s = subject.trim();
    match kind {
        ReplyKind::Forward => {
            let lower = s.to_ascii_lowercase();
            if lower.starts_with("fwd:") || lower.starts_with("fw:") {
                s.to_string()
            } else {
                format!("Fwd: {s}")
            }
        }
        ReplyKind::Reply | ReplyKind::ReplyAll => {
            if s.to_ascii_lowercase().starts_with("re:") {
                s.to_string()
            } else {
                format!("Re: {s}")
            }
        }
    }
}

/// Formats `date_ms` into a human-readable attribution timestamp (`Nov 14, 2023, 10:13 PM`).
pub fn format_reply_date(date_ms: i64) -> String {
    let Some(dt_utc) = DateTime::from_timestamp_millis(date_ms) else {
        return String::new();
    };
    let local: DateTime<Local> = dt_utc.with_timezone(&Local);
    local.format("%b %-d, %Y, %-I:%M %p").to_string()
}

fn quote_text(text: &str) -> String {
    let normalized = text.replace("\r\n", "\n");
    let trimmed = normalized.trim_end();
    trimmed
        .split('\n')
        .map(|line| {
            if line.is_empty() {
                ">".to_string()
            } else {
                format!("> {line}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Selects the `Identity` in `mine` matching `To`, then `Cc`, then `Delivered-To`, then `From` if sent by self.
pub fn select_identity(original: &Original, mine: &[Address]) -> Option<Address> {
    for group in [&original.to, &original.cc, &original.delivered_to] {
        if let Some(found) = mine
            .iter()
            .find(|m| group.iter().any(|a| same_address(a, m)))
        {
            return Some(found.clone());
        }
    }
    if let Some(ref sender) = original.from
        && let Some(found) = mine.iter().find(|m| same_address(m, sender))
    {
        return Some(found.clone());
    }
    None
}

fn tail_references(refs: &[String], message_id: Option<&str>) -> Option<Vec<String>> {
    let mut chain: Vec<String> = match message_id {
        Some(mid) if !mid.trim().is_empty() => {
            let mut out: Vec<String> = refs
                .iter()
                .filter(|r| !r.trim().is_empty() && r.trim() != mid.trim())
                .cloned()
                .collect();
            out.push(mid.trim().to_string());
            out
        }
        _ => refs
            .iter()
            .filter(|r| !r.trim().is_empty())
            .cloned()
            .collect(),
    };
    if chain.is_empty() {
        return None;
    }
    if chain.len() > MAX_REFERENCES {
        let start = chain.len() - MAX_REFERENCES;
        chain = chain.split_off(start);
    }
    Some(chain)
}

/// Plans a Reply, Reply All, or Forward using the local timezone attribution date.
pub fn plan_reply(kind: ReplyKind, original: &Original, mine: &[Address]) -> ReplyPlan {
    let date_label = format_reply_date(original.date_ms);
    plan_reply_with_date(kind, original, mine, &date_label)
}

/// Plans a Reply, Reply All, or Forward with an explicit pre-formatted date label.
pub fn plan_reply_with_date(
    kind: ReplyKind,
    original: &Original,
    mine: &[Address],
    date_label: &str,
) -> ReplyPlan {
    let from_me = original
        .from
        .as_ref()
        .is_some_and(|sender| mine.iter().any(|m| same_address(m, sender)));
    let identity = select_identity(original, mine);

    if kind == ReplyKind::Forward {
        let mut header = vec![
            "---------- Forwarded message ---------".to_string(),
            format!("From: {}", sender_label(original.from.as_ref())),
            format!("Date: {date_label}"),
            format!("Subject: {}", original.subject),
            format!("To: {}", join_labels(&original.to)),
        ];
        if !original.cc.is_empty() {
            header.push(format!("Cc: {}", join_labels(&original.cc)));
        }
        let body = format!(
            "\n\n{}\n\n{}",
            header.join("\n"),
            original.text.replace("\r\n", "\n").trim_end()
        );
        return ReplyPlan {
            from: identity,
            to: Vec::new(),
            cc: Vec::new(),
            bcc: Vec::new(),
            subject: prefixed(&original.subject, ReplyKind::Forward),
            body,
            in_reply_to: None,
            references: None,
            attachments: original.attachments.clone(),
        };
    }

    // Replying to my own message goes to the people I wrote to.
    let primary = if from_me {
        original.to.clone()
    } else if !original.reply_to.is_empty() {
        original.reply_to.clone()
    } else if let Some(ref sender) = original.from {
        vec![sender.clone()]
    } else {
        Vec::new()
    };

    let mut to = dedupe_addresses(primary);
    let mut cc = Vec::new();
    if kind == ReplyKind::ReplyAll {
        if !from_me {
            let mut combined = to;
            combined.extend(without_addresses(&original.to, mine));
            to = dedupe_addresses(combined);
        }
        let mut excluded = mine.to_vec();
        excluded.extend(to.iter().cloned());
        cc = without_addresses(&dedupe_addresses(original.cc.clone()), &excluded);
    }
    if !from_me {
        to = without_addresses(&to, mine);
    }

    let in_reply_to = original
        .message_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let references = tail_references(&original.references, in_reply_to.as_deref());
    let body = format!(
        "\n\nOn {date_label}, {} wrote:\n{}",
        sender_label(original.from.as_ref()),
        quote_text(&original.text)
    );

    ReplyPlan {
        from: identity,
        to,
        cc,
        bcc: Vec::new(),
        subject: prefixed(&original.subject, kind),
        body,
        in_reply_to,
        references,
        attachments: Vec::new(),
    }
}
