//! Mailbox sync: headers, flags, bodies, threading, and thread refresh.

use crate::domain::{
    Address, FLAGGED_FLAG, INBOX_LABEL, Mailbox, MailboxRole, RemoteHeader, SEEN_FLAG,
    SNOOZED_LABEL, SyncState, ThreadAction, thread_row_key,
};
use crate::mime::extract_attachments;
use crate::store::actor::{
    ApplyChangesBatch, ApplyChangesResult, BodyInput, DELETE_HOLD_MS, PutBodiesResult, Store,
    StoreError,
};
use crate::store::queries::{folder_thread_label, my_addresses, note_contacts};
use crate::store::schedule::cancel_answered_reminders_tx;
use crate::store::triage::{edit_messages_tx, list_pending_rows, record_action_tx};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{BTreeSet, HashMap, HashSet};

const NEWS_SLACK_MS: i64 = 10 * 60_000;

const DRAFT_FLAG: &str = "\\Draft";

impl Store {
    /// Upserts `mailboxes` for `account_id`, pruning any un-synced stale entries.
    pub fn set_mailboxes(&self, account_id: &str, mailboxes: &[Mailbox]) -> Result<(), StoreError> {
        let account_id = account_id.to_string();
        let mailboxes = mailboxes.to_vec();
        self.with_writer(move |conn| {
            let tx = conn.transaction()?;
            let keep: HashSet<String> = mailboxes.iter().map(|m| m.path.clone()).collect();
            for mb in &mailboxes {
                let role_str = mb.role.map(mailbox_role_to_str);
                tx.execute(
                    "INSERT INTO mailboxes(account_id, path, role) VALUES (?1, ?2, ?3)
                     ON CONFLICT(account_id, path) DO UPDATE SET role = excluded.role",
                    params![account_id, mb.path, role_str],
                )?;
            }
            let existing: Vec<String> = {
                let mut stmt = tx.prepare(
                    "SELECT path FROM mailboxes WHERE account_id = ?1 AND uid_validity IS NULL",
                )?;
                let rows = stmt.query_map(params![account_id], |r| r.get(0))?;
                rows.collect::<rusqlite::Result<Vec<String>>>()?
            };
            for path in existing {
                if !keep.contains(&path) {
                    tx.execute(
                        "DELETE FROM mailboxes WHERE account_id = ?1 AND path = ?2",
                        params![account_id, path],
                    )?;
                }
            }
            tx.commit()?;
            Ok(())
        })
    }

