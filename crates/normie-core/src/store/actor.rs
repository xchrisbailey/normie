//! SQLite WAL single-writer actor and read-only worker connection with idle memory shrink.

use crate::domain::{
    AccountId, AccountKind, Address, AttachmentInfo, ChangeResult, FlagChange, INBOX_LABEL,
    LabelSet, Mailbox, MailboxRole, MessageEdit, PendingChange, RemoteHeader, RowTags,
    SNOOZED_LABEL, SyncState, ThreadAction, ThreadMessage, ThreadRow, parse_thread_key,
    thread_row_key,
};
use crate::mime::{
    AttachmentContent, ParsedBody, extract_attachment_content, parse_message_body,
    resolve_cid_images,
};
use crate::store::migrations::{SchemaError, apply_migrations};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::Duration;
use thiserror::Error;

const DEFAULT_IDLE_SHRINK: Duration = Duration::from_secs(5);

const ROW_COLS: &str = "t.account_id, t.thread_key, t.subject, t.from_label, t.last_date, t.snippet, \
    t.unread, t.starred, t.count, t.is_list, t.sender, t.labels_json, t.woke_at, \
    t.sender in (select address from vip) vip, \
    t.sender in (select address from contacts where sent_count > 0) known";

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
}

/// Summary returned by [`Store::put_bodies`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PutBodiesResult {
    pub thread_keys: Vec<String>,
    pub inbox_changed: bool,
}

/// Result returned by [`Store::record_action`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RecordActionResult {
    pub changes: Vec<PendingChange>,
    pub inbox_changed: bool,
}

/// Result returned by [`Store::undo`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UndoResult {
    pub accounts: Vec<AccountId>,
    pub inbox_changed: bool,
}

