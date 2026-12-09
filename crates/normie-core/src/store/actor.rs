//! SQLite WAL single-writer actor and read-only worker connection with idle memory shrink.

use crate::domain::{
    AccountId, AccountKind, Address, AttachmentInfo, ChangeResult, DraftContent, DraftDeletion,
    DraftSummary, DraftToSync, FLAGGED_FLAG, FlagChange, INBOX_LABEL, LabelSet, Mailbox,
    MailboxRole, MessageEdit, OutboxItem, OutboxState, OutgoingMessage, PendingChange,
    PendingStatus, RemoteHeader, RowTags, SEEN_FLAG, SNOOZED_LABEL, SyncState, TRASH_LABEL,
    ThreadAction, ThreadMessage, ThreadRow, generate_message_id, parse_thread_key, thread_row_key,
};
use crate::mime::{
    AttachmentContent, ParsedBody, extract_attachment_content, extract_attachments,
    parse_message_body, parse_original_from_raw, resolve_cid_images,
};
use crate::reply::Original;
use crate::search::{ParsedSearchQuery, parse_search_query};
use crate::store::migrations::{SchemaError, apply_migrations};
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params, params_from_iter};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::Duration;
use thiserror::Error;

const DEFAULT_IDLE_SHRINK: Duration = Duration::from_secs(5);
/// How long a `Delete` waits in `pending_changes` before server replay so `Undo` (`z`) can cancel it.
pub const DELETE_HOLD_MS: i64 = 10_000;
/// Number of permanent server rejections (`NO`/`BAD`) before a queued edit is rolled back locally.
pub const MAX_REJECTIONS: i64 = 3;
/// Number of applied/undone rows retained for `Undo` (`z`) history.
const KEEP_APPLIED: i64 = 500;

const ROW_COLS: &str = "t.account_id, t.thread_key, t.subject, t.from_label, t.last_date, t.snippet, \
    t.unread, t.starred, t.count, t.is_list, t.sender, t.labels_json, t.woke_at, \
    t.sender in (select address from vip) vip, \
    t.sender in (select address from contacts where sent_count > 0) known, \
    exists (select 1 from muted_threads m where m.account_id = t.account_id and m.thread_key = t.thread_key) muted";

/// Configuration for opening a [`Store`].
#[derive(Debug, Clone, Copy)]
pub struct StoreConfig {
    /// Duration of query idle after which reader and writer run `PRAGMA shrink_memory`.
    pub idle_shrink_after: Duration,
}

impl Default for StoreConfig {
    fn default() -> Self {
        Self {
            idle_shrink_after: DEFAULT_IDLE_SHRINK,
        }
    }
}

/// Server coordinates (`account_id`, `mailbox`, `uid`) for a stored message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageLocator {
    pub id: i64,
    pub account_id: String,
    pub mailbox: String,
    pub uid: u32,
}

/// Runtime PRAGMA and memory-shrink diagnostics for a [`Store`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreStats {
    pub journal_mode: String,
    pub foreign_keys_enabled: bool,
    pub synchronous_mode: i64,
    pub writer_shrink_count: u64,
    pub reader_shrink_count: u64,
}

/// Raw RFC 5322 message body + extracted plain text to store for a synced message UID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BodyInput {
    pub uid: u32,
    pub raw: Vec<u8>,
    pub text: String,
}

/// A batch of header, flag-delta, and vanished-UID changes for one mailbox.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ApplyChangesBatch {
    pub state: Option<SyncState>,
    pub reset: bool,
    pub headers: Vec<RemoteHeader>,
    pub flag_changes: Vec<FlagChange>,
    pub vanished: Vec<u32>,
}

/// Summary returned by [`Store::apply_changes`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ApplyChangesResult {
    pub inbox_changed: bool,
    pub arrived_threads: Vec<String>,
    pub replay_needed: bool,
}

/// Summary returned by [`Store::record_action`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RecordActionResult {
    pub changes: Vec<PendingChange>,
    pub inbox_changed: bool,
}

/// Summary returned by [`Store::undo_changes`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UndoResult {
    pub accounts: Vec<AccountId>,
    pub inbox_changed: bool,
    pub undone: bool,
}

/// Summary returned by [`Store::rollback_change`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RollbackResult {
    pub account_id: AccountId,
    pub thread_key: String,
    pub subject: String,
    pub inbox_changed: bool,
}

/// Summary returned by [`Store::put_bodies`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PutBodiesResult {
    pub thread_keys: Vec<String>,
    pub inbox_changed: bool,
}

/// A snoozed `Thread` whose `wake_at` timestamp has arrived.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DueSnooze {
    pub account_id: AccountId,
    pub thread_key: String,
    pub wake_at: i64,
}

/// A `Reminder` entry persisted in `reminders`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReminderItem {
    pub id: i64,
    pub account_id: AccountId,
    pub message_id: String,
    pub due_at: i64,
}

/// A `Reminder` that resurfaced its `Thread` into the Inbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FiredReminder {
    pub account_id: AccountId,
    pub thread_key: String,
}

/// Errors produced by [`Store`] operations.
#[derive(Debug, Error)]
pub enum StoreError {
    #[error(transparent)]
    Schema(#[from] SchemaError),
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("sqlite actor channel disconnected")]
    ActorDisconnected,
}

type WriteTask = Box<dyn FnOnce(&mut Connection) + Send>;
type ReadTask = Box<dyn FnOnce(&Connection) + Send>;

#[derive(Clone)]
struct SharedShrinkCounters {
    writer: Arc<AtomicU64>,
    reader: Arc<AtomicU64>,
}

/// Thread-safe handle to Normie's SQLite store.
///
/// Enforces single-writer serialization on a dedicated writer thread and non-blocking reads on a
/// dedicated read-only worker connection (`journal_mode = WAL`, `foreign_keys = ON`,
/// `synchronous = NORMAL`), shrinking SQLite's page cache after 5s of idle.
#[derive(Clone)]
pub struct Store {
    inner: Arc<StoreInner>,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store").finish_non_exhaustive()
    }
}

struct StoreInner {
    writer_tx: Sender<ActorMsg<WriteTask>>,
    reader_tx: Sender<ActorMsg<ReadTask>>,
    shrink_counters: SharedShrinkCounters,
    handles: std::sync::Mutex<Option<(JoinHandle<()>, JoinHandle<()>)>>,
}

enum ActorMsg<F> {
    Run(F),
    Shutdown,
}

impl Drop for StoreInner {
    fn drop(&mut self) {
        let _ = self.writer_tx.send(ActorMsg::Shutdown);
        let _ = self.reader_tx.send(ActorMsg::Shutdown);
        if let Ok(mut guard) = self.handles.lock()
            && let Some((w, r)) = guard.take()
        {
            let _ = w.join();
            let _ = r.join();
        }
    }
}

impl Store {
    /// Opens (or creates) the SQLite database at `path` with default [`StoreConfig`].
    pub fn open(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        Self::open_with_config(path, StoreConfig::default())
    }