    /// Lists stored [`Mailbox`] records for `account_id`.
    pub fn mailboxes(&self, account_id: &str) -> Result<Vec<Mailbox>, StoreError> {
        let account_id = account_id.to_string();
        self.with_reader(move |conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT path, role FROM mailboxes WHERE account_id = ?1 ORDER BY path COLLATE NOCASE",
            )?;
            let rows = stmt.query_map(params![account_id], |r| {
                let path: String = r.get(0)?;
                let role_str: Option<String> = r.get(1)?;
                Ok(Mailbox {
                    path,
                    role: role_str.as_deref().and_then(mailbox_role_from_str),
                })
            })?;
            rows.collect()
        })
    }

    /// Returns the stored [`SyncState`] for `(account_id, path)`, if synced at least once.
    pub fn mailbox_state(
        &self,
        account_id: &str,
        path: &str,
    ) -> Result<Option<SyncState>, StoreError> {
        let account_id = account_id.to_string();
        let path = path.to_string();
        self.with_reader(move |conn| {
            let row = conn
                .query_row(
                    "SELECT uid_validity, uid_next, highest_modseq FROM mailboxes WHERE account_id = ?1 AND path = ?2",
                    params![account_id, path],
                    |r| {
                        let uid_validity: Option<String> = r.get(0)?;
                        let uid_next: Option<i64> = r.get(1)?;
                        let highest_modseq: Option<String> = r.get(2)?;
                        Ok((uid_validity, uid_next, highest_modseq))
                    },
                )
                .optional()?;
            let Some((Some(uid_validity), uid_next, highest_modseq)) = row else {
                return Ok(None);
            };
            Ok(Some(SyncState {
                uid_validity,
                uid_next: uid_next.unwrap_or(0).max(0) as u32,
                highest_modseq,
            }))
        })
    }

    /// Returns all known UIDs in `(account_id, mailbox)` dated on or after `since_ms`.
    pub fn known_uids(
        &self,
        account_id: &str,
        mailbox: &str,
        since_ms: i64,
    ) -> Result<Vec<u32>, StoreError> {
        let account_id = account_id.to_string();
        let mailbox = mailbox.to_string();
        self.with_reader(move |conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT uid FROM messages WHERE account_id = ?1 AND mailbox = ?2 AND date >= ?3 ORDER BY uid",
            )?;
            let rows = stmt.query_map(params![account_id, mailbox, since_ms], |r| {
                r.get::<_, i64>(0).map(|v| v as u32)
            })?;
            rows.collect()
        })
    }

    /// Returns UIDs in `(account_id, mailbox)` within the sync window that still lack a body, newest first.
    pub fn uids_needing_bodies(
        &self,
        account_id: &str,
        mailbox: &str,
        window_start_ms: i64,
        limit: usize,
    ) -> Result<Vec<u32>, StoreError> {
        let account_id = account_id.to_string();
        let mailbox = mailbox.to_string();
        let limit = limit as i64;
        self.with_reader(move |conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT uid FROM messages
                 WHERE account_id = ?1 AND mailbox = ?2 AND has_body = 0 AND date >= ?3
                 ORDER BY date DESC LIMIT ?4",
            )?;
            let rows = stmt
                .query_map(params![account_id, mailbox, window_start_ms, limit], |r| {
                    r.get::<_, i64>(0).map(|v| v as u32)
                })?;
            rows.collect()
        })
    }

    /// Applies one batch of header, flag-delta, and deletion changes in a single writer transaction.
    pub fn apply_changes(
        &self,
        account_id: &str,
        mailbox: &str,
        batch: &ApplyChangesBatch,
        now_ms: i64,
    ) -> Result<ApplyChangesResult, StoreError> {
        let account_id = account_id.to_string();
        let mailbox = mailbox.to_string();
        let batch = batch.clone();
        self.with_writer(move |conn| apply_changes_tx(conn, &account_id, &mailbox, &batch, now_ms))
    }

    /// Persists fetched RFC 5322 raw bodies and extracted plain text, refreshing affected `Thread`s.
    pub fn put_bodies(
        &self,
        account_id: &str,
        mailbox: &str,
        bodies: &[BodyInput],
    ) -> Result<PutBodiesResult, StoreError> {
        let account_id = account_id.to_string();
        let mailbox = mailbox.to_string();
        let bodies = bodies.to_vec();
        self.with_writer(move |conn| put_bodies_tx(conn, &account_id, &mailbox, &bodies))
    }
}

fn mailbox_role_to_str(role: MailboxRole) -> &'static str {
    match role {
        MailboxRole::Inbox => "inbox",
        MailboxRole::Sent => "sent",
        MailboxRole::Drafts => "drafts",
        MailboxRole::All => "all",
        MailboxRole::Trash => "trash",
        MailboxRole::Junk => "junk",
        MailboxRole::Flagged => "flagged",
        MailboxRole::Archive => "archive",
    }
}

fn mailbox_role_from_str(s: &str) -> Option<MailboxRole> {
    match s {
        "inbox" => Some(MailboxRole::Inbox),
        "sent" => Some(MailboxRole::Sent),
        "drafts" => Some(MailboxRole::Drafts),
        "all" => Some(MailboxRole::All),
        "trash" => Some(MailboxRole::Trash),
        "junk" => Some(MailboxRole::Junk),
        "flagged" => Some(MailboxRole::Flagged),
        "archive" => Some(MailboxRole::Archive),
        _ => None,
    }
}

fn extract_message_ids(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut rest = trimmed;
    while let Some(start) = rest.find('<') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('>') else {
            break;
        };
        let inner = after[..end].trim();
        if !inner.is_empty() && !inner.chars().any(char::is_whitespace) {
            out.push(format!("<{inner}>"));
        }
        rest = &after[end + 1..];
    }
    if out.is_empty() {
        let bare = trimmed.trim_matches(|c| c == '<' || c == '>').trim();
        if !bare.is_empty() {
            out.push(format!("<{bare}>"));
        }
    }
    out
}

