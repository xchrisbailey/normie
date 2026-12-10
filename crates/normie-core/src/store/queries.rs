//! Read-side queries: inbox, search, thread rows/messages, labels, and contacts.

use crate::domain::{
    Address, AttachmentInfo, LabelSet, RowTags, SNOOZED_LABEL, ThreadMessage, ThreadRow,
    thread_row_key,
};
use crate::mime::{parse_message_body, resolve_cid_images};
use crate::search::{ParsedSearchQuery, parse_search_query};
use crate::store::actor::{Store, StoreError};
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};
use std::collections::{HashMap, HashSet};

const ROW_COLS: &str = "t.account_id, t.thread_key, t.subject, t.from_label, t.last_date, t.snippet, \
    t.unread, t.starred, t.count, t.is_list, t.sender, t.labels_json, t.woke_at, \
    t.sender in (select address from vip) vip, \
    t.sender in (select address from contacts where sent_count > 0) known, \
    exists (select 1 from muted_threads m where m.account_id = t.account_id and m.thread_key = t.thread_key) muted";

impl Store {
    /// Returns the `Unified Inbox` `Thread`s across all `Account`s, newest first.
    ///
    /// Matches `Store.rows('inbox', limit)` in `src/core/store.ts`: merges `in_inbox = 1`,
    /// woken `Thread`s, `Snooze`d `Thread`s, and `Reminder` `Thread`s via indexed queries.
    pub fn unified_inbox(&self, limit: usize) -> Result<Vec<ThreadRow>, StoreError> {
        self.with_reader(move |conn| query_unified_inbox(conn, limit))
    }

