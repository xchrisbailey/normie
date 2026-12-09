//! Reusable text snippets (`snippets.json`), atomic persistence, and `;trigger` expansion.

use crate::config::{ConfigError, write_file_atomic};
use crate::keymap::fuzzy_score;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::path::Path;

/// A reusable text snippet loaded from `snippets.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snippet {
    pub trigger: String,
    pub name: String,
    pub text: String,
}

/// Result of parsing `snippets.json`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParsedSnippets {
    pub snippets: Vec<Snippet>,
    pub problems: Vec<String>,
}

/// Result of applying a snippet expansion or insertion to text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnippetEdit {
    pub text: String,
    /// Byte offset where the caret should be placed after applying the edit.
    pub cursor: usize,
}

/// Matched `;trigger` span in a body buffer prior to replacement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SnippetMatch<'a> {
    pub start: usize,
    pub end: usize,
    pub snippet: &'a Snippet,
}

/// Returns `true` when `trigger` matches `^[a-z0-9][a-z0-9_-]*$` (ASCII case-insensitive).
pub fn is_valid_trigger(trigger: &str) -> bool {
    let mut chars = trigger.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphanumeric()
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Parses a `serde_json::Value` representing `snippets.json` into [`ParsedSnippets`].
pub fn parse_snippets_value(value: Option<&Value>) -> ParsedSnippets {
    let Some(val) = value else {
        return ParsedSnippets::default();
    };
    if val.is_null() {
        return ParsedSnippets::default();
    }
    let Some(obj) = val.as_object() else {
        return ParsedSnippets {
            snippets: Vec::new(),
            problems: vec!["snippets.json must be a JSON object of triggers to text.".to_string()],
        };
    };

    let mut snippets = Vec::new();
    let mut problems = Vec::new();

    for (trigger, entry) in obj {
        if !is_valid_trigger(trigger) {
            problems.push(format!(
                "\"{trigger}\": a trigger is letters, digits, - and _ only."
            ));
            continue;
        }
        match entry {
            Value::String(text) => snippets.push(Snippet {
                trigger: trigger.clone(),
                name: trigger.clone(),
                text: text.clone(),
            }),
            Value::Object(map) => {
                if let Some(Value::String(text)) = map.get("text") {
                    let name = map
                        .get("name")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(trigger)
                        .to_string();
                    snippets.push(Snippet {
                        trigger: trigger.clone(),
                        name,
                        text: text.clone(),
                    });
                } else {
                    problems.push(format!(
                        "\"{trigger}\": give the text as a string, or as {{ \"name\": …, \"text\": … }}."
                    ));
                }
            }
            _ => {
                problems.push(format!(
                    "\"{trigger}\": give the text as a string, or as {{ \"name\": …, \"text\": … }}."
                ));
            }
        }
    }

    ParsedSnippets { snippets, problems }
}

/// Parses raw JSON text from `snippets.json` into [`ParsedSnippets`].
pub fn parse_snippets_str(raw: &str) -> ParsedSnippets {
    if raw.trim().is_empty() {
        return ParsedSnippets::default();
    }
    match serde_json::from_str::<Value>(raw) {
        Ok(val) => parse_snippets_value(Some(&val)),
        Err(err) => ParsedSnippets {
            snippets: Vec::new(),
            problems: vec![format!("Failed to parse snippets.json: {err}")],
        },
    }
}

/// Loads `snippets.json` from `path`, returning empty [`ParsedSnippets`] if missing.
pub fn load_snippets_file(path: &Path) -> ParsedSnippets {
    match std::fs::read_to_string(path) {
        Ok(raw) => parse_snippets_str(&raw),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => ParsedSnippets::default(),
        Err(err) => ParsedSnippets {
            snippets: Vec::new(),
            problems: vec![format!("Failed to read snippets.json: {err}")],
        },
    }
}

/// Serializes `snippets` to `snippets.json` format and writes atomically (`write` + `sync_all` + `rename`).
pub fn save_snippets_atomic(path: &Path, snippets: &[Snippet]) -> Result<(), ConfigError> {
    let mut root = Map::new();
    for s in snippets {
        let val = if s.name.trim().is_empty() || s.name == s.trigger {
            Value::String(s.text.clone())
        } else {
            let mut obj = Map::new();
            obj.insert("name".to_string(), Value::String(s.name.clone()));
            obj.insert("text".to_string(), Value::String(s.text.clone()));
            Value::Object(obj)
        };
        root.insert(s.trigger.clone(), val);
    }

    let serialized = serde_json::to_string_pretty(&Value::Object(root))?;
    write_file_atomic(path, serialized.as_bytes())?;
    Ok(())
}

/// Looks up a [`Snippet`] by exact `trigger` (case-insensitive), falling back to `name`.
pub fn find_snippet<'a>(snippets: &'a [Snippet], query: &str) -> Option<&'a Snippet> {
    let q = query.trim();
    if q.is_empty() {
        return None;
    }
    snippets
        .iter()
        .find(|s| s.trigger.eq_ignore_ascii_case(q))
        .or_else(|| snippets.iter().find(|s| s.name.eq_ignore_ascii_case(q)))
}