    /// Opens (or creates) the SQLite database at `path` with explicit [`StoreConfig`].
    pub fn open_with_config(
        path: impl AsRef<Path>,
        config: StoreConfig,
    ) -> Result<Self, StoreError> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }

        let shrink_counters = SharedShrinkCounters {
            writer: Arc::new(AtomicU64::new(0)),
            reader: Arc::new(AtomicU64::new(0)),
        };

        let (writer_tx, writer_rx) = mpsc::channel::<ActorMsg<WriteTask>>();
        let (init_tx, init_rx) = mpsc::sync_channel::<Result<(), StoreError>>(1);
        let writer_path = path.clone();
        let writer_counter = Arc::clone(&shrink_counters.writer);
        let idle = config.idle_shrink_after;

        let writer_handle = std::thread::Builder::new()
            .name("normie-sqlite-writer".to_string())
            .spawn(move || {
                let mut conn = match open_writer_connection(&writer_path) {
                    Ok(c) => {
                        let _ = init_tx.send(Ok(()));
                        c
                    }
                    Err(err) => {
                        let _ = init_tx.send(Err(err));
                        return;
                    }
                };
                run_actor_loop(writer_rx, idle, &writer_counter, &mut conn, |c, task| {
                    task(c);
                });
            })?;

        match init_rx.recv() {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                let _ = writer_handle.join();
                return Err(err);
            }
            Err(_) => {
                let _ = writer_handle.join();
                return Err(StoreError::ActorDisconnected);
            }
        }

        let (reader_tx, reader_rx) = mpsc::channel::<ActorMsg<ReadTask>>();
        let (r_init_tx, r_init_rx) = mpsc::sync_channel::<Result<(), StoreError>>(1);
        let reader_counter = Arc::clone(&shrink_counters.reader);

        let reader_handle = std::thread::Builder::new()
            .name("normie-sqlite-reader".to_string())
            .spawn(move || {
                let mut conn = match open_reader_connection(&path) {
                    Ok(c) => {
                        let _ = r_init_tx.send(Ok(()));
                        c
                    }
                    Err(err) => {
                        let _ = r_init_tx.send(Err(err));
                        return;
                    }
                };
                run_actor_loop(reader_rx, idle, &reader_counter, &mut conn, |c, task| {
                    task(c);
                });
            })?;

        match r_init_rx.recv() {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                let _ = writer_tx.send(ActorMsg::Shutdown);
                let _ = writer_handle.join();
                let _ = reader_handle.join();
                return Err(err);
            }
            Err(_) => {
                let _ = writer_tx.send(ActorMsg::Shutdown);
                let _ = writer_handle.join();
                let _ = reader_handle.join();
                return Err(StoreError::ActorDisconnected);
            }
        }

        Ok(Self {
            inner: Arc::new(StoreInner {
                writer_tx,
                reader_tx,
                shrink_counters,
                handles: std::sync::Mutex::new(Some((writer_handle, reader_handle))),
            }),
        })
    }

    /// Gracefully shuts down both writer and reader actor threads.
    pub fn close(self) -> Result<(), StoreError> {
        drop(self);
        Ok(())
    }

    /// Runs a serialized write closure on the dedicated writer actor thread.
    pub fn with_writer<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Connection) -> rusqlite::Result<T> + Send + 'static,
    ) -> Result<T, StoreError> {
        let (tx, rx) = mpsc::sync_channel::<rusqlite::Result<T>>(1);
        let task: WriteTask = Box::new(move |conn| {
            let _ = tx.send(f(conn));
        });
        self.inner
            .writer_tx
            .send(ActorMsg::Run(task))
            .map_err(|_| StoreError::ActorDisconnected)?;
        rx.recv()
            .map_err(|_| StoreError::ActorDisconnected)?
            .map_err(StoreError::Sqlite)
    }

    /// Convenience alias for tests running custom SQL against the serialized writer actor.
    pub fn with_writer_for_test<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Connection) -> rusqlite::Result<T> + Send + 'static,
    ) -> Result<T, StoreError> {
        self.with_writer(f)
    }

    /// Runs a read-only closure on the dedicated reader worker connection.
    pub fn with_reader<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Connection) -> rusqlite::Result<T> + Send + 'static,
    ) -> Result<T, StoreError> {
        let (tx, rx) = mpsc::sync_channel::<rusqlite::Result<T>>(1);
        let task: ReadTask = Box::new(move |conn| {
            let _ = tx.send(f(conn));
        });
        self.inner
            .reader_tx
            .send(ActorMsg::Run(task))
            .map_err(|_| StoreError::ActorDisconnected)?;
        rx.recv()
            .map_err(|_| StoreError::ActorDisconnected)?
            .map_err(StoreError::Sqlite)
    }

    /// Returns the stored `PRAGMA user_version`.
    pub fn schema_version(&self) -> Result<i64, StoreError> {
        self.with_reader(|conn| conn.pragma_query_value(None, "user_version", |r| r.get(0)))
    }

    /// Returns active PRAGMA settings and idle shrink counts.
    pub fn stats(&self) -> Result<StoreStats, StoreError> {
        let (journal_mode, foreign_keys_enabled, synchronous_mode) = self.with_writer(|conn| {
            let jm: String = conn.pragma_query_value(None, "journal_mode", |r| r.get(0))?;
            let fk: i64 = conn.pragma_query_value(None, "foreign_keys", |r| r.get(0))?;
            let sync: i64 = conn.pragma_query_value(None, "synchronous", |r| r.get(0))?;
            Ok((jm, fk == 1, sync))
        })?;
        Ok(StoreStats {
            journal_mode,
            foreign_keys_enabled,
            synchronous_mode,
            writer_shrink_count: self.inner.shrink_counters.writer.load(Ordering::Relaxed),
            reader_shrink_count: self.inner.shrink_counters.reader.load(Ordering::Relaxed),
        })
    }

    /// Upserts an [`Account`](crate::domain::Account) row in SQLite.
    pub fn upsert_account(
        &self,
        id: &str,
        kind: AccountKind,
        email: &str,
    ) -> Result<(), StoreError> {
        let id = id.to_string();
        let kind_str = match kind {
            AccountKind::Gmail => "gmail",
            AccountKind::Imap => "imap",
            AccountKind::Fake => "fake",
        };
        let email = email.to_string();
        self.with_writer(move |conn| {
            conn.execute(
                "INSERT INTO accounts(id, kind, email) VALUES (?1, ?2, ?3)
                 ON CONFLICT(id) DO UPDATE SET kind = excluded.kind, email = excluded.email",
                params![id, kind_str, email],
            )?;
            Ok(())
        })
    }

    /// Removes all local SQLite state for `account_id` (matching `Store.removeAccount` in `store.ts`).
    pub fn remove_account(&self, account_id: &str) -> Result<(), StoreError> {
        let account_id = account_id.to_string();
        self.with_writer(move |conn| {
            let tx = conn.transaction()?;
            tx.execute(
                "DELETE FROM bodies WHERE message_id IN (SELECT id FROM messages WHERE account_id = ?1)",
                params![account_id],
            )?;
            for table in [
                "threads",
                "messages",
                "mailboxes",
                "pending_changes",
                "muted_threads",
                "outbox",
                "drafts",
                "draft_deletions",
                "thread_refs",
                "identities",
                "snoozes",
                "reminders",
            ] {
                tx.execute(
                    &format!("DELETE FROM {table} WHERE account_id = ?1"),
                    params![account_id],
                )?;
            }
            tx.execute("DELETE FROM accounts WHERE id = ?1", params![account_id])?;
            tx.commit()?;
            Ok(())
        })
    }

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

    /// Marks a `Thread` as [`Done`](crate::domain::ThreadAction::Done) locally (`in_inbox = 0`).
    /// Returns `true` if a row was updated out of the inbox.
    pub fn mark_done(&self, account_id: &str, thread_key: &str) -> Result<bool, StoreError> {
        let account_id = account_id.to_string();
        let thread_key = thread_key.to_string();
        self.with_writer(move |conn| {
            let tx = conn.transaction()?;
            let changed = tx.execute(
                "UPDATE threads SET in_inbox = 0, reminded_at = NULL
                 WHERE account_id = ?1 AND thread_key = ?2 AND (in_inbox = 1 OR reminded_at IS NOT NULL)",
                params![account_id, thread_key],
            )?;
            tx.execute(
                "UPDATE messages SET in_inbox = 0
                 WHERE account_id = ?1 AND thread_key = ?2 AND in_inbox = 1",
                params![account_id, thread_key],
            )?;
            tx.commit()?;
            Ok(changed > 0)
        })
    }

    /// Records a triage action on a `Thread` (`accountId:threadKey`), mutating SQLite
    /// optimistically and queueing server replay edits in `pending_changes`.
    pub fn record_action(
        &self,
        key: &str,
        action: &ThreadAction,
        now_ms: i64,
        hold_ms: i64,
    ) -> Result<RecordActionResult, StoreError> {
        let key = key.to_string();
        let action = action.clone();
        self.with_writer(move |conn| {
            let mine = my_addresses(conn)?;
            let tx = conn.transaction()?;
            let res = record_action_tx(&tx, &key, &action, now_ms, hold_ms, &mine)?;
            tx.commit()?;
            Ok(res)
        })
    }

    /// Lists queued `pending_changes` ready to replay for `account_id` at `now_ms`.
    ///
    /// Clears `cancelled` rows and holds back any `Thread` with a held edit (`send_after > now_ms`).
    pub fn pending_changes(
        &self,
        account_id: &str,
        now_ms: i64,
    ) -> Result<Vec<PendingChange>, StoreError> {
        let account_id = account_id.to_string();
        self.with_writer(move |conn| {
            let tx = conn.transaction()?;
            tx.execute(
                "DELETE FROM pending_changes WHERE account_id = ?1 AND state = 'cancelled'",
                params![account_id],
            )?;
            let rows = list_pending_rows(&tx, &account_id)?;
            tx.commit()?;
            let mut held: HashSet<String> = HashSet::new();
            let mut out = Vec::new();
            for row in rows {
                if row.send_after > now_ms || held.contains(&row.change.thread_key) {
                    held.insert(row.change.thread_key);
                } else {
                    out.push(row.change);
                }
            }
            Ok(out)
        })
    }

    /// Returns the earliest `send_after` timestamp (ms) for a held pending change of `account_id`.
    pub fn next_send_at(&self, account_id: &str) -> Result<Option<i64>, StoreError> {
        let account_id = account_id.to_string();
        self.with_reader(move |conn| {
            conn.query_row(
                "SELECT min(send_after) FROM pending_changes
                 WHERE account_id = ?1 AND state = 'pending' AND send_after > 0",
                params![account_id],
                |r| r.get(0),
            )
        })
    }

    /// Returns total pending operations and those waiting after at least one server error.
    pub fn pending_status(&self) -> Result<PendingStatus, StoreError> {
        self.with_reader(|conn| {
            let (p_count, p_wait): (i64, i64) = conn.query_row(
                "SELECT count(*), count(last_error) FROM pending_changes WHERE state = 'pending'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let (o_count, o_wait): (i64, i64) = conn.query_row(
                "SELECT count(*), count(last_error) FROM outbox WHERE state IN ('queued', 'sending')",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            Ok(PendingStatus {
                count: (p_count + o_count).max(0) as usize,
                waiting: (p_wait + o_wait).max(0) as usize,
            })
        })
    }

    /// Marks pending change `id` as applied on the server, returning `Some(account_id)` if the
    /// change was cancelled while in flight and its inverse was queued for replay.
    pub fn change_applied(
        &self,
        id: i64,
        result: Option<&ChangeResult>,
    ) -> Result<Option<AccountId>, StoreError> {
        let result = result.cloned();
        self.with_writer(move |conn| {
            let Some(c) = load_change_row(conn, id)? else {
                return Ok(None);
            };
            let result_json = result.as_ref().and_then(|r| serde_json::to_string(r).ok());
            if c.state == "cancelled" {
                let inverse = inverse_change(&c, result_json.as_deref());
                let tx = conn.transaction()?;
                if let Some(inv) = &inverse {
                    queue_change_tx(
                        &tx,
                        &c.account_id,
                        &c.thread_key,
                        &inv.mailbox,
                        &inv.uids,
                        &inv.edit,
                        c.created_at,
                        0,
                    )?;
                }
                tx.execute("DELETE FROM pending_changes WHERE id = ?1", params![id])?;
                tx.commit()?;
                return Ok(inverse.map(|_| c.account_id));
            }
            let tx = conn.transaction()?;
            let edit: MessageEdit = serde_json::from_str(&c.edit_json).unwrap_or_default();
            if let (Some(dest), Some(res)) = (edit.move_to.as_deref(), result.as_ref())
                && let Some(moved_uids) = res.moved_uids.as_deref()
            {
                let orig_uids: Vec<u32> = serde_json::from_str(&c.uids_json).unwrap_or_default();
                relocate_moved_messages(
                    &tx,
                    &c.account_id,
                    &c.thread_key,
                    &c.mailbox,
                    &orig_uids,
                    dest,
                    moved_uids,
                )?;
            }
            tx.execute(
                "UPDATE pending_changes SET state = 'applied', last_error = NULL, result_json = ?1 WHERE id = ?2",
                params![result_json, id],
            )?;
            tx.execute(
                "DELETE FROM pending_changes
                 WHERE state IN ('applied', 'undone')
                   AND id <= (SELECT coalesce(max(id), 0) FROM pending_changes) - ?1",
                params![KEEP_APPLIED],
            )?;
            tx.commit()?;
            Ok(None)
        })
    }

    /// Records a failed replay attempt on `id`, incrementing `attempts` only for server rejections.
    pub fn change_failed(&self, id: i64, error: &str, rejected: bool) -> Result<i64, StoreError> {
        let error = error.to_string();
        self.with_writer(move |conn| {
            let Some(c) = load_change_row(conn, id)? else {
                return Ok(0);
            };
            if c.state == "cancelled" {
                conn.execute("DELETE FROM pending_changes WHERE id = ?1", params![id])?;
                return Ok(0);
            }
            conn.execute(
                "UPDATE pending_changes SET attempts = attempts + ?1, last_error = ?2 WHERE id = ?3",
                params![i64::from(rejected), error, id],
            )?;
            let attempts: i64 = conn
                .query_row(
                    "SELECT attempts FROM pending_changes WHERE id = ?1",
                    params![id],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or(0);
            Ok(attempts)
        })
    }

    /// Gives up on permanently rejected pending change `id`, deleting it and reverting SQLite locally.
    pub fn rollback_change(&self, id: i64) -> Result<Option<RollbackResult>, StoreError> {
        self.with_writer(move |conn| {
            let Some(c) = load_change_row(conn, id)? else {
                return Ok(None);
            };
            if c.state != "pending" {
                return Ok(None);
            }
            let mine = my_addresses(conn)?;
            let tx = conn.transaction()?;
            tx.execute("DELETE FROM pending_changes WHERE id = ?1", params![id])?;
            let inbox_changed = revert_locally_tx(&tx, &c, &mine)?;
            tx.commit()?;
            let subject: String = conn
                .query_row(
                    "SELECT subject FROM threads WHERE account_id = ?1 AND thread_key = ?2",
                    params![c.account_id, c.thread_key],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or_default();
            Ok(Some(RollbackResult {
                account_id: c.account_id,
                thread_key: c.thread_key,
                subject,
                inbox_changed,
            }))
        })
    }

    /// Undoes triage changes (`ids`, newest first) locally and cancels/reverses server replay.
    pub fn undo_changes(&self, ids: &[i64]) -> Result<UndoResult, StoreError> {
        let ids = ids.to_vec();
        self.with_writer(move |conn| {
            let tx = conn.transaction()?;
            drop_snoozes_for_tx(&tx, &ids)?;
            let res = undo_changes_tx(&tx, &ids)?;
            tx.commit()?;
            Ok(res)
        })
    }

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

    /// Returns server coordinates (`account_id`, `mailbox`, `uid`) for `message_id`.
    pub fn message_locator(&self, message_id: i64) -> Result<Option<MessageLocator>, StoreError> {
        self.with_reader(move |conn| {
            conn.query_row(
                "SELECT id, account_id, mailbox, uid FROM messages WHERE id = ?1",
                params![message_id],
                |r| {
                    let uid_i64: i64 = r.get(3)?;
                    Ok(MessageLocator {
                        id: r.get(0)?,
                        account_id: r.get(1)?,
                        mailbox: r.get(2)?,
                        uid: u32::try_from(uid_i64).unwrap_or(0),
                    })
                },
            )
            .optional()
        })
    }

    /// Returns stored raw RFC 5322 bytes for `message_id`, if present in `bodies`.
    pub fn message_raw_bytes(&self, message_id: i64) -> Result<Option<Vec<u8>>, StoreError> {
        self.with_reader(move |conn| {
            conn.query_row(
                "SELECT raw FROM bodies WHERE message_id = ?1",
                params![message_id],
                |r| r.get::<_, Vec<u8>>(0),
            )
            .optional()
            .map(|opt| opt.filter(|b| !b.is_empty()))
        })
    }

    /// Extracts decoded attachment bytes for `(message_id, index)` from local `bodies.raw`.
    pub fn message_attachment(
        &self,
        message_id: i64,
        index: usize,
    ) -> Result<Option<AttachmentContent>, StoreError> {
        let Some(raw) = self.message_raw_bytes(message_id)? else {
            return Ok(None);
        };
        Ok(extract_attachment_content(&raw, index))
    }

    /// Loads [`Original`] reply/forward context for a single `message_id`, merging SQLite metadata
    /// with full RFC 5322 headers (`Reply-To`, `Cc`, `References`, `Delivered-To`, attachments).
    pub fn message_original(
        &self,
        message_id: i64,
        with_attachments: bool,
    ) -> Result<Option<Original>, StoreError> {
        let row = self.with_reader(move |conn| {
            conn.query_row(
                "SELECT m.message_id, m.from_json, m.to_json, m.subject, m.date, b.text, b.raw
                 FROM messages m
                 LEFT JOIN bodies b ON b.message_id = m.id
                 WHERE m.id = ?1",
                params![message_id],
                |r| {
                    Ok((
                        r.get::<_, Option<String>>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, i64>(4)?,
                        r.get::<_, Option<String>>(5)?,
                        r.get::<_, Option<Vec<u8>>>(6)?,
                    ))
                },
            )
            .optional()
        })?;
        let Some((msg_id, from_json, to_json, subject, date_ms, text, raw)) = row else {
            return Ok(None);
        };
        let from: Option<Address> = from_json
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok());
        let to: Vec<Address> = serde_json::from_str(&to_json).unwrap_or_default();
        let known = Original {
            message_id: msg_id.filter(|s| !s.trim().is_empty()),
            references: Vec::new(),
            from,
            reply_to: Vec::new(),
            to,
            cc: Vec::new(),
            delivered_to: Vec::new(),
            subject,
            date_ms,
            text: text.unwrap_or_default(),
            attachments: Vec::new(),
        };
        let Some(raw_bytes) = raw.filter(|b| !b.is_empty()) else {
            return Ok(Some(known));
        };
        let Some(read) = parse_original_from_raw(&raw_bytes, with_attachments) else {
            return Ok(Some(known));
        };
        Ok(Some(Original {
            message_id: read.message_id.or(known.message_id),
            references: read.references,
            from: read.from.or(known.from),
            reply_to: read.reply_to,
            to: if read.to.is_empty() {
                known.to
            } else {
                read.to
            },
            cc: read.cc,
            delivered_to: read.delivered_to,
            subject: if read.subject.is_empty() {
                known.subject
            } else {
                read.subject
            },
            date_ms: if read.date_ms == 0 {
                known.date_ms
            } else {
                read.date_ms
            },
            text: if read.text.is_empty() {
                known.text
            } else {
                read.text
            },
            attachments: read.attachments,
        }))
    }

    /// Loads [`Original`] reply/forward context for the latest message in `(account_id, thread_key)`.
    pub fn latest_thread_original(
        &self,
        account_id: &str,
        thread_key: &str,
        with_attachments: bool,
    ) -> Result<Option<Original>, StoreError> {
        let account_id = account_id.to_string();
        let thread_key = thread_key.to_string();
        let latest_id = self.with_reader(move |conn| {
            conn.query_row(
                "SELECT id FROM messages
                 WHERE account_id = ?1 AND thread_key = ?2
                 ORDER BY date DESC, id DESC LIMIT 1",
                params![account_id, thread_key],
                |r| r.get::<_, i64>(0),
            )
            .optional()
        })?;
        match latest_id {
            Some(id) => self.message_original(id, with_attachments),
            None => Ok(None),
        }
    }

    /// Persists fetched RFC 5322 raw bytes for `message_id`, extracting `text`, `html` (with
    /// inline `cid:` images embedded as `data:` URIs), and `attachments_json`.
    pub fn store_message_body_raw(
        &self,
        message_id: i64,
        raw: &[u8],
    ) -> Result<ParsedBody, StoreError> {
        let parsed = parse_message_body(raw);
        let raw_owned = raw.to_vec();
        let text = parsed.text.clone().unwrap_or_default();
        let html = parsed.html.clone().unwrap_or_default();
        let attachments_json =
            serde_json::to_string(&parsed.attachments).unwrap_or_else(|_| "[]".to_string());

        self.with_writer(move |conn| {
            let tx = conn.transaction()?;
            tx.execute(
                "INSERT INTO bodies(message_id, raw, text, html, attachments_json)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(message_id) DO UPDATE SET
                   raw = excluded.raw,
                   text = excluded.text,
                   html = excluded.html,
                   attachments_json = excluded.attachments_json",
                params![message_id, raw_owned, text, html, attachments_json],
            )?;
            tx.execute(
                "UPDATE messages SET has_body = 1 WHERE id = ?1",
                params![message_id],
            )?;
            tx.commit()?;
            Ok(())
        })?;

        Ok(parsed)
    }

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

    /// Lists available `Label`s for `account_id` (multi-label tags on Gmail; folder destinations elsewhere).
    pub fn labels(&self, account_id: &str) -> Result<LabelSet, StoreError> {
        let account_id = account_id.to_string();
        self.with_reader(move |conn| query_labels(conn, &account_id))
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

fn open_writer_connection(path: &Path) -> Result<Connection, StoreError> {
    let mut conn = Connection::open(path)?;
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA foreign_keys = ON;
         PRAGMA synchronous = NORMAL;
         PRAGMA busy_timeout = 5000;",
    )?;
    apply_migrations(&mut conn)?;
    // A send interrupted by a crash or quit goes back in the queue.
    conn.execute(
        "UPDATE outbox SET state = 'queued' WHERE state = 'sending'",
        [],
    )?;
    Ok(conn)
}

fn open_reader_connection(path: &Path) -> Result<Connection, StoreError> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(path, flags)?;
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;",
    )?;
    Ok(conn)
}