    /// Searches synced `Thread`s (including archived/older mail) via SQLite FTS5 and structured operators.
    pub fn search(
        &self,
        query: &str,
        account_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ThreadRow>, StoreError> {
        let parsed = parse_search_query(query);
        if parsed.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let account_id = account_id.map(str::to_string);
        self.with_reader(move |conn| query_search(conn, &parsed, account_id.as_deref(), limit))
    }

    /// Returns whether `(account_id, thread_key)` is currently in `muted_threads`.
    pub fn is_thread_muted(&self, account_id: &str, thread_key: &str) -> Result<bool, StoreError> {
        let account_id = account_id.to_string();
        let thread_key = thread_key.to_string();
        self.with_reader(move |conn| {
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM muted_threads WHERE account_id = ?1 AND thread_key = ?2)",
                params![account_id, thread_key],
                |r| r.get::<_, i64>(0),
            )
            .map(|v| v != 0)
        })
    }

    /// Fetches a single `ThreadRow` by `(account_id, thread_key)` regardless of `in_inbox`.
    pub fn thread_row(
        &self,
        account_id: &str,
        thread_key: &str,
    ) -> Result<Option<ThreadRow>, StoreError> {
        let account_id = account_id.to_string();
        let thread_key = thread_key.to_string();
        self.with_reader(move |conn| {
            let sql = format!(
                "SELECT {ROW_COLS}, (SELECT wake_at FROM snoozes s WHERE s.account_id = t.account_id AND s.thread_key = t.thread_key) wake_at
                 FROM threads t WHERE t.account_id = ?1 AND t.thread_key = ?2"
            );
            conn.query_row(&sql, params![account_id, thread_key], |r| {
                map_row(r, true, false)
            })
            .optional()
            .map(|opt| opt.map(RawRowData::into_thread_row))
        })
    }

    /// Replaces the known `Identity` addresses for `account_id`.
    pub fn set_identities(&self, account_id: &str, addresses: &[String]) -> Result<(), StoreError> {
        let account_id = account_id.to_string();
        let addresses: Vec<String> = addresses.iter().map(|a| a.to_ascii_lowercase()).collect();
        self.with_writer(move |conn| {
            let tx = conn.transaction()?;
            tx.execute(
                "DELETE FROM identities WHERE account_id = ?1",
                params![account_id],
            )?;
            for addr in &addresses {
                tx.execute(
                    "INSERT OR IGNORE INTO identities(account_id, address) VALUES (?1, ?2)",
                    params![account_id, addr],
                )?;
                tx.execute("DELETE FROM contacts WHERE address = ?1", params![addr])?;
            }
            tx.commit()?;
            Ok(())
        })
    }

    /// Searches SQLite `contacts` matching the prefix of `address` or any word of `name`,
    /// ranking people the user has written to (`sent_count > 0`) first, then by frequency and recency.
    pub fn search_contacts(
        &self,
        query: &str,
        limit: usize,
        now_ms: i64,
    ) -> Result<Vec<Address>, StoreError> {
        let q: String = query
            .trim()
            .to_ascii_lowercase()
            .chars()
            .filter(|c| !matches!(c, '%' | '_' | '\\'))
            .collect();
        if q.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        self.with_reader(move |conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT address, name FROM contacts
                 WHERE address LIKE ?1 || '%'
                    OR lower(name) LIKE ?1 || '%'
                    OR lower(name) LIKE '% ' || ?1 || '%'
                 ORDER BY (sent_count > 0) DESC,
                   (sent_count * 4 + seen_count) * (1.0 / (1.0 + max(0.0, (?2 - last_at) / 2592000000.0))) DESC,
                   last_at DESC,
                   address ASC
                 LIMIT ?3",
            )?;
            let rows = stmt.query_map(params![q, now_ms as f64, limit as i64], |r| {
                let address: String = r.get(0)?;
                let name: Option<String> = r.get(1)?;
                Ok(Address {
                    name: name.filter(|n| !n.is_empty()),
                    address,
                })
            })?;
            rows.collect()
        })
    }

    /// Records sent recipients in `contacts` (incrementing `sent_count` and updating `last_at`),
    /// skipping invalid addresses and the user's own `Account`/`Identity` addresses.
    pub fn record_sent_contacts(
        &self,
        recipients: &[Address],
        now_ms: i64,
    ) -> Result<(), StoreError> {
        if recipients.is_empty() {
            return Ok(());
        }
        let recipients = recipients.to_vec();
        self.with_writer(move |conn| {
            let mine = my_addresses(conn)?;
            let tx = conn.transaction()?;
            note_sent_recipients(&tx, &mine, &recipients, now_ms)?;
            tx.commit()?;
            Ok(())
        })
    }

    /// Rebuilds `contacts` from every stored message in SQLite.
    pub fn rebuild_contacts(&self) -> Result<(), StoreError> {
        self.with_writer(move |conn| {
            let tx = conn.transaction()?;
            rebuild_contacts_tx(&tx)?;
            tx.commit()?;
            Ok(())
        })
    }

    /// Loads every message in a `Thread` (`account_id`, `thread_key`), oldest first,
    /// including `image_senders` allowlist status.
    pub fn thread_messages(
        &self,
        account_id: &str,
        thread_key: &str,
    ) -> Result<Vec<ThreadMessage>, StoreError> {
        let account_id = account_id.to_string();
        let thread_key = thread_key.to_string();
        self.with_reader(move |conn| query_thread_messages(conn, &account_id, &thread_key))
    }

    /// Adds `address` (case-insensitive) to the VIP list, or takes it off.
    pub fn set_vip(&self, address: &str, on: bool) -> Result<(), StoreError> {
        let normalized = address.trim().to_ascii_lowercase();
        if normalized.is_empty() {
            return Ok(());
        }
        self.with_writer(move |conn| {
            let sql = if on {
                "INSERT INTO vip(address) VALUES (?1) ON CONFLICT DO NOTHING"
            } else {
                "DELETE FROM vip WHERE address = ?1"
            };
            conn.execute(sql, params![normalized])?;
            Ok(())
        })
    }

    /// Permanently allows remote images for `address` (case-insensitive) in `image_senders`.
    pub fn allow_images_from(&self, address: &str) -> Result<(), StoreError> {
        let normalized = address.trim().to_ascii_lowercase();
        if normalized.is_empty() {
            return Ok(());
        }
        self.with_writer(move |conn| {
            conn.execute(
                "INSERT INTO image_senders(address) VALUES (?1) ON CONFLICT DO NOTHING",
                params![normalized],
            )?;
            Ok(())
        })
    }

    /// Returns whether `address` (case-insensitive) is in `image_senders`.
    pub fn is_image_sender_allowed(&self, address: &str) -> Result<bool, StoreError> {
        let normalized = address.trim().to_ascii_lowercase();
        if normalized.is_empty() {
            return Ok(false);
        }
        self.with_reader(move |conn| {
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM image_senders WHERE address = ?1)",
                params![normalized],
                |r| r.get::<_, i64>(0),
            )
            .map(|v| v != 0)
        })
    }

    /// Lists available `Label`s for `account_id` (multi-label tags on Gmail; folder destinations elsewhere).
    pub fn labels(&self, account_id: &str) -> Result<LabelSet, StoreError> {
        let account_id = account_id.to_string();
        self.with_reader(move |conn| query_labels(conn, &account_id))
    }
}

