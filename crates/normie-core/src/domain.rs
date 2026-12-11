//! Domain types matching `GLOSSARY.md` and `src/core/types.ts`.

use serde::{Deserialize, Serialize};

/// Unique identifier for an [`Account`] (for example `"gmail:me@example.com"` or `"fake:me@example.com"`).
pub type AccountId = String;

/// The mailbox Label or folder where snoozed mail waits.
pub const SNOOZED_LABEL: &str = "Snoozed";
/// Gmail's Inbox system label.
pub const INBOX_LABEL: &str = "\\Inbox";
/// Gmail's Trash system label.
pub const TRASH_LABEL: &str = "\\Trash";
/// IMAP `\Seen` flag.
pub const SEEN_FLAG: &str = "\\Seen";
/// IMAP `\Flagged` flag.
pub const FLAGGED_FLAG: &str = "\\Flagged";

/// Provider kind for an [`Account`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccountKind {
    Gmail,
    Imap,
    Fake,
}

/// Authentication status of an [`Account`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AccountStatus {
    Connected,
    NeedsSignIn,
}

/// An email address with an optional display name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Address {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub address: String,
}

impl Address {
    /// Returns the display name if non-empty, otherwise the email address.
    pub fn label(&self) -> &str {
        match &self.name {
            Some(name) if !name.is_empty() => name,
            _ => &self.address,
        }
    }
}

/// A From name and address an [`Account`] can send as.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Identity {
    pub account_id: AccountId,
    pub address: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

impl Identity {
    /// Converts this [`Identity`] into an [`Address`] for Composer/MIME headers.
    pub fn to_address(&self) -> Address {
        Address {
            name: self.name.clone().filter(|n| !n.trim().is_empty()),
            address: self.address.clone(),
        }
    }
}

impl From<&Identity> for Address {
    fn from(value: &Identity) -> Self {
        value.to_address()
    }
}

/// One mailbox the user signs into on one mail server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Account {
    pub id: AccountId,
    pub kind: AccountKind,
    pub email: String,
    pub status: AccountStatus,
    #[serde(default)]
    pub identities: Vec<Identity>,
}

impl Account {
    /// Returns this Account's configured [`Identity`] list, falling back to its login email.
    pub fn effective_identities(&self) -> Vec<Identity> {
        if self.identities.is_empty() {
            vec![Identity {
                account_id: self.id.clone(),
                address: self.email.clone(),
                name: None,
            }]
        } else {
            self.identities.clone()
        }
    }

    /// Returns this Account's default sending [`Address`] (first `Identity`, or `email` if none).
    pub fn default_identity_address(&self) -> Address {
        self.identities
            .first()
            .map(Identity::to_address)
            .unwrap_or_else(|| Address {
                name: None,
                address: self.email.clone(),
            })
    }
}

/// A saved filter over the `Unified Inbox`, shown as a tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SplitId {
    Inbox,
}

/// Special-use role of a mailbox, found by flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MailboxRole {
    Inbox,
    Sent,
    Drafts,
    All,
    Trash,
    Junk,
    Flagged,
    Archive,
}

/// A server mailbox/folder with an optional special-use role.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mailbox {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<MailboxRole>,
}

/// Available `Label`s for one [`Account`] and whether applying one moves the `Thread`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LabelSet {
    /// True on folder-only servers where applying a `Label` moves the `Thread`.
    pub moves: bool,
    /// Sorted user `Label` names for this `Account`.
    pub names: Vec<String>,
}

/// Server capability flags driving [`MailProvider`](normie_sync) behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Caps {
    pub condstore: bool,
    pub qresync: bool,
    #[serde(rename = "move")]
    pub move_cap: bool,
    /// Messages can carry several [`Label`]s (Gmail).
    pub labels: bool,
    /// The server supplies thread ids (Gmail `X-GM-THRID`).
    pub server_threads: bool,
    /// The server files SMTP mail in Sent by itself.
    pub saves_sent: bool,
}

/// Where sync left off in one mailbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncState {
    pub uid_validity: String,
    pub uid_next: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub highest_modseq: Option<String>,
}