fn run_actor_loop<T>(
    rx: mpsc::Receiver<ActorMsg<T>>,
    idle_shrink_after: Duration,
    shrink_counter: &AtomicU64,
    conn: &mut Connection,
    mut run: impl FnMut(&mut Connection, T),
) {
    let mut shrunk_since_last_op = false;
    loop {
        let msg = if shrunk_since_last_op {
            match rx.recv() {
                Ok(m) => m,
                Err(_) => break,
            }
        } else {
            match rx.recv_timeout(idle_shrink_after) {
                Ok(m) => m,
                Err(RecvTimeoutError::Timeout) => {
                    if conn.pragma_update(None, "shrink_memory", "").is_ok() {
                        shrink_counter.fetch_add(1, Ordering::Relaxed);
                    }
                    shrunk_since_last_op = true;
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        };

        match msg {
            ActorMsg::Run(task) => {
                run(conn, task);
                shrunk_since_last_op = false;
            }
            ActorMsg::Shutdown => break,
        }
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

const NEWS_SLACK_MS: i64 = 10 * 60_000;
const DRAFT_FLAG: &str = "\\Draft";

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

fn my_addresses(conn: &Connection) -> rusqlite::Result<HashSet<String>> {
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

fn note_contacts(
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

fn refresh_thread(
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

    tx.commit()?;
    Ok(ApplyChangesResult {
        inbox_changed,
        arrived_threads,
        replay_needed,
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

struct ActionMessage {
    mailbox: String,
    uid: u32,
    labels: Vec<String>,
    unread: bool,
    starred: bool,
    role: Option<String>,
}

struct Folders {
    archive: String,
    trash: String,
    snoozed: String,
}

struct PendingRow {
    change: PendingChange,
    send_after: i64,
}

struct StoredChangeRow {
    id: i64,
    account_id: String,
    thread_key: String,
    mailbox: String,
    uids_json: String,
    edit_json: String,
    result_json: Option<String>,
    state: String,
    created_at: i64,
}

struct InverseSpec {
    mailbox: String,
    uids: Vec<u32>,
    edit: MessageEdit,
}

fn edited_list(xs: &[String], add: Option<&[String]>, remove: Option<&[String]>) -> Vec<String> {
    let remove_set: HashSet<&str> = remove.unwrap_or(&[]).iter().map(String::as_str).collect();
    let mut out: Vec<String> = Vec::with_capacity(xs.len());
    let mut seen: HashSet<String> = HashSet::new();
    for item in xs {
        if !remove_set.contains(item.as_str()) && seen.insert(item.clone()) {
            out.push(item.clone());
        }
    }
    if let Some(to_add) = add {
        for item in to_add {
            if seen.insert(item.clone()) {
                out.push(item.clone());
            }
        }
    }
    out
}

fn folders_of(conn: &Connection, account_id: &str) -> rusqlite::Result<Option<Folders>> {
    let mut stmt = conn.prepare_cached("SELECT path, role FROM mailboxes WHERE account_id = ?1")?;
    let boxes: Vec<(String, Option<String>)> = stmt
        .query_map(params![account_id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    if boxes.is_empty() || boxes.iter().any(|(_, r)| r.as_deref() == Some("all")) {
        return Ok(None);
    }
    let archive = boxes
        .iter()
        .find(|(_, r)| r.as_deref() == Some("archive"))
        .map(|(p, _)| p.clone())
        .unwrap_or_else(|| "Archive".to_string());
    let trash = boxes
        .iter()
        .find(|(_, r)| r.as_deref() == Some("trash"))
        .map(|(p, _)| p.clone())
        .unwrap_or_else(|| "Trash".to_string());
    Ok(Some(Folders {
        archive,
        trash,
        snoozed: SNOOZED_LABEL.to_string(),
    }))
}

fn plan_folder_action<'a>(
    action: &ThreadAction,
    msgs: &'a [ActionMessage],
    folders: &Folders,
) -> Option<Vec<(Vec<&'a ActionMessage>, MessageEdit)>> {
    let in_inbox = || -> Vec<&'a ActionMessage> {
        msgs.iter()
            .filter(|m| m.role.as_deref() == Some("inbox"))
            .collect()
    };
    match action {
        ThreadAction::Done => Some(vec![(
            in_inbox(),
            MessageEdit {
                move_to: Some(folders.archive.clone()),
                ..MessageEdit::default()
            },
        )]),
        ThreadAction::Mute { on } => Some(if *on {
            vec![(
                in_inbox(),
                MessageEdit {
                    move_to: Some(folders.archive.clone()),
                    ..MessageEdit::default()
                },
            )]
        } else {
            Vec::new()
        }),
        ThreadAction::Snooze { .. } => Some(vec![(
            in_inbox(),
            MessageEdit {
                move_to: Some(folders.snoozed.clone()),
                ..MessageEdit::default()
            },
        )]),
        ThreadAction::Delete => Some(vec![(
            msgs.iter().filter(|m| m.mailbox != folders.trash).collect(),
            MessageEdit {
                move_to: Some(folders.trash.clone()),
                ..MessageEdit::default()
            },
        )]),
        ThreadAction::Label { label, on } => {
            if !*on {
                return Some(Vec::new());
            }
            Some(vec![(
                msgs.iter()
                    .filter(|m| {
                        matches!(m.role.as_deref(), None | Some("inbox") | Some("archive"))
                            && m.mailbox != *label
                    })
                    .collect(),
                MessageEdit {
                    move_to: Some(label.clone()),
                    ..MessageEdit::default()
                },
            )])
        }
        ThreadAction::Star { .. } | ThreadAction::Read { .. } | ThreadAction::Unsnooze => None,
    }
}

fn plan_action<'a>(
    action: &ThreadAction,
    msgs: &'a [ActionMessage],
    folders: Option<&Folders>,
) -> Vec<(Vec<&'a ActionMessage>, MessageEdit)> {
    if let Some(f) = folders
        && let Some(plan) = plan_folder_action(action, msgs, f)
    {
        return plan;
    }
    let labelled: Vec<&ActionMessage> = msgs
        .iter()
        .filter(|m| m.role.as_deref() != Some("inbox"))
        .collect();
    let in_inbox: Vec<&ActionMessage> = labelled
        .iter()
        .copied()
        .filter(|m| m.labels.iter().any(|l| l == INBOX_LABEL))
        .collect();
    let latest = msgs.last();

    match action {
        ThreadAction::Done => vec![(
            in_inbox,
            MessageEdit {
                remove_labels: Some(vec![INBOX_LABEL.to_string()]),
                ..MessageEdit::default()
            },
        )],
        ThreadAction::Label { label, on } => {
            let pick = if *on {
                labelled
                    .into_iter()
                    .filter(|m| !m.labels.iter().any(|l| l == label))
                    .collect()
            } else {
                labelled
                    .into_iter()
                    .filter(|m| m.labels.iter().any(|l| l == label))
                    .collect()
            };
            let edit = if *on {
                MessageEdit {
                    add_labels: Some(vec![label.clone()]),
                    ..MessageEdit::default()
                }
            } else {
                MessageEdit {
                    remove_labels: Some(vec![label.clone()]),
                    ..MessageEdit::default()
                }
            };
            vec![(pick, edit)]
        }
        ThreadAction::Snooze { .. } => vec![(
            in_inbox,
            MessageEdit {
                remove_labels: Some(vec![INBOX_LABEL.to_string()]),
                add_labels: Some(vec![SNOOZED_LABEL.to_string()]),
                ..MessageEdit::default()
            },
        )],
        ThreadAction::Unsnooze => Vec::new(),
        ThreadAction::Mute { on } => {
            if *on {
                vec![(
                    in_inbox,
                    MessageEdit {
                        remove_labels: Some(vec![INBOX_LABEL.to_string()]),
                        ..MessageEdit::default()
                    },
                )]
            } else {
                Vec::new()
            }
        }
        ThreadAction::Delete => vec![
            (
                labelled,
                MessageEdit {
                    add_labels: Some(vec![TRASH_LABEL.to_string()]),
                    ..MessageEdit::default()
                },
            ),
            (
                in_inbox,
                MessageEdit {
                    remove_labels: Some(vec![INBOX_LABEL.to_string()]),
                    ..MessageEdit::default()
                },
            ),
        ],
        ThreadAction::Star { on } => {
            if *on {
                let pick = if msgs.iter().any(|m| m.starred) {
                    Vec::new()
                } else {
                    latest.into_iter().collect()
                };
                vec![(
                    pick,
                    MessageEdit {
                        add_flags: Some(vec![FLAGGED_FLAG.to_string()]),
                        ..MessageEdit::default()
                    },
                )]
            } else {
                vec![(
                    msgs.iter().filter(|m| m.starred).collect(),
                    MessageEdit {
                        remove_flags: Some(vec![FLAGGED_FLAG.to_string()]),
                        ..MessageEdit::default()
                    },
                )]
            }
        }
        ThreadAction::Read { on } => {
            if *on {
                vec![(
                    msgs.iter().filter(|m| m.unread).collect(),
                    MessageEdit {
                        add_flags: Some(vec![SEEN_FLAG.to_string()]),
                        ..MessageEdit::default()
                    },
                )]
            } else {
                let pick = if msgs.iter().any(|m| m.unread) {
                    Vec::new()
                } else {
                    latest.into_iter().collect()
                };
                vec![(
                    pick,
                    MessageEdit {
                        remove_flags: Some(vec![SEEN_FLAG.to_string()]),
                        ..MessageEdit::default()
                    },
                )]
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn queue_change_tx(
    conn: &Connection,
    account_id: &str,
    thread_key: &str,
    mailbox: &str,
    uids: &[u32],
    edit: &MessageEdit,
    now_ms: i64,
    send_after: i64,
) -> rusqlite::Result<i64> {
    let uids_json = serde_json::to_string(uids).unwrap_or_else(|_| "[]".to_string());
    let edit_json = serde_json::to_string(edit).unwrap_or_else(|_| "{}".to_string());
    conn.execute(
        "INSERT INTO pending_changes(account_id, thread_key, mailbox, uids_json, edit_json, created_at, send_after)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![account_id, thread_key, mailbox, uids_json, edit_json, now_ms, send_after],
    )?;
    Ok(conn.last_insert_rowid())
}

fn edit_messages_tx(
    conn: &Connection,
    account_id: &str,
    mailbox: &str,
    uids: &[u32],
    edit: &MessageEdit,
) -> rusqlite::Result<Vec<String>> {
    if uids.is_empty() {
        return Ok(Vec::new());
    }
    let mut keys = Vec::new();
    let mut seen_keys = HashSet::new();

    if let Some(dest) = edit.move_to.as_deref() {
        let dest_role: Option<String> = conn
            .query_row(
                "SELECT role FROM mailboxes WHERE account_id = ?1 AND path = ?2",
                params![account_id, dest],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        let inbox = i64::from(dest_role.as_deref() == Some("inbox"));
        let is_gmail = is_gmail_account(conn, account_id)?;
        let dest_labels_json = if is_gmail {
            None
        } else {
            Some(serde_json::to_string(&[dest]).unwrap_or_else(|_| "[]".to_string()))
        };
        let mut stmt = conn.prepare_cached(
            "UPDATE messages
             SET in_inbox = ?1, labels_json = COALESCE(?2, labels_json)
             WHERE account_id = ?3 AND mailbox = ?4 AND uid = ?5
             RETURNING thread_key",
        )?;
        for &uid in uids {
            let rows = stmt.query_map(
                params![inbox, dest_labels_json, account_id, mailbox, uid as i64],
                |r| r.get::<_, String>(0),
            )?;
            for res in rows {
                let k = res?;
                if seen_keys.insert(k.clone()) {
                    keys.push(k);
                }
            }
        }
        return Ok(keys);
    }

    let box_role: Option<String> = conn
        .query_row(
            "SELECT role FROM mailboxes WHERE account_id = ?1 AND path = ?2",
            params![account_id, mailbox],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let is_inbox_mailbox = box_role.as_deref() == Some("inbox");

    let labels_touched = edit.add_labels.is_some() || edit.remove_labels.is_some();
    let mut get_stmt = conn.prepare_cached(
        "SELECT flags_json, labels_json, thread_key FROM messages
         WHERE account_id = ?1 AND mailbox = ?2 AND uid = ?3",
    )?;
    let mut set_stmt = conn.prepare_cached(
        "UPDATE messages
         SET flags_json = ?1, labels_json = ?2, unread = ?3, starred = ?4, in_inbox = COALESCE(?5, in_inbox)
         WHERE account_id = ?6 AND mailbox = ?7 AND uid = ?8",
    )?;

    for &uid in uids {
        let row: Option<(String, String, String)> = get_stmt
            .query_row(params![account_id, mailbox, uid as i64], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .optional()?;
        let Some((flags_json, labels_json, thread_key)) = row else {
            continue;
        };
        let cur_flags: Vec<String> = serde_json::from_str(&flags_json).unwrap_or_default();
        let cur_labels: Vec<String> = serde_json::from_str(&labels_json).unwrap_or_default();
        let next_flags = edited_list(
            &cur_flags,
            edit.add_flags.as_deref(),
            edit.remove_flags.as_deref(),
        );
        let next_labels = edited_list(
            &cur_labels,
            edit.add_labels.as_deref(),
            edit.remove_labels.as_deref(),
        );
        let unread = i64::from(!next_flags.iter().any(|f| f == SEEN_FLAG));
        let starred = i64::from(next_flags.iter().any(|f| f == FLAGGED_FLAG));
        let in_inbox = labels_touched
            .then(|| i64::from(is_inbox_mailbox || next_labels.iter().any(|l| l == INBOX_LABEL)));
        set_stmt.execute(params![
            serde_json::to_string(&next_flags).unwrap_or_else(|_| "[]".to_string()),
            serde_json::to_string(&next_labels).unwrap_or_else(|_| "[]".to_string()),
            unread,
            starred,
            in_inbox,
            account_id,
            mailbox,
            uid as i64,
        ])?;
        if seen_keys.insert(thread_key.clone()) {
            keys.push(thread_key);
        }
    }
    Ok(keys)
}

fn record_action_tx(
    conn: &Connection,
    key: &str,
    action: &ThreadAction,
    now_ms: i64,
    hold_ms: i64,
    mine: &HashSet<String>,
) -> rusqlite::Result<RecordActionResult> {
    let Some((account_id, thread_key)) = parse_thread_key(key) else {
        return Ok(RecordActionResult::default());
    };
    let msgs: Vec<ActionMessage> = {
        let mut stmt = conn.prepare_cached(
            "SELECT m.mailbox, m.uid, m.labels_json, m.unread, m.starred, mb.role
             FROM messages m
             LEFT JOIN mailboxes mb ON mb.account_id = m.account_id AND mb.path = m.mailbox
             WHERE m.account_id = ?1 AND m.thread_key = ?2
             ORDER BY m.date ASC, m.id ASC",
        )?;
        let rows = stmt.query_map(params![account_id, thread_key], |r| {
            let labels_json: String = r.get(2)?;
            let labels: Vec<String> = serde_json::from_str(&labels_json).unwrap_or_default();
            Ok(ActionMessage {
                mailbox: r.get(0)?,
                uid: r.get::<_, i64>(1)? as u32,
                labels,
                unread: r.get::<_, i64>(3)? != 0,
                starred: r.get::<_, i64>(4)? != 0,
                role: r.get(5)?,
            })
        })?;
        rows.collect::<rusqlite::Result<_>>()?
    };

    if let ThreadAction::Label { label, on: true } = action
        && !label.trim().is_empty()
        && !label.trim().starts_with('\\')
        && is_user_label_folder(label.trim(), None)
    {
        conn.execute(
            "INSERT OR IGNORE INTO mailboxes(account_id, path, role) VALUES (?1, ?2, NULL)",
            params![account_id, label],
        )?;
    }

    if let ThreadAction::Mute { on } = action {
        if *on {
            conn.execute(
                "INSERT INTO muted_threads(account_id, thread_key) VALUES (?1, ?2)
                 ON CONFLICT DO NOTHING",
                params![account_id, thread_key],
            )?;
        } else {
            conn.execute(
                "DELETE FROM muted_threads WHERE account_id = ?1 AND thread_key = ?2",
                params![account_id, thread_key],
            )?;
        }
    }

    let send_after = if matches!(action, ThreadAction::Delete) {
        now_ms + hold_ms
    } else {
        0
    };
    let folders = folders_of(conn, &account_id)?;
    let mut changes = Vec::new();
    let mut inbox_changed = false;

    for (pick, edit) in plan_action(action, &msgs, folders.as_ref()) {
        if pick.is_empty() {
            continue;
        }
        let mut by_mailbox: BTreeMap<String, Vec<u32>> = BTreeMap::new();
        for m in pick {
            by_mailbox.entry(m.mailbox.clone()).or_default().push(m.uid);
        }
        for (mailbox, uids) in by_mailbox {
            let id = queue_change_tx(
                conn,
                &account_id,
                &thread_key,
                &mailbox,
                &uids,
                &edit,
                now_ms,
                send_after,
            )?;
            changes.push(PendingChange {
                id,
                account_id: account_id.clone(),
                thread_key: thread_key.clone(),
                mailbox: mailbox.clone(),
                uids: uids.clone(),
                edit: edit.clone(),
                attempts: 0,
            });
            for touched_key in edit_messages_tx(conn, &account_id, &mailbox, &uids, &edit)? {
                if refresh_thread(conn, &account_id, &touched_key, mine)? {
                    inbox_changed = true;
                }
            }
        }
    }

    if matches!(
        action,
        ThreadAction::Done
            | ThreadAction::Delete
            | ThreadAction::Snooze { .. }
            | ThreadAction::Mute { .. }
            | ThreadAction::Label { .. }
    ) {
        conn.execute(
            "UPDATE threads SET reminded_at = NULL
             WHERE account_id = ?1 AND thread_key = ?2 AND reminded_at IS NOT NULL",
            params![account_id, thread_key],
        )?;
    }

    if let ThreadAction::Snooze { until } = action {
        if !changes.is_empty() {
            let ids_json = serde_json::to_string(&changes.iter().map(|c| c.id).collect::<Vec<_>>())
                .unwrap_or_else(|_| "[]".to_string());
            conn.execute(
                "INSERT OR REPLACE INTO snoozes(account_id, thread_key, wake_at, change_ids_json)
                 VALUES (?1, ?2, ?3, ?4)",
                params![account_id, thread_key, until, ids_json],
            )?;
        } else {
            conn.execute(
                "UPDATE snoozes SET wake_at = ?3 WHERE account_id = ?1 AND thread_key = ?2",
                params![account_id, thread_key, until],
            )?;
        }
    }

    Ok(RecordActionResult {
        changes,
        inbox_changed,
    })
}

fn list_pending_rows(conn: &Connection, account_id: &str) -> rusqlite::Result<Vec<PendingRow>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, account_id, thread_key, mailbox, uids_json, edit_json, attempts, send_after
         FROM pending_changes
         WHERE account_id = ?1 AND state = 'pending'
         ORDER BY id",
    )?;
    let rows = stmt.query_map(params![account_id], |r| {
        let uids_json: String = r.get(4)?;
        let edit_json: String = r.get(5)?;
        let uids: Vec<u32> = serde_json::from_str(&uids_json).unwrap_or_default();
        let edit: MessageEdit = serde_json::from_str(&edit_json).unwrap_or_default();
        Ok(PendingRow {
            change: PendingChange {
                id: r.get(0)?,
                account_id: r.get(1)?,
                thread_key: r.get(2)?,
                mailbox: r.get(3)?,
                uids,
                edit,
                attempts: r.get(6)?,
            },
            send_after: r.get(7)?,
        })
    })?;
    rows.collect()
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

fn cancel_answered_reminders_tx(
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

fn drop_snoozes_for_tx(conn: &Connection, change_ids: &[i64]) -> rusqlite::Result<()> {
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

fn undo_changes_tx(tx: &Connection, ids: &[i64]) -> rusqlite::Result<UndoResult> {
    let mut rows = Vec::new();
    for &id in ids {
        if let Some(c) = load_change_row(tx, id)? {
            rows.push(c);
        }
    }
    let stuck = rows.iter().any(|c| {
        if c.state != "applied" {
            return false;
        }
        let edit: MessageEdit = serde_json::from_str(&c.edit_json).unwrap_or_default();
        let trashed = edit
            .add_labels
            .as_ref()
            .is_some_and(|l| l.iter().any(|x| x == TRASH_LABEL));
        trashed || inverse_change(c, c.result_json.as_deref()).is_none()
    });
    if stuck {
        return Ok(UndoResult {
            accounts: Vec::new(),
            inbox_changed: false,
            undone: false,
        });
    }

    let mine = my_addresses(tx)?;
    let mut sorted = rows;
    sorted.sort_by_key(|a| std::cmp::Reverse(a.id));

    let mut accounts: BTreeSet<AccountId> = BTreeSet::new();
    let mut inbox_changed = false;
    let mut any_undone = false;

    for c in sorted {
        if c.state == "cancelled" || c.state == "undone" {
            continue;
        }
        any_undone = true;
        if c.state == "pending" {
            tx.execute(
                "UPDATE pending_changes SET state = 'cancelled' WHERE id = ?1",
                params![c.id],
            )?;
        } else {
            tx.execute(
                "UPDATE pending_changes SET state = 'undone' WHERE id = ?1",
                params![c.id],
            )?;
            if let Some(mut inv) = inverse_change(&c, c.result_json.as_deref()) {
                if inv.edit.move_to.is_some() {
                    let has_exact: bool = inv.uids.iter().any(|&uid| {
                        tx.query_row(
                            "SELECT EXISTS(SELECT 1 FROM messages WHERE account_id = ?1 AND mailbox = ?2 AND uid = ?3)",
                            params![c.account_id, inv.mailbox, uid as i64],
                            |r| r.get::<_, i64>(0),
                        )
                        .unwrap_or(0)
                            != 0
                    });
                    if !has_exact {
                        let mut stmt = tx.prepare_cached(
                            "SELECT uid FROM messages WHERE account_id = ?1 AND thread_key = ?2 AND mailbox = ?3",
                        )?;
                        let actual: Vec<u32> = stmt
                            .query_map(
                                params![c.account_id, c.thread_key, inv.mailbox],
                                |r| Ok(r.get::<_, i64>(0)? as u32),
                            )?
                            .collect::<rusqlite::Result<_>>()?;
                        if !actual.is_empty() {
                            inv.uids = actual;
                        }
                    }
                }
                queue_change_tx(
                    tx,
                    &c.account_id,
                    &c.thread_key,
                    &inv.mailbox,
                    &inv.uids,
                    &inv.edit,
                    c.created_at,
                    0,
                )?;
                accounts.insert(c.account_id.clone());
            }
        }
        if revert_locally_tx(tx, &c, &mine)? {
            inbox_changed = true;
        }
    }

    Ok(UndoResult {
        accounts: accounts.into_iter().collect(),
        inbox_changed,
        undone: any_undone,
    })
}

fn load_change_row(conn: &Connection, id: i64) -> rusqlite::Result<Option<StoredChangeRow>> {
    conn.query_row(
        "SELECT id, account_id, thread_key, mailbox, uids_json, edit_json, result_json, state, created_at
         FROM pending_changes WHERE id = ?1",
        params![id],
        |r| {
            Ok(StoredChangeRow {
                id: r.get(0)?,
                account_id: r.get(1)?,
                thread_key: r.get(2)?,
                mailbox: r.get(3)?,
                uids_json: r.get(4)?,
                edit_json: r.get(5)?,
                result_json: r.get(6)?,
                state: r.get(7)?,
                created_at: r.get(8)?,
            })
        },
    )
    .optional()
}

fn inverse_change(c: &StoredChangeRow, result_override: Option<&str>) -> Option<InverseSpec> {
    let edit: MessageEdit = serde_json::from_str(&c.edit_json).unwrap_or_default();
    let Some(dest) = edit.move_to.as_ref() else {
        let uids: Vec<u32> = serde_json::from_str(&c.uids_json).unwrap_or_default();
        return Some(InverseSpec {
            mailbox: c.mailbox.clone(),
            uids,
            edit: edit.inverse(),
        });
    };
    let result_raw = result_override.or(c.result_json.as_deref())?;
    let result: ChangeResult = serde_json::from_str(result_raw).ok()?;
    let moved: Vec<u32> = result.moved_uids?.into_iter().filter(|&u| u > 0).collect();
    if moved.is_empty() {
        return None;
    }
    Some(InverseSpec {
        mailbox: dest.clone(),
        uids: moved,
        edit: MessageEdit {
            move_to: Some(c.mailbox.clone()),
            ..MessageEdit::default()
        },
    })
}

fn revert_locally_tx(
    conn: &Connection,
    c: &StoredChangeRow,
    mine: &HashSet<String>,
) -> rusqlite::Result<bool> {
    let edit: MessageEdit = serde_json::from_str(&c.edit_json).unwrap_or_default();
    let uids: Vec<u32> = serde_json::from_str(&c.uids_json).unwrap_or_default();
    let mut keys: BTreeSet<String> = BTreeSet::new();

    if let Some(dest) = edit.move_to.as_deref() {
        let back = MessageEdit {
            move_to: Some(c.mailbox.clone()),
            ..MessageEdit::default()
        };
        for k in edit_messages_tx(conn, &c.account_id, &c.mailbox, &uids, &back)? {
            keys.insert(k);
        }
        if let Some(ref res_json) = c.result_json
            && let Ok(res) = serde_json::from_str::<ChangeResult>(res_json)
            && let Some(moved) = res.moved_uids
        {
            let moved: Vec<u32> = moved.into_iter().filter(|&u| u > 0).collect();
            if !moved.is_empty() {
                for k in edit_messages_tx(conn, &c.account_id, dest, &moved, &back)? {
                    keys.insert(k);
                }
            }
        }
        if keys.is_empty() {
            let mut stmt = conn.prepare_cached(
                "SELECT uid FROM messages WHERE account_id = ?1 AND thread_key = ?2 AND mailbox = ?3",
            )?;
            let actual: Vec<u32> = stmt
                .query_map(params![c.account_id, c.thread_key, dest], |r| {
                    Ok(r.get::<_, i64>(0)? as u32)
                })?
                .collect::<rusqlite::Result<_>>()?;
            if !actual.is_empty() {
                for k in edit_messages_tx(conn, &c.account_id, dest, &actual, &back)? {
                    keys.insert(k);
                }
            }
        }
    } else {
        let inv = edit.inverse();
        for k in edit_messages_tx(conn, &c.account_id, &c.mailbox, &uids, &inv)? {
            keys.insert(k);
        }
    }

    let mut inbox_changed = false;
    for k in keys {
        if refresh_thread(conn, &c.account_id, &k, mine)? {
            inbox_changed = true;
        }
    }
    Ok(inbox_changed)
}

fn is_gmail_account(conn: &Connection, account_id: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT 1 FROM mailboxes WHERE account_id = ?1 AND role = 'all'",
        params![account_id],
        |_| Ok(true),
    )
    .optional()
    .map(|v| v.unwrap_or(false))
}

fn is_user_label_folder(path: &str, role: Option<&str>) -> bool {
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

fn folder_thread_label(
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

fn relocate_moved_messages(
    tx: &Connection,
    account_id: &str,
    thread_key: &str,
    src_mailbox: &str,
    orig_uids: &[u32],
    dest: &str,
    moved_uids: &[u32],
) -> rusqlite::Result<()> {
    let is_gmail = is_gmail_account(tx, account_id)?;
    let dest_in_inbox = i64::from(
        tx.query_row(
            "SELECT role FROM mailboxes WHERE account_id = ?1 AND path = ?2",
            params![account_id, dest],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten()
        .as_deref()
            == Some("inbox"),
    );
    let dest_labels_json = if is_gmail {
        None
    } else {
        Some(serde_json::to_string(&[dest]).unwrap_or_else(|_| "[]".to_string()))
    };
    for (&old_uid, &new_uid) in orig_uids.iter().zip(moved_uids.iter()) {
        if new_uid == 0 {
            continue;
        }
        let dest_exists: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM messages WHERE account_id = ?1 AND mailbox = ?2 AND uid = ?3)",
                params![account_id, dest, new_uid as i64],
                |r| r.get::<_, i64>(0),
            )?
            != 0;
        if dest_exists {
            tx.execute(
                "DELETE FROM messages WHERE account_id = ?1 AND mailbox = ?2 AND uid = ?3",
                params![account_id, src_mailbox, old_uid as i64],
            )?;
        } else {
            let new_remote_id = if is_gmail {
                None
            } else {
                Some(format!("{dest}:{new_uid}"))
            };
            tx.execute(
                "UPDATE messages
                 SET mailbox = ?1,
                     uid = ?2,
                     remote_id = COALESCE(?3, remote_id),
                     labels_json = COALESCE(?4, labels_json),
                     in_inbox = ?5
                 WHERE account_id = ?6 AND mailbox = ?7 AND uid = ?8",
                params![
                    dest,
                    new_uid as i64,
                    new_remote_id,
                    dest_labels_json,
                    dest_in_inbox,
                    account_id,
                    src_mailbox,
                    old_uid as i64,
                ],
            )?;
        }
    }
    let mine = my_addresses(tx)?;
    let _ = refresh_thread(tx, account_id, thread_key, &mine)?;
    Ok(())
}