/// Filters and ranks `snippets` against `query` (matching name, trigger, or body text).
pub fn filter_snippets<'a>(snippets: &'a [Snippet], query: &str) -> Vec<&'a Snippet> {
    let q = query.trim();
    if q.is_empty() {
        return snippets.iter().collect();
    }
    let mut scored: Vec<(usize, f64, &'a Snippet)> = snippets
        .iter()
        .enumerate()
        .filter_map(|(idx, s)| {
            let name_score = fuzzy_score(q, &s.name);
            let trigger_score = fuzzy_score(q, &s.trigger).map(|v| v + 1.0);
            let text_score = fuzzy_score(q, &s.text).map(|v| v - 3.0);
            let best = [name_score, trigger_score, text_score]
                .into_iter()
                .flatten()
                .fold(f64::NEG_INFINITY, f64::max);
            best.is_finite().then_some((idx, best, s))
        })
        .collect();
    scored.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.0.cmp(&b.0))
    });
    scored.into_iter().map(|(_, _, s)| s).collect()
}

/// Finds a `;trigger` match immediately preceding `cursor_byte` (at start of text or after
/// whitespace or `'('`).
pub fn match_expand_at<'a>(
    text: &str,
    cursor_byte: usize,
    snippets: &'a [Snippet],
) -> Option<SnippetMatch<'a>> {
    let cursor = text.floor_char_boundary(cursor_byte.min(text.len()));
    let before = &text[..cursor];
    let semi_idx = before.rfind(';')?;
    if semi_idx > 0 {
        let prev = before[..semi_idx].chars().next_back()?;
        if !prev.is_whitespace() && prev != '(' {
            return None;
        }
    }
    let trigger = &before[semi_idx + 1..];
    if !is_valid_trigger(trigger) {
        return None;
    }
    let snippet = snippets
        .iter()
        .find(|s| s.trigger.eq_ignore_ascii_case(trigger))?;
    Some(SnippetMatch {
        start: semi_idx,
        end: cursor,
        snippet,
    })
}

/// Expands `;trigger` just before `cursor_byte` into a [`SnippetEdit`], or returns `None`.
pub fn expand_at(text: &str, cursor_byte: usize, snippets: &[Snippet]) -> Option<SnippetEdit> {
    let m = match_expand_at(text, cursor_byte, snippets)?;
    Some(insert_at(text, m.start, m.end, &m.snippet.text))
}

/// Replaces `text[start_byte..end_byte]` with `insert` and returns the updated text + caret offset.
pub fn insert_at(text: &str, start_byte: usize, end_byte: usize, insert: &str) -> SnippetEdit {
    let a = text.floor_char_boundary(start_byte.min(text.len()));
    let b = text.floor_char_boundary(end_byte.min(text.len()));
    let (start, end) = if a <= b { (a, b) } else { (b, a) };
    let mut out = String::with_capacity(text.len() - (end - start) + insert.len());
    out.push_str(&text[..start]);
    out.push_str(insert);
    out.push_str(&text[end..]);
    SnippetEdit {
        text: out,
        cursor: start + insert.len(),
    }
}