/// A message's headers and state as reported by a mail provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteHeader {
    pub uid: u32,
    pub remote_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub in_reply_to: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub references: Option<Vec<String>>,
    pub subject: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<Address>,
    pub to: Vec<Address>,
    /// Milliseconds since epoch.
    pub date: i64,
    pub flags: Vec<String>,
    pub labels: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_list: Option<bool>,
}

/// Flag/label delta for a single UID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlagChange {
    pub uid: u32,
    pub flags: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub labels: Option<Vec<String>>,
}

/// Incremental or reset batch returned by a provider sync call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangeSet {
    pub state: SyncState,
    pub reset: bool,
    pub headers: Vec<RemoteHeader>,
    pub flag_changes: Vec<FlagChange>,
    pub vanished: Vec<u32>,
}

/// Raw RFC 5322 bytes for a fetched message UID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawMessage {
    pub uid: u32,
    pub raw: Vec<u8>,
}

/// Live mailbox event emitted by IMAP `IDLE`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MailEvent {
    Exists {
        mailbox: String,
    },
    Flags {
        mailbox: String,
        uid: u32,
        flags: Vec<String>,
    },
    Expunge {
        mailbox: String,
        uid: Option<u32>,
    },
}

/// Changes applied to messages (flags, Labels, or a folder move).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageEdit {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub add_flags: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remove_flags: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub add_labels: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remove_labels: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub move_to: Option<String>,
}

impl MessageEdit {
    /// Returns the inverse edit for non-move flag/label mutations.
    pub fn inverse(&self) -> Self {
        Self {
            add_flags: self.remove_flags.clone(),
            remove_flags: self.add_flags.clone(),
            add_labels: self.remove_labels.clone(),
            remove_labels: self.add_labels.clone(),
            move_to: None,
        }
    }
}

/// Server-assigned UIDs resulting from a replayed move.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangeResult {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub moved_uids: Option<Vec<u32>>,
}

/// A queued local triage mutation waiting to be replayed to the mail server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingChange {
    pub id: i64,
    pub account_id: AccountId,
    pub thread_key: String,
    pub mailbox: String,
    pub uids: Vec<u32>,
    pub edit: MessageEdit,
    pub attempts: i64,
}

/// Counts of pending triage/outbox operations and those waiting after at least one server error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PendingStatus {
    pub count: usize,
    pub waiting: usize,
}

/// Triage action taken by the user on a [`ThreadRow`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ThreadAction {
    Done,
    Delete,
    Star { on: bool },
    Read { on: bool },
    Mute { on: bool },
    Label { label: String, on: bool },
    Snooze { until: i64 },
    Unsnooze,
}

/// State of an item in the [`Outbox`](OutboxItem).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OutboxState {
    Queued,
    Sending,
    Failed,
}

impl OutboxState {
    /// Returns the SQLite string representation for `outbox.state`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Sending => "sending",
            Self::Failed => "failed",
        }
    }

    /// Parses `outbox.state` from SQLite.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "queued" => Some(Self::Queued),
            "sending" => Some(Self::Sending),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }
}

/// Result of parsing a comma/semicolon-separated address field.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParsedAddresses {
    pub addresses: Vec<Address>,
    pub invalid: Vec<String>,
}

/// The entry currently being typed in an address field (everything after the last `,` or `;`
/// outside quotes and `<...>`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CurrentAddressEntry {
    pub head: String,
    pub entry: String,
}

/// Splits `input` into `(head, entry)` where `entry` is the trimmed trailing segment after
/// the last `,` or `;` outside quotes and angle brackets.
pub fn current_address_entry(input: &str) -> CurrentAddressEntry {
    let mut quoted = false;
    let mut angle = 0usize;
    let mut cut = 0usize;
    for (idx, ch) in input.char_indices() {
        if ch == '"' {
            quoted = !quoted;
        } else if ch == '<' && !quoted {
            angle += 1;
        } else if ch == '>' && !quoted {
            angle = angle.saturating_sub(1);
        } else if (ch == ',' || ch == ';') && !quoted && angle == 0 {
            cut = idx + ch.len_utf8();
        }
    }
    CurrentAddressEntry {
        head: input[..cut].to_string(),
        entry: input[cut..].trim().to_string(),
    }
}

