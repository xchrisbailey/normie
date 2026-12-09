//! Central command registry, `keymap.json` override merging, sequence resolution,
//! fuzzy palette ranking, and native menu / `?` key-help projections.

use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::Path;

/// UI context where a command keybinding is active.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Context {
    List,
    Reader,
    Composer,
}

/// Static definition of a built-in Normie command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActionDef {
    pub id: &'static str,
    pub name: &'static str,
    pub default_keys: &'static [&'static str],
    pub contexts: &'static [Context],
}

/// Resolved command with active keybindings (after applying `keymap.json` overrides).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedAction {
    pub id: String,
    pub name: String,
    pub keys: Vec<String>,
    pub contexts: Vec<Context>,
}

impl From<&ActionDef> for ResolvedAction {
    fn from(def: &ActionDef) -> Self {
        Self {
            id: def.id.to_string(),
            name: def.name.to_string(),
            keys: def.default_keys.iter().map(|k| (*k).to_string()).collect(),
            contexts: def.contexts.to_vec(),
        }
    }
}

const LIST: &[Context] = &[Context::List];
const READER: &[Context] = &[Context::Reader];
const LIST_READER: &[Context] = &[Context::List, Context::Reader];
const ALL_CONTEXTS: &[Context] = &[Context::List, Context::Reader, Context::Composer];

