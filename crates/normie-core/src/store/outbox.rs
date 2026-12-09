//! Drafts and the outgoing `Outbox`: send queue, retries, and server draft cleanup.

use crate::domain::{
    AccountId, DraftContent, DraftDeletion, DraftSummary, DraftToSync, OutboxItem, OutboxState,
    OutgoingMessage, generate_message_id,
};
use crate::store::actor::{Store, StoreError};
use rusqlite::{Connection, OptionalExtension, params};

impl Store {
    /// Enqueues an outgoing message in the `Outbox` for `send_at_ms` (after undo window or `Send Later`),
    /// and registers any attached `Reminder` (`message.remind_at`) in `reminders`.
    pub fn enqueue_outbox(
        &self,
        message: &OutgoingMessage,
        message_id: &str,
        send_at_ms: i64,
        now_ms: i64,
    ) -> Result<i64, StoreError> {
        let account_id = message.account_id.clone();
        let message_id = message_id.to_string();
        let remind_at = message.remind_at;
        let message_json = serde_json::to_string(message)
            .map_err(|e| StoreError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, e)))?;
        self.with_writer(move |conn| {
            let tx = conn.transaction()?;
            tx.execute(
                "INSERT INTO outbox(account_id, message_id, message_json, send_at, state, created_at)
                 VALUES (?1, ?2, ?3, ?4, 'queued', ?5)",
                params![account_id, message_id, message_json, send_at_ms, now_ms],
            )?;
            let id = tx.last_insert_rowid();
            if let Some(due_at) = remind_at {
                tx.execute(
                    "INSERT INTO reminders(account_id, message_id, due_at) VALUES (?1, ?2, ?3)",
                    params![account_id, message_id, due_at],
                )?;
            }
            tx.commit()?;
            Ok(id)
        })
    }

    /// Lists all `Outbox` items ordered by earliest `send_at`, then `id`.
    pub fn list_outbox(&self) -> Result<Vec<OutboxItem>, StoreError> {
        self.with_reader(|conn| query_outbox(conn, None))
    }

    /// Lists due `'queued'` `Outbox` items (`send_at <= now_ms`), ordered earliest first.
    pub fn due_outbox(&self, now_ms: i64) -> Result<Vec<OutboxItem>, StoreError> {
        self.with_reader(move |conn| query_outbox(conn, Some(now_ms)))
    }

    /// Returns the earliest `send_at` timestamp (ms) among `'queued'` `Outbox` items.
    pub fn next_outbox_send_at(&self) -> Result<Option<i64>, StoreError> {
        self.with_reader(|conn| {
            conn.query_row(
                "SELECT min(send_at) FROM outbox WHERE state = 'queued'",
                [],
                |r| r.get(0),
            )
        })
    }

    /// Cancels an `Outbox` item (`'queued'` or `'failed'`) and returns its [`OutgoingMessage`]
    /// so it can be reopened in the Composer. Returns `None` if already `'sending'` or missing.
    pub fn cancel_outbox_item(&self, id: i64) -> Result<Option<OutgoingMessage>, StoreError> {
        self.with_writer(move |conn| {
            let tx = conn.transaction()?;
            let row: Option<(String, String)> = tx
                .query_row(
                    "SELECT message_json, message_id FROM outbox WHERE id = ?1 AND state IN ('queued', 'failed')",
                    params![id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((json, message_id)) = row else {
                return Ok(None);
            };
            let msg: OutgoingMessage = serde_json::from_str(&json).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    0,
                    rusqlite::types::Type::Text,
                    Box::new(e),
                )
            })?;
            tx.execute("DELETE FROM outbox WHERE id = ?1", params![id])?;
            tx.execute(
                "DELETE FROM reminders WHERE message_id = ?1",
                params![message_id],
            )?;
            tx.commit()?;
            Ok(Some(msg))
        })
    }

    /// Atomically marks a `'queued'` `Outbox` item as `'sending'`. Returns `false` if already
    /// `'sending'`, `'failed'`, or cancelled.
    pub fn mark_outbox_sending(&self, id: i64) -> Result<bool, StoreError> {
        self.with_writer(move |conn| {
            let changed = conn.execute(
                "UPDATE outbox SET state = 'sending' WHERE id = ?1 AND state = 'queued'",
                params![id],
            )?;
            Ok(changed > 0)
        })
    }

    /// Deletes a successfully delivered `Outbox` item.
    pub fn mark_outbox_sent(&self, id: i64) -> Result<(), StoreError> {
        self.with_writer(move |conn| {
            conn.execute("DELETE FROM outbox WHERE id = ?1", params![id])?;
            Ok(())
        })
    }

    /// Records a failed SMTP send attempt.
    ///
    /// Permanent rejections (`permanent == true`) or reaching `max_attempts` transition the row to
    /// `'failed'` (returning `true`); transient failures increment `attempts` and return to
    /// `'queued'` for retry (returning `false`).
    pub fn mark_outbox_failed(
        &self,
        id: i64,
        error: &str,
        permanent: bool,
        max_attempts: i64,
    ) -> Result<bool, StoreError> {
        let error = error.to_string();
        let max_attempts = max_attempts.max(1);
        self.with_writer(move |conn| {
            let tx = conn.transaction()?;
            let current_attempts: Option<i64> = tx
                .query_row(
                    "SELECT attempts FROM outbox WHERE id = ?1",
                    params![id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(prev_attempts) = current_attempts else {
                return Ok(false);
            };
            let next_attempts = prev_attempts + 1;
            let gave_up = permanent || next_attempts >= max_attempts;
            let next_state = if gave_up {
                OutboxState::Failed.as_str()
            } else {
                OutboxState::Queued.as_str()
            };
            tx.execute(
                "UPDATE outbox SET attempts = ?1, last_error = ?2, state = ?3 WHERE id = ?4",
                params![next_attempts, error, next_state, id],
            )?;
            tx.commit()?;
            Ok(gave_up)
        })
    }

    // --- Drafts

    /// Saves a draft (inserting when `id` is `None` or missing; updating otherwise). Returns its id.
    pub fn save_draft(
        &self,
        id: Option<i64>,
        content: &DraftContent,
        now_ms: i64,
    ) -> Result<i64, StoreError> {
        let account_id = content.account_id.clone();
        let content_json = serde_json::to_string(content)
            .map_err(|e| StoreError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, e)))?;
        self.with_writer(move |conn| {
            if let Some(draft_id) = id {
                let updated = conn.execute(
                    "UPDATE drafts SET account_id = ?1, content_json = ?2, updated_at = ?3 WHERE id = ?4",
                    params![account_id, content_json, now_ms, draft_id],
                )?;
                if updated > 0 {
                    return Ok(draft_id);
                }
            }
            conn.execute(
                "INSERT INTO drafts(account_id, content_json, updated_at) VALUES (?1, ?2, ?3)",
                params![account_id, content_json, now_ms],
            )?;
            Ok(conn.last_insert_rowid())
        })
    }

    /// Lists saved drafts newest first for the Command Palette.
    pub fn list_drafts(&self) -> Result<Vec<DraftSummary>, StoreError> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT id, account_id, content_json, updated_at FROM drafts ORDER BY updated_at DESC, id DESC",
            )?;
            let rows = stmt.query_map([], |r| {
                let id: i64 = r.get(0)?;
                let account_id: String = r.get(1)?;
                let content_json: String = r.get(2)?;
                let updated_at: i64 = r.get(3)?;
                let content: DraftContent = serde_json::from_str(&content_json).unwrap_or_default();
                Ok(DraftSummary {
                    id,
                    account_id,
                    subject: content.subject,
                    to: content.to,
                    updated_at,
                })
            })?;
            rows.collect()
        })
    }

    /// Returns the full [`DraftContent`] for `id`, if it still exists.
    pub fn get_draft(&self, id: i64) -> Result<Option<DraftContent>, StoreError> {
        self.with_reader(move |conn| {
            let content_json: Option<String> = conn
                .query_row(
                    "SELECT content_json FROM drafts WHERE id = ?1",
                    params![id],
                    |r| r.get(0),
                )
                .optional()?;
            content_json
                .map(|json| {
                    serde_json::from_str(&json).map_err(|e| {
                        rusqlite::Error::FromSqlConversionFailure(
                            0,
                            rusqlite::types::Type::Text,
                            Box::new(e),
                        )
                    })
                })
                .transpose()
        })
    }

    /// Deletes a local draft and queues its synced server copy (if any) for `UID EXPUNGE`.
    ///
    /// Returns `Some(account_id)` when a server deletion was queued so background Drafts sync can
    /// tidy the server mailbox.
    pub fn delete_draft(&self, id: i64) -> Result<Option<AccountId>, StoreError> {
        self.with_writer(move |conn| {
            let tx = conn.transaction()?;
            let existing: Option<(String, Option<String>, Option<i64>)> = tx
                .query_row(
                    "SELECT account_id, server_mailbox, server_uid FROM drafts WHERE id = ?1",
                    params![id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let Some((account_id, server_mailbox, server_uid)) = existing else {
                return Ok(None);
            };
            tx.execute("DELETE FROM drafts WHERE id = ?1", params![id])?;
            let queued_account = if let (Some(mailbox), Some(uid)) = (server_mailbox, server_uid)
                && uid > 0
            {
                tx.execute(
                    "INSERT INTO draft_deletions(account_id, mailbox, uid) VALUES (?1, ?2, ?3)",
                    params![account_id, mailbox, uid],
                )?;
                Some(account_id)
            } else {
                None
            };
            tx.commit()?;
            Ok(queued_account)
        })
    }

    /// Lists drafts for `account_id` whose latest edit (`updated_at`) has not yet synced to the server.
    pub fn drafts_to_sync(&self, account_id: &str) -> Result<Vec<DraftToSync>, StoreError> {
        let account_id = account_id.to_string();
        self.with_reader(move |conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT id, content_json, updated_at FROM drafts WHERE account_id = ?1 AND updated_at > synced_at ORDER BY id ASC",
            )?;
            let rows = stmt.query_map(params![account_id], |r| {
                let id: i64 = r.get(0)?;
                let content_json: String = r.get(1)?;
                let updated_at: i64 = r.get(2)?;
                let content: DraftContent = serde_json::from_str(&content_json).map_err(|e| {
                    rusqlite::Error::FromSqlConversionFailure(
                        1,
                        rusqlite::types::Type::Text,
                        Box::new(e),
                    )
                })?;
                let from_addr = content
                    .from
                    .as_ref()
                    .map(|a| a.address.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("draft@normie.local");
                let message_id = generate_message_id(from_addr, updated_at, id.max(0) as u64);
                Ok(DraftToSync {
                    id,
                    updated_at,
                    message_id,
                    content,
                })
            })?;
            rows.collect()
        })
    }

    /// Records that version `updated_at` of draft `id` was appended to `mailbox` at `uid`.
    ///
    /// Queues any previous server copy (`server_uid != uid`) — or `uid` itself if the local draft
    /// was already sent or discarded while the `APPEND` was in flight — for deletion.
    pub fn mark_draft_synced(
        &self,
        id: i64,
        account_id: &str,
        updated_at: i64,
        mailbox: &str,
        uid: Option<u32>,
    ) -> Result<(), StoreError> {
        let account_id = account_id.to_string();
        let mailbox = mailbox.to_string();
        let uid_i64 = uid.filter(|&u| u > 0).map(i64::from);
        self.with_writer(move |conn| {
            let tx = conn.transaction()?;
            let existing: Option<(Option<String>, Option<i64>)> = tx
                .query_row(
                    "SELECT server_mailbox, server_uid FROM drafts WHERE id = ?1",
                    params![id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((prev_mailbox, prev_uid)) = existing else {
                if let Some(u) = uid_i64 {
                    tx.execute(
                        "INSERT INTO draft_deletions(account_id, mailbox, uid) VALUES (?1, ?2, ?3)",
                        params![account_id, mailbox, u],
                    )?;
                }
                tx.commit()?;
                return Ok(());
            };
            if let (Some(pm), Some(pu)) = (prev_mailbox, prev_uid)
                && pu > 0
                && (pm != mailbox || Some(pu) != uid_i64)
            {
                tx.execute(
                    "INSERT INTO draft_deletions(account_id, mailbox, uid) VALUES (?1, ?2, ?3)",
                    params![account_id, pm, pu],
                )?;
            }
            tx.execute(
                "UPDATE drafts SET synced_at = max(synced_at, ?1), server_mailbox = ?2, server_uid = ?3 WHERE id = ?4",
                params![updated_at, mailbox, uid_i64, id],
            )?;
            tx.commit()?;
            Ok(())
        })
    }

    /// Lists server draft copies waiting to be expunged for `account_id`.
    pub fn draft_deletions(&self, account_id: &str) -> Result<Vec<DraftDeletion>, StoreError> {
        let account_id = account_id.to_string();
        self.with_reader(move |conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT id, account_id, mailbox, uid FROM draft_deletions WHERE account_id = ?1 ORDER BY id ASC",
            )?;
            let rows = stmt.query_map(params![account_id], |r| {
                let uid_i64: i64 = r.get(3)?;
                Ok(DraftDeletion {
                    id: r.get(0)?,
                    account_id: r.get(1)?,
                    mailbox: r.get(2)?,
                    uid: uid_i64.max(0) as u32,
                })
            })?;
            rows.collect()
        })
    }

    /// Removes a completed server draft deletion entry from `draft_deletions`.
    pub fn mark_draft_deleted(&self, deletion_id: i64) -> Result<(), StoreError> {
        self.with_writer(move |conn| {
            conn.execute(
                "DELETE FROM draft_deletions WHERE id = ?1",
                params![deletion_id],
            )?;
            Ok(())
        })
    }
}

