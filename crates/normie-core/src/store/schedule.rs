//! Snoozes and reminders that resurface `Thread`s into the Inbox.

use crate::domain::{AccountId, Address, OutgoingMessage, thread_row_key};
use crate::store::actor::{
    DueSnooze, FiredReminder, ReminderItem, ScheduledAlert, ScheduledAlertKind, Store, StoreError,
};
use crate::store::queries::my_addresses;
use crate::store::triage::undo_changes_tx;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{BTreeSet, HashSet};

impl Store {
    /// Returns the earliest `wake_at` timestamp (ms) across all active `snoozes`.
    pub fn next_snooze_wake_at(&self) -> Result<Option<i64>, StoreError> {
        self.with_reader(|conn| {
            conn.query_row("SELECT min(wake_at) FROM snoozes", [], |r| r.get(0))
        })
    }

    /// Lists all `Snooze`d `Thread`s whose `wake_at <= now_ms`, ordered earliest first.
    pub fn due_snoozes(&self, now_ms: i64) -> Result<Vec<DueSnooze>, StoreError> {
        self.with_reader(move |conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT account_id, thread_key, wake_at
                 FROM snoozes
                 WHERE wake_at <= ?1
                 ORDER BY wake_at ASC",
            )?;
            let rows = stmt.query_map(params![now_ms], |r| {
                Ok(DueSnooze {
                    account_id: r.get(0)?,
                    thread_key: r.get(1)?,
                    wake_at: r.get(2)?,
                })
            })?;
            rows.collect()
        })
    }

    /// Wakes a snoozed `Thread`: removes its `snoozes` row, undoes the snoozing edits (returning it
    /// to the Inbox locally and queueing server replay), and sets `woke_at = now_ms` so it sits on
    /// top of the Inbox. Returns `Some(accounts_to_replay)` or `None` if it wasn't snoozed.
    pub fn wake_snooze(
        &self,
        account_id: &str,
        thread_key: &str,
        now_ms: i64,
    ) -> Result<Option<Vec<AccountId>>, StoreError> {
        let account_id = account_id.to_string();
        let thread_key = thread_key.to_string();
        self.with_writer(move |conn| {
            let ids_json: Option<String> = conn
                .query_row(
                    "SELECT change_ids_json FROM snoozes WHERE account_id = ?1 AND thread_key = ?2",
                    params![account_id, thread_key],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(ids_json) = ids_json else {
                return Ok(None);
            };
            let ids: Vec<i64> = serde_json::from_str(&ids_json).unwrap_or_default();
            let tx = conn.transaction()?;
            tx.execute(
                "DELETE FROM snoozes WHERE account_id = ?1 AND thread_key = ?2",
                params![account_id, thread_key],
            )?;
            let undo_res = undo_changes_tx(&tx, &ids)?;
            tx.execute(
                "UPDATE threads SET woke_at = ?1 WHERE account_id = ?2 AND thread_key = ?3",
                params![now_ms, account_id, thread_key],
            )?;
            tx.commit()?;
            Ok(Some(undo_res.accounts))
        })
    }

    /// Records a `Reminder` due timestamp for an outgoing `message_id`.
    pub fn add_reminder(
        &self,
        account_id: &str,
        message_id: &str,
        due_at_ms: i64,
    ) -> Result<i64, StoreError> {
        let account_id = account_id.to_string();
        let message_id = message_id.to_string();
        self.with_writer(move |conn| {
            conn.execute(
                "INSERT INTO reminders(account_id, message_id, due_at) VALUES (?1, ?2, ?3)",
                params![account_id, message_id, due_at_ms],
            )?;
            Ok(conn.last_insert_rowid())
        })
    }

    /// Inserts or replaces a `Reminder` due timestamp for `(account_id, message_id)`.
    pub fn upsert_reminder(
        &self,
        account_id: &str,
        message_id: &str,
        due_at_ms: i64,
    ) -> Result<i64, StoreError> {
        let account_id = account_id.to_string();
        let message_id = message_id.to_string();
        self.with_writer(move |conn| {
            let tx = conn.transaction()?;
            tx.execute(
                "DELETE FROM reminders
                 WHERE account_id = ?1
                   AND (message_id = ?2 OR trim(message_id, '<>') = trim(?2, '<>'))",
                params![account_id, message_id],
            )?;
            tx.execute(
                "INSERT INTO reminders(account_id, message_id, due_at) VALUES (?1, ?2, ?3)",
                params![account_id, message_id, due_at_ms],
            )?;
            let id = tx.last_insert_rowid();
            tx.commit()?;
            Ok(id)
        })
    }

    /// Returns the `message_id` of the latest message sent by the user in `(account_id, thread_key)`
    /// that has not yet received an external reply, or `None` if the `Thread` is not awaiting a reply.
    pub fn latest_sent_message_id(
        &self,
        account_id: &str,
        thread_key: &str,
    ) -> Result<Option<String>, StoreError> {
        let account_id = account_id.to_string();
        let thread_key = thread_key.to_string();
        self.with_reader(move |conn| {
            let mine = my_addresses(conn)?;
            let mut stmt = conn.prepare_cached(
                "SELECT id, message_id, from_json, date FROM messages
                 WHERE account_id = ?1 AND thread_key = ?2
                 ORDER BY date DESC, id DESC",
            )?;
            let rows = stmt.query_map(params![account_id, thread_key], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            })?;
            for row in rows {
                let (msg_row_id, msg_id, from_json, date) = row?;
                let is_mine = from_json
                    .as_deref()
                    .and_then(|j| serde_json::from_str::<Address>(j).ok())
                    .is_some_and(|a| mine.contains(&a.address.to_ascii_lowercase()));
                if !is_mine {
                    continue;
                }
                let Some(clean_id) = msg_id
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                if has_external_reply_after(
                    conn,
                    &account_id,
                    &thread_key,
                    msg_row_id,
                    date,
                    &mine,
                )? {
                    return Ok(None);
                }
                return Ok(Some(clean_id));
            }
            Ok(None)
        })
    }

    /// Returns the earliest pending `Reminder` due timestamp (ms) attached to `(account_id, thread_key)`.
    pub fn reminder_due_for_thread(
        &self,
        account_id: &str,
        thread_key: &str,
    ) -> Result<Option<i64>, StoreError> {
        let account_id = account_id.to_string();
        let thread_key = thread_key.to_string();
        self.with_reader(move |conn| {
            conn.query_row(
                "SELECT min(r.due_at)
                 FROM reminders r
                 JOIN messages m
                   ON m.account_id = r.account_id
                  AND (m.message_id = r.message_id OR trim(m.message_id, '<>') = trim(r.message_id, '<>'))
                 WHERE r.account_id = ?1 AND m.thread_key = ?2",
                params![account_id, thread_key],
                |r| r.get(0),
            )
        })
    }

    /// Lists all active `reminders` rows ordered by `due_at ASC`.
    pub fn list_reminders(&self) -> Result<Vec<ReminderItem>, StoreError> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT id, account_id, message_id, due_at FROM reminders ORDER BY due_at ASC, id ASC",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok(ReminderItem {
                    id: r.get(0)?,
                    account_id: r.get(1)?,
                    message_id: r.get(2)?,
                    due_at: r.get(3)?,
                })
            })?;
            rows.collect()
        })
    }

    /// Returns the earliest `due_at` timestamp (ms) across active `reminders`.
    pub fn next_reminder_due_at(&self) -> Result<Option<i64>, StoreError> {
        self.with_reader(|conn| {
            conn.query_row("SELECT min(due_at) FROM reminders", [], |r| r.get(0))
        })
    }

    /// Evaluates due `reminders` (`due_at <= now_ms`).
    ///
    /// If the sent message has not synced back yet, defers by 10 minutes. If someone else replied
    /// after the sent message, deletes the reminder without resurfacing. Otherwise resurfaces the
    /// `Thread` at the top of the Inbox (`reminded_at = now_ms`, `woke_at = now_ms`).
    pub fn fire_reminders(&self, now_ms: i64) -> Result<Vec<FiredReminder>, StoreError> {
        self.with_writer(move |conn| {
            let mine = my_addresses(conn)?;
            let tx = conn.transaction()?;
            let due: Vec<(i64, String, String)> = {
                let mut stmt = tx.prepare_cached(
                    "SELECT id, account_id, message_id FROM reminders
                     WHERE due_at <= ?1 ORDER BY due_at ASC, id ASC",
                )?;
                let rows =
                    stmt.query_map(params![now_ms], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
                rows.collect::<rusqlite::Result<_>>()?
            };

            let mut fired = Vec::new();
            for (rem_id, account_id, message_id) in due {
                let mine_msg: Option<(i64, String, i64)> = tx
                    .query_row(
                        "SELECT id, thread_key, date FROM messages
                         WHERE account_id = ?1
                           AND (message_id = ?2 OR trim(message_id, '<>') = trim(?2, '<>'))
                         ORDER BY date ASC, id ASC LIMIT 1",
                        params![account_id, message_id],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .optional()?;
                let Some((sent_id, thread_key, sent_date)) = mine_msg else {
                    tx.execute(
                        "UPDATE reminders SET due_at = ?1 WHERE id = ?2",
                        params![now_ms + 10 * 60_000, rem_id],
                    )?;
                    continue;
                };
                tx.execute("DELETE FROM reminders WHERE id = ?1", params![rem_id])?;
                if has_external_reply_after(
                    &tx,
                    &account_id,
                    &thread_key,
                    sent_id,
                    sent_date,
                    &mine,
                )? {
                    continue;
                }
                tx.execute(
                    "UPDATE threads SET reminded_at = ?1, woke_at = ?1
                     WHERE account_id = ?2 AND thread_key = ?3",
                    params![now_ms, account_id, thread_key],
                )?;
                fired.push(FiredReminder {
                    account_id,
                    thread_key,
                });
            }
            tx.commit()?;
            Ok(fired)
        })
    }

    /// Queries all active future `Snooze`s (`wake_at > now_ms`) and `Reminder`s (`due_at > now_ms`),
    /// resolving `Thread` metadata (with `Outbox` fallback for unsynced sent messages), sorted by
    /// `due_at_ms` ascending and truncated to `limit`.
    pub fn list_future_scheduled_alerts(
        &self,
        now_ms: i64,
        limit: usize,
    ) -> Result<Vec<ScheduledAlert>, StoreError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        self.with_reader(move |conn| {
            let mut alerts = Vec::new();
            {
                let mut stmt = conn.prepare_cached(
                    "SELECT s.account_id, s.thread_key, s.wake_at, coalesce(t.subject, ''), coalesce(t.from_label, '')
                     FROM snoozes s
                     LEFT JOIN threads t
                       ON t.account_id = s.account_id AND t.thread_key = s.thread_key
                     WHERE s.wake_at > ?1
                     ORDER BY s.wake_at ASC, s.account_id ASC, s.thread_key ASC",
                )?;
                let rows = stmt.query_map(params![now_ms], |r| {
                    let account_id: String = r.get(0)?;
                    let raw_thread_key: String = r.get(1)?;
                    let full_key = thread_row_key(&account_id, &raw_thread_key);
                    Ok(ScheduledAlert {
                        kind: ScheduledAlertKind::Snooze,
                        account_id,
                        target_id: full_key.clone(),
                        thread_key: Some(full_key),
                        due_at_ms: r.get(2)?,
                        subject: r.get(3)?,
                        participant: r.get(4)?,
                    })
                })?;
                for row in rows {
                    alerts.push(row?);
                }
            }

            {
                let mut stmt = conn.prepare_cached(
                    "SELECT id, account_id, message_id, due_at
                     FROM reminders
                     WHERE due_at > ?1
                     ORDER BY due_at ASC, id ASC",
                )?;
                let rem_rows = stmt.query_map(params![now_ms], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)?,
                    ))
                })?;
                for row in rem_rows {
                    let (_id, account_id, message_id, due_at_ms) = row?;
                    let (thread_key, subject, participant) =
                        resolve_reminder_metadata(conn, &account_id, &message_id)?;
                    let norm_msg_id = message_id.trim().trim_matches(|c| c == '<' || c == '>');
                    let target_id = thread_row_key(&account_id, norm_msg_id);
                    alerts.push(ScheduledAlert {
                        kind: ScheduledAlertKind::Reminder,
                        account_id,
                        target_id,
                        thread_key,
                        due_at_ms,
                        subject,
                        participant,
                    });
                }
            }

            alerts.sort_by(|a, b| {
                a.due_at_ms
                    .cmp(&b.due_at_ms)
                    .then_with(|| a.target_id.cmp(&b.target_id))
            });
            alerts.truncate(limit);
            Ok(alerts)
        })
    }
}