fn is_valid_email_addr(addr: &str) -> bool {
    let Some((local, domain)) = addr.split_once('@') else {
        return false;
    };
    if local.is_empty() || domain.is_empty() || domain.contains('@') {
        return false;
    }
    let bad =
        |c: char| c.is_whitespace() || matches!(c, '<' | '>' | '(' | ')' | ',' | ';' | ':' | '"');
    if local.chars().any(bad) || domain.chars().any(bad) {
        return false;
    }
    match domain.split_once('.') {
        Some((head, tail)) => !head.is_empty() && !tail.is_empty() && !domain.ends_with('.'),
        None => false,
    }
}

fn split_address_list(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut angle = 0usize;
    for ch in input.chars() {
        if ch == '"' {
            quoted = !quoted;
        } else if ch == '<' && !quoted {
            angle += 1;
        } else if ch == '>' && !quoted {
            angle = angle.saturating_sub(1);
        }
        if (ch == ',' || ch == ';') && !quoted && angle == 0 {
            let trimmed = cur.trim();
            if !trimmed.is_empty() {
                out.push(trimmed.to_string());
            }
            cur.clear();
        } else {
            cur.push(ch);
        }
    }
    let trimmed = cur.trim();
    if !trimmed.is_empty() {
        out.push(trimmed.to_string());
    }
    out
}

/// Parses a user-typed address list (`"Ada <ada@example.com>, grace@example.com"`).
pub fn parse_addresses(input: &str) -> ParsedAddresses {
    let mut addresses = Vec::new();
    let mut invalid = Vec::new();
    for part in split_address_list(input) {
        if let Some(open) = part.rfind('<')
            && part.ends_with('>')
        {
            let addr = part[open + 1..part.len() - 1].trim();
            let raw_name = part[..open].trim();
            let name = raw_name
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .unwrap_or(raw_name)
                .trim();
            if is_valid_email_addr(addr) {
                addresses.push(Address {
                    name: (!name.is_empty()).then(|| name.to_string()),
                    address: addr.to_string(),
                });
            } else {
                invalid.push(part);
            }
        } else if is_valid_email_addr(part.trim()) {
            addresses.push(Address {
                name: None,
                address: part.trim().to_string(),
            });
        } else {
            invalid.push(part);
        }
    }
    ParsedAddresses { addresses, invalid }
}

/// Formats an address slice for display inside a Composer address field.
pub fn format_addresses(list: &[Address]) -> String {
    list.iter()
        .map(|a| match &a.name {
            Some(name) if !name.is_empty() => {
                if name.contains([',', ';', '"']) {
                    format!("\"{}\" <{}>", name.replace('"', ""), a.address)
                } else {
                    format!("{name} <{}>", a.address)
                }
            }
            _ => a.address.clone(),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Generates a unique RFC 5322 `Message-ID` using the sender address's domain.
pub fn generate_message_id(from_address: &str, now_ms: i64, seq: u64) -> String {
    let domain = from_address
        .split_once('@')
        .map(|(_, d)| d.trim())
        .filter(|d| !d.is_empty())
        .unwrap_or("localhost");
    format!("<{now_ms}.{seq}.{}@{domain}>", std::process::id())
}

/// An attachment payload stored with a draft or outgoing message.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentPayload {
    pub filename: String,
    pub content_type: String,
    #[serde(default, alias = "content")]
    pub content_base64: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
}

/// Editable draft content saved as the user composes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DraftContent {
    pub account_id: AccountId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<Address>,
    #[serde(default)]
    pub to: String,
    #[serde(default)]
    pub cc: String,
    #[serde(default)]
    pub bcc: String,
    #[serde(default)]
    pub subject: String,
    #[serde(default)]
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_reply_to: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub references: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<AttachmentPayload>,
}

/// Summary of a saved draft shown in the Command Palette.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DraftSummary {
    pub id: i64,
    pub account_id: AccountId,
    pub subject: String,
    pub to: String,
    pub updated_at: i64,
}

