//! Structured search query parser (`from:`, `to:`, `cc:`, `subject:`, `label:`, `is:`,
//! `has:`, `after:`, `before:`, quoted phrases, and free-text terms) and FTS5 / server query builders.

use chrono::{NaiveDate, NaiveTime, TimeZone, Utc};

/// Field qualifier for FTS5 / IMAP header text terms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchField {
    From,
    To,
    Subject,
}

impl SearchField {
    fn fts_column(self) -> &'static str {
        match self {
            Self::From => "sender",
            Self::To => "recipients",
            Self::Subject => "subject",
        }
    }
}

/// A single text or field-qualified term extracted from a user search query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchTerm {
    pub field: Option<SearchField>,
    pub text: String,
    pub is_phrase: bool,
}

/// Structured representation of a Normie search query.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParsedSearchQuery {
    pub raw: String,
    pub terms: Vec<SearchTerm>,
    pub labels: Vec<String>,
    pub unread: Option<bool>,
    pub starred: Option<bool>,
    pub has_attachment: Option<bool>,
    pub after_ms: Option<i64>,
    pub before_ms: Option<i64>,
}

impl ParsedSearchQuery {
    /// Returns `true` when no searchable text terms or structured predicates are present.
    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
            && self.labels.is_empty()
            && self.unread.is_none()
            && self.starred.is_none()
            && self.has_attachment.is_none()
            && self.after_ms.is_none()
            && self.before_ms.is_none()
    }

    /// Formats the text terms into a safe SQLite FTS5 `MATCH` expression, or `None` if no text terms exist.
    pub fn to_fts_query(&self) -> Option<String> {
        let mut parts = Vec::with_capacity(self.terms.len());
        for term in &self.terms {
            let cleaned = term.text.replace('\0', "");
            let trimmed = cleaned.trim();
            if !has_alnum(trimmed) {
                continue;
            }
            let quoted = quote_fts(trimmed);
            let expr = if term.is_phrase {
                quoted
            } else {
                format!("{quoted}*")
            };
            if let Some(field) = term.field {
                parts.push(format!("{} : {expr}", field.fts_column()));
            } else {
                parts.push(expr);
            }
        }
        (!parts.is_empty()).then(|| parts.join(" AND "))
    }
}

/// Search query sent to a mail server (`X-GM-RAW` on Gmail; IMAP `UID SEARCH` elsewhere).
pub type ServerQuery = ParsedSearchQuery;

fn has_alnum(s: &str) -> bool {
    s.chars().any(char::is_alphanumeric)
}

fn quote_fts(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

fn clean_unknown_token(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_space = false;
    for ch in raw.chars() {
        if ch.is_alphanumeric() || matches!(ch, '@' | '.' | '_' | ':' | '-' | '"') {
            out.push(ch);
            prev_space = false;
        } else if !prev_space {
            out.push(' ');
            prev_space = true;
        }
    }
    out.trim().to_string()
}

fn parse_date_utc_ms(raw: &str) -> Option<i64> {
    let s = raw.trim();
    let date = NaiveDate::parse_from_str(s, "%Y-%m-%d")
        .or_else(|_| NaiveDate::parse_from_str(s, "%Y/%m/%d"))
        .ok()?;
    let dt = date.and_time(NaiveTime::MIN);
    Some(Utc.from_utc_datetime(&dt).timestamp_millis())
}

enum RawToken<'a> {
    Phrase(&'a str),
    Word(&'a str),
    Operator {
        op: &'a str,
        value: &'a str,
        is_phrase: bool,
        full: &'a str,
    },
}

fn read_quoted(s: &str, start_after_quote: usize) -> (&str, usize) {
    let bytes = s.as_bytes();
    let mut i = start_after_quote;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            return (&s[start_after_quote..i], i + 1);
        }
        i += 1;
    }
    (&s[start_after_quote..], s.len())
}

fn scan_tokens(input: &str) -> Vec<RawToken<'_>> {
    let mut tokens = Vec::new();
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        while i < len && input[i..].chars().next().is_some_and(char::is_whitespace) {
            i += input[i..].chars().next().unwrap().len_utf8();
        }
        if i >= len {
            break;
        }

        if bytes[i] == b'"' {
            let (phrase, next_i) = read_quoted(input, i + 1);
            tokens.push(RawToken::Phrase(phrase));
            i = next_i;
            continue;
        }

        let start = i;
        let mut colon_pos = None;
        let mut emitted = false;
        while i < len {
            let ch = input[i..].chars().next().unwrap();
            if ch.is_whitespace() {
                break;
            }
            if ch == ':' && colon_pos.is_none() {
                let prefix = &input[start..i];
                if !prefix.is_empty() && prefix.chars().all(|c| c.is_alphanumeric() || c == '_') {
                    colon_pos = Some(i);
                    i += 1;
                    if i < len && bytes[i] == b'"' {
                        let (val, next_i) = read_quoted(input, i + 1);
                        tokens.push(RawToken::Operator {
                            op: prefix,
                            value: val,
                            is_phrase: true,
                            full: &input[start..next_i],
                        });
                        i = next_i;
                        colon_pos = None;
                        emitted = true;
                        break;
                    }
                    continue;
                }
            }
            i += ch.len_utf8();
        }

        if let Some(cpos) = colon_pos {
            tokens.push(RawToken::Operator {
                op: &input[start..cpos],
                value: &input[cpos + 1..i],
                is_phrase: false,
                full: &input[start..i],
            });
        } else if !emitted && i > start {
            tokens.push(RawToken::Word(&input[start..i]));
        }
    }

    tokens
}

