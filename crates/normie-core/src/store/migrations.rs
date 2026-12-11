//! Verbatim SQLite schema migrations preserved from Electron `v0.1.3` (`src/core/store.ts`).
//!
//! Note: `src/core/store.ts` in `v0.1.3` has 20 migrations (`PRAGMA user_version = 20`), verified
//! against `bench/.fixtures/store-100k.sqlite` (`user_version = 20`). Additive Rust migrations
//! start at version 21+.

use crate::domain::{INBOX_LABEL, SNOOZED_LABEL, decode_gmail_label, unescape_imap_quoted};
use rusqlite::{Connection, params};
use std::collections::BTreeSet;
use thiserror::Error;

/// All 20 `v0.1.3` SQLite migrations, copied verbatim from `src/core/store.ts`.
pub const MIGRATIONS: &[&str] = &[
    // 1: core tables
    r#"
  create table accounts (
    id text primary key,
    kind text not null,
    email text not null
  );
  create table mailboxes (
    account_id text not null,
    path text not null,
    role text,
    uid_validity text,
    uid_next integer,
    highest_modseq text,
    primary key (account_id, path)
  );
  create table messages (
    id integer primary key,
    account_id text not null,
    mailbox text not null,
    uid integer not null,
    remote_id text not null,
    thread_key text not null,
    message_id text,
    subject text not null,
    from_json text,
    to_json text not null,
    date integer not null,
    flags_json text not null,
    labels_json text not null,
    in_inbox integer not null,
    unread integer not null,
    snippet text not null default '',
    has_body integer not null default 0,
    unique (account_id, mailbox, uid)
  );
  create index messages_thread on messages (account_id, thread_key);
  create index messages_remote on messages (account_id, remote_id);
  create table bodies (
    message_id integer primary key references messages(id) on delete cascade,
    raw blob not null,
    text text not null
  );
  create table threads (
    account_id text not null,
    thread_key text not null,
    subject text not null,
    from_label text not null,
    last_date integer not null,
    snippet text not null,
    unread integer not null,
    count integer not null,
    in_inbox integer not null,
    primary key (account_id, thread_key)
  );
  create index threads_inbox on threads (in_inbox, last_date desc);
  "#,
    // 2: Triage actions waiting to reach the server. Each targets messages in one mailbox.
    r#"
  create table pending_changes (
    id integer primary key,
    account_id text not null,
    thread_key text not null,
    mailbox text not null,
    uids_json text not null,
    edit_json text not null,
    created_at integer not null,
    attempts integer not null default 0,
    last_error text
  );
  create index pending_changes_account on pending_changes (account_id, id);
  "#,
    // 3: Applied changes are kept for a while, so they can be undone. See Store.undo.
    r#"
  alter table pending_changes add column state text not null default 'pending';
  "#,
    // 4: Starred (the Flagged flag), per message and per Thread.
    r#"
  alter table messages add column starred integer not null default 0;
  alter table threads add column starred integer not null default 0;
  update messages set starred = 1 where flags_json like '%Flagged%';
  update threads set starred = 1 where exists (
    select 1 from messages m where m.account_id = threads.account_id and m.thread_key = threads.thread_key and m.starred = 1);
  alter table pending_changes add column send_after integer not null default 0;
  "#,
    // 5: Muted Threads: kept here, since Gmail doesn't offer mute over IMAP.
    r#"
  create table muted_threads (
    account_id text not null,
    thread_key text not null,
    primary key (account_id, thread_key)
  );
  "#,
    // 6: HTML parts, extracted on first open (NULL: not yet; '': none), and senders whose remote images always load.
    r#"
  alter table bodies add column html text;
  create table image_senders (address text primary key);
  "#,
    // 7: Attachments listed with the HTML part; existing extractions are redone to fill them in.
    r#"
  alter table bodies add column attachments_json text;
  update bodies set html = null;
  "#,
    // 8: The Outbox: messages waiting to be sent (first for the undo window, then for the connection).
    r#"
  create table outbox (
    id integer primary key,
    account_id text not null,
    message_id text not null,
    message_json text not null,
    send_at integer not null,
    state text not null default 'queued',
    attempts integer not null default 0,
    last_error text,
    created_at integer not null
  );
  create index outbox_due on outbox (account_id, state, send_at);
  "#,
    // 9: Drafts, saved as the user types, and old server copies waiting to be deleted.
    r#"
  create table drafts (
    id integer primary key,
    account_id text not null,
    content_json text not null,
    updated_at integer not null,
    synced_at integer not null default 0,
    server_mailbox text,
    server_uid integer
  );
  create table draft_deletions (
    id integer primary key,
    account_id text not null,
    mailbox text not null,
    uid integer not null
  );
  "#,
    // 10: People to suggest in address fields, built from the mail already here and kept up to date by sync.
    r#"
  create table contacts (
    address text primary key,
    name text,
    sent_count integer not null default 0,
    seen_count integer not null default 0,
    last_at integer not null default 0
  );
  "#,
    // 11: REBUILD_CONTACTS_V1
    r#"
  delete from contacts;
  insert into contacts(address, name, sent_count, seen_count, last_at)
  select address, max(name), sum(sent), sum(1 - sent), max(date) from (
    select lower(json_extract(m.from_json, '$.address')) address, nullif(json_extract(m.from_json, '$.name'), '') name, 0 sent, m.date date
      from messages m where m.from_json is not null
    union all
    select lower(json_extract(t.value, '$.address')), nullif(json_extract(t.value, '$.name'), ''),
      (lower(json_extract(m.from_json, '$.address')) in (select lower(email) from accounts)), m.date
      from messages m, json_each(m.to_json) t
  ) where address is not null and address like '%@%' and address not in (select lower(email) from accounts)
  group by address;
"#,
    // 12: Local threading on folder servers: every Message-ID seen (in a message or its references) and its Thread.
    r#"
  create table thread_refs (
    account_id text not null,
    message_id text not null,
    thread_key text not null,
    primary key (account_id, message_id)
  );
  create index thread_refs_thread on thread_refs (account_id, thread_key);
  "#,
    // 13: What a replayed change left behind for undo (where moved messages are now).
    r#"
  alter table pending_changes add column result_json text;
  "#,
    // 14: Every address that's mine: each Account's Identities.
    r#"
  create table identities (
    account_id text not null,
    address text not null,
    primary key (account_id, address)
  );
  "#,
    // 15: Splits: whether a message went to a list (NULL: not known yet), each Thread's other person, and my VIPs.
    r#"
  alter table messages add column is_list integer;
  alter table threads add column is_list integer not null default 0;
  alter table threads add column sender text;
  create table vip (address text primary key);
  update threads set sender = (
    select lower(json_extract(m.from_json, '$.address')) from messages m
    where m.account_id = threads.account_id and m.thread_key = threads.thread_key and m.from_json is not null
      and lower(json_extract(m.from_json, '$.address')) not in (select lower(email) from accounts union select address from identities)
    order by m.date desc limit 1);
  "#,
    // 16: Each Thread's own Labels, for Split rules.
    r#"
  alter table threads add column labels_json text not null default '[]';
  update threads set labels_json = coalesce((
    select json_group_array(distinct j.value) from messages m, json_each(m.labels_json) j
    where m.account_id = threads.account_id and m.thread_key = threads.thread_key and substr(j.value, 1, 1) != '\'), '[]')
  where exists (select 1 from mailboxes mb where mb.account_id = threads.account_id and mb.role = 'all');
  "#,
    // 17: When each mailbox was last checked: mail dated before it isn't news.
    r#"
  alter table mailboxes add column checked_at integer;
  "#,
    // 18: Snooze: when each snoozed Thread wakes, and the changes that snoozed it (undone to wake it). Woken Threads go on top.
    r#"
  create table snoozes (
    account_id text not null,
    thread_key text not null,
    wake_at integer not null,
    change_ids_json text not null,
    primary key (account_id, thread_key)
  );
  create index snoozes_wake on snoozes (wake_at);
  alter table threads add column woke_at integer;
  create index threads_woke on threads (woke_at) where woke_at is not null;
  "#,
    // 19: Reminders: a message of mine, and when to bring its Thread back if nobody has answered. Fired ones mark the Thread.
    r#"
  create table reminders (
    id integer primary key,
    account_id text not null,
    message_id text not null,
    due_at integer not null
  );
  create index reminders_due on reminders (due_at);
  alter table threads add column reminded_at integer;
  create index threads_reminded on threads (reminded_at) where reminded_at is not null;
  "#,
    // 20: Full-text search: subject, sender, recipients and body of every message, kept in step by triggers.
    r#"
  create virtual table search using fts5(subject, sender, recipients, body, tokenize = 'unicode61 remove_diacritics 2');
  create table meta (key text primary key, value text);
  insert into meta(key, value) select 'search_backfill_below', coalesce(max(id), 0) + 1 from messages;
  create trigger search_message_insert after insert on messages begin
    insert into search(rowid, subject, sender, recipients, body) values (new.id, new.subject, coalesce(json_extract(new.from_json, '$.name'), '') || ' ' || coalesce(json_extract(new.from_json, '$.address'), ''), coalesce((select group_concat(coalesce(json_extract(value, '$.name'), '') || ' ' || coalesce(json_extract(value, '$.address'), ''), ' ') from json_each(new.to_json)), ''), '');
  end;
  create trigger search_message_update after update of subject, from_json, to_json on messages begin
    update search set subject = new.subject, sender = coalesce(json_extract(new.from_json, '$.name'), '') || ' ' || coalesce(json_extract(new.from_json, '$.address'), ''), recipients = coalesce((select group_concat(coalesce(json_extract(value, '$.name'), '') || ' ' || coalesce(json_extract(value, '$.address'), ''), ' ') from json_each(new.to_json)), '') where rowid = new.id;
  end;
  create trigger search_message_delete after delete on messages begin
    delete from search where rowid = old.id;
  end;
  create trigger search_body_insert after insert on bodies begin
    update search set body = new.text where rowid = new.message_id;
  end;
  create trigger search_body_update after update of text on bodies begin
    update search set body = new.text where rowid = new.message_id;
  end;
  "#,
];

/// Current SQLite schema version (`MIGRATIONS.len()` verbatim `v0.1.3` migrations plus Rust
/// additive migrations 21–22).
pub const SCHEMA_VERSION: usize = MIGRATIONS.len() + 2;

/// Errors returned while inspecting or applying SQLite migrations.
#[derive(Debug, Error)]
pub enum SchemaError {
    #[error(
        "database schema version {stored} is newer than this version of Normie supports (max {supported})"
    )]
    FutureSchemaVersion { stored: i64, supported: usize },
    #[error("invalid negative database schema version {stored}")]
    NegativeSchemaVersion { stored: i64 },
    #[error("sqlite error during migration: {0}")]
    Sqlite(#[from] rusqlite::Error),
}

/// Checks `PRAGMA user_version` and applies any pending migrations up to [`SCHEMA_VERSION`].
///
/// Refuses cleanly without mutating the database if `user_version > SCHEMA_VERSION`.
pub fn apply_migrations(conn: &mut Connection) -> Result<i64, SchemaError> {
    let stored: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if stored < 0 {
        return Err(SchemaError::NegativeSchemaVersion { stored });
    }
    let stored_usize = stored as usize;
    if stored_usize > SCHEMA_VERSION {
        return Err(SchemaError::FutureSchemaVersion {
            stored,
            supported: SCHEMA_VERSION,
        });
    }
    for (idx, sql) in MIGRATIONS.iter().enumerate().skip(stored_usize) {
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", (idx + 1) as i64)?;
        tx.commit()?;
    }
    if stored_usize < 21 {
        let tx = conn.transaction()?;
        repair_gmail_labels_v21(&tx)?;
        tx.pragma_update(None, "user_version", 21i64)?;
        tx.commit()?;
    }
    if stored_usize < 22 {
        let tx = conn.transaction()?;
        repair_escaped_envelope_subjects_v22(&tx)?;
        tx.pragma_update(None, "user_version", SCHEMA_VERSION as i64)?;
        tx.commit()?;
    }
    Ok(SCHEMA_VERSION as i64)
}

/// Migration 21: unescapes double-escaped IMAP quoted system labels (`\\Inbox` -> `\Inbox`) and
/// decodes modified UTF-7 user labels (`Ads &- newsletters` -> `Ads & newsletters`) on Gmail rows,
/// restoring `messages.in_inbox`, `threads.in_inbox`, and `threads.labels_json`.
fn repair_gmail_labels_v21(tx: &rusqlite::Transaction<'_>) -> rusqlite::Result<()> {
    let rows: Vec<(i64, String, String, String)> = {
        let mut stmt = tx.prepare(
            r#"SELECT m.id, m.account_id, m.thread_key, m.labels_json
               FROM messages m
               WHERE (EXISTS (SELECT 1 FROM mailboxes mb WHERE mb.account_id = m.account_id AND mb.role = 'all')
                      OR EXISTS (SELECT 1 FROM accounts a WHERE a.id = m.account_id AND a.kind = 'gmail'))
                 AND (instr(m.labels_json, '\') > 0 OR instr(m.labels_json, '&') > 0)"#,
        )?;
        let mapped = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        mapped.collect::<rusqlite::Result<Vec<_>>>()?
    };

    let mut touched: BTreeSet<(String, String)> = BTreeSet::new();
    {
        let mut update_msg =
            tx.prepare("UPDATE messages SET labels_json = ?1, in_inbox = ?2 WHERE id = ?3")?;
        for (id, account_id, thread_key, labels_json) in rows {
            let Ok(labels) = serde_json::from_str::<Vec<String>>(&labels_json) else {
                continue;
            };
            let mut repaired = Vec::with_capacity(labels.len());
            for label in &labels {
                let decoded = decode_gmail_label(label);
                if !repaired.contains(&decoded) {
                    repaired.push(decoded);
                }
            }
            if repaired != labels {
                let new_labels_json =
                    serde_json::to_string(&repaired).unwrap_or_else(|_| "[]".to_string());
                let in_inbox = i64::from(repaired.iter().any(|l| l == INBOX_LABEL));
                update_msg.execute(params![new_labels_json, in_inbox, id])?;
                touched.insert((account_id, thread_key));
            }
        }
    }

    if !touched.is_empty() {
        let mut update_thread = tx.prepare(
            r#"UPDATE threads SET
                 in_inbox = COALESCE((SELECT max(m.in_inbox) FROM messages m WHERE m.account_id = ?1 AND m.thread_key = ?2), 0),
                 labels_json = COALESCE((
                   SELECT json_group_array(DISTINCT j.value)
                   FROM messages m, json_each(m.labels_json) j
                   WHERE m.account_id = ?1 AND m.thread_key = ?2
                     AND substr(j.value, 1, 1) != '\'
                     AND j.value != ?3
                 ), '[]')
               WHERE account_id = ?1 AND thread_key = ?2"#,
        )?;
        for (account_id, thread_key) in touched {
            update_thread.execute(params![account_id, thread_key, SNOOZED_LABEL])?;
        }
    }

    Ok(())
}

/// Migration 22: unescapes `\"` / `\\` left by `imap-proto`'s quoted-string parser in
/// `ENVELOPE` subjects on existing `messages` (firing FTS5 update triggers) and `threads`.
fn repair_escaped_envelope_subjects_v22(tx: &rusqlite::Transaction<'_>) -> rusqlite::Result<()> {
    let msg_rows: Vec<(i64, String)> = {
        let mut stmt =
            tx.prepare(r#"SELECT id, subject FROM messages WHERE instr(subject, '\"') > 0"#)?;
        let mapped = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        mapped.collect::<rusqlite::Result<Vec<_>>>()?
    };
    if !msg_rows.is_empty() {
        let mut update_msg = tx.prepare("UPDATE messages SET subject = ?1 WHERE id = ?2")?;
        for (id, subject) in msg_rows {
            let unescaped = unescape_imap_quoted(&subject);
            if unescaped != subject {
                update_msg.execute(params![unescaped, id])?;
            }
        }
    }

    let thread_rows: Vec<(String, String, String)> = {
        let mut stmt = tx.prepare(
            r#"SELECT account_id, thread_key, subject FROM threads WHERE instr(subject, '\"') > 0"#,
        )?;
        let mapped = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        mapped.collect::<rusqlite::Result<Vec<_>>>()?
    };
    if !thread_rows.is_empty() {
        let mut update_thread = tx
            .prepare("UPDATE threads SET subject = ?1 WHERE account_id = ?2 AND thread_key = ?3")?;
        for (account_id, thread_key, subject) in thread_rows {
            let unescaped = unescape_imap_quoted(&subject);
            if unescaped != subject {
                update_thread.execute(params![unescaped, account_id, thread_key])?;
            }
        }
    }

    Ok(())
}