/// A draft whose latest local version has not yet synced to the server Drafts mailbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DraftToSync {
    pub id: i64,
    pub updated_at: i64,
    pub message_id: String,
    pub content: DraftContent,
}

/// A superseded or discarded server draft copy queued for `UID EXPUNGE`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DraftDeletion {
    pub id: i64,
    pub account_id: AccountId,
    pub mailbox: String,
    pub uid: u32,
}

/// A message composed by the user waiting in the `Outbox` or ready to send.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutgoingMessage {
    pub account_id: AccountId,
    pub from: Address,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub bcc: Vec<Address>,
    pub subject: String,
    pub body: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub in_reply_to: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub references: Option<Vec<String>>,
    #[serde(default)]
    pub attachments: Vec<AttachmentPayload>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remind_at: Option<i64>,
}

/// A message in the `Outbox` (undo window or `Send Later`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutboxItem {
    pub id: i64,
    pub account_id: AccountId,
    pub message_id: String,
    pub message: OutgoingMessage,
    pub send_at: i64,
    pub state: OutboxState,
    pub attempts: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub created_at: i64,
}

/// Facts about a `Thread` used by `Split` rule evaluation.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RowTags {
    pub newsletter: bool,
    pub vip: bool,
    pub known: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sender: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snoozed_until: Option<i64>,
    #[serde(default)]
    pub reminder: bool,
    #[serde(default)]
    pub muted: bool,
}

/// One row of a `Split` / `Unified Inbox`: a `Thread` inside a single [`Account`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadRow {
    /// Cross-account unique key formatted via [`thread_row_key`].
    pub key: String,
    pub account_id: AccountId,
    pub thread_key: String,
    pub subject: String,
    pub from: String,
    /// Latest message or wake timestamp in ms.
    pub date: i64,
    pub snippet: String,
    pub unread: bool,
    pub starred: bool,
    pub count: i64,
    pub tags: RowTags,
}

/// Attachment metadata for Reader display.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentInfo {
    pub index: usize,
    pub filename: String,
    pub content_type: String,
    pub size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_id: Option<String>,
}

/// A message within a `Thread` for Reader display.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadMessage {
    pub id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<Address>,
    pub to: Vec<Address>,
    pub date: i64,
    pub subject: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub html: Option<String>,
    pub images_allowed: bool,
    pub attachments: Vec<AttachmentInfo>,
}

/// Encodes `"accountId:threadKey"` matching `src/core/keys.ts` (`encodeURIComponent(accountId)`).
pub fn thread_row_key(account_id: &str, thread_key: &str) -> String {
    format!("{}:{thread_key}", encode_uri_component(account_id))
}

/// Splits a key created by [`thread_row_key`] into `(account_id, thread_key)`.
pub fn parse_thread_key(key: &str) -> Option<(String, String)> {
    let idx = key.find(':')?;
    let account_id = decode_uri_component(&key[..idx])?;
    let thread_key = key[idx + 1..].to_string();
    Some((account_id, thread_key))
}

fn is_uri_unreserved(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
        )
}