struct RawRowData {
    account_id: String,
    thread_key: String,
    subject: String,
    from_label: String,
    last_date: i64,
    snippet: String,
    unread: bool,
    starred: bool,
    count: i64,
    is_list: bool,
    sender: Option<String>,
    labels_json: String,
    woke_at: Option<i64>,
    vip: bool,
    known: bool,
    muted: bool,
    wake_at: Option<i64>,
    reminded: bool,
}

impl RawRowData {
    fn sort_key(&self) -> i64 {
        self.last_date.max(self.woke_at.unwrap_or(0))
    }

    fn into_thread_row(self) -> ThreadRow {
        let date = self.sort_key();
        let labels: Vec<String> = if self.labels_json == "[]" {
            Vec::new()
        } else {
            serde_json::from_str(&self.labels_json).unwrap_or_default()
        };
        let key = thread_row_key(&self.account_id, &self.thread_key);
        ThreadRow {
            key,
            account_id: self.account_id,
            thread_key: self.thread_key,
            subject: self.subject,
            from: self.from_label,
            date,
            snippet: self.snippet,
            unread: self.unread,
            starred: self.starred,
            count: self.count,
            tags: RowTags {
                newsletter: self.is_list,
                vip: self.vip,
                known: self.known,
                sender: self.sender,
                labels,
                snoozed_until: self.wake_at,
                reminder: self.reminded,
                muted: self.muted,
            },
        }
    }
}

fn map_row(
    row: &rusqlite::Row<'_>,
    has_wake: bool,
    has_reminded: bool,
) -> rusqlite::Result<RawRowData> {
    let wake_at = if has_wake {
        row.get::<_, Option<i64>>(16)?
    } else {
        None
    };
    let reminded = if has_reminded {
        row.get::<_, i64>(16)? != 0
    } else {
        false
    };
    Ok(RawRowData {
        account_id: row.get(0)?,
        thread_key: row.get(1)?,
        subject: row.get(2)?,
        from_label: row.get(3)?,
        last_date: row.get(4)?,
        snippet: row.get(5)?,
        unread: row.get::<_, i64>(6)? != 0,
        starred: row.get::<_, i64>(7)? != 0,
        count: row.get(8)?,
        is_list: row.get::<_, i64>(9)? != 0,
        sender: row.get(10)?,
        labels_json: row.get(11)?,
        woke_at: row.get(12)?,
        vip: row.get::<_, Option<i64>>(13)?.unwrap_or(0) != 0,
        known: row.get::<_, Option<i64>>(14)?.unwrap_or(0) != 0,
        muted: row.get::<_, Option<i64>>(15)?.unwrap_or(0) != 0,
        wake_at,
        reminded,
    })
}