/// Central registry of all Normie commands, matching `src/renderer/commands/registry.ts`.
pub const DEFAULT_ACTIONS: &[ActionDef] = &[
    ActionDef {
        id: "list.down",
        name: "Next Thread",
        default_keys: &["j", "ArrowDown"],
        contexts: LIST,
    },
    ActionDef {
        id: "list.up",
        name: "Previous Thread",
        default_keys: &["k", "ArrowUp"],
        contexts: LIST,
    },
    ActionDef {
        id: "list.top",
        name: "First Thread",
        default_keys: &["g g"],
        contexts: LIST,
    },
    ActionDef {
        id: "list.bottom",
        name: "Last Thread",
        default_keys: &["Shift-G"],
        contexts: LIST,
    },
    ActionDef {
        id: "list.open",
        name: "Open Thread",
        default_keys: &["Enter", "o"],
        contexts: LIST,
    },
    ActionDef {
        id: "reader.next",
        name: "Next Thread",
        default_keys: &["j", "ArrowDown"],
        contexts: READER,
    },
    ActionDef {
        id: "reader.prev",
        name: "Previous Thread",
        default_keys: &["k", "ArrowUp"],
        contexts: READER,
    },
    ActionDef {
        id: "reader.pageDown",
        name: "Scroll Down",
        default_keys: &["Space"],
        contexts: READER,
    },
    ActionDef {
        id: "reader.pageUp",
        name: "Scroll Up",
        default_keys: &["Shift-Space"],
        contexts: READER,
    },
    ActionDef {
        id: "reader.images",
        name: "Load Images",
        default_keys: &["i"],
        contexts: READER,
    },
    ActionDef {
        id: "reader.imagesAlways",
        name: "Always Load Images from Sender",
        default_keys: &["Shift-I"],
        contexts: READER,
    },
    ActionDef {
        id: "reader.close",
        name: "Back to List",
        default_keys: &["Escape"],
        contexts: READER,
    },
    ActionDef {
        id: "compose.new",
        name: "Compose",
        default_keys: &["c"],
        contexts: LIST_READER,
    },
    ActionDef {
        id: "compose.reply",
        name: "Reply",
        default_keys: &["r"],
        contexts: LIST_READER,
    },
    ActionDef {
        id: "compose.replyAll",
        name: "Reply All",
        default_keys: &["a", "Shift-R"],
        contexts: LIST_READER,
    },
    ActionDef {
        id: "compose.forward",
        name: "Forward",
        default_keys: &["f"],
        contexts: LIST_READER,
    },
    ActionDef {
        id: "send.undo",
        name: "Undo Send",
        default_keys: &["Cmd-Z"],
        contexts: LIST_READER,
    },
    ActionDef {
        id: "search.open",
        name: "Search",
        default_keys: &["/"],
        contexts: LIST_READER,
    },
    ActionDef {
        id: "search.close",
        name: "Close Search",
        default_keys: &["Escape"],
        contexts: LIST,
    },
    ActionDef {
        id: "thread.done",
        name: "Mark Done",
        default_keys: &["e"],
        contexts: LIST_READER,
    },
    ActionDef {
        id: "thread.star",
        name: "Star or Unstar",
        default_keys: &["s"],
        contexts: LIST_READER,
    },
    ActionDef {
        id: "thread.delete",
        name: "Delete",
        default_keys: &["#"],
        contexts: LIST_READER,
    },
    ActionDef {
        id: "thread.toggleRead",
        name: "Mark Read or Unread",
        default_keys: &["u"],
        contexts: LIST_READER,
    },
    ActionDef {
        id: "thread.label",
        name: "Apply Label",
        default_keys: &["l"],
        contexts: LIST_READER,
    },
    ActionDef {
        id: "thread.snooze",
        name: "Snooze",
        default_keys: &["h"],
        contexts: LIST_READER,
    },
    ActionDef {
        id: "thread.unsnooze",
        name: "Unsnooze",
        default_keys: &["Shift-U"],
        contexts: LIST_READER,
    },
    ActionDef {
        id: "thread.mute",
        name: "Mute",
        default_keys: &["m"],
        contexts: LIST_READER,
    },
    ActionDef {
        id: "thread.unmute",
        name: "Unmute",
        default_keys: &[],
        contexts: LIST_READER,
    },
    ActionDef {
        id: "undo",
        name: "Undo",
        default_keys: &["z"],
        contexts: LIST_READER,
    },
    ActionDef {
        id: "split.next",
        name: "Next Split",
        default_keys: &["Tab", "]"],
        contexts: LIST_READER,
    },
    ActionDef {
        id: "split.prev",
        name: "Previous Split",
        default_keys: &["Shift-Tab", "["],
        contexts: LIST_READER,
    },
    ActionDef {
        id: "vip.add",
        name: "Add Sender to VIP",
        default_keys: &[],
        contexts: LIST_READER,
    },
    ActionDef {
        id: "vip.remove",
        name: "Remove Sender from VIP",
        default_keys: &[],
        contexts: LIST_READER,
    },
    ActionDef {
        id: "filter.all",
        name: "Show All Accounts",
        default_keys: &["0"],
        contexts: LIST_READER,
    },
    ActionDef {
        id: "filter.1",
        name: "Show Account 1",
        default_keys: &["1"],
        contexts: LIST_READER,
    },
    ActionDef {
        id: "filter.2",
        name: "Show Account 2",
        default_keys: &["2"],
        contexts: LIST_READER,
    },
    ActionDef {
        id: "filter.3",
        name: "Show Account 3",
        default_keys: &["3"],
        contexts: LIST_READER,
    },
    ActionDef {
        id: "filter.4",
        name: "Show Account 4",
        default_keys: &["4"],
        contexts: LIST_READER,
    },
    ActionDef {
        id: "filter.5",
        name: "Show Account 5",
        default_keys: &["5"],
        contexts: LIST_READER,
    },
    ActionDef {
        id: "filter.6",
        name: "Show Account 6",
        default_keys: &["6"],
        contexts: LIST_READER,
    },
    ActionDef {
        id: "filter.7",
        name: "Show Account 7",
        default_keys: &["7"],
        contexts: LIST_READER,
    },
    ActionDef {
        id: "filter.8",
        name: "Show Account 8",
        default_keys: &["8"],
        contexts: LIST_READER,
    },
    ActionDef {
        id: "filter.9",
        name: "Show Account 9",
        default_keys: &["9"],
        contexts: LIST_READER,
    },
    ActionDef {
        id: "go.inbox",
        name: "Go to Inbox",
        default_keys: &["g i"],
        contexts: LIST_READER,
    },
    ActionDef {
        id: "mail.check",
        name: "Check for New Mail",
        default_keys: &["Cmd-Shift-N"],
        contexts: LIST_READER,
    },
    ActionDef {
        id: "help.keys",
        name: "Show Keyboard Shortcuts",
        default_keys: &["?"],
        contexts: LIST_READER,
    },
    ActionDef {
        id: "palette.open",
        name: "Command Palette",
        default_keys: &["Cmd-K"],
        contexts: ALL_CONTEXTS,
    },
    ActionDef {
        id: "settings.open",
        name: "Settings",
        default_keys: &["Cmd-,"],
        contexts: LIST_READER,
    },
    ActionDef {
        id: "theme.mode.system",
        name: "Color Mode: System",
        default_keys: &[],
        contexts: LIST_READER,
    },
    ActionDef {
        id: "theme.mode.light",
        name: "Color Mode: Light",
        default_keys: &[],
        contexts: LIST_READER,
    },
    ActionDef {
        id: "theme.mode.dark",
        name: "Color Mode: Dark",
        default_keys: &[],
        contexts: LIST_READER,
    },
    ActionDef {
        id: "app.loginItem",
        name: "Start at Login: On or Off",
        default_keys: &[],
        contexts: LIST_READER,
    },
    ActionDef {
        id: "update.check",
        name: "Check for Updates",
        default_keys: &[],
        contexts: LIST_READER,
    },
    ActionDef {
        id: "update.install",
        name: "Restart to Update",
        default_keys: &[],
        contexts: LIST_READER,
    },
    ActionDef {
        id: "dev.overlay",
        name: "Toggle Performance Overlay",
        default_keys: &["Cmd-Shift-D"],
        contexts: ALL_CONTEXTS,
    },
];