/// Result returned by [`Store::rollback_change`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RollbackResult {
    pub subject: String,
    pub inbox_changed: bool,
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

    /// Returns the `Unified Inbox` `Thread`s across all `Account`s, newest first.
    ///
    /// Matches `Store.rows('inbox', limit)` in `src/core/store.ts`: merges `in_inbox = 1`,
    /// woken `Thread`s, `Snooze`d `Thread`s, and `Reminder` `Thread`s via indexed queries.
    pub fn unified_inbox(&self, limit: usize) -> Result<Vec<ThreadRow>, StoreError> {
        self.with_reader(move |conn| query_unified_inbox(conn, limit))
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

    /// Returns a single [`ThreadRow`] by `(account_id, thread_key)`, even if no longer in the Inbox.
    pub fn thread_row(
        &self,
        account_id: &str,
        thread_key: &str,
    ) -> Result<Option<ThreadRow>, StoreError> {
        let account_id = account_id.to_string();
        let thread_key = thread_key.to_string();
        self.with_reader(move |conn| query_thread_row(conn, &account_id, &thread_key))
    }

    /// Lists available `Label`s for `account_id`.
    pub fn labels(&self, account_id: &str) -> Result<LabelSet, StoreError> {
        let account_id = account_id.to_string();
        self.with_reader(move |conn| query_labels(conn, &account_id))
    }

    /// Records a [`ThreadAction`] locally and queues `pending_changes` for server replay.
    pub fn record_action(
        &self,
        key: &str,
        action: &ThreadAction,
        now_ms: i64,
        hold_ms: i64,
    ) -> Result<RecordActionResult, StoreError> {
        let key = key.to_string();
        let action = action.clone();
        self.with_writer(move |conn| record_action_tx(conn, &key, &action, now_ms, hold_ms))
    }

    /// Lists pending server edits due for replay (`send_after <= now_ms`), preserving per-thread order.
    pub fn pending_changes(
        &self,
        account_id: &str,
        now_ms: i64,
    ) -> Result<Vec<PendingChange>, StoreError> {
        let account_id = account_id.to_string();
        self.with_writer(move |conn| pending_changes_tx(conn, &account_id, now_ms))
    }

    /// Returns the earliest `send_after` timestamp among held `pending_changes`, if any.
    pub fn next_send_at(&self, account_id: &str) -> Result<Option<i64>, StoreError> {
        let account_id = account_id.to_string();
        self.with_reader(move |conn| {
            conn.query_row(
                "SELECT min(send_after) FROM pending_changes
                 WHERE account_id = ?1 AND state = 'pending' AND send_after > 0",
                params![account_id],
                |r| r.get::<_, Option<i64>>(0),
            )
        })
    }

    /// Marks `pending_changes` row `id` as applied on the server (or queues inverse if cancelled in-flight).
    pub fn change_applied(
        &self,
        id: i64,
        result: Option<&ChangeResult>,
    ) -> Result<Option<AccountId>, StoreError> {
        let result = result.cloned();
        self.with_writer(move |conn| change_applied_tx(conn, id, result.as_ref()))
    }

    /// Records a server failure on `pending_changes` row `id`, incrementing `attempts` only if rejected.
    pub fn change_failed(&self, id: i64, error: &str, rejected: bool) -> Result<i64, StoreError> {
        let error = error.to_string();
        self.with_writer(move |conn| change_failed_tx(conn, id, &error, rejected))
    }

    /// Rolls back a pending change locally and deletes it.
    pub fn rollback_change(&self, id: i64) -> Result<Option<RollbackResult>, StoreError> {
        self.with_writer(move |conn| rollback_change_tx(conn, id))
    }

    /// Undoes one or more triage changes locally and queues server inverses where already applied.
    pub fn undo(&self, ids: &[i64]) -> Result<UndoResult, StoreError> {
        let ids = ids.to_vec();
        self.with_writer(move |conn| undo_tx(conn, &ids))
    }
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
        row.get::<_, Option<i64>>(15)?
    } else {
        None
    };
    let reminded = if has_reminded {
        row.get::<_, i64>(15)? != 0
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

const NEWS_SLACK_MS: i64 = 10 * 60_000;
const KEEP_APPLIED: i64 = 500;
const DRAFT_FLAG: &str = "\\Draft";
const SEEN_FLAG: &str = "\\Seen";
const FLAGGED_FLAG: &str = "\\Flagged";
const TRASH_LABEL: &str = "\\Trash";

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
             WHERE m.account_id = ?1 AND m.thread_key = ?2 AND substr(j.value, 1, 1) != '\\'",
        )?;
        let rows = stmt.query_map(params![account_id, thread_key], |r| r.get::<_, String>(0))?;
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

    // Re-apply un-replayed pending changes over newly synced headers/flags so local triage isn't overwritten.
    let mut written: HashSet<u32> = batch.headers.iter().map(|h| h.uid).collect();
    written.extend(batch.flag_changes.iter().map(|f| f.uid));
    if !written.is_empty() {
        for (c, _) in list_pending_rows(&tx, account_id)? {
            if c.mailbox != mailbox {
                continue;
            }
            let uids: Vec<u32> = c.uids.into_iter().filter(|u| written.contains(u)).collect();
            if !uids.is_empty() {
                for k in edit_messages(&tx, account_id, mailbox, &uids, &c.edit)? {
                    touched.insert(k);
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

    let _ = arrived;
    tx.commit()?;
    Ok(ApplyChangesResult {
        inbox_changed,
        arrived_threads,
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
        tx.execute(
            "INSERT INTO bodies(message_id, raw, text) VALUES (?1, ?2, ?3)
             ON CONFLICT(message_id) DO UPDATE SET raw = excluded.raw, text = excluded.text, html = NULL",
            params![msg_id, body.raw, body.text],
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

fn query_thread_row(
    conn: &Connection,
    account_id: &str,
    thread_key: &str,
) -> rusqlite::Result<Option<ThreadRow>> {
    let sql = format!(
        "SELECT {ROW_COLS}, s.wake_at, (t.reminded_at IS NOT NULL) AS reminded
         FROM threads t
         LEFT JOIN snoozes s ON s.account_id = t.account_id AND s.thread_key = t.thread_key
         WHERE t.account_id = ?1 AND t.thread_key = ?2"
    );
    conn.query_row(&sql, params![account_id, thread_key], |r| {
        let wake_at: Option<i64> = r.get(15)?;
        let reminded: bool = r.get::<_, i64>(16)? != 0;
        let raw = RawRowData {
            account_id: r.get(0)?,
            thread_key: r.get(1)?,
            subject: r.get(2)?,
            from_label: r.get(3)?,
            last_date: r.get(4)?,
            snippet: r.get(5)?,
            unread: r.get::<_, i64>(6)? != 0,
            starred: r.get::<_, i64>(7)? != 0,
            count: r.get(8)?,
            is_list: r.get::<_, i64>(9)? != 0,
            sender: r.get(10)?,
            labels_json: r.get(11)?,
            woke_at: r.get(12)?,
            vip: r.get::<_, Option<i64>>(13)?.unwrap_or(0) != 0,
            known: r.get::<_, Option<i64>>(14)?.unwrap_or(0) != 0,
            wake_at,
            reminded,
        };
        Ok(raw.into_thread_row())
    })
    .optional()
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

struct Folders {
    archive: String,
    trash: String,
    snoozed: String,
}

fn folders_of(conn: &Connection, account_id: &str) -> rusqlite::Result<Option<Folders>> {
    let mut stmt = conn.prepare_cached("SELECT path, role FROM mailboxes WHERE account_id = ?1")?;
    let boxes: Vec<(String, Option<String>)> = stmt
        .query_map(params![account_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    if boxes.is_empty() || boxes.iter().any(|(_, role)| role.as_deref() == Some("all")) {
        return Ok(None);
    }
    let archive = boxes
        .iter()
        .find(|(_, role)| role.as_deref() == Some("archive"))
        .map(|(p, _)| p.clone())
        .unwrap_or_else(|| "Archive".to_string());
    let trash = boxes
        .iter()
        .find(|(_, role)| role.as_deref() == Some("trash"))
        .map(|(p, _)| p.clone())
        .unwrap_or_else(|| "Trash".to_string());
    Ok(Some(Folders {
        archive,
        trash,
        snoozed: SNOOZED_LABEL.to_string(),
    }))
}

#[derive(Clone)]
struct ActionMessage {
    mailbox: String,
    uid: u32,
    labels: Vec<String>,
    unread: bool,
    starred: bool,
    role: Option<String>,
}

struct PlannedEdit {
    pick: Vec<ActionMessage>,
    edit: MessageEdit,
}

fn plan_folder_action(
    action: &ThreadAction,
    msgs: &[ActionMessage],
    folders: &Folders,
) -> Option<Vec<PlannedEdit>> {
    let in_inbox: Vec<ActionMessage> = msgs
        .iter()
        .filter(|m| m.role.as_deref() == Some("inbox"))
        .cloned()
        .collect();
    match action {
        ThreadAction::Done => Some(vec![PlannedEdit {
            pick: in_inbox,
            edit: MessageEdit {
                move_to: Some(folders.archive.clone()),
                ..Default::default()
            },
        }]),
        ThreadAction::Mute { on } => Some(if *on {
            vec![PlannedEdit {
                pick: in_inbox,
                edit: MessageEdit {
                    move_to: Some(folders.archive.clone()),
                    ..Default::default()
                },
            }]
        } else {
            Vec::new()
        }),
        ThreadAction::Snooze { .. } => Some(vec![PlannedEdit {
            pick: in_inbox,
            edit: MessageEdit {
                move_to: Some(folders.snoozed.clone()),
                ..Default::default()
            },
        }]),
        ThreadAction::Delete => Some(vec![PlannedEdit {
            pick: msgs
                .iter()
                .filter(|m| m.mailbox != folders.trash)
                .cloned()
                .collect(),
            edit: MessageEdit {
                move_to: Some(folders.trash.clone()),
                ..Default::default()
            },
        }]),
        ThreadAction::Label { label, on } => {
            if !*on {
                return Some(Vec::new());
            }
            Some(vec![PlannedEdit {
                pick: msgs
                    .iter()
                    .filter(|m| {
                        matches!(m.role.as_deref(), None | Some("inbox") | Some("archive"))
                            && m.mailbox != *label
                    })
                    .cloned()
                    .collect(),
                edit: MessageEdit {
                    move_to: Some(label.clone()),
                    ..Default::default()
                },
            }])
        }
        ThreadAction::Star { .. } | ThreadAction::Read { .. } | ThreadAction::Unsnooze => None,
    }
}

fn plan_action(
    action: &ThreadAction,
    msgs: &[ActionMessage],
    folders: Option<&Folders>,
) -> Vec<PlannedEdit> {
    if let Some(f) = folders
        && let Some(plan) = plan_folder_action(action, msgs, f)
    {
        return plan;
    }
    let labelled: Vec<ActionMessage> = msgs
        .iter()
        .filter(|m| m.role.as_deref() != Some("inbox"))
        .cloned()
        .collect();
    let in_inbox: Vec<ActionMessage> = labelled
        .iter()
        .filter(|m| m.labels.iter().any(|l| l == INBOX_LABEL))
        .cloned()
        .collect();
    let latest = msgs.last().cloned();
    match action {
        ThreadAction::Done => vec![PlannedEdit {
            pick: in_inbox,
            edit: MessageEdit {
                remove_labels: Some(vec![INBOX_LABEL.to_string()]),
                ..Default::default()
            },
        }],
        ThreadAction::Label { label, on } => {
            let has = |m: &ActionMessage| m.labels.iter().any(|l| l == label);
            if *on {
                vec![PlannedEdit {
                    pick: labelled.into_iter().filter(|m| !has(m)).collect(),
                    edit: MessageEdit {
                        add_labels: Some(vec![label.clone()]),
                        ..Default::default()
                    },
                }]
            } else {
                vec![PlannedEdit {
                    pick: labelled.into_iter().filter(has).collect(),
                    edit: MessageEdit {
                        remove_labels: Some(vec![label.clone()]),
                        ..Default::default()
                    },
                }]
            }
        }
        ThreadAction::Snooze { .. } => vec![PlannedEdit {
            pick: in_inbox,
            edit: MessageEdit {
                remove_labels: Some(vec![INBOX_LABEL.to_string()]),
                add_labels: Some(vec![SNOOZED_LABEL.to_string()]),
                ..Default::default()
            },
        }],
        ThreadAction::Unsnooze => Vec::new(),
        ThreadAction::Mute { on } => {
            if *on {
                vec![PlannedEdit {
                    pick: in_inbox,
                    edit: MessageEdit {
                        remove_labels: Some(vec![INBOX_LABEL.to_string()]),
                        ..Default::default()
                    },
                }]
            } else {
                Vec::new()
            }
        }
        ThreadAction::Delete => vec![
            PlannedEdit {
                pick: labelled,
                edit: MessageEdit {
                    add_labels: Some(vec![TRASH_LABEL.to_string()]),
                    ..Default::default()
                },
            },
            PlannedEdit {
                pick: in_inbox,
                edit: MessageEdit {
                    remove_labels: Some(vec![INBOX_LABEL.to_string()]),
                    ..Default::default()
                },
            },
        ],
        ThreadAction::Star { on } => {
            if *on {
                let pick = if msgs.iter().any(|m| m.starred) {
                    Vec::new()
                } else {
                    latest.into_iter().collect()
                };
                vec![PlannedEdit {
                    pick,
                    edit: MessageEdit {
                        add_flags: Some(vec![FLAGGED_FLAG.to_string()]),
                        ..Default::default()
                    },
                }]
            } else {
                vec![PlannedEdit {
                    pick: msgs.iter().filter(|m| m.starred).cloned().collect(),
                    edit: MessageEdit {
                        remove_flags: Some(vec![FLAGGED_FLAG.to_string()]),
                        ..Default::default()
                    },
                }]
            }
        }
        ThreadAction::Read { on } => {
            if *on {
                vec![PlannedEdit {
                    pick: msgs.iter().filter(|m| m.unread).cloned().collect(),
                    edit: MessageEdit {
                        add_flags: Some(vec![SEEN_FLAG.to_string()]),
                        ..Default::default()
                    },
                }]
            } else {
                let pick = if msgs.iter().any(|m| m.unread) {
                    Vec::new()
                } else {
                    latest.into_iter().collect()
                };
                vec![PlannedEdit {
                    pick,
                    edit: MessageEdit {
                        remove_flags: Some(vec![SEEN_FLAG.to_string()]),
                        ..Default::default()
                    },
                }]
            }
        }
    }
}

fn edited_vec(xs: Vec<String>, add: Option<&[String]>, remove: Option<&[String]>) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let remove_set: HashSet<&str> = remove.unwrap_or(&[]).iter().map(String::as_str).collect();
    for x in xs {
        if !remove_set.contains(x.as_str()) && seen.insert(x.clone()) {
            out.push(x);
        }
    }
    for x in add.unwrap_or(&[]) {
        if seen.insert(x.clone()) {
            out.push(x.clone());
        }
    }
    out
}

fn edit_messages(
    conn: &Connection,
    account_id: &str,
    mailbox: &str,
    uids: &[u32],
    edit: &MessageEdit,
) -> rusqlite::Result<Vec<String>> {
    let mut keys = BTreeSet::new();
    let mailbox_role = |path: &str| -> rusqlite::Result<Option<String>> {
        conn.query_row(
            "SELECT role FROM mailboxes WHERE account_id = ?1 AND path = ?2",
            params![account_id, path],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()
        .map(Option::flatten)
    };

    if let Some(dest) = edit.move_to.as_deref() {
        let in_inbox = i64::from(mailbox_role(dest)?.as_deref() == Some("inbox"));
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
            let mut rows = stmt.query(params![
                in_inbox,
                dest_labels_json,
                account_id,
                mailbox,
                uid as i64
            ])?;
            while let Some(r) = rows.next()? {
                keys.insert(r.get::<_, String>(0)?);
            }
        }
        return Ok(keys.into_iter().collect());
    }

    let is_inbox_mailbox = mailbox_role(mailbox)?.as_deref() == Some("inbox");
    let mut get = conn.prepare_cached(
        "SELECT flags_json, labels_json, thread_key FROM messages
         WHERE account_id = ?1 AND mailbox = ?2 AND uid = ?3",
    )?;
    let mut set = conn.prepare_cached(
        "UPDATE messages
         SET flags_json = ?1, labels_json = ?2, unread = ?3, starred = ?4, in_inbox = ?5
         WHERE account_id = ?6 AND mailbox = ?7 AND uid = ?8",
    )?;
    for &uid in uids {
        let Some((flags_json, labels_json, thread_key)) = get
            .query_row(params![account_id, mailbox, uid as i64], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })
            .optional()?
        else {
            continue;
        };
        let flags = edited_vec(
            serde_json::from_str(&flags_json).unwrap_or_default(),
            edit.add_flags.as_deref(),
            edit.remove_flags.as_deref(),
        );
        let labels = edited_vec(
            serde_json::from_str(&labels_json).unwrap_or_default(),
            edit.add_labels.as_deref(),
            edit.remove_labels.as_deref(),
        );
        let unread = i64::from(!flags.iter().any(|f| f == SEEN_FLAG));
        let starred = i64::from(flags.iter().any(|f| f == FLAGGED_FLAG));
        let in_inbox = i64::from(is_inbox_mailbox || labels.iter().any(|l| l == INBOX_LABEL));
        set.execute(params![
            serde_json::to_string(&flags).unwrap_or_else(|_| "[]".to_string()),
            serde_json::to_string(&labels).unwrap_or_else(|_| "[]".to_string()),
            unread,
            starred,
            in_inbox,
            account_id,
            mailbox,
            uid as i64,
        ])?;
        keys.insert(thread_key);
    }
    Ok(keys.into_iter().collect())
}

struct NewPendingChange<'a> {
    account_id: &'a str,
    thread_key: &'a str,
    mailbox: &'a str,
    uids: &'a [u32],
    edit: &'a MessageEdit,
    now_ms: i64,
    send_after: i64,
}

fn queue_change(conn: &Connection, change: NewPendingChange<'_>) -> rusqlite::Result<i64> {
    let uids_json = serde_json::to_string(change.uids).unwrap_or_else(|_| "[]".to_string());
    let edit_json = serde_json::to_string(change.edit).unwrap_or_else(|_| "{}".to_string());
    conn.execute(
        "INSERT INTO pending_changes(account_id, thread_key, mailbox, uids_json, edit_json, created_at, send_after)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            change.account_id,
            change.thread_key,
            change.mailbox,
            uids_json,
            edit_json,
            change.now_ms,
            change.send_after,
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

fn record_action_tx(
    conn: &mut Connection,
    key: &str,
    action: &ThreadAction,
    now_ms: i64,
    hold_ms: i64,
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
            Ok(ActionMessage {
                mailbox: r.get(0)?,
                uid: u32::try_from(r.get::<_, i64>(1)?).unwrap_or(0),
                labels: serde_json::from_str(&labels_json).unwrap_or_default(),
                unread: r.get::<_, i64>(3)? != 0,
                starred: r.get::<_, i64>(4)? != 0,
                role: r.get(5)?,
            })
        })?;
        rows.collect::<rusqlite::Result<_>>()?
    };

    let send_after = if matches!(action, ThreadAction::Delete) && hold_ms > 0 {
        now_ms + hold_ms
    } else {
        0
    };
    let mut changes = Vec::new();
    let mut inbox_changed = false;

    let tx = conn.transaction()?;
    if let ThreadAction::Mute { on } = action {
        if *on {
            tx.execute(
                "INSERT INTO muted_threads(account_id, thread_key) VALUES (?1, ?2) ON CONFLICT DO NOTHING",
                params![account_id, thread_key],
            )?;
        } else {
            tx.execute(
                "DELETE FROM muted_threads WHERE account_id = ?1 AND thread_key = ?2",
                params![account_id, thread_key],
            )?;
        }
    }

    let folders = folders_of(&tx, &account_id)?;
    let mine = my_addresses(&tx)?;
    for planned in plan_action(action, &msgs, folders.as_ref()) {
        let mut by_mailbox: Vec<(String, Vec<u32>)> = Vec::new();
        for m in planned.pick {
            if let Some((_, uids)) = by_mailbox.iter_mut().find(|(mb, _)| *mb == m.mailbox) {
                uids.push(m.uid);
            } else {
                by_mailbox.push((m.mailbox, vec![m.uid]));
            }
        }
        for (mailbox, uids) in by_mailbox {
            let id = queue_change(
                &tx,
                NewPendingChange {
                    account_id: &account_id,
                    thread_key: &thread_key,
                    mailbox: &mailbox,
                    uids: &uids,
                    edit: &planned.edit,
                    now_ms,
                    send_after,
                },
            )?;
            changes.push(PendingChange {
                id,
                account_id: account_id.clone(),
                thread_key: thread_key.clone(),
                mailbox: mailbox.clone(),
                uids: uids.clone(),
                edit: planned.edit.clone(),
                attempts: 0,
            });
            for k in edit_messages(&tx, &account_id, &mailbox, &uids, &planned.edit)? {
                if refresh_thread(&tx, &account_id, &k, &mine)? {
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
        tx.execute(
            "UPDATE threads SET reminded_at = NULL
             WHERE account_id = ?1 AND thread_key = ?2 AND reminded_at IS NOT NULL",
            params![account_id, thread_key],
        )?;
    }
    if let ThreadAction::Snooze { until } = action
        && !changes.is_empty()
    {
        let ids_json = serde_json::to_string(&changes.iter().map(|c| c.id).collect::<Vec<_>>())
            .unwrap_or_else(|_| "[]".to_string());
        tx.execute(
            "INSERT OR REPLACE INTO snoozes(account_id, thread_key, wake_at, change_ids_json)
             VALUES (?1, ?2, ?3, ?4)",
            params![account_id, thread_key, until, ids_json],
        )?;
    }

    tx.commit()?;
    Ok(RecordActionResult {
        changes,
        inbox_changed,
    })
}

fn list_pending_rows(
    conn: &Connection,
    account_id: &str,
) -> rusqlite::Result<Vec<(PendingChange, i64)>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, account_id, thread_key, mailbox, uids_json, edit_json, attempts, send_after
         FROM pending_changes
         WHERE account_id = ?1 AND state = 'pending'
         ORDER BY id",
    )?;
    let rows = stmt.query_map(params![account_id], |r| {
        let uids_json: String = r.get(4)?;
        let edit_json: String = r.get(5)?;
        let change = PendingChange {
            id: r.get(0)?,
            account_id: r.get(1)?,
            thread_key: r.get(2)?,
            mailbox: r.get(3)?,
            uids: serde_json::from_str(&uids_json).unwrap_or_default(),
            edit: serde_json::from_str(&edit_json).unwrap_or_default(),
            attempts: r.get(6)?,
        };
        let send_after: i64 = r.get(7)?;
        Ok((change, send_after))
    })?;
    rows.collect()
}

fn pending_changes_tx(
    conn: &mut Connection,
    account_id: &str,
    now_ms: i64,
) -> rusqlite::Result<Vec<PendingChange>> {
    conn.execute(
        "DELETE FROM pending_changes WHERE account_id = ?1 AND state = 'cancelled'",
        params![account_id],
    )?;
    let mut held = HashSet::new();
    let mut out = Vec::new();
    for (c, send_after) in list_pending_rows(conn, account_id)? {
        if send_after > now_ms || held.contains(&c.thread_key) {
            held.insert(c.thread_key);
        } else {
            out.push(c);
        }
    }
    Ok(out)
}

struct StoredChangeRow {
    account_id: String,
    thread_key: String,
    mailbox: String,
    uids: Vec<u32>,
    edit: MessageEdit,
    state: String,
    result: Option<ChangeResult>,
}

fn load_change_row(conn: &Connection, id: i64) -> rusqlite::Result<Option<StoredChangeRow>> {
    conn.query_row(
        "SELECT account_id, thread_key, mailbox, uids_json, edit_json, state, result_json
         FROM pending_changes WHERE id = ?1",
        params![id],
        |r| {
            let uids_json: String = r.get(3)?;
            let edit_json: String = r.get(4)?;
            let result_json: Option<String> = r.get(6)?;
            Ok(StoredChangeRow {
                account_id: r.get(0)?,
                thread_key: r.get(1)?,
                mailbox: r.get(2)?,
                uids: serde_json::from_str(&uids_json).unwrap_or_default(),
                edit: serde_json::from_str(&edit_json).unwrap_or_default(),
                state: r.get(5)?,
                result: result_json
                    .as_deref()
                    .and_then(|s| serde_json::from_str(s).ok()),
            })
        },
    )
    .optional()
}

fn inverse_of_edit(edit: &MessageEdit) -> MessageEdit {
    MessageEdit {
        add_flags: edit.remove_flags.clone(),
        remove_flags: edit.add_flags.clone(),
        add_labels: edit.remove_labels.clone(),
        remove_labels: edit.add_labels.clone(),
        move_to: None,
    }
}

fn inverse_change(c: &StoredChangeRow) -> Option<(String, Vec<u32>, MessageEdit)> {
    let Some(dest) = c.edit.move_to.as_deref() else {
        return Some((c.mailbox.clone(), c.uids.clone(), inverse_of_edit(&c.edit)));
    };
    let moved: Vec<u32> = c
        .result
        .as_ref()
        .and_then(|r| r.moved_uids.as_ref())
        .map(|u| u.iter().copied().filter(|&x| x > 0).collect())
        .unwrap_or_default();
    if moved.is_empty() {
        None
    } else {
        Some((
            dest.to_string(),
            moved,
            MessageEdit {
                move_to: Some(c.mailbox.clone()),
                ..Default::default()
            },
        ))
    }
}

fn relocate_moved_messages(
    tx: &Connection,
    c: &StoredChangeRow,
    dest: &str,
    moved_uids: &[u32],
) -> rusqlite::Result<()> {
    let is_gmail = is_gmail_account(tx, &c.account_id)?;
    let dest_in_inbox = i64::from(
        tx.query_row(
            "SELECT role FROM mailboxes WHERE account_id = ?1 AND path = ?2",
            params![c.account_id, dest],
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
    for (&old_uid, &new_uid) in c.uids.iter().zip(moved_uids.iter()) {
        if new_uid == 0 {
            continue;
        }
        let dest_exists: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM messages WHERE account_id = ?1 AND mailbox = ?2 AND uid = ?3)",
                params![c.account_id, dest, new_uid as i64],
                |r| r.get::<_, i64>(0),
            )?
            != 0;
        if dest_exists {
            tx.execute(
                "DELETE FROM messages WHERE account_id = ?1 AND mailbox = ?2 AND uid = ?3",
                params![c.account_id, c.mailbox, old_uid as i64],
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
                    c.account_id,
                    c.mailbox,
                    old_uid as i64,
                ],
            )?;
        }
    }
    let mine = my_addresses(tx)?;
    let _ = refresh_thread(tx, &c.account_id, &c.thread_key, &mine)?;
    Ok(())
}

fn change_applied_tx(
    conn: &mut Connection,
    id: i64,
    result: Option<&ChangeResult>,
) -> rusqlite::Result<Option<AccountId>> {
    let Some(mut c) = load_change_row(conn, id)? else {
        return Ok(None);
    };
    let result_json = result.and_then(|r| serde_json::to_string(r).ok());
    if c.state == "cancelled" {
        c.result = result.cloned();
        let inv = inverse_change(&c);
        let tx = conn.transaction()?;
        if let Some((mailbox, uids, edit)) = &inv {
            queue_change(
                &tx,
                NewPendingChange {
                    account_id: &c.account_id,
                    thread_key: &c.thread_key,
                    mailbox,
                    uids,
                    edit,
                    now_ms: 0,
                    send_after: 0,
                },
            )?;
        }
        tx.execute("DELETE FROM pending_changes WHERE id = ?1", params![id])?;
        tx.commit()?;
        return Ok(inv.map(|_| c.account_id));
    }

    let tx = conn.transaction()?;
    if let (Some(dest), Some(res)) = (c.edit.move_to.as_deref(), result)
        && let Some(moved_uids) = res.moved_uids.as_deref()
    {
        relocate_moved_messages(&tx, &c, dest, moved_uids)?;
    }
    tx.execute(
        "UPDATE pending_changes SET state = 'applied', last_error = NULL, result_json = ?1 WHERE id = ?2",
        params![result_json, id],
    )?;
    tx.execute(
        "DELETE FROM pending_changes
         WHERE state IN ('applied', 'undone')
           AND id <= COALESCE((SELECT max(id) FROM pending_changes), 0) - ?1",
        params![KEEP_APPLIED],
    )?;
    tx.commit()?;
    Ok(None)
}

fn change_failed_tx(
    conn: &mut Connection,
    id: i64,
    error: &str,
    rejected: bool,
) -> rusqlite::Result<i64> {
    if load_change_row(conn, id)?.is_some_and(|c| c.state == "cancelled") {
        conn.execute("DELETE FROM pending_changes WHERE id = ?1", params![id])?;
        return Ok(0);
    }
    conn.execute(
        "UPDATE pending_changes SET attempts = attempts + ?1, last_error = ?2 WHERE id = ?3",
        params![i64::from(rejected), error, id],
    )?;
    conn.query_row(
        "SELECT attempts FROM pending_changes WHERE id = ?1",
        params![id],
        |r| r.get::<_, i64>(0),
    )
    .optional()
    .map(|v| v.unwrap_or(0))
}

fn revert_locally(conn: &Connection, c: &StoredChangeRow) -> rusqlite::Result<bool> {
    let mut keys = BTreeSet::new();
    if c.edit.move_to.is_none() {
        for k in edit_messages(
            conn,
            &c.account_id,
            &c.mailbox,
            &c.uids,
            &inverse_of_edit(&c.edit),
        )? {
            keys.insert(k);
        }
    } else {
        let back = MessageEdit {
            move_to: Some(c.mailbox.clone()),
            ..Default::default()
        };
        for k in edit_messages(conn, &c.account_id, &c.mailbox, &c.uids, &back)? {
            keys.insert(k);
        }
        if let Some(dest) = c.edit.move_to.as_deref()
            && let Some(moved) = c.result.as_ref().and_then(|r| r.moved_uids.as_ref())
        {
            let positive: Vec<u32> = moved.iter().copied().filter(|&u| u > 0).collect();
            if !positive.is_empty() {
                for k in edit_messages(conn, &c.account_id, dest, &positive, &back)? {
                    keys.insert(k);
                }
            }
        }
    }
    let mine = my_addresses(conn)?;
    let mut inbox_changed = false;
    for k in keys {
        if refresh_thread(conn, &c.account_id, &k, &mine)? {
            inbox_changed = true;
        }
    }
    Ok(inbox_changed)
}

fn rollback_change_tx(conn: &mut Connection, id: i64) -> rusqlite::Result<Option<RollbackResult>> {
    let Some(c) = load_change_row(conn, id)? else {
        return Ok(None);
    };
    if c.state != "pending" {
        return Ok(None);
    }
    let tx = conn.transaction()?;
    tx.execute("DELETE FROM pending_changes WHERE id = ?1", params![id])?;
    let inbox_changed = revert_locally(&tx, &c)?;
    let subject: String = tx
        .query_row(
            "SELECT subject FROM threads WHERE account_id = ?1 AND thread_key = ?2",
            params![c.account_id, c.thread_key],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or_default();
    tx.commit()?;
    Ok(Some(RollbackResult {
        subject,
        inbox_changed,
    }))
}

fn undo_tx(conn: &mut Connection, ids: &[i64]) -> rusqlite::Result<UndoResult> {
    let mut sorted = ids.to_vec();
    sorted.sort_unstable_by(|a, b| b.cmp(a));
    for &id in &sorted {
        if let Some(c) = load_change_row(conn, id)?
            && c.state == "applied"
            && (c
                .edit
                .add_labels
                .as_ref()
                .is_some_and(|ls| ls.iter().any(|l| l == TRASH_LABEL))
                || inverse_change(&c).is_none())
        {
            return Ok(UndoResult::default());
        }
    }

    let mut accounts = BTreeSet::new();
    let mut inbox_changed = false;
    let tx = conn.transaction()?;
    for id in sorted {
        let Some(c) = load_change_row(&tx, id)? else {
            continue;
        };
        if c.state == "cancelled" || c.state == "undone" {
            continue;
        }
        if c.state == "pending" {
            tx.execute(
                "UPDATE pending_changes SET state = 'cancelled' WHERE id = ?1",
                params![id],
            )?;
        } else {
            tx.execute(
                "UPDATE pending_changes SET state = 'undone' WHERE id = ?1",
                params![id],
            )?;
            if let Some((mailbox, uids, edit)) = inverse_change(&c) {
                queue_change(
                    &tx,
                    NewPendingChange {
                        account_id: &c.account_id,
                        thread_key: &c.thread_key,
                        mailbox: &mailbox,
                        uids: &uids,
                        edit: &edit,
                        now_ms: 0,
                        send_after: 0,
                    },
                )?;
                accounts.insert(c.account_id.clone());
            }
        }
        if revert_locally(&tx, &c)? {
            inbox_changed = true;
        }
    }
    tx.commit()?;
    Ok(UndoResult {
        accounts: accounts.into_iter().collect(),
        inbox_changed,
    })
}