fn query_unified_inbox(conn: &Connection, limit: usize) -> rusqlite::Result<Vec<ThreadRow>> {
    let limit_i64 = limit as i64;
    let mut all = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();

    let mut push_unique = |row: RawRowData| {
        let key = (row.account_id.clone(), row.thread_key.clone());
        if seen.insert(key) {
            all.push(row);
        }
    };

    // Order matches `src/core/store.ts` `rows('inbox')`: snoozed, reminded, woken, inbox.
    {
        let sql = format!(
            "SELECT {ROW_COLS}, s.wake_at FROM snoozes s \
             JOIN threads t ON t.account_id = s.account_id AND t.thread_key = s.thread_key"
        );
        let mut stmt = conn.prepare_cached(&sql)?;
        let rows = stmt.query_map([], |r| map_row(r, true, false))?;
        for r in rows {
            push_unique(r?);
        }
    }
    {
        let sql =
            format!("SELECT {ROW_COLS}, 1 reminded FROM threads t WHERE t.reminded_at IS NOT NULL");
        let mut stmt = conn.prepare_cached(&sql)?;
        let rows = stmt.query_map([], |r| map_row(r, false, true))?;
        for r in rows {
            push_unique(r?);
        }
    }
    {
        let sql = format!(
            "SELECT {ROW_COLS} FROM threads t \
             WHERE t.woke_at IS NOT NULL AND t.woke_at > t.last_date AND t.in_inbox = 1"
        );
        let mut stmt = conn.prepare_cached(&sql)?;
        let rows = stmt.query_map([], |r| map_row(r, false, false))?;
        for r in rows {
            push_unique(r?);
        }
    }
    {
        let sql = format!(
            "SELECT {ROW_COLS} FROM threads t WHERE t.in_inbox = 1 ORDER BY t.last_date DESC LIMIT ?1"
        );
        let mut stmt = conn.prepare_cached(&sql)?;
        let rows = stmt.query_map(params![limit_i64], |r| map_row(r, false, false))?;
        for r in rows {
            push_unique(r?);
        }
    }

    all.sort_by_key(|r| std::cmp::Reverse(r.sort_key()));
    all.truncate(limit);
    Ok(all.into_iter().map(RawRowData::into_thread_row).collect())
}

fn push_thread_predicates(
    where_clauses: &mut Vec<String>,
    params: &mut Vec<SqlValue>,
    parsed: &ParsedSearchQuery,
    account_id: Option<&str>,
    include_dates: bool,
) {
    if let Some(acct) = account_id {
        params.push(SqlValue::Text(acct.to_string()));
        where_clauses.push(format!("t.account_id = ?{}", params.len()));
    }
    if let Some(unread) = parsed.unread {
        params.push(SqlValue::Integer(i64::from(unread)));
        where_clauses.push(format!("t.unread = ?{}", params.len()));
    }
    if let Some(starred) = parsed.starred {
        params.push(SqlValue::Integer(i64::from(starred)));
        where_clauses.push(format!("t.starred = ?{}", params.len()));
    }
    if let Some(has_att) = parsed.has_attachment {
        let exists_expr = "EXISTS (SELECT 1 FROM messages m2 JOIN bodies b ON b.message_id = m2.id \
             WHERE m2.account_id = t.account_id AND m2.thread_key = t.thread_key \
             AND b.attachments_json IS NOT NULL AND json_array_length(b.attachments_json) > 0)";
        if has_att {
            where_clauses.push(exists_expr.to_string());
        } else {
            where_clauses.push(format!("NOT {exists_expr}"));
        }
    }
    for label in &parsed.labels {
        params.push(SqlValue::Text(label.clone()));
        let p_thread = params.len();
        params.push(SqlValue::Text(label.clone()));
        let p_box = params.len();
        params.push(SqlValue::Text(label.clone()));
        let p_msg_lbl = params.len();
        where_clauses.push(format!(
            "(EXISTS (SELECT 1 FROM json_each(t.labels_json) j WHERE lower(j.value) = lower(?{p_thread})) \
             OR EXISTS (SELECT 1 FROM messages m2 WHERE m2.account_id = t.account_id AND m2.thread_key = t.thread_key \
             AND (lower(m2.mailbox) = lower(?{p_box}) OR EXISTS (SELECT 1 FROM json_each(m2.labels_json) j2 WHERE lower(j2.value) = lower(?{p_msg_lbl})))))"
        ));
    }
    if include_dates {
        if let Some(after_ms) = parsed.after_ms {
            params.push(SqlValue::Integer(after_ms));
            let p1 = params.len();
            params.push(SqlValue::Integer(after_ms));
            let p2 = params.len();
            where_clauses.push(format!(
                "(EXISTS (SELECT 1 FROM messages m2 WHERE m2.account_id = t.account_id AND m2.thread_key = t.thread_key AND m2.date >= ?{p1}) \
                 OR (NOT EXISTS (SELECT 1 FROM messages m2 WHERE m2.account_id = t.account_id AND m2.thread_key = t.thread_key) AND t.last_date >= ?{p2}))"
            ));
        }
        if let Some(before_ms) = parsed.before_ms {
            params.push(SqlValue::Integer(before_ms));
            let p1 = params.len();
            params.push(SqlValue::Integer(before_ms));
            let p2 = params.len();
            where_clauses.push(format!(
                "(EXISTS (SELECT 1 FROM messages m2 WHERE m2.account_id = t.account_id AND m2.thread_key = t.thread_key AND m2.date < ?{p1}) \
                 OR (NOT EXISTS (SELECT 1 FROM messages m2 WHERE m2.account_id = t.account_id AND m2.thread_key = t.thread_key) AND t.last_date < ?{p2}))"
            ));
        }
    }
}