/// Returns `true` if `id` is a known command id in [`DEFAULT_ACTIONS`].
pub fn is_action_id(id: &str) -> bool {
    DEFAULT_ACTIONS.iter().any(|a| a.id == id)
}

const MODIFIER_ORDER: &[&str] = &["Cmd", "Alt", "Shift"];

/// Normalizes a single key press token (`"cmd-shift-d"` -> `"Cmd-Shift-D"`, `"shift-h"` -> `"Shift-H"`).
/// Returns `None` if malformed.
pub fn normalize_token(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    if raw == "-" {
        return Some("-".to_string());
    }
    let mut parts: Vec<&str> = raw.split('-').collect();
    if raw.ends_with('-') && raw.len() > 1 {
        let len = parts.len();
        parts.splice((len - 2)..len, ["-"]);
    }
    let key = parts.pop()?;
    if key.is_empty() {
        return None;
    }

    let mut mods: HashSet<&'static str> = HashSet::new();
    for p in parts {
        let canonical = if p.eq_ignore_ascii_case("cmd")
            || p.eq_ignore_ascii_case("command")
            || p.eq_ignore_ascii_case("meta")
            || p.eq_ignore_ascii_case("ctrl")
            || p.eq_ignore_ascii_case("control")
        {
            "Cmd"
        } else if p.eq_ignore_ascii_case("alt") {
            "Alt"
        } else if p.eq_ignore_ascii_case("shift") {
            "Shift"
        } else {
            return None;
        };
        mods.insert(canonical);
    }

    let char_count = key.chars().count();
    let is_letter = char_count == 1 && key.chars().next().is_some_and(|c| c.is_ascii_alphabetic());
    if char_count > 1 {
        let mut chars = key.chars();
        let first_ok = chars.next().is_some_and(|c| c.is_ascii_uppercase());
        let rest_ok = chars.all(|c| c.is_ascii_alphanumeric());
        if !first_ok || !rest_ok {
            return None;
        }
    }

    // Shifted symbols are their own character, e.g. "#".
    if !is_letter && char_count == 1 {
        mods.remove("Shift");
    }

    let normalized_key = if is_letter {
        if mods.is_empty() {
            key.to_ascii_lowercase()
        } else {
            key.to_ascii_uppercase()
        }
    } else {
        key.to_string()
    };

    let mut out: Vec<String> = MODIFIER_ORDER
        .iter()
        .copied()
        .filter(|m| mods.contains(m))
        .map(str::to_string)
        .collect();
    out.push(normalized_key);
    Some(out.join("-"))
}

/// Normalizes a key press or space-separated sequence (`"g i"`). Returns `None` if any press is malformed.
pub fn normalize_key(raw: &str) -> Option<String> {
    let presses: Vec<String> = raw
        .split_whitespace()
        .map(normalize_token)
        .collect::<Option<Vec<_>>>()?;
    if presses.is_empty() {
        return None;
    }
    Some(presses.join(" "))
}

/// Result of merging `keymap.json` overrides with [`DEFAULT_ACTIONS`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeymapResult {
    pub actions: Vec<ResolvedAction>,
    pub problems: Vec<String>,
}

fn overlaps(a: &[Context], b: &[Context]) -> bool {
    a.iter().any(|c| b.contains(c))
}

fn collide(a: &str, b: &str) -> bool {
    a == b
        || b.strip_prefix(a).is_some_and(|rest| rest.starts_with(' '))
        || a.strip_prefix(b).is_some_and(|rest| rest.starts_with(' '))
}