fn merge_threads(
    conn: &Connection,
    account_id: &str,
    from_key: &str,
    into_key: &str,
    touched: &mut BTreeSet<String>,
    merges: &mut HashMap<String, String>,
) -> rusqlite::Result<()> {
    if from_key == into_key {
        return Ok(());
    }
    for table in ["messages", "thread_refs", "pending_changes"] {
        let sql =
            format!("UPDATE {table} SET thread_key = ?1 WHERE account_id = ?2 AND thread_key = ?3");
        conn.execute(&sql, params![into_key, account_id, from_key])?;
    }
    let deleted = conn.execute(
        "DELETE FROM muted_threads WHERE account_id = ?1 AND thread_key = ?2",
        params![account_id, from_key],
    )?;
    if deleted > 0 {
        conn.execute(
            "INSERT INTO muted_threads(account_id, thread_key) VALUES (?1, ?2) ON CONFLICT DO NOTHING",
            params![account_id, into_key],
        )?;
    }
    if let Some((wake_at, change_ids_json)) = conn
        .query_row(
            "SELECT wake_at, change_ids_json FROM snoozes WHERE account_id = ?1 AND thread_key = ?2",
            params![account_id, from_key],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?
    {
        conn.execute(
            "DELETE FROM snoozes WHERE account_id = ?1 AND thread_key = ?2",
            params![account_id, from_key],
        )?;
        conn.execute(
            "INSERT INTO snoozes(account_id, thread_key, wake_at, change_ids_json)
             VALUES (?1, ?2, ?3, ?4) ON CONFLICT DO NOTHING",
            params![account_id, into_key, wake_at, change_ids_json],
        )?;
    }
    touched.insert(from_key.to_string());
    touched.insert(into_key.to_string());
    merges.insert(from_key.to_string(), into_key.to_string());
    Ok(())
}

fn local_thread(
    conn: &Connection,
    account_id: &str,
    header: &RemoteHeader,
    touched: &mut BTreeSet<String>,
    merges: &mut HashMap<String, String>,
) -> rusqlite::Result<String> {
    let mut ids: Vec<String> = Vec::new();
    let mut seen_id = HashSet::new();
    let mut push_raw = |raw: &str| {
        for id in extract_message_ids(raw) {
            if seen_id.insert(id.clone()) {
                ids.push(id);
            }
        }
    };
    if let Some(refs) = &header.references {
        for r in refs {
            push_raw(r);
        }
    }
    if let Some(irt) = &header.in_reply_to {
        push_raw(irt);
    }
    if let Some(mid) = &header.message_id {
        push_raw(mid);
    }
    let Some(first) = ids.first().cloned() else {
        return Ok(header.remote_id.clone());
    };

    let mut known: Vec<String> = Vec::new();
    let mut known_seen = HashSet::new();
    {
        let mut key_of = conn.prepare_cached(
            "SELECT thread_key FROM thread_refs WHERE account_id = ?1 AND message_id = ?2",
        )?;
        for id in &ids {
            if let Some(k) = key_of
                .query_row(params![account_id, id], |r| r.get::<_, String>(0))
                .optional()?
                && known_seen.insert(k.clone())
            {
                known.push(k);
            }
        }
    }

    let key = known.first().cloned().unwrap_or(first);
    for other in known.iter().skip(1) {
        merge_threads(conn, account_id, other, &key, touched, merges)?;
    }

    let mut put = conn.prepare_cached(
        "INSERT INTO thread_refs(account_id, message_id, thread_key) VALUES (?1, ?2, ?3)
         ON CONFLICT(account_id, message_id) DO UPDATE SET thread_key = excluded.thread_key",
    )?;
    for id in &ids {
        put.execute(params![account_id, id, key])?;
    }
    Ok(key)
}

pub(super) fn refresh_thread(
    conn: &Connection,
    account_id: &str,
    thread_key: &str,
    mine: &HashSet<String>,
) -> rusqlite::Result<bool> {
    let was_in_inbox = conn
        .query_row(
            "SELECT in_inbox FROM threads WHERE account_id = ?1 AND thread_key = ?2",
            params![account_id, thread_key],
            |r| r.get::<_, i64>(0),
        )
        .optional()?
        .unwrap_or(0)
        == 1;

    let (n, last_date, unread, in_inbox, starred, is_list): (
        i64,
        Option<i64>,
        Option<i64>,
        Option<i64>,
        Option<i64>,
        i64,
    ) = conn.query_row(
        "SELECT count(*), max(date), max(unread), max(in_inbox), max(starred), coalesce(max(is_list), 0)
         FROM messages WHERE account_id = ?1 AND thread_key = ?2",
        params![account_id, thread_key],
        |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        },
    )?;

    if n == 0 {
        conn.execute(
            "DELETE FROM threads WHERE account_id = ?1 AND thread_key = ?2",
            params![account_id, thread_key],
        )?;
        return Ok(was_in_inbox);
    }

    let (latest_subject, latest_from_json, latest_snippet): (String, Option<String>, String) = conn
        .query_row(
            "SELECT subject, from_json, snippet FROM messages
             WHERE account_id = ?1 AND thread_key = ?2 ORDER BY date DESC LIMIT 1",
            params![account_id, thread_key],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;

    let first_subject: Option<String> = conn
        .query_row(
            "SELECT subject FROM messages
             WHERE account_id = ?1 AND thread_key = ?2 ORDER BY date ASC LIMIT 1",
            params![account_id, thread_key],
            |r| r.get(0),
        )
        .optional()?;

    let subject = first_subject
        .filter(|s| !s.is_empty())
        .unwrap_or(latest_subject);
    let from_label = latest_from_json
        .as_deref()
        .and_then(|j| serde_json::from_str::<Address>(j).ok())
        .map(|a| a.label().to_string())
        .unwrap_or_default();

    let mut sender: Option<String> = None;
    {
        let mut stmt = conn.prepare_cached(
            "SELECT from_json FROM messages
             WHERE account_id = ?1 AND thread_key = ?2 AND from_json IS NOT NULL
             ORDER BY date DESC LIMIT 20",
        )?;
        let rows = stmt.query_map(params![account_id, thread_key], |r| r.get::<_, String>(0))?;
        for r in rows {
            let json = r?;
            if let Ok(addr) = serde_json::from_str::<Address>(&json) {
                let lower = addr.address.to_ascii_lowercase();
                if !mine.contains(&lower) {
                    sender = Some(lower);
                    break;
                }
            }
        }
    }

    let is_gmail = conn
        .query_row(
            "SELECT 1 FROM mailboxes WHERE account_id = ?1 AND role = 'all'",
            params![account_id],
            |_| Ok(true),
        )
        .optional()?
        .unwrap_or(false);

    let labels: Vec<String> = if is_gmail {
        let mut stmt = conn.prepare_cached(
            "SELECT DISTINCT j.value FROM messages m, json_each(m.labels_json) j
             WHERE m.account_id = ?1 AND m.thread_key = ?2 AND substr(j.value, 1, 1) != '\\' AND j.value != ?3",
        )?;
        let rows = stmt.query_map(params![account_id, thread_key, SNOOZED_LABEL], |r| {
            r.get::<_, String>(0)
        })?;
        rows.collect::<rusqlite::Result<Vec<String>>>()?
    } else {
        folder_thread_label(conn, account_id, thread_key)?
            .into_iter()
            .collect()
    };
    let labels_json = serde_json::to_string(&labels).unwrap_or_else(|_| "[]".to_string());
    let in_inbox_i = in_inbox.unwrap_or(0);

    conn.execute(
        "INSERT INTO threads(account_id, thread_key, subject, from_label, last_date, snippet, unread, count, in_inbox, starred, is_list, sender, labels_json)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
         ON CONFLICT(account_id, thread_key) DO UPDATE SET
           subject = excluded.subject,
           from_label = excluded.from_label,
           last_date = excluded.last_date,
           snippet = excluded.snippet,
           unread = excluded.unread,
           count = excluded.count,
           in_inbox = excluded.in_inbox,
           starred = excluded.starred,
           is_list = excluded.is_list,
           sender = excluded.sender,
           labels_json = excluded.labels_json",
        params![
            account_id,
            thread_key,
            subject,
            from_label,
            last_date.unwrap_or(0),
            latest_snippet,
            unread.unwrap_or(0),
            n,
            in_inbox_i,
            starred.unwrap_or(0),
            is_list,
            sender,
            labels_json,
        ],
    )?;

    Ok(was_in_inbox || in_inbox_i == 1)
}

fn apply_changes_tx(
    conn: &mut Connection,
    account_id: &str,
    mailbox: &str,
    batch: &ApplyChangesBatch,
    now_ms: i64,
) -> rusqlite::Result<ApplyChangesResult> {
    let checked_at: Option<i64> = conn
        .query_row(
            "SELECT checked_at FROM mailboxes WHERE account_id = ?1 AND path = ?2",
            params![account_id, mailbox],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let mine = my_addresses(conn)?;
    let is_inbox_mailbox = conn
        .query_row(
            "SELECT role FROM mailboxes WHERE account_id = ?1 AND path = ?2",
            params![account_id, mailbox],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten()
        .as_deref()
        == Some("inbox");

    let in_inbox_of = |labels: &[String]| -> i64 {
        i64::from(is_inbox_mailbox || labels.iter().any(|l| l == INBOX_LABEL))
    };

    let mut touched = BTreeSet::new();
    let mut arrived = BTreeSet::new();
    let mut news = BTreeSet::new();
    let mut merges: HashMap<String, String> = HashMap::new();
    let mut inbox_changed = false;

    let tx = conn.transaction()?;

    if batch.reset {
        {
            let mut stmt = tx.prepare_cached(
                "SELECT DISTINCT thread_key FROM messages WHERE account_id = ?1 AND mailbox = ?2",
            )?;
            let keys = stmt.query_map(params![account_id, mailbox], |r| r.get::<_, String>(0))?;
            for k in keys {
                touched.insert(k?);
            }
        }
        tx.execute(
            "DELETE FROM messages WHERE account_id = ?1 AND mailbox = ?2",
            params![account_id, mailbox],
        )?;
    }

    for h in &batch.headers {
        let old: Option<String> = tx
            .query_row(
                "SELECT thread_key FROM messages WHERE account_id = ?1 AND mailbox = ?2 AND uid = ?3",
                params![account_id, mailbox, h.uid as i64],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(ref old_key) = old {
            touched.insert(old_key.clone());
        }
        if h.flags.iter().any(|f| f == DRAFT_FLAG) {
            if old.is_some() {
                tx.execute(
                    "DELETE FROM messages WHERE account_id = ?1 AND mailbox = ?2 AND uid = ?3",
                    params![account_id, mailbox, h.uid as i64],
                )?;
            }
            continue;
        }
        let thread_key = match &h.thread_id {
            Some(tid) => tid.clone(),
            None => local_thread(&tx, account_id, h, &mut touched, &mut merges)?,
        };
        if old.is_none() {
            arrived.insert(thread_key.clone());
            note_contacts(&tx, &mine, h.from.as_ref(), &h.to, h.date)?;
            if !batch.reset
                && let Some(ca) = checked_at
                && h.date >= ca - NEWS_SLACK_MS
                && !h
                    .from
                    .as_ref()
                    .is_some_and(|a| mine.contains(&a.address.to_ascii_lowercase()))
            {
                news.insert(thread_key.clone());
            }
        }
        touched.insert(thread_key.clone());

        let from_json = h.from.as_ref().and_then(|f| serde_json::to_string(f).ok());
        let to_json = serde_json::to_string(&h.to).unwrap_or_else(|_| "[]".to_string());
        let flags_json = serde_json::to_string(&h.flags).unwrap_or_else(|_| "[]".to_string());
        let labels_json = serde_json::to_string(&h.labels).unwrap_or_else(|_| "[]".to_string());
        let unread = i64::from(!h.flags.iter().any(|f| f == SEEN_FLAG));
        let starred = i64::from(h.flags.iter().any(|f| f == FLAGGED_FLAG));
        let is_list = h.is_list.map(i64::from);

        tx.execute(
            "INSERT INTO messages(account_id, mailbox, uid, remote_id, thread_key, message_id, subject, from_json, to_json, date,
                                  flags_json, labels_json, in_inbox, unread, starred, is_list)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
             ON CONFLICT(account_id, mailbox, uid) DO UPDATE SET
               remote_id = excluded.remote_id,
               thread_key = excluded.thread_key,
               message_id = excluded.message_id,
               subject = excluded.subject,
               from_json = excluded.from_json,
               to_json = excluded.to_json,
               date = excluded.date,
               flags_json = excluded.flags_json,
               labels_json = excluded.labels_json,
               in_inbox = excluded.in_inbox,
               unread = excluded.unread,
               starred = excluded.starred,
               is_list = COALESCE(excluded.is_list, is_list)",
            params![
                account_id,
                mailbox,
                h.uid as i64,
                h.remote_id,
                thread_key,
                h.message_id,
                h.subject,
                from_json,
                to_json,
                h.date,
                flags_json,
                labels_json,
                in_inbox_of(&h.labels),
                unread,
                starred,
                is_list,
            ],
        )?;
    }

    for f in &batch.flag_changes {
        let key: Option<String> = tx
            .query_row(
                "SELECT thread_key FROM messages WHERE account_id = ?1 AND mailbox = ?2 AND uid = ?3",
                params![account_id, mailbox, f.uid as i64],
                |r| r.get(0),
            )
            .optional()?;
        let Some(key) = key else {
            continue;
        };
        touched.insert(key);
        if f.flags.iter().any(|fl| fl == DRAFT_FLAG) {
            tx.execute(
                "DELETE FROM messages WHERE account_id = ?1 AND mailbox = ?2 AND uid = ?3",
                params![account_id, mailbox, f.uid as i64],
            )?;
            continue;
        }
        let flags_json = serde_json::to_string(&f.flags).unwrap_or_else(|_| "[]".to_string());
        let unread = i64::from(!f.flags.iter().any(|fl| fl == SEEN_FLAG));
        let starred = i64::from(f.flags.iter().any(|fl| fl == FLAGGED_FLAG));
        let labels_json = f
            .labels
            .as_ref()
            .and_then(|l| serde_json::to_string(l).ok());
        let in_inbox = f.labels.as_deref().map(in_inbox_of);
        tx.execute(
            "UPDATE messages SET
               flags_json = ?1,
               unread = ?2,
               starred = ?3,
               labels_json = COALESCE(?4, labels_json),
               in_inbox = COALESCE(?5, in_inbox)
             WHERE account_id = ?6 AND mailbox = ?7 AND uid = ?8",
            params![
                flags_json,
                unread,
                starred,
                labels_json,
                in_inbox,
                account_id,
                mailbox,
                f.uid as i64,
            ],
        )?;
    }

    for &uid in &batch.vanished {
        let key: Option<String> = tx
            .query_row(
                "SELECT thread_key FROM messages WHERE account_id = ?1 AND mailbox = ?2 AND uid = ?3",
                params![account_id, mailbox, uid as i64],
                |r| r.get(0),
            )
            .optional()?;
        let Some(key) = key else {
            continue;
        };
        touched.insert(key);
        tx.execute(
            "DELETE FROM messages WHERE account_id = ?1 AND mailbox = ?2 AND uid = ?3",
            params![account_id, mailbox, uid as i64],
        )?;
    }

    // Re-lay local pending changes over freshly synced server headers/flags so optimistic
    // triage state isn't overwritten before replay finishes.
    let written: HashSet<u32> = batch
        .headers
        .iter()
        .map(|h| h.uid)
        .chain(batch.flag_changes.iter().map(|f| f.uid))
        .collect();
    if !written.is_empty() {
        for pending in list_pending_rows(&tx, account_id)? {
            if pending.change.mailbox != mailbox {
                continue;
            }
            let uids: Vec<u32> = pending
                .change
                .uids
                .iter()
                .copied()
                .filter(|u| written.contains(u))
                .collect();
            if !uids.is_empty() {
                for key in edit_messages_tx(&tx, account_id, mailbox, &uids, &pending.change.edit)?
                {
                    touched.insert(key);
                }
            }
        }
    }

    if let Some(state) = &batch.state {
        tx.execute(
            "UPDATE mailboxes
             SET checked_at = ?1, uid_validity = ?2, uid_next = ?3, highest_modseq = ?4
             WHERE account_id = ?5 AND path = ?6",
            params![
                now_ms,
                state.uid_validity,
                state.uid_next as i64,
                state.highest_modseq,
                account_id,
                mailbox,
            ],
        )?;
    }

    for key in &touched {
        if refresh_thread(&tx, account_id, key, &mine)? {
            inbox_changed = true;
        }
    }
    cancel_answered_reminders_tx(&tx, account_id, &touched, &mine)?;

    let resolve_merged = |mut k: String| -> String {
        let mut hops = 0;
        while let Some(next) = merges.get(&k) {
            if next == &k || hops >= merges.len() {
                break;
            }
            k = next.clone();
            hops += 1;
        }
        k
    };
    let resolved_news: BTreeSet<String> = news.into_iter().map(&resolve_merged).collect();
    let resolved_arrived: BTreeSet<String> = arrived.into_iter().map(&resolve_merged).collect();

    let mut arrived_threads = Vec::new();
    for key in &resolved_news {
        let in_inbox_now: i64 = tx
            .query_row(
                "SELECT in_inbox FROM threads WHERE account_id = ?1 AND thread_key = ?2",
                params![account_id, key],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0);
        let muted: bool = tx
            .query_row(
                "SELECT 1 FROM muted_threads WHERE account_id = ?1 AND thread_key = ?2",
                params![account_id, key],
                |_| Ok(true),
            )
            .optional()?
            .unwrap_or(false);
        if in_inbox_now == 1 && !muted {
            arrived_threads.push(thread_row_key(account_id, key));
        }
    }

    let mut replay_needed = false;
    for key in &resolved_arrived {
        let muted: bool = tx
            .query_row(
                "SELECT 1 FROM muted_threads WHERE account_id = ?1 AND thread_key = ?2",
                params![account_id, key],
                |_| Ok(true),
            )
            .optional()?
            .unwrap_or(false);
        if !muted {
            continue;
        }
        let res = record_action_tx(
            &tx,
            &thread_row_key(account_id, key),
            &ThreadAction::Done,
            now_ms,
            DELETE_HOLD_MS,
            &mine,
        )?;
        if !res.changes.is_empty() {
            replay_needed = true;
            inbox_changed = true;
        }
    }

    let touched_threads = touched
        .into_iter()
        .map(|k| thread_row_key(account_id, &k))
        .collect();

    tx.commit()?;
    Ok(ApplyChangesResult {
        inbox_changed,
        arrived_threads,
        replay_needed,
        touched_threads,
    })
}

fn body_snippet(text: &str) -> String {
    let joined = text
        .lines()
        .filter(|l| !l.starts_with('>'))
        .collect::<Vec<_>>()
        .join(" ");
    let collapsed = joined.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(200).collect()
}

fn put_bodies_tx(
    conn: &mut Connection,
    account_id: &str,
    mailbox: &str,
    bodies: &[BodyInput],
) -> rusqlite::Result<PutBodiesResult> {
    let mine = my_addresses(conn)?;
    let mut touched = BTreeSet::new();
    let mut inbox_changed = false;
    let tx = conn.transaction()?;

    for body in bodies {
        let row: Option<(i64, String)> = tx
            .query_row(
                "SELECT id, thread_key FROM messages WHERE account_id = ?1 AND mailbox = ?2 AND uid = ?3",
                params![account_id, mailbox, body.uid as i64],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((msg_id, thread_key)) = row else {
            continue;
        };
        let attachments = extract_attachments(&body.raw);
        let attachments_json =
            serde_json::to_string(&attachments).unwrap_or_else(|_| "[]".to_string());
        tx.execute(
            "INSERT INTO bodies(message_id, raw, text, attachments_json) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(message_id) DO UPDATE SET raw = excluded.raw, text = excluded.text, html = NULL, attachments_json = excluded.attachments_json",
            params![msg_id, body.raw, body.text, attachments_json],
        )?;
        tx.execute(
            "UPDATE messages SET has_body = 1, snippet = ?1 WHERE id = ?2",
            params![body_snippet(&body.text), msg_id],
        )?;
        touched.insert(thread_key);
    }

    for key in &touched {
        if refresh_thread(&tx, account_id, key, &mine)? {
            inbox_changed = true;
        }
    }
    cancel_answered_reminders_tx(&tx, account_id, &touched, &mine)?;

    tx.commit()?;
    Ok(PutBodiesResult {
        thread_keys: touched
            .into_iter()
            .map(|k| thread_row_key(account_id, &k))
            .collect(),
        inbox_changed,
    })
}