fn query_search(
    conn: &Connection,
    parsed: &ParsedSearchQuery,
    account_id: Option<&str>,
    limit: usize,
) -> rusqlite::Result<Vec<ThreadRow>> {
    let mut params: Vec<SqlValue> = Vec::new();
    let mut where_clauses: Vec<String> = Vec::new();

    let sql = if let Some(fts_match) = parsed.to_fts_query() {
        params.push(SqlValue::Text(fts_match));
        let mut msg_clauses = vec![format!("search MATCH ?{}", params.len())];
        if let Some(acct) = account_id {
            params.push(SqlValue::Text(acct.to_string()));
            msg_clauses.push(format!("m.account_id = ?{}", params.len()));
        }
        if let Some(after_ms) = parsed.after_ms {
            params.push(SqlValue::Integer(after_ms));
            msg_clauses.push(format!("m.date >= ?{}", params.len()));
        }
        if let Some(before_ms) = parsed.before_ms {
            params.push(SqlValue::Integer(before_ms));
            msg_clauses.push(format!("m.date < ?{}", params.len()));
        }
        push_thread_predicates(&mut where_clauses, &mut params, parsed, account_id, false);
        params.push(SqlValue::Integer(limit as i64));
        let limit_param = params.len();
        let outer_where = if where_clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", where_clauses.join(" AND "))
        };
        format!(
            "SELECT {ROW_COLS}, (SELECT wake_at FROM snoozes s WHERE s.account_id = t.account_id AND s.thread_key = t.thread_key) AS wake_at \
             FROM threads t \
             JOIN ( \
               SELECT m.account_id, m.thread_key, max(m.date) AS d \
               FROM search s \
               JOIN messages m ON m.id = s.rowid \
               WHERE {} \
               GROUP BY m.account_id, m.thread_key \
             ) hit ON hit.account_id = t.account_id AND hit.thread_key = t.thread_key \
             {outer_where} \
             ORDER BY hit.d DESC \
             LIMIT ?{limit_param}",
            msg_clauses.join(" AND ")
        )
    } else {
        push_thread_predicates(&mut where_clauses, &mut params, parsed, account_id, true);
        params.push(SqlValue::Integer(limit as i64));
        let limit_param = params.len();
        let outer_where = if where_clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", where_clauses.join(" AND "))
        };
        format!(
            "SELECT {ROW_COLS}, (SELECT wake_at FROM snoozes s WHERE s.account_id = t.account_id AND s.thread_key = t.thread_key) AS wake_at \
             FROM threads t \
             {outer_where} \
             ORDER BY t.last_date DESC \
             LIMIT ?{limit_param}"
        )
    };

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(params), |r| map_row(r, true, false))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?.into_thread_row());
    }
    Ok(out)
}

pub(super) fn my_addresses(conn: &Connection) -> rusqlite::Result<HashSet<String>> {
    let mut stmt = conn.prepare_cached(
        "SELECT lower(email) FROM accounts UNION SELECT lower(address) FROM identities",
    )?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    rows.collect()
}