/// Merges a parsed `keymap.json` [`Value`] over `defaults`, validating keys and reporting collisions.
pub fn merge_keymap(defaults: &[ActionDef], file: Option<&Value>) -> KeymapResult {
    let mut problems = Vec::new();
    let default_resolved: Vec<ResolvedAction> = defaults.iter().map(ResolvedAction::from).collect();
    let Some(file) = file else {
        return KeymapResult {
            actions: default_resolved,
            problems,
        };
    };
    if file.is_null() {
        return KeymapResult {
            actions: default_resolved,
            problems,
        };
    }
    let Some(obj) = file.as_object() else {
        problems.push("The keymap must be a JSON object of action ids to keys.".to_string());
        return KeymapResult {
            actions: default_resolved,
            problems,
        };
    };

    let by_id: HashMap<&str, &ActionDef> = defaults.iter().map(|a| (a.id, a)).collect();
    let mut user: Vec<(String, Vec<String>)> = Vec::new();
    let mut user_map: HashMap<String, Vec<String>> = HashMap::new();

    for (id, value) in obj {
        let Some(&mine) = by_id.get(id.as_str()) else {
            problems.push(format!("Unknown action \"{id}\"."));
            continue;
        };
        let raw_list: Option<Vec<&str>> = if let Some(s) = value.as_str() {
            Some(vec![s])
        } else if let Some(arr) = value.as_array() {
            arr.iter().map(|v| v.as_str()).collect()
        } else {
            None
        };
        let Some(raw_list) = raw_list else {
            problems.push(format!(
                "\"{id}\": keys must be a string or a list of strings."
            ));
            continue;
        };

        let mut keys = Vec::new();
        for r in raw_list {
            if let Some(k) = normalize_key(r) {
                keys.push(k);
            } else {
                problems.push(format!(
                    "\"{id}\": \"{r}\" isn't a key this app understands."
                ));
            }
        }

        // Earlier user bindings keep colliding keys.
        let mut kept = Vec::with_capacity(keys.len());
        for k in keys {
            let clash = user.iter().find_map(|(other_id, other_keys)| {
                let other = by_id.get(other_id.as_str())?;
                if !overlaps(other.contexts, mine.contexts) {
                    return None;
                }
                other_keys
                    .iter()
                    .find(|o| collide(o, &k))
                    .map(|o| (other_id.as_str(), o.as_str()))
            });
            if let Some((other_id, hit)) = clash {
                problems.push(format!(
                    "\"{id}\": \"{k}\" clashes with \"{hit}\" for \"{other_id}\"; kept it for \"{other_id}\"."
                ));
            } else {
                kept.push(k);
            }
        }
        user_map.insert(id.clone(), kept.clone());
        user.push((id.clone(), kept));
    }

    let actions = defaults
        .iter()
        .map(|a| {
            if let Some(own) = user_map.get(a.id) {
                return ResolvedAction {
                    id: a.id.to_string(),
                    name: a.name.to_string(),
                    keys: own.clone(),
                    contexts: a.contexts.to_vec(),
                };
            }
            let keys = a
                .default_keys
                .iter()
                .filter_map(|&k| {
                    let loser = user.iter().find(|(uid, uks)| {
                        by_id.get(uid.as_str()).is_some_and(|other| {
                            overlaps(other.contexts, a.contexts)
                                && uks.iter().any(|u| collide(u, k))
                        })
                    });
                    if let Some((uid, _)) = loser {
                        problems.push(format!(
                            "\"{}\" lost its default key \"{k}\" to \"{uid}\".",
                            a.id
                        ));
                        None
                    } else {
                        Some(k.to_string())
                    }
                })
                .collect();
            ResolvedAction {
                id: a.id.to_string(),
                name: a.name.to_string(),
                keys,
                contexts: a.contexts.to_vec(),
            }
        })
        .collect();

    KeymapResult { actions, problems }
}

/// Loads `keymap.json` from `path`, falling back to [`DEFAULT_ACTIONS`] if missing or invalid.
pub fn load_keymap_or_default(path: &Path) -> KeymapResult {
    let raw = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return merge_keymap(DEFAULT_ACTIONS, None);
        }
        Err(err) => {
            let mut res = merge_keymap(DEFAULT_ACTIONS, None);
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("keymap.json");
            res.problems.push(format!("Couldn't read {name}: {err}"));
            return res;
        }
    };
    match serde_json::from_str::<Value>(&raw) {
        Ok(val) => merge_keymap(DEFAULT_ACTIONS, Some(&val)),
        Err(err) => {
            let mut res = merge_keymap(DEFAULT_ACTIONS, None);
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("keymap.json");
            res.problems.push(format!("{name} isn't valid JSON: {err}"));
            res
        }
    }
}

