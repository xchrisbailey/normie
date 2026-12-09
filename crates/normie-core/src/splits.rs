//! Local `Split` rule evaluator, `splits.json` persistence, and tab overflow fitting.

use crate::config::ConfigError;
use crate::domain::{Account, ThreadRow};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

static SPLITS_TMP_SEQ: AtomicUsize = AtomicUsize::new(1);

/// String or list of strings in `splits.json` (`"from"` / `"label"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum StringOrList {
    One(String),
    Many(Vec<String>),
}

impl StringOrList {
    /// Returns the non-empty trimmed strings in this value.
    pub fn as_vec(&self) -> Vec<String> {
        match self {
            Self::One(s) => vec![s.clone()],
            Self::Many(v) => v.clone(),
        }
    }

    /// Formats as comma-separated display text for Settings inputs.
    pub fn to_csv(&self) -> String {
        self.as_vec().join(", ")
    }

    /// Parses comma-separated text into `Option<StringOrList>` (empty -> `None`).
    pub fn from_csv(raw: &str) -> Option<Self> {
        let items: Vec<String> = raw
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        match items.len() {
            0 => None,
            1 => Some(Self::One(items.into_iter().next().unwrap())),
            _ => Some(Self::Many(items)),
        }
    }
}

/// Serializable entry in `splits.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SplitEntry {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<StringOrList>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<StringOrList>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub newsletter: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vip: Option<bool>,
}

impl SplitEntry {
    /// Returns `true` if `id` is one of the built-in `Split` ids (`inbox`, `important`, `other`,
    /// `newsletters`, `vip`, `accounts`, `snoozed`).
    pub fn is_built_in_id(id: &str) -> bool {
        matches!(
            id,
            "inbox" | "important" | "other" | "newsletters" | "vip" | "accounts" | "snoozed"
        )
    }

    /// Default display name for built-in ids when `name` is `None`.
    pub fn default_name_for(id: &str) -> &'static str {
        match id {
            "inbox" => "Inbox",
            "important" => "Important",
            "other" => "Other",
            "newsletters" => "Newsletters",
            "vip" => "VIP",
            "accounts" => "Accounts",
            "snoozed" => "Snoozed",
            _ => "",
        }
    }
}

/// Result of parsing `splits.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitsParseResult {
    pub splits: Vec<SplitDef>,
    pub entries: Vec<SplitEntry>,
    pub problems: Vec<String>,
}

/// Per-`Account` total and unread `Thread` counts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountSummary {
    pub account_id: String,
    pub count: usize,
    pub unread_count: usize,
}

/// Minimal `Account` descriptor used by `Split` expansion and rule resolution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SplitAccount {
    pub id: String,
    pub name: String,
}

impl From<&Account> for SplitAccount {
    fn from(account: &Account) -> Self {
        Self {
            id: account.id.clone(),
            name: account.email.clone(),
        }
    }
}

/// Rule predicates for a user-defined `Split` (AND-combined when multiple are specified).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SplitRules {
    pub from: Vec<String>,
    pub account_id: Option<String>,
    pub labels: Vec<String>,
    pub newsletter: Option<bool>,
    pub vip: Option<bool>,
}

/// Built-in or custom `Split` classification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SplitKind {
    BuiltInInbox,
    BuiltInImportant,
    BuiltInOther,
    BuiltInNewsletters,
    BuiltInVip,
    Account { account_id: String },
    Custom(SplitRules),
    Snoozed,
}

/// A compiled `Split` tab over the `Unified Inbox`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitDef {
    pub id: String,
    pub name: String,
    pub notify: bool,
    pub kind: SplitKind,
}

impl SplitDef {
    /// Returns `true` if `row` matches this `Split`.
    pub fn matches(&self, row: &ThreadRow) -> bool {
        let is_snoozed = row.tags.snoozed_until.is_some();
        match &self.kind {
            SplitKind::Snoozed => is_snoozed,
            _ if is_snoozed => false,
            SplitKind::BuiltInInbox => true,
            SplitKind::BuiltInImportant => !row.tags.newsletter && (row.tags.vip || row.tags.known),
            SplitKind::BuiltInOther => !row.tags.newsletter && !row.tags.vip && !row.tags.known,
            SplitKind::BuiltInNewsletters => row.tags.newsletter,
            SplitKind::BuiltInVip => row.tags.vip,
            SplitKind::Account { account_id } => row.account_id == *account_id,
            SplitKind::Custom(rules) => matches_custom_rules(rules, row),
        }
    }
}