fn encode_uri_component(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for &b in input.as_bytes() {
        if is_uri_unreserved(b) {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
    out
}

fn decode_uri_component(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = (bytes[i + 1] as char).to_digit(16)?;
            let lo = (bytes[i + 2] as char).to_digit(16)?;
            out.push(((hi << 4) | lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Decodes a raw `X-GM-LABELS` token returned by `imap-proto`.
///
/// `imap-proto`'s `quoted_utf8` strips outer double quotes from RFC 3501 quoted strings
/// without unescaping `\\` / `\"`, and Gmail sends user labels in modified IMAP UTF-7
/// (e.g. `"\\\\Inbox"` -> `"\\Inbox"` after unescaping, `"Ads &- newsletters"` -> `"Ads & newsletters"`).
pub fn decode_gmail_label(raw: &str) -> String {
    let unescaped = unescape_imap_quoted(raw);
    if unescaped.starts_with('\\') {
        unescaped
    } else {
        decode_imap_utf7_lossless(&unescaped)
    }
}

/// Unescapes RFC 3501 quoted-string escapes (`\\` -> `\` and `\"` -> `"`) without modifying
/// single-backslash prefixes such as `\Inbox`.
pub fn unescape_imap_quoted(raw: &str) -> String {
    if !raw.contains('\\') {
        return raw.to_string();
    }
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.peek() {
                Some(&'\\') => {
                    chars.next();
                    out.push('\\');
                }
                Some(&'"') => {
                    chars.next();
                    out.push('"');
                }
                _ => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// Decodes modified IMAP UTF-7 sequences (`&-` -> `&`, `&...-...-` -> UTF-8), leaving
/// already-decoded or malformed `&` sequences untouched without panicking.
pub fn decode_imap_utf7_lossless(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    use base64::Engine as _;

    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut last = 0usize;
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i] != b'&' {
            i += 1;
            continue;
        }
        out.push_str(&s[last..i]);
        if i + 1 < bytes.len() && bytes[i + 1] == b'-' {
            out.push('&');
            i += 2;
            last = i;
            continue;
        }
        if let Some(rel_end) = bytes[i + 1..].iter().position(|&b| b == b'-') {
            let encoded = &s[i + 1..i + 1 + rel_end];
            if !encoded.is_empty()
                && encoded
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b',')
            {
                let mut b64 = encoded.replace(',', "/");
                while !b64.len().is_multiple_of(4) {
                    b64.push('=');
                }
                if let Ok(raw_utf16) = base64::engine::general_purpose::STANDARD.decode(&b64)
                    && !raw_utf16.is_empty()
                    && raw_utf16.len().is_multiple_of(2)
                {
                    let (chunks, _) = raw_utf16.as_chunks::<2>();
                    let units: Vec<u16> = chunks.iter().map(|&c| u16::from_be_bytes(c)).collect();
                    if let Ok(decoded) = String::from_utf16(&units) {
                        out.push_str(&decoded);
                        i = i + 1 + rel_end + 1;
                        last = i;
                        continue;
                    }
                }
            }
        }
        out.push('&');
        i += 1;
        last = i;
    }
    out.push_str(&s[last..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_gmail_label_handles_quoted_system_labels_and_utf7() {
        // Double-escaped system labels as returned by imap-proto quoted_utf8
        assert_eq!(decode_gmail_label(r"\\Inbox"), r"\Inbox");
        assert_eq!(decode_gmail_label(r"\\Important"), r"\Important");
        assert_eq!(decode_gmail_label(r"\\Sent"), r"\Sent");
        assert_eq!(decode_gmail_label(r"\\Starred"), r"\Starred");

        // Already-unquoted system labels remain unchanged (idempotent)
        assert_eq!(decode_gmail_label(r"\Inbox"), r"\Inbox");
        assert_eq!(decode_gmail_label(r"\Important"), r"\Important");

        // Escaped quotes in user labels
        assert_eq!(decode_gmail_label(r#"Foo \"Bar\""#), r#"Foo "Bar""#);

        // Modified IMAP UTF-7 user labels
        assert_eq!(
            decode_gmail_label("Ads &- newsletters"),
            "Ads & newsletters"
        );
        assert_eq!(decode_gmail_label("Caf&AOk-"), "Café");
        assert_eq!(
            decode_gmail_label("&BB4EQgQ,BEAEMAQyBDsENQQ9BD0ESwQ1-"),
            "Отправленные"
        );

        // Idempotent on already-decoded or malformed & sequences (no panics)
        assert_eq!(decode_gmail_label("Ads & newsletters"), "Ads & newsletters");
        assert_eq!(decode_gmail_label("R&D - Q4"), "R&D - Q4");
        assert_eq!(decode_gmail_label("AT&T"), "AT&T");
        assert_eq!(decode_gmail_label("&invalid!base64-"), "&invalid!base64-");
        assert_eq!(decode_gmail_label("&A-"), "&A-");
    }
}