/// Result of feeding one key token into [`KeyResolver`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolution {
    Action(String),
    Pending,
    None,
}

#[derive(Debug, Clone)]
struct Binding {
    seq: Vec<String>,
    id: String,
    contexts: Vec<Context>,
}

/// Resolves key tokens into command ids, buffering multi-key sequences (such as `"g g"` or `"g i"`)
/// until they match, fail, or time out.
#[derive(Debug, Clone)]
pub struct KeyResolver {
    bindings: Vec<Binding>,
    pending: Vec<String>,
    pending_at_ms: u64,
    timeout_ms: u64,
}

impl KeyResolver {
    /// Creates a resolver for `actions` with the given sequence timeout in milliseconds (e.g. `1000`).
    pub fn new(actions: &[ResolvedAction], timeout_ms: u64) -> Self {
        let mut resolver = Self {
            bindings: Vec::new(),
            pending: Vec::new(),
            pending_at_ms: 0,
            timeout_ms,
        };
        resolver.set_actions(actions);
        resolver
    }

    /// Replaces the active bindings and clears any in-progress sequence.
    pub fn set_actions(&mut self, actions: &[ResolvedAction]) {
        self.bindings.clear();
        for a in actions {
            for k in &a.keys {
                let seq: Vec<String> = k.split_whitespace().map(str::to_string).collect();
                if !seq.is_empty() {
                    self.bindings.push(Binding {
                        seq,
                        id: a.id.clone(),
                        contexts: a.contexts.clone(),
                    });
                }
            }
        }
        self.pending.clear();
    }

    /// Feeds one normalized key token (`"j"`, `"g"`, `"Cmd-K"`, etc.) in `context`.
    pub fn feed(&mut self, token: &str, context: Context, now_ms: u64) -> Resolution {
        if !self.pending.is_empty() && now_ms.saturating_sub(self.pending_at_ms) > self.timeout_ms {
            self.pending.clear();
        }
        let mut seq = self.pending.clone();
        seq.push(token.to_string());

        let live: Vec<&Binding> = self
            .bindings
            .iter()
            .filter(|b| {
                b.contexts.contains(&context)
                    && b.seq.len() >= seq.len()
                    && seq.iter().enumerate().all(|(i, t)| b.seq[i] == *t)
            })
            .collect();

        if let Some(exact) = live.iter().find(|b| b.seq.len() == seq.len())
            && live.len() == 1
        {
            self.pending.clear();
            return Resolution::Action(exact.id.clone());
        }
        if !live.is_empty() {
            self.pending = seq;
            self.pending_at_ms = now_ms;
            return Resolution::Pending;
        }
        let had_prefix = seq.len() > 1;
        self.pending.clear();
        if had_prefix {
            self.feed(token, context, now_ms)
        } else {
            Resolution::None
        }
    }

    /// Discards any buffered sequence prefix.
    pub fn reset(&mut self) {
        self.pending.clear();
    }
}

/// Fuzzy score of `query` against `text` (higher is better; `None` if `query` does not match).
/// Matches `src/renderer/commands/palette.ts`: word starts and consecutive runs score higher.
pub fn fuzzy_score(query: &str, text: &str) -> Option<f64> {
    let q: Vec<char> = query
        .chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(|c| c.to_lowercase())
        .collect();
    if q.is_empty() {
        return Some(0.0);
    }
    let t: Vec<char> = text.chars().flat_map(|c| c.to_lowercase()).collect();
    let mut score = 0.0_f64;
    let mut ti = 0_usize;
    let mut run = 0_usize;

    for ch in q {
        let rel = t[ti..].iter().position(|&c| c == ch)?;
        let at = ti + rel;
        let word_start = at == 0
            || matches!(
                t[at - 1],
                ' ' | '\t' | '\n' | '\r' | '-' | '_' | '/' | '.' | ':'
            );
        run = if at == ti && ti > 0 { run + 1 } else { 0 };
        let gap = (at - ti).min(10) as f64;
        score += 1.0 + if word_start { 8.0 } else { 0.0 } + (run as f64) * 4.0 - gap * 0.5;
        ti = at + 1;
    }

    Some(score - (t.len() as f64) * 0.05)
}