/// Parses `input` into a [`ParsedSearchQuery`].
pub fn parse_search_query(input: &str) -> ParsedSearchQuery {
    let mut query = ParsedSearchQuery {
        raw: input.trim().to_string(),
        ..ParsedSearchQuery::default()
    };

    for tok in scan_tokens(input) {
        match tok {
            RawToken::Phrase(p) => {
                let text = p.trim();
                if has_alnum(text) {
                    query.terms.push(SearchTerm {
                        field: None,
                        text: text.to_string(),
                        is_phrase: true,
                    });
                }
            }
            RawToken::Word(w) => {
                let text = w.trim();
                if has_alnum(text) {
                    query.terms.push(SearchTerm {
                        field: None,
                        text: text.to_string(),
                        is_phrase: false,
                    });
                }
            }
            RawToken::Operator {
                op,
                value,
                is_phrase,
                full,
            } => {
                let op_lower = op.to_ascii_lowercase();
                let val = value.trim();
                match op_lower.as_str() {
                    "from" => {
                        if has_alnum(val) {
                            query.terms.push(SearchTerm {
                                field: Some(SearchField::From),
                                text: val.to_string(),
                                is_phrase,
                            });
                        }
                    }
                    "to" | "cc" => {
                        if has_alnum(val) {
                            query.terms.push(SearchTerm {
                                field: Some(SearchField::To),
                                text: val.to_string(),
                                is_phrase,
                            });
                        }
                    }
                    "subject" => {
                        if has_alnum(val) {
                            query.terms.push(SearchTerm {
                                field: Some(SearchField::Subject),
                                text: val.to_string(),
                                is_phrase,
                            });
                        }
                    }
                    "label" => {
                        if !val.is_empty() {
                            query.labels.push(val.to_string());
                        }
                    }
                    "is" => match val.to_ascii_lowercase().as_str() {
                        "unread" => query.unread = Some(true),
                        "read" => query.unread = Some(false),
                        "starred" => query.starred = Some(true),
                        "unstarred" => query.starred = Some(false),
                        _ => {
                            let cleaned = clean_unknown_token(full);
                            if has_alnum(&cleaned) {
                                query.terms.push(SearchTerm {
                                    field: None,
                                    text: cleaned,
                                    is_phrase: false,
                                });
                            }
                        }
                    },
                    "has" => match val.to_ascii_lowercase().as_str() {
                        "attachment" | "attachments" => query.has_attachment = Some(true),
                        _ => {
                            let cleaned = clean_unknown_token(full);
                            if has_alnum(&cleaned) {
                                query.terms.push(SearchTerm {
                                    field: None,
                                    text: cleaned,
                                    is_phrase: false,
                                });
                            }
                        }
                    },
                    "after" => {
                        if let Some(ms) = parse_date_utc_ms(val) {
                            query.after_ms = Some(ms);
                        } else {
                            let cleaned = clean_unknown_token(full);
                            if has_alnum(&cleaned) {
                                query.terms.push(SearchTerm {
                                    field: None,
                                    text: cleaned,
                                    is_phrase: false,
                                });
                            }
                        }
                    }
                    "before" => {
                        if let Some(ms) = parse_date_utc_ms(val) {
                            query.before_ms = Some(ms);
                        } else {
                            let cleaned = clean_unknown_token(full);
                            if has_alnum(&cleaned) {
                                query.terms.push(SearchTerm {
                                    field: None,
                                    text: cleaned,
                                    is_phrase: false,
                                });
                            }
                        }
                    }
                    _ => {
                        let cleaned = clean_unknown_token(full);
                        if has_alnum(&cleaned) {
                            query.terms.push(SearchTerm {
                                field: None,
                                text: cleaned,
                                is_phrase: false,
                            });
                        }
                    }
                }
            }
        }
    }

    query
}

/// Builds a SQLite FTS5 `MATCH` expression from `input`, or `None` when there are no text terms.
pub fn fts_query(input: &str) -> Option<String> {
    parse_search_query(input).to_fts_query()
}

/// Builds a [`ServerQuery`] from `input`, or `None` when the query has no searchable criteria.
pub fn server_query(input: &str) -> Option<ServerQuery> {
    let parsed = parse_search_query(input);
    (!parsed.is_empty()).then_some(parsed)
}