fn matches_custom_rules(rules: &SplitRules, row: &ThreadRow) -> bool {
    if !rules.from.is_empty() {
        let Some(sender) = row.tags.sender.as_deref() else {
            return false;
        };
        let sender_lower = sender.trim().to_ascii_lowercase();
        let matched = rules.from.iter().any(|pat| {
            if pat.starts_with('@') {
                sender_lower.ends_with(pat)
            } else {
                sender_lower == *pat
            }
        });
        if !matched {
            return false;
        }
    }
    if let Some(ref want_acct) = rules.account_id
        && row.account_id != *want_acct
    {
        return false;
    }
    if !rules.labels.is_empty() {
        let matched = row.tags.labels.iter().any(|lbl| {
            let lbl_lower = lbl.to_ascii_lowercase();
            rules.labels.iter().any(|want| want == &lbl_lower)
        });
        if !matched {
            return false;
        }
    }
    if let Some(want_newsletter) = rules.newsletter
        && row.tags.newsletter != want_newsletter
    {
        return false;
    }
    if let Some(want_vip) = rules.vip
        && row.tags.vip != want_vip
    {
        return false;
    }
    true
}

fn snoozed_split() -> SplitDef {
    SplitDef {
        id: "snoozed".to_string(),
        name: "Snoozed".to_string(),
        notify: false,
        kind: SplitKind::Snoozed,
    }
}

fn account_splits(accounts: &[SplitAccount], notify: bool) -> Vec<SplitDef> {
    if accounts.len() <= 1 {
        return Vec::new();
    }
    accounts
        .iter()
        .map(|a| SplitDef {
            id: format!("account:{}", a.id),
            name: a.name.clone(),
            notify,
            kind: SplitKind::Account {
                account_id: a.id.clone(),
            },
        })
        .collect()
}

/// Returns the default built-in `Split`s (`Inbox`, `Important`, `Other`, `Newsletters`, `VIP`,
/// per-`Account` tabs when > 1 `Account` is configured, and `Snoozed` last).
pub fn built_in_splits(accounts: &[SplitAccount]) -> Vec<SplitDef> {
    let mut out = vec![
        SplitDef {
            id: "inbox".to_string(),
            name: "Inbox".to_string(),
            notify: false,
            kind: SplitKind::BuiltInInbox,
        },
        SplitDef {
            id: "important".to_string(),
            name: "Important".to_string(),
            notify: true,
            kind: SplitKind::BuiltInImportant,
        },
        SplitDef {
            id: "other".to_string(),
            name: "Other".to_string(),
            notify: false,
            kind: SplitKind::BuiltInOther,
        },
        SplitDef {
            id: "newsletters".to_string(),
            name: "Newsletters".to_string(),
            notify: false,
            kind: SplitKind::BuiltInNewsletters,
        },
        SplitDef {
            id: "vip".to_string(),
            name: "VIP".to_string(),
            notify: false,
            kind: SplitKind::BuiltInVip,
        },
    ];
    out.extend(account_splits(accounts, false));
    out.push(snoozed_split());
    out
}

/// Summary counts and newest `Thread`s for a single `Split`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SplitSummary {
    pub count: usize,
    pub unread: bool,
    pub unread_count: usize,
    pub newest: Vec<ThreadRow>,
}

/// Computes each `Split`'s [`SplitSummary`] in a single pass over `rows` (assumed newest first).
pub fn split_summaries(
    splits: &[SplitDef],
    rows: &[ThreadRow],
    peek: usize,
) -> BTreeMap<String, SplitSummary> {
    let mut out: BTreeMap<String, SplitSummary> = splits
        .iter()
        .map(|s| (s.id.clone(), SplitSummary::default()))
        .collect();

    for r in rows {
        for s in splits {
            if s.matches(r)
                && let Some(sum) = out.get_mut(&s.id)
            {
                sum.count += 1;
                sum.unread |= r.unread;
                if r.unread {
                    sum.unread_count += 1;
                }
                if sum.newest.len() < peek {
                    sum.newest.push(r.clone());
                }
            }
        }
    }
    out
}