/// An item displayed in the `Cmd+K` Command Palette.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaletteItem {
    pub id: String,
    pub name: String,
    pub hint: Option<String>,
    pub keywords: Option<String>,
}

/// Returns up to `limit` items matching `query`, ordered best-first (preserving order for empty query).
pub fn rank_items(query: &str, items: &[PaletteItem], limit: usize) -> Vec<PaletteItem> {
    if query.trim().is_empty() {
        return items.iter().take(limit).cloned().collect();
    }
    let mut scored: Vec<(usize, f64, &PaletteItem)> = items
        .iter()
        .enumerate()
        .filter_map(|(i, item)| {
            let name_score = fuzzy_score(query, &item.name);
            let kw_score = item
                .keywords
                .as_deref()
                .and_then(|kw| fuzzy_score(query, kw))
                .map(|s| s - 2.0);
            let best = match (name_score, kw_score) {
                (Some(a), Some(b)) => a.max(b),
                (Some(a), None) => a,
                (None, Some(b)) => b,
                (None, None) => return None,
            };
            Some((i, best, item))
        })
        .collect();

    scored.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.0.cmp(&b.0))
    });
    scored
        .into_iter()
        .take(limit)
        .map(|(_, _, item)| item.clone())
        .collect()
}

/// Formats a key or sequence for display in the Command Palette, `?` sheet, and menus
/// (`"Cmd-Shift-D"` -> `"⌘⇧D"`, `"g i"` -> `"G I"`).
pub fn key_label(key: &str) -> String {
    key.split(' ')
        .map(|token| {
            token
                .split('-')
                .map(|part| match part {
                    "Cmd" => "⌘".to_string(),
                    "Shift" => "⇧".to_string(),
                    "Alt" => "⌥".to_string(),
                    "Enter" => "↩".to_string(),
                    "Escape" => "Esc".to_string(),
                    "ArrowDown" => "↓".to_string(),
                    "ArrowUp" => "↑".to_string(),
                    "ArrowLeft" => "←".to_string(),
                    "ArrowRight" => "→".to_string(),
                    "Tab" => "⇥".to_string(),
                    p if p.chars().count() == 1 => p.to_uppercase(),
                    p => p.to_string(),
                })
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Builds Command Palette items for all actions active in `context`, showing each action's first key.
pub fn action_items(actions: &[ResolvedAction], context: Context) -> Vec<PaletteItem> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for a in actions {
        if !a.contexts.contains(&context) || !seen.insert(a.name.clone()) {
            continue;
        }
        out.push(PaletteItem {
            id: a.id.clone(),
            name: a.name.clone(),
            hint: a.keys.first().map(|k| key_label(k)),
            keywords: None,
        });
    }
    out
}

/// Name of the application menu section (`"Normie"`).
pub const APP_SECTION: &str = "Normie";

const EDIT_MENU_KEYS: &[&str] = &["Cmd-Z", "Cmd-Shift-Z", "Cmd-X", "Cmd-C", "Cmd-V", "Cmd-A"];

fn section_of(id: &str) -> &'static str {
    if id.starts_with("update.") {
        APP_SECTION
    } else if id.starts_with("compose.") || id.starts_with("send.") {
        "Message"
    } else if id.starts_with("thread.") || id == "undo" {
        "Thread"
    } else if id.starts_with("dev.")
        || id.starts_with("palette.")
        || id.starts_with("help.")
        || id.starts_with("theme.")
        || id.starts_with("app.")
        || id.starts_with("settings.")
    {
        "View"
    } else {
        "Go"
    }
}

/// A single entry in a native menu section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuEntry {
    pub label: String,
    pub ids: Vec<String>,
    /// Primary `Cmd-*` shortcut token (e.g. `"Cmd-K"`), if eligible for a native menu key equivalent.
    pub key: Option<String>,
}

/// Top-level native menu section projected from the command registry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuSection {
    pub label: String,
    pub entries: Vec<MenuEntry>,
}

