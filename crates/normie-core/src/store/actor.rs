//! SQLite WAL single-writer actor and read-only worker connection with idle memory shrink.

use crate::domain::{
    AccountKind, Address, AttachmentInfo, RowTags, ThreadMessage, ThreadRow, thread_row_key,
};
use crate::mime::{
    AttachmentContent, ParsedBody, extract_attachment_content, parse_message_body,
    resolve_cid_images,
};
use crate::store::migrations::{SchemaError, apply_migrations};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use std::collections::HashSet;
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