fn query_outbox(
    conn: &Connection,
    due_before_ms: Option<i64>,
) -> rusqlite::Result<Vec<OutboxItem>> {
    let sql = if due_before_ms.is_some() {
        "SELECT id, account_id, message_id, message_json, send_at, state, attempts, last_error, created_at
         FROM outbox WHERE state = 'queued' AND send_at <= ?1 ORDER BY send_at ASC, id ASC"
    } else {
        "SELECT id, account_id, message_id, message_json, send_at, state, attempts, last_error, created_at
         FROM outbox ORDER BY send_at ASC, id ASC"
    };
    let mut stmt = conn.prepare_cached(sql)?;
    let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<OutboxItem> {
        let id: i64 = r.get(0)?;
        let account_id: String = r.get(1)?;
        let message_id: String = r.get(2)?;
        let message_json: String = r.get(3)?;
        let send_at: i64 = r.get(4)?;
        let state_str: String = r.get(5)?;
        let attempts: i64 = r.get(6)?;
        let last_error: Option<String> = r.get(7)?;
        let created_at: i64 = r.get(8)?;
        let message: OutgoingMessage = serde_json::from_str(&message_json).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(3, rusqlite::types::Type::Text, Box::new(e))
        })?;
        let state = OutboxState::parse(&state_str).unwrap_or(OutboxState::Queued);
        Ok(OutboxItem {
            id,
            account_id,
            message_id,
            message,
            send_at,
            state,
            attempts,
            last_error,
            created_at,
        })
    };
    let rows = if let Some(cutoff) = due_before_ms {
        stmt.query_map(params![cutoff], map_row)?
    } else {
        stmt.query_map([], map_row)?
    };
    rows.collect()
}