/// Projects `actions` into native menu sections (`Normie`, `Go`, `Thread`, `Message`, `View`).
pub fn menu_sections(actions: &[ResolvedAction]) -> Vec<MenuSection> {
    let mut sections: Vec<MenuSection> = [APP_SECTION, "Go", "Thread", "Message", "View"]
        .into_iter()
        .map(|label| MenuSection {
            label: label.to_string(),
            entries: Vec::new(),
        })
        .collect();

    for a in actions {
        let sec_name = section_of(&a.id);
        let section = sections
            .iter_mut()
            .find(|s| s.label == sec_name)
            .expect("every action maps to a known menu section");
        if let Some(existing) = section.entries.iter_mut().find(|e| e.label == a.name) {
            existing.ids.push(a.id.clone());
            continue;
        }
        let key = a
            .keys
            .iter()
            .find(|k| {
                k.starts_with("Cmd-") && !k.contains(' ') && !EDIT_MENU_KEYS.contains(&k.as_str())
            })
            .cloned();
        section.entries.push(MenuEntry {
            label: a.name.clone(),
            ids: vec![a.id.clone()],
            key,
        });
    }
    sections
}

/// One row in the `?` keyboard shortcut help overlay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelpRow {
    pub name: String,
    pub keys: Vec<String>,
}

/// One section in the `?` keyboard shortcut help overlay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelpSection {
    pub title: String,
    pub rows: Vec<HelpRow>,
}

/// Builds the `?` shortcut help sections reflecting active `actions` (including `keymap.json` overrides).
pub fn help_sections(actions: &[ResolvedAction]) -> Vec<HelpSection> {
    let by_id: HashMap<&str, &ResolvedAction> =
        actions.iter().map(|a| (a.id.as_str(), a)).collect();

    let mut sections: Vec<HelpSection> = menu_sections(actions)
        .into_iter()
        .map(|sec| {
            let mut rows = Vec::new();
            for entry in sec.entries {
                let mut seen_keys = HashSet::new();
                let mut keys = Vec::new();
                for id in &entry.ids {
                    if let Some(action) = by_id.get(id.as_str()) {
                        for k in &action.keys {
                            if seen_keys.insert(k.clone()) {
                                keys.push(key_label(k));
                            }
                        }
                    }
                }
                if !keys.is_empty() {
                    rows.push(HelpRow {
                        name: entry.label,
                        keys,
                    });
                }
            }
            HelpSection {
                title: sec.label,
                rows,
            }
        })
        .collect();

    for sec in &mut sections {
        let account_indices: Vec<usize> = sec
            .rows
            .iter()
            .enumerate()
            .filter_map(|(i, r)| {
                r.name
                    .strip_prefix("Show Account ")
                    .filter(|rest| rest.len() == 1 && rest.chars().all(|c| c.is_ascii_digit()))
                    .map(|_| i)
            })
            .collect();
        if account_indices.len() > 1 {
            let first_idx = account_indices[0];
            let first_key = sec.rows[first_idx]
                .keys
                .first()
                .cloned()
                .unwrap_or_default();
            let last_key = sec.rows[*account_indices.last().unwrap()]
                .keys
                .first()
                .cloned()
                .unwrap_or_default();
            let mut idx = 0;
            sec.rows.retain(|_| {
                let keep = !account_indices.contains(&idx);
                idx += 1;
                keep
            });
            sec.rows.insert(
                first_idx,
                HelpRow {
                    name: "Show an Account's Tab".to_string(),
                    keys: vec![format!("{first_key}–{last_key}")],
                },
            );
        }
    }

    sections.retain(|s| !s.rows.is_empty());
    sections.push(HelpSection {
        title: "Composer".to_string(),
        rows: vec![
            HelpRow {
                name: "Send".to_string(),
                keys: vec!["⌘↩".to_string()],
            },
            HelpRow {
                name: "Send Later".to_string(),
                keys: vec!["⌘⇧↩".to_string()],
            },
            HelpRow {
                name: "Remind Me If No Reply".to_string(),
                keys: vec!["⌘⇧H".to_string()],
            },
            HelpRow {
                name: "Attach Files".to_string(),
                keys: vec!["⌘⇧A".to_string()],
            },
            HelpRow {
                name: "Close, Keeping the Draft".to_string(),
                keys: vec!["Esc".to_string()],
            },
            HelpRow {
                name: "Discard".to_string(),
                keys: vec!["⌘⇧⌫".to_string()],
            },
            HelpRow {
                name: "Expand a Snippet".to_string(),
                keys: vec![";name ⇥".to_string()],
            },
        ],
    });
    sections
}