/// Computes each `Split`'s matching `Thread` count in a single pass over `rows`.
pub fn split_counts(splits: &[SplitDef], rows: &[ThreadRow]) -> BTreeMap<String, usize> {
    split_summaries(splits, rows, 0)
        .into_iter()
        .map(|(id, s)| (id, s.count))
        .collect()
}

/// Returns `true` if RFC 5322 headers indicate list/newsletter mail (`List-Unsubscribe`,
/// `List-Id`, or `Precedence: bulk|list|junk`).
pub fn is_list_mail(raw_headers: &str) -> bool {
    if raw_headers.is_empty() {
        return false;
    }
    // Unfold RFC 5322 continuation lines (`\r?\n[ \t]+` -> single space) over the header block.
    let header_block = raw_headers
        .split("\r\n\r\n")
        .next()
        .and_then(|s| s.split("\n\n").next())
        .unwrap_or(raw_headers);
    let mut unfolded = String::with_capacity(header_block.len());
    for line in header_block.lines() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if (line.starts_with(' ') || line.starts_with('\t')) && !unfolded.is_empty() {
            unfolded.push(' ');
            unfolded.push_str(line.trim_start());
        } else {
            if !unfolded.is_empty() {
                unfolded.push('\n');
            }
            unfolded.push_str(line);
        }
    }

    for line in unfolded.lines() {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let name_lower = name.trim().to_ascii_lowercase();
        if name_lower == "list-unsubscribe" || name_lower == "list-id" {
            return true;
        }
        if name_lower == "precedence" {
            let first_word = value
                .trim_start()
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();
            if matches!(first_word.as_str(), "bulk" | "list" | "junk") {
                return true;
            }
        }
    }
    false
}

const RULE_KEYS: &[&str] = &["from", "account", "label", "newsletter", "vip"];
const KNOWN_KEYS: &[&str] = &[
    "id",
    "name",
    "notify",
    "from",
    "account",
    "label",
    "newsletter",
    "vip",
];

fn built_in_template(id: &str) -> Option<(&'static str, bool, SplitKind)> {
    match id {
        "inbox" => Some(("Inbox", false, SplitKind::BuiltInInbox)),
        "important" => Some(("Important", true, SplitKind::BuiltInImportant)),
        "other" => Some(("Other", false, SplitKind::BuiltInOther)),
        "newsletters" => Some(("Newsletters", false, SplitKind::BuiltInNewsletters)),
        "vip" => Some(("VIP", false, SplitKind::BuiltInVip)),
        _ => None,
    }
}

/// Returns whether `id` is a valid `Split` id (`^[a-z0-9-]+$`).
pub fn is_valid_split_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Converts a display name into a valid `Split` id slug (`^[a-z0-9-]+$`).
pub fn slugify_split_id(name: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in name.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_lowercase() || lower.is_ascii_digit() {
            out.push(lower);
            prev_dash = false;
        } else if !out.is_empty() && !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

/// Default `SplitEntry` list matching `built_in_splits(accounts)` (omitting `snoozed`, which is
/// always appended last).
pub fn default_split_entries(accounts: &[SplitAccount]) -> Vec<SplitEntry> {
    let mut entries = vec![
        SplitEntry {
            id: "inbox".to_string(),
            name: None,
            notify: None,
            from: None,
            account: None,
            label: None,
            newsletter: None,
            vip: None,
        },
        SplitEntry {
            id: "important".to_string(),
            name: None,
            notify: Some(true),
            from: None,
            account: None,
            label: None,
            newsletter: None,
            vip: None,
        },
        SplitEntry {
            id: "other".to_string(),
            name: None,
            notify: None,
            from: None,
            account: None,
            label: None,
            newsletter: None,
            vip: None,
        },
        SplitEntry {
            id: "newsletters".to_string(),
            name: None,
            notify: None,
            from: None,
            account: None,
            label: None,
            newsletter: None,
            vip: None,
        },
        SplitEntry {
            id: "vip".to_string(),
            name: None,
            notify: None,
            from: None,
            account: None,
            label: None,
            newsletter: None,
            vip: None,
        },
    ];
    if accounts.len() > 1 {
        entries.push(SplitEntry {
            id: "accounts".to_string(),
            name: None,
            notify: None,
            from: None,
            account: None,
            label: None,
            newsletter: None,
            vip: None,
        });
    }
    entries
}

fn parse_string_list(val: &serde_json::Value) -> Option<Vec<String>> {
    match val {
        serde_json::Value::String(s) => Some(vec![s.clone()]),
        serde_json::Value::Array(arr) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                let s = item.as_str()?;
                out.push(s.to_string());
            }
            Some(out)
        }
        _ => None,
    }
}