fn resolve_reminder_metadata(
    conn: &Connection,
    account_id: &str,
    message_id: &str,
) -> rusqlite::Result<(Option<String>, String, String)> {
    let from_messages: Option<(String, String, String)> = conn
        .query_row(
            "SELECT m.thread_key, coalesce(nullif(t.subject, ''), m.subject), coalesce(t.from_label, '')
             FROM messages m
             LEFT JOIN threads t
               ON t.account_id = m.account_id AND t.thread_key = m.thread_key
             WHERE m.account_id = ?1
               AND (m.message_id = ?2 OR trim(m.message_id, '<>') = trim(?2, '<>'))
             ORDER BY m.date ASC, m.id ASC
             LIMIT 1",
            params![account_id, message_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    if let Some((raw_thread_key, subject, participant)) = from_messages {
        return Ok((
            Some(thread_row_key(account_id, &raw_thread_key)),
            subject,
            participant,
        ));
    }

    let outbox_json: Option<String> = conn
        .query_row(
            "SELECT message_json
             FROM outbox
             WHERE account_id = ?1
               AND (message_id = ?2 OR trim(message_id, '<>') = trim(?2, '<>'))
             ORDER BY id DESC
             LIMIT 1",
            params![account_id, message_id],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(json) = outbox_json
        && let Ok(msg) = serde_json::from_str::<OutgoingMessage>(&json)
    {
        let participant = outbox_recipient_summary(&msg);
        let parent_key = resolve_reply_thread_key(conn, account_id, &msg)?
            .map(|raw| thread_row_key(account_id, &raw));
        return Ok((parent_key, msg.subject, participant));
    }

    Ok((None, String::new(), String::new()))
}

fn outbox_recipient_summary(msg: &OutgoingMessage) -> String {
    let first = msg.to.first().or_else(|| msg.cc.first());
    first
        .map(|addr| addr.label().trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_default()
}

fn resolve_reply_thread_key(
    conn: &Connection,
    account_id: &str,
    msg: &OutgoingMessage,
) -> rusqlite::Result<Option<String>> {
    let candidates = msg
        .in_reply_to
        .iter()
        .chain(msg.references.iter().flatten());
    for raw_ref in candidates {
        let trimmed = raw_ref.trim();
        if trimmed.is_empty() {
            continue;
        }
        let via_msg: Option<String> = conn
            .query_row(
                "SELECT thread_key FROM messages
                 WHERE account_id = ?1
                   AND (message_id = ?2 OR trim(message_id, '<>') = trim(?2, '<>'))
                 ORDER BY date ASC, id ASC
                 LIMIT 1",
                params![account_id, trimmed],
                |r| r.get(0),
            )
            .optional()?;
        if via_msg.is_some() {
            return Ok(via_msg);
        }
        let bracketed = format!("<{}>", trimmed.trim_matches(|c| c == '<' || c == '>'));
        let via_refs: Option<String> = conn
            .query_row(
                "SELECT thread_key FROM thread_refs
                 WHERE account_id = ?1 AND (message_id = ?2 OR message_id = ?3)
                 LIMIT 1",
                params![account_id, trimmed, bracketed],
                |r| r.get(0),
            )
            .optional()?;
        if via_refs.is_some() {
            return Ok(via_refs);
        }
    }
    Ok(None)
}

fn has_external_reply_after(
    conn: &Connection,
    account_id: &str,
    thread_key: &str,
    sent_id: i64,
    after_date: i64,
    mine: &HashSet<String>,
) -> rusqlite::Result<bool> {
    let mut stmt = conn.prepare_cached(
        "SELECT from_json FROM messages
         WHERE account_id = ?1 AND thread_key = ?2
           AND (date > ?3 OR (date = ?3 AND id > ?4))
           AND from_json IS NOT NULL",
    )?;
    let rows = stmt.query_map(params![account_id, thread_key, after_date, sent_id], |r| {
        r.get::<_, String>(0)
    })?;
    for row in rows {
        let json = row?;
        if let Ok(addr) = serde_json::from_str::<Address>(&json)
            && !mine.contains(&addr.address.to_ascii_lowercase())
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn cancel_answered_reminders_tx(
    conn: &Connection,
    account_id: &str,
    touched: &BTreeSet<String>,
    mine: &HashSet<String>,
) -> rusqlite::Result<()> {
    if touched.is_empty() {
        return Ok(());
    }
    let has_reminders: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM reminders WHERE account_id = ?1)",
            params![account_id],
            |r| r.get::<_, i64>(0),
        )
        .map(|v| v != 0)?;
    if !has_reminders {
        return Ok(());
    }

    let mut stmt = conn.prepare_cached(
        "SELECT r.id, m.id, m.date
         FROM reminders r
         JOIN messages m
           ON m.account_id = r.account_id
          AND (m.message_id = r.message_id OR trim(m.message_id, '<>') = trim(r.message_id, '<>'))
         WHERE r.account_id = ?1 AND m.thread_key = ?2",
    )?;
    let mut to_delete = Vec::new();
    for thread_key in touched {
        let rows = stmt.query_map(params![account_id, thread_key], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?;
        for row in rows {
            let (rem_id, sent_id, sent_date) = row?;
            if has_external_reply_after(conn, account_id, thread_key, sent_id, sent_date, mine)? {
                to_delete.push(rem_id);
            }
        }
    }
    for rem_id in to_delete {
        conn.execute("DELETE FROM reminders WHERE id = ?1", params![rem_id])?;
    }
    Ok(())
}

pub(super) fn drop_snoozes_for_tx(conn: &Connection, change_ids: &[i64]) -> rusqlite::Result<()> {
    if change_ids.is_empty() {
        return Ok(());
    }
    let rows: Vec<(String, String, String)> = {
        let mut stmt =
            conn.prepare_cached("SELECT account_id, thread_key, change_ids_json FROM snoozes")?;
        let mapped = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        mapped.collect::<rusqlite::Result<_>>()?
    };
    for (account_id, thread_key, ids_json) in rows {
        let ids: Vec<i64> = serde_json::from_str(&ids_json).unwrap_or_default();
        if ids.iter().any(|id| change_ids.contains(id)) {
            conn.execute(
                "DELETE FROM snoozes WHERE account_id = ?1 AND thread_key = ?2",
                params![account_id, thread_key],
            )?;
        }
    }
    Ok(())
}
