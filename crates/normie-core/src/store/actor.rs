//! SQLite WAL single-writer actor and read-only worker connection with idle memory shrink.

use crate::domain::{AccountId, AccountKind, FlagChange, PendingChange, RemoteHeader, SyncState};
use crate::store::migrations::{SchemaError, apply_migrations};
use rusqlite::{Connection, OpenFlags, params};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::Duration;
use thiserror::Error;

// `fake.rs` reaches through this module for the shared rebuild helper.
pub(crate) use crate::store::queries::rebuild_contacts_tx;

const DEFAULT_IDLE_SHRINK: Duration = Duration::from_secs(5);

/// How long a `Delete` waits in `pending_changes` before server replay so `Undo` (`z`) can cancel it.
pub const DELETE_HOLD_MS: i64 = 10_000;

/// Number of permanent server rejections (`NO`/`BAD`) before a queued edit is rolled back locally.
pub const MAX_REJECTIONS: i64 = 3;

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
    pub touched_threads: Vec<String>,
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

/// Kind of future scheduled local alert queried from `Store`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScheduledAlertKind {
    Snooze,
    Reminder,
}

/// Active future `Snooze` or `Reminder` entry with resolved `Thread` or `Outbox` metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduledAlert {
    pub kind: ScheduledAlertKind,
    pub account_id: AccountId,
    pub target_id: String,
    pub thread_key: Option<String>,
    pub due_at_ms: i64,
    pub subject: String,
    pub participant: String,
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

    /// Checkpoints committed WAL frames into the main SQLite database file so background
    /// execution can exit cleanly without leaving un-checkpointed WAL state.
    pub fn flush(&self) -> Result<(), StoreError> {
        self.with_writer(|conn| conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE);"))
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