/// Parses `splits.json` content (`None` or `Value::Null` -> built-ins), returning compiled
/// [`SplitDef`]s, valid [`SplitEntry`] records, and non-fatal validation problems.
pub fn parse_splits_value(
    file: Option<&serde_json::Value>,
    accounts: &[SplitAccount],
) -> SplitsParseResult {
    let Some(val) = file.filter(|v| !v.is_null()) else {
        return SplitsParseResult {
            splits: built_in_splits(accounts),
            entries: default_split_entries(accounts),
            problems: Vec::new(),
        };
    };

    let Some(entries_val) = val.as_array() else {
        return SplitsParseResult {
            splits: built_in_splits(accounts),
            entries: default_split_entries(accounts),
            problems: vec![
                "splits.json must be a list of Splits, in the order of the tabs.".to_string(),
            ],
        };
    };

    let mut problems = Vec::new();
    let mut out = Vec::new();
    let mut valid_entries = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for (i, entry_val) in entries_val.iter().enumerate() {
        let where_idx = format!("Split {}", i + 1);
        let Some(obj) = entry_val.as_object() else {
            problems.push(format!("{where_idx}: give it as {{ \"id\": … }}."));
            continue;
        };

        let id = obj
            .get("id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");
        if !is_valid_split_id(id) {
            problems.push(format!(
                "{where_idx}: \"id\" is lowercase letters, digits and -."
            ));
            continue;
        }
        if !seen.insert(id.to_string()) {
            problems.push(format!("\"{id}\" is listed twice; the first one is kept."));
            continue;
        }

        for k in obj.keys() {
            if !KNOWN_KEYS.contains(&k.as_str()) {
                problems.push(format!("\"{id}\": unknown setting \"{k}\"."));
            }
        }

        let notify = obj.get("notify").and_then(|v| v.as_bool());
        let name = obj
            .get("name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let has_rules = RULE_KEYS.iter().any(|k| obj.contains_key(*k));

        if id == "snoozed" {
            seen.remove(id);
            problems.push("\"snoozed\" is always the last tab; leave it out.".to_string());
            continue;
        }

        if id == "accounts" {
            out.extend(account_splits(accounts, notify.unwrap_or(false)));
            valid_entries.push(SplitEntry {
                id: id.to_string(),
                name: None,
                notify,
                from: None,
                account: None,
                label: None,
                newsletter: None,
                vip: None,
            });
            continue;
        }

        if let Some((default_name, default_notify, kind)) = built_in_template(id) {
            if has_rules {
                seen.remove(id);
                problems.push(format!(
                    "\"{id}\" is built in; its rules can't change (make your own Split instead)."
                ));
                continue;
            }
            out.push(SplitDef {
                id: id.to_string(),
                name: name.clone().unwrap_or_else(|| default_name.to_string()),
                notify: notify.unwrap_or(default_notify),
                kind,
            });
            valid_entries.push(SplitEntry {
                id: id.to_string(),
                name,
                notify,
                from: None,
                account: None,
                label: None,
                newsletter: None,
                vip: None,
            });
            continue;
        }

        let Some(custom_name) = name else {
            seen.remove(id);
            problems.push(format!("\"{id}\": a Split of your own needs a \"name\"."));
            continue;
        };

        let mut rules = SplitRules::default();
        let mut bad = false;
        let mut entry_from = None;
        let mut entry_account = None;
        let mut entry_label = None;

        if let Some(from_val) = obj.get("from") {
            if let Some(raw_from) = parse_string_list(from_val) {
                rules.from = raw_from
                    .iter()
                    .map(|f| f.trim().to_ascii_lowercase())
                    .filter(|f| !f.is_empty())
                    .collect();
                entry_from = match raw_from.len() {
                    1 => Some(StringOrList::One(raw_from.into_iter().next().unwrap())),
                    _ => Some(StringOrList::Many(raw_from)),
                };
            } else {
                bad = true;
                problems.push(format!(
                    "\"{id}\": \"from\" is an address, \"@domain\", or a list of them."
                ));
            }
        }

        if let Some(acct_val) = obj.get("account") {
            let want = acct_val
                .as_str()
                .map(str::trim)
                .map(str::to_ascii_lowercase)
                .unwrap_or_default();
            if let Some(acct) = accounts
                .iter()
                .find(|a| a.id.to_ascii_lowercase() == want || a.name.to_ascii_lowercase() == want)
            {
                rules.account_id = Some(acct.id.clone());
                entry_account = acct_val.as_str().map(str::trim).map(str::to_string);
            } else {
                bad = true;
                let display = acct_val
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| acct_val.to_string());
                problems.push(format!("\"{id}\": no Account \"{display}\"."));
            }
        }

        if let Some(label_val) = obj.get("label") {
            if let Some(raw_labels) = parse_string_list(label_val) {
                rules.labels = raw_labels
                    .iter()
                    .map(|l| l.trim().to_ascii_lowercase())
                    .filter(|l| !l.is_empty())
                    .collect();
                entry_label = match raw_labels.len() {
                    1 => Some(StringOrList::One(raw_labels.into_iter().next().unwrap())),
                    _ => Some(StringOrList::Many(raw_labels)),
                };
            } else {
                bad = true;
                problems.push(format!(
                    "\"{id}\": \"label\" is a Label name or a list of them."
                ));
            }
        }

        if let Some(news_val) = obj.get("newsletter") {
            if let Some(b) = news_val.as_bool() {
                rules.newsletter = Some(b);
            } else {
                bad = true;
                problems.push(format!("\"{id}\": \"newsletter\" is true or false."));
            }
        }

        if let Some(vip_val) = obj.get("vip") {
            if let Some(b) = vip_val.as_bool() {
                rules.vip = Some(b);
            } else {
                bad = true;
                problems.push(format!("\"{id}\": \"vip\" is true or false."));
            }
        }

        if bad {
            seen.remove(id);
            continue;
        }

        out.push(SplitDef {
            id: id.to_string(),
            name: custom_name.clone(),
            notify: notify.unwrap_or(false),
            kind: SplitKind::Custom(rules.clone()),
        });
        valid_entries.push(SplitEntry {
            id: id.to_string(),
            name: Some(custom_name),
            notify,
            from: entry_from,
            account: entry_account,
            label: entry_label,
            newsletter: rules.newsletter,
            vip: rules.vip,
        });
    }

    // Inbox is always first, and Snoozed is always last.
    let inbox_idx = out.iter().position(|s| s.id == "inbox");
    let inbox = match inbox_idx {
        Some(idx) => out.remove(idx),
        None => SplitDef {
            id: "inbox".to_string(),
            name: "Inbox".to_string(),
            notify: false,
            kind: SplitKind::BuiltInInbox,
        },
    };
    let mut final_splits = Vec::with_capacity(out.len() + 2);
    final_splits.push(inbox);
    final_splits.extend(out);
    final_splits.push(snoozed_split());

    let entry_inbox_idx = valid_entries.iter().position(|e| e.id == "inbox");
    let inbox_entry = match entry_inbox_idx {
        Some(idx) => valid_entries.remove(idx),
        None => SplitEntry {
            id: "inbox".to_string(),
            name: None,
            notify: None,
            from: None,
            account: None,
            label: None,
            newsletter: None,
            vip: None,
        },
    };
    let mut final_entries = Vec::with_capacity(valid_entries.len() + 1);
    final_entries.push(inbox_entry);
    final_entries.extend(valid_entries);

    SplitsParseResult {
        splits: final_splits,
        entries: final_entries,
        problems,
    }
}