fn note_sent_recipients(
    conn: &Connection,
    mine: &HashSet<String>,
    recipients: &[Address],
    date: i64,
) -> rusqlite::Result<()> {
    let mut up = conn.prepare_cached(
        "INSERT INTO contacts(address, name, sent_count, seen_count, last_at)
         VALUES (?1, ?2, 1, 0, ?3)
         ON CONFLICT(address) DO UPDATE SET
           name = COALESCE(excluded.name, name),
           sent_count = sent_count + 1,
           last_at = max(last_at, excluded.last_at)",
    )?;
    for addr in recipients {
        let lower = addr.address.trim().to_ascii_lowercase();
        if !lower.contains('@') || mine.contains(&lower) {
            continue;
        }
        let name = addr
            .name
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty());
        up.execute(params![lower, name, date])?;
    }
    Ok(())
}

/// Rebuilds `contacts` from every stored message inside an open transaction.
pub(crate) fn rebuild_contacts_tx(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "DELETE FROM contacts;
         INSERT INTO contacts(address, name, sent_count, seen_count, last_at)
         SELECT address, max(name), sum(sent), sum(1 - sent), max(date) FROM (
           SELECT lower(json_extract(m.from_json, '$.address')) AS address,
                  nullif(json_extract(m.from_json, '$.name'), '') AS name,
                  0 AS sent,
                  m.date AS date
             FROM messages m WHERE m.from_json IS NOT NULL
           UNION ALL
           SELECT lower(json_extract(t.value, '$.address')) AS address,
                  nullif(json_extract(t.value, '$.name'), '') AS name,
                  (lower(json_extract(m.from_json, '$.address')) IN (
                     SELECT lower(email) FROM accounts UNION SELECT lower(address) FROM identities
                   )) AS sent,
                  m.date AS date
             FROM messages m, json_each(m.to_json) t
         )
         WHERE address IS NOT NULL
           AND address LIKE '%@%'
           AND address NOT IN (
             SELECT lower(email) FROM accounts UNION SELECT lower(address) FROM identities
           )
         GROUP BY address;",
    )
}

pub(super) fn note_contacts(
    conn: &Connection,
    mine: &HashSet<String>,
    from: Option<&Address>,
    to: &[Address],
    date: i64,
) -> rusqlite::Result<()> {
    let sent = from.is_some_and(|a| mine.contains(&a.address.to_ascii_lowercase()));
    let mut up = conn.prepare_cached(
        "INSERT INTO contacts(address, name, sent_count, seen_count, last_at)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(address) DO UPDATE SET
           name = COALESCE(excluded.name, name),
           sent_count = sent_count + excluded.sent_count,
           seen_count = seen_count + excluded.seen_count,
           last_at = max(last_at, excluded.last_at)",
    )?;
    let mut note = |addr: &Address, is_sent: bool| -> rusqlite::Result<()> {
        let lower = addr.address.to_ascii_lowercase();
        if !lower.contains('@') || mine.contains(&lower) {
            return Ok(());
        }
        let name = addr.name.as_deref().filter(|n| !n.is_empty());
        up.execute(params![
            lower,
            name,
            i64::from(is_sent),
            i64::from(!is_sent),
            date
        ])?;
        Ok(())
    };
    if let Some(f) = from {
        note(f, false)?;
    }
    for recipient in to {
        note(recipient, sent)?;
    }
    Ok(())
}