/// Loads `splits.json` from `path` (missing file -> built-ins with empty problems).
pub fn load_splits_file(path: &Path, accounts: &[SplitAccount]) -> SplitsParseResult {
    let raw = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return parse_splits_value(None, accounts);
        }
        Err(err) => {
            let mut res = parse_splits_value(None, accounts);
            res.problems
                .push(format!("Could not read splits.json: {err}"));
            return res;
        }
    };

    match serde_json::from_str::<serde_json::Value>(&raw) {
        Ok(val) => parse_splits_value(Some(&val), accounts),
        Err(err) => {
            let mut res = parse_splits_value(None, accounts);
            res.problems
                .push(format!("splits.json is not valid JSON: {err}"));
            res
        }
    }
}

/// Persists `entries` to `splits.json` atomically (`write` + `sync_all` + `rename`).
pub fn save_splits_atomic(path: &Path, entries: &[SplitEntry]) -> Result<(), ConfigError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }

    let serialized = serde_json::to_string_pretty(entries)?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let seq = SPLITS_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("splits.json");
    let tmp_path = parent.join(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));

    let write_res = (|| -> Result<(), std::io::Error> {
        let mut file = std::fs::File::create(&tmp_path)?;
        file.write_all(serialized.as_bytes())?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        std::fs::rename(&tmp_path, path)?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(ConfigError::Io(err));
    }
    Ok(())
}

/// Filters `rows` to a single `Account` when `account_id` is `Some`, or returns all rows.
pub fn filter_rows_by_account(rows: &[ThreadRow], account_id: Option<&str>) -> Vec<ThreadRow> {
    match account_id {
        Some(id) => rows
            .iter()
            .filter(|r| r.account_id == id)
            .cloned()
            .collect(),
        None => rows.to_vec(),
    }
}

/// Computes total and unread `Thread` counts per `Account` across `rows`.
pub fn account_summaries(accounts: &[Account], rows: &[ThreadRow]) -> Vec<AccountSummary> {
    accounts
        .iter()
        .map(|acct| {
            let mut count = 0usize;
            let mut unread_count = 0usize;
            for r in rows {
                if r.account_id == acct.id {
                    count += 1;
                    if r.unread {
                        unread_count += 1;
                    }
                }
            }
            AccountSummary {
                account_id: acct.id.clone(),
                count,
                unread_count,
            }
        })
        .collect()
}

/// Computes how many `Split` tabs fit in `room` logical pixels, in order, given each tab's
/// measured width and `gap` between items. When not all tabs fit, reserves room for the `More`
/// button (`more` wide, after a `gap`).
pub fn tabs_that_fit(widths: &[f32], room: f32, more: f32, gap: f32) -> usize {
    let total: f32 = widths
        .iter()
        .enumerate()
        .map(|(i, &w)| w + if i > 0 { gap } else { 0.0 })
        .sum();
    if total <= room {
        return widths.len();
    }
    let mut used = more;
    let mut n = 0usize;
    for &w in widths {
        if used + gap + w > room {
            break;
        }
        used += gap + w;
        n += 1;
    }
    n
}

/// Splits `splits` into `(shown, more)` given `fit` capacity. The active `open_id` `Split` always
/// shows: if it would overflow into `More`, it replaces the last visible slot so the tab bar
/// always displays where the user is.
pub fn split_tabs<'a>(
    splits: &'a [SplitDef],
    fit: usize,
    open_id: &str,
) -> (Vec<&'a SplitDef>, Vec<&'a SplitDef>) {
    if splits.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let keep = fit.max(1).min(splits.len());
    let mut shown: Vec<&'a SplitDef> = splits.iter().take(keep).collect();
    if let Some(open) = splits.iter().find(|s| s.id == open_id)
        && !shown.iter().any(|s| s.id == open_id)
    {
        let last = shown.len() - 1;
        shown[last] = open;
    }
    let shown_ids: HashSet<&str> = shown.iter().map(|s| s.id.as_str()).collect();
    let more: Vec<&'a SplitDef> = splits
        .iter()
        .filter(|s| !shown_ids.contains(s.id.as_str()))
        .collect();
    (shown, more)
}