fn query_thread_messages(
    conn: &Connection,
    account_id: &str,
    thread_key: &str,
) -> rusqlite::Result<Vec<ThreadMessage>> {
    let mut stmt = conn.prepare_cached(
        "SELECT m.id, m.from_json, m.to_json, m.date, m.subject, b.text, b.html, b.attachments_json,
                EXISTS (
                    SELECT 1 FROM image_senders s
                    WHERE s.address = lower(json_extract(m.from_json, '$.address'))
                ) AS images_allowed,
                CASE
                    WHEN b.raw IS NOT NULL AND length(b.raw) > 0
                         AND (b.html IS NULL OR b.attachments_json IS NULL OR instr(lower(b.html), 'cid:') > 0)
                    THEN b.raw
                    ELSE NULL
                END AS raw_needed
         FROM messages m
         LEFT JOIN bodies b ON b.message_id = m.id
         WHERE m.account_id = ?1 AND m.thread_key = ?2
         ORDER BY m.date ASC, m.id ASC",
    )?;
    let rows = stmt.query_map(params![account_id, thread_key], |r| {
        let id: i64 = r.get(0)?;
        let from_json: Option<String> = r.get(1)?;
        let to_json: String = r.get(2)?;
        let date: i64 = r.get(3)?;
        let subject: String = r.get(4)?;
        let mut text: Option<String> = r.get(5)?;
        let html_raw: Option<String> = r.get(6)?;
        let attachments_json: Option<String> = r.get(7)?;
        let images_allowed: i64 = r.get(8)?;
        let raw_needed: Option<Vec<u8>> = r.get(9)?;

        let from: Option<Address> = from_json
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok());
        let to: Vec<Address> = serde_json::from_str(&to_json).unwrap_or_default();

        let mut html = html_raw
            .as_deref()
            .filter(|h| !h.is_empty())
            .map(str::to_string);
        let mut attachments: Vec<AttachmentInfo> = attachments_json
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();

        if let Some(raw) = raw_needed.as_deref().filter(|b| !b.is_empty()) {
            if html_raw.is_none() || attachments_json.is_none() {
                let parsed = parse_message_body(raw);
                if html_raw.is_none() {
                    html = parsed.html;
                } else if let Some(existing) = html {
                    html = Some(resolve_cid_images(&existing, raw));
                }
                if text.as_deref().is_none_or(|t| t.is_empty()) && parsed.text.is_some() {
                    text = parsed.text;
                }
                if attachments_json.is_none() {
                    attachments = parsed.attachments;
                }
            } else if let Some(existing) = html {
                html = Some(resolve_cid_images(&existing, raw));
            }
        }

        Ok(ThreadMessage {
            id,
            from,
            to,
            date,
            subject,
            text,
            html,
            images_allowed: images_allowed != 0,
            attachments,
        })
    })?;

    rows.collect()
}

pub(super) fn is_user_label_folder(path: &str, role: Option<&str>) -> bool {
    role.is_none()
        && !path.eq_ignore_ascii_case("INBOX")
        && path != SNOOZED_LABEL
        && !path.starts_with("[Gmail]/")
        && !path.starts_with("[Google Mail]/")
}

fn query_labels(conn: &Connection, account_id: &str) -> rusqlite::Result<LabelSet> {
    let mut stmt = conn.prepare_cached(
        "SELECT path, role FROM mailboxes WHERE account_id = ?1 ORDER BY path COLLATE NOCASE",
    )?;
    let rows = stmt.query_map(params![account_id], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
    })?;
    let boxes: Vec<(String, Option<String>)> = rows.collect::<rusqlite::Result<_>>()?;
    if boxes.is_empty() {
        return Ok(LabelSet {
            moves: false,
            names: Vec::new(),
        });
    }
    let moves = !boxes.iter().any(|(_, role)| role.as_deref() == Some("all"));
    let names = boxes
        .into_iter()
        .filter(|(path, role)| is_user_label_folder(path, role.as_deref()))
        .map(|(path, _)| path)
        .collect();
    Ok(LabelSet { moves, names })
}

pub(super) fn folder_thread_label(
    conn: &Connection,
    account_id: &str,
    thread_key: &str,
) -> rusqlite::Result<Option<String>> {
    let mut role_stmt =
        conn.prepare_cached("SELECT path, role FROM mailboxes WHERE account_id = ?1")?;
    let roles: HashMap<String, Option<String>> = role_stmt
        .query_map(params![account_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
        })?
        .collect::<rusqlite::Result<_>>()?;

    let mut msg_stmt = conn.prepare_cached(
        "SELECT labels_json, mailbox FROM messages
         WHERE account_id = ?1 AND thread_key = ?2
         ORDER BY date DESC, id DESC",
    )?;
    let rows = msg_stmt.query_map(params![account_id, thread_key], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })?;
    for row in rows {
        let (labels_json, mailbox) = row?;
        let candidates: Vec<String> = serde_json::from_str(&labels_json).unwrap_or_default();
        let folder = candidates.into_iter().next().unwrap_or(mailbox);
        let role = roles.get(&folder).and_then(|r| r.as_deref());
        if is_user_label_folder(&folder, role) {
            return Ok(Some(folder));
        }
    }
    Ok(None)
}
