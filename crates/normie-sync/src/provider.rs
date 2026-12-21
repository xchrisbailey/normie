//! `MailProvider` trait skeleton and capability flags (ADR-0003).

use crate::mime::extract_text;
use async_trait::async_trait;
use mail_parser::MessageParser;
use normie_core::current_epoch_ms;
use normie_core::domain::{
    Address, Caps, ChangeSet, MailEvent, Mailbox, MailboxRole, MessageEdit, RawMessage,
    RemoteHeader, SyncState,
};
use normie_core::mime::extract_attachments;
pub use normie_core::search::{SearchField, ServerQuery, server_query};
use normie_core::store::{ApplyChangesBatch, BodyInput, Store};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use thiserror::Error;
use tokio::sync::{mpsc, watch};

/// Errors returned by a [`MailProvider`].
#[derive(Debug, Error)]
pub enum SyncError {
    #[error("provider not connected")]
    NotConnected,
    #[error("server rejected edit: {0}")]
    Rejected(String),
    #[error("sync error: {0}")]
    Other(String),
}

impl SyncError {
    /// Returns `true` when this error indicates OAuth / account re-authentication is required
    /// rather than a transient network or server fault.
    pub fn is_sign_in_required(&self) -> bool {
        match self {
            Self::Rejected(msg) => {
                msg.contains("Sign-in required:")
                    || msg.contains("no stored Google OAuth credentials")
                    || msg.contains("stored credential is not a Google OAuth token set")
            }
            _ => false,
        }
    }
}

/// Options constraining a mailbox sync window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChangesOptions {
    /// Only consider messages dated on or after this timestamp (ms since epoch).
    pub window_start: i64,
}

/// Single abstraction for Gmail IMAP, iCloud IMAP, and generic IMAP providers.
///
/// Differences between servers are expressed through [`Caps`] rather than separate provider code paths.
pub trait MailProvider: Send + Sync {
    /// Optional [`AccountId`](normie_core::domain::AccountId) bound to this provider instance.
    fn account_id(&self) -> Option<&str> {
        None
    }

    /// Returns the server's capability flags.
    fn caps(&self) -> Caps;

    /// Connects and authenticates with the mail server.
    fn connect(&mut self) -> Result<(), SyncError>;

    /// Closes the mail server connection.
    fn close(&mut self) -> Result<(), SyncError>;

    /// Lists mailboxes with detected special-use [`MailboxRole`]s.
    fn list_mailboxes(&self) -> Result<Vec<Mailbox>, SyncError>;

    /// Pulls new headers, flag deltas, and vanished UIDs since `since`.
    fn changes(
        &self,
        mailbox: &str,
        since: Option<&SyncState>,
        opts: ChangesOptions,
    ) -> Result<ChangeSet, SyncError>;

    /// Lists all UIDs inside the sync window for deletion diffing when `QRESYNC` is unavailable.
    fn uids(&self, mailbox: &str, opts: ChangesOptions) -> Result<Vec<u32>, SyncError>;

    /// Fetches headers for specific UIDs.
    fn headers(&self, mailbox: &str, uids: &[u32]) -> Result<Vec<RemoteHeader>, SyncError>;

    /// Fetches raw RFC 5322 message bodies for specific UIDs.
    fn fetch_bodies(&self, mailbox: &str, uids: &[u32]) -> Result<Vec<RawMessage>, SyncError>;

    /// Applies flag or label edits to messages in `mailbox`.
    fn edit(&mut self, mailbox: &str, uids: &[u32], edit: &MessageEdit) -> Result<(), SyncError>;

    /// Searches a mailbox on the server and returns matching UIDs.
    fn search(&self, mailbox: &str, query: &ServerQuery) -> Result<Vec<u32>, SyncError>;

    /// Searches relevant mailboxes on the server, fetches older matching messages not yet in
    /// `store`, and persists them cleanly. Returns the number of newly persisted messages.
    fn search_server(
        &mut self,
        account_id: &str,
        store: &Store,
        query: &ServerQuery,
    ) -> Result<usize, SyncError> {
        if query.is_empty() {
            return Ok(0);
        }
        let boxes = self.list_mailboxes()?;
        let targets = search_target_mailboxes(self.caps(), &boxes, query);
        let now_ms = current_epoch_ms();
        let mut fetched = 0usize;

        for mailbox in targets {
            let hits = self.search(&mailbox, query)?;
            let missing = missing_search_uids(account_id, &mailbox, &hits, store)?;
            if missing.is_empty() {
                continue;
            }
            let headers = self.headers(&mailbox, &missing)?;
            let header_count = headers.len();
            if header_count > 0 {
                store
                    .apply_changes(
                        account_id,
                        &mailbox,
                        &ApplyChangesBatch {
                            headers,
                            ..Default::default()
                        },
                        now_ms,
                    )
                    .map_err(|e| SyncError::Other(e.to_string()))?;
            }
            for chunk in missing.chunks(50) {
                let raws = self.fetch_bodies(&mailbox, chunk)?;
                let inputs: Vec<BodyInput> = raws
                    .into_iter()
                    .map(|r| {
                        let text = extract_text(&r.raw);
                        BodyInput {
                            uid: r.uid,
                            raw: r.raw,
                            text,
                        }
                    })
                    .collect();
                if !inputs.is_empty() {
                    store
                        .put_bodies(account_id, &mailbox, &inputs)
                        .map_err(|e| SyncError::Other(e.to_string()))?;
                }
            }
            fetched += header_count;
        }
        Ok(fetched)
    }

    /// Moves messages to `destination` and returns new UIDs (0 where unknown).
    fn move_messages(
        &mut self,
        mailbox: &str,
        uids: &[u32],
        destination: &str,
    ) -> Result<Vec<u32>, SyncError>;
}

/// Dedicated second-connection `IDLE` watcher handle (independent of the command session lock).
#[async_trait]
pub trait IdleWatcher: Send + Sync {
    async fn watch_idle(
        &self,
        mailbox: &str,
        cancel: watch::Receiver<bool>,
        events: mpsc::UnboundedSender<MailEvent>,
    ) -> Result<(), SyncError>;
}

struct NoopIdleWatcher;

#[async_trait]
impl IdleWatcher for NoopIdleWatcher {
    async fn watch_idle(
        &self,
        _mailbox: &str,
        mut cancel: watch::Receiver<bool>,
        _events: mpsc::UnboundedSender<MailEvent>,
    ) -> Result<(), SyncError> {
        while !*cancel.borrow() {
            if cancel.changed().await.is_err() {
                break;
            }
        }
        Ok(())
    }
}

/// Async [`MailProvider`] abstraction driven by the background Tokio [`SyncEngine`](crate::sync_engine::SyncEngine).
#[async_trait]
pub trait AsyncMailProvider: Send + Sync {
    /// Returns the server's capability flags.
    fn caps(&self) -> Caps;

    /// Connects and authenticates with the mail server.
    async fn connect(&mut self) -> Result<(), SyncError>;

    /// Closes the mail server connection.
    async fn close(&mut self) -> Result<(), SyncError>;

    /// Lists mailboxes with detected special-use [`MailboxRole`]s.
    async fn list_mailboxes(&mut self) -> Result<Vec<Mailbox>, SyncError>;

    /// Pulls new headers, flag deltas, and vanished UIDs since `since`.
    async fn changes(
        &mut self,
        mailbox: &str,
        since: Option<&SyncState>,
        opts: ChangesOptions,
    ) -> Result<ChangeSet, SyncError>;

    /// Lists all UIDs inside the sync window for deletion diffing when `QRESYNC` is unavailable.
    async fn uids(&mut self, mailbox: &str, opts: ChangesOptions) -> Result<Vec<u32>, SyncError>;

    /// Lists all UIDs dated strictly before `before_ms` for older header backfill.
    async fn uids_before(&mut self, mailbox: &str, before_ms: i64) -> Result<Vec<u32>, SyncError>;

    /// Fetches headers for specific UIDs.
    async fn headers(
        &mut self,
        mailbox: &str,
        uids: &[u32],
    ) -> Result<Vec<RemoteHeader>, SyncError>;

    /// Fetches raw RFC 5322 message bodies for specific UIDs.
    async fn fetch_bodies(
        &mut self,
        mailbox: &str,
        uids: &[u32],
    ) -> Result<Vec<RawMessage>, SyncError>;

    /// Applies flag or label edits to messages in `mailbox`.
    async fn edit(
        &mut self,
        mailbox: &str,
        uids: &[u32],
        edit: &MessageEdit,
    ) -> Result<(), SyncError>;

    /// Searches a mailbox on the server and returns matching UIDs.
    async fn search(&mut self, mailbox: &str, query: &ServerQuery) -> Result<Vec<u32>, SyncError>;

    /// Searches relevant mailboxes on the server, fetches older matching messages not yet in
    /// `store`, and persists them cleanly. Returns the number of newly persisted messages.
    async fn search_server(
        &mut self,
        account_id: &str,
        store: &Store,
        query: &ServerQuery,
    ) -> Result<usize, SyncError> {
        let boxes = self.list_mailboxes().await?;
        let outcome =
            search_server_with_async_provider(self, account_id, &boxes, store, query).await?;
        Ok(outcome.fetched)
    }

    /// Moves messages to `destination` and returns new UIDs (0 where unknown).
    async fn move_messages(
        &mut self,
        mailbox: &str,
        uids: &[u32],
        destination: &str,
    ) -> Result<Vec<u32>, SyncError>;

    /// Appends a raw message to `mailbox`, returning its `APPENDUID` if provided by `UIDPLUS`.
    async fn append(
        &mut self,
        mailbox: &str,
        raw: &[u8],
        flags: &[String],
    ) -> Result<Option<u32>, SyncError>;

    /// Marks `uids` as `\Deleted` and expunges them from `mailbox`.
    async fn delete_messages(&mut self, mailbox: &str, uids: &[u32]) -> Result<(), SyncError>;

    /// Creates a mailbox on the server.
    async fn create_mailbox(&mut self, mailbox: &str) -> Result<(), SyncError>;

    /// Returns a standalone [`IdleWatcher`] that opens its own second connection for `IDLE`.
    fn idle_watcher(&self) -> Arc<dyn IdleWatcher>;
}

/// Gmail default capability flags (Labels, server `X-GM-THRID`, `CONDSTORE` without `QRESYNC`).
pub const GMAIL_CAPS: Caps = Caps {
    condstore: true,
    qresync: false,
    move_cap: true,
    labels: true,
    server_threads: true,
    saves_sent: true,
};

/// iCloud default capability flags (folders, `CONDSTORE` + `QRESYNC`, no `MOVE`).
pub const ICLOUD_CAPS: Caps = Caps {
    condstore: true,
    qresync: true,
    move_cap: false,
    labels: false,
    server_threads: false,
    saves_sent: false,
};

/// In-memory [`MailProvider`] skeleton for tests and local fake accounts.
#[derive(Debug, Clone)]
pub struct FakeMailProvider {
    account_id: Option<String>,
    caps: Caps,
    mailboxes: Vec<Mailbox>,
    connected: bool,
    email: String,
    raw_messages: HashMap<(String, u32), Vec<u8>>,
}

impl FakeMailProvider {
    /// Creates a Gmail-shaped fake provider.
    pub fn gmail(email: impl Into<String>) -> Self {
        Self {
            account_id: None,
            caps: GMAIL_CAPS,
            mailboxes: vec![
                Mailbox {
                    path: "INBOX".to_string(),
                    role: Some(MailboxRole::Inbox),
                },
                Mailbox {
                    path: "[Gmail]/All Mail".to_string(),
                    role: Some(MailboxRole::All),
                },
                Mailbox {
                    path: "[Gmail]/Sent Mail".to_string(),
                    role: Some(MailboxRole::Sent),
                },
                Mailbox {
                    path: "[Gmail]/Drafts".to_string(),
                    role: Some(MailboxRole::Drafts),
                },
            ],
            connected: false,
            email: email.into(),
            raw_messages: HashMap::new(),
        }
    }

    /// Creates an iCloud-shaped fake provider.
    pub fn icloud(email: impl Into<String>) -> Self {
        Self {
            account_id: None,
            caps: ICLOUD_CAPS,
            mailboxes: vec![
                Mailbox {
                    path: "INBOX".to_string(),
                    role: Some(MailboxRole::Inbox),
                },
                Mailbox {
                    path: "Sent Messages".to_string(),
                    role: Some(MailboxRole::Sent),
                },
                Mailbox {
                    path: "Drafts".to_string(),
                    role: Some(MailboxRole::Drafts),
                },
                Mailbox {
                    path: "Archive".to_string(),
                    role: Some(MailboxRole::Archive),
                },
                Mailbox {
                    path: "Deleted Messages".to_string(),
                    role: Some(MailboxRole::Trash),
                },
            ],
            connected: false,
            email: email.into(),
            raw_messages: HashMap::new(),
        }
    }

    /// Binds this provider to an explicit [`AccountId`](normie_core::domain::AccountId).
    pub fn with_account_id(mut self, account_id: impl Into<String>) -> Self {
        self.account_id = Some(account_id.into());
        self
    }

    /// Registers raw RFC 5322 bytes served by [`MailProvider::fetch_bodies`].
    pub fn with_raw_message(mut self, mailbox: impl Into<String>, uid: u32, raw: Vec<u8>) -> Self {
        self.raw_messages.insert((mailbox.into(), uid), raw);
        self
    }

    /// Returns the account email configured for this fake provider.
    pub fn email(&self) -> &str {
        &self.email
    }
}

impl MailProvider for FakeMailProvider {
    fn account_id(&self) -> Option<&str> {
        self.account_id.as_deref()
    }

    fn caps(&self) -> Caps {
        self.caps
    }

    fn connect(&mut self) -> Result<(), SyncError> {
        self.connected = true;
        Ok(())
    }

    fn close(&mut self) -> Result<(), SyncError> {
        self.connected = false;
        Ok(())
    }

    fn list_mailboxes(&self) -> Result<Vec<Mailbox>, SyncError> {
        Ok(self.mailboxes.clone())
    }

    fn changes(
        &self,
        _mailbox: &str,
        _since: Option<&SyncState>,
        _opts: ChangesOptions,
    ) -> Result<ChangeSet, SyncError> {
        Ok(ChangeSet {
            state: SyncState {
                uid_validity: "1".to_string(),
                uid_next: 1,
                highest_modseq: self.caps.condstore.then(|| "1".to_string()),
            },
            reset: false,
            headers: Vec::new(),
            flag_changes: Vec::new(),
            vanished: Vec::new(),
        })
    }

    fn uids(&self, _mailbox: &str, _opts: ChangesOptions) -> Result<Vec<u32>, SyncError> {
        Ok(Vec::new())
    }

    fn headers(&self, mailbox: &str, uids: &[u32]) -> Result<Vec<RemoteHeader>, SyncError> {
        let mut out = Vec::new();
        for &uid in uids {
            let Some(raw) = self.raw_messages.get(&(mailbox.to_string(), uid)) else {
                continue;
            };
            if let Some(h) = parse_fake_remote_header(mailbox, uid, raw, self.caps.labels) {
                out.push(h);
            }
        }
        Ok(out)
    }

    fn fetch_bodies(&self, mailbox: &str, uids: &[u32]) -> Result<Vec<RawMessage>, SyncError> {
        Ok(uids
            .iter()
            .filter_map(|uid| {
                self.raw_messages
                    .get(&(mailbox.to_string(), *uid))
                    .map(|raw| RawMessage {
                        uid: *uid,
                        raw: raw.clone(),
                    })
            })
            .collect())
    }

    fn edit(
        &mut self,
        _mailbox: &str,
        _uids: &[u32],
        _edit: &MessageEdit,
    ) -> Result<(), SyncError> {
        if !self.connected {
            return Err(SyncError::NotConnected);
        }
        Ok(())
    }

    fn search(&self, mailbox: &str, query: &ServerQuery) -> Result<Vec<u32>, SyncError> {
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let mut uids: Vec<u32> = self
            .raw_messages
            .iter()
            .filter_map(|((mb, uid), raw)| {
                if mb != mailbox {
                    return None;
                }
                matches_raw_message(mb, raw, &[], &[], None, query).then_some(*uid)
            })
            .collect();
        uids.sort_unstable();
        Ok(uids)
    }

    fn move_messages(
        &mut self,
        _mailbox: &str,
        uids: &[u32],
        _destination: &str,
    ) -> Result<Vec<u32>, SyncError> {
        if !self.connected {
            return Err(SyncError::NotConnected);
        }
        Ok(vec![0; uids.len()])
    }
}

#[async_trait]
impl AsyncMailProvider for FakeMailProvider {
    fn caps(&self) -> Caps {
        MailProvider::caps(self)
    }

    async fn connect(&mut self) -> Result<(), SyncError> {
        MailProvider::connect(self)
    }

    async fn close(&mut self) -> Result<(), SyncError> {
        MailProvider::close(self)
    }

    async fn list_mailboxes(&mut self) -> Result<Vec<Mailbox>, SyncError> {
        MailProvider::list_mailboxes(self)
    }

    async fn changes(
        &mut self,
        mailbox: &str,
        since: Option<&SyncState>,
        opts: ChangesOptions,
    ) -> Result<ChangeSet, SyncError> {
        MailProvider::changes(self, mailbox, since, opts)
    }

    async fn uids(&mut self, mailbox: &str, opts: ChangesOptions) -> Result<Vec<u32>, SyncError> {
        MailProvider::uids(self, mailbox, opts)
    }

    async fn uids_before(
        &mut self,
        _mailbox: &str,
        _before_ms: i64,
    ) -> Result<Vec<u32>, SyncError> {
        Ok(Vec::new())
    }

    async fn headers(
        &mut self,
        mailbox: &str,
        uids: &[u32],
    ) -> Result<Vec<RemoteHeader>, SyncError> {
        MailProvider::headers(self, mailbox, uids)
    }

    async fn fetch_bodies(
        &mut self,
        mailbox: &str,
        uids: &[u32],
    ) -> Result<Vec<RawMessage>, SyncError> {
        MailProvider::fetch_bodies(self, mailbox, uids)
    }

    async fn edit(
        &mut self,
        mailbox: &str,
        uids: &[u32],
        edit: &MessageEdit,
    ) -> Result<(), SyncError> {
        MailProvider::edit(self, mailbox, uids, edit)
    }

    async fn search(&mut self, mailbox: &str, query: &ServerQuery) -> Result<Vec<u32>, SyncError> {
        MailProvider::search(self, mailbox, query)
    }

    async fn move_messages(
        &mut self,
        mailbox: &str,
        uids: &[u32],
        destination: &str,
    ) -> Result<Vec<u32>, SyncError> {
        MailProvider::move_messages(self, mailbox, uids, destination)
    }

    async fn append(
        &mut self,
        _mailbox: &str,
        _raw: &[u8],
        _flags: &[String],
    ) -> Result<Option<u32>, SyncError> {
        if !self.connected {
            return Err(SyncError::NotConnected);
        }
        Ok(None)
    }

    async fn delete_messages(&mut self, mailbox: &str, uids: &[u32]) -> Result<(), SyncError> {
        if !self.connected {
            return Err(SyncError::NotConnected);
        }
        for uid in uids {
            self.raw_messages.remove(&(mailbox.to_string(), *uid));
        }
        Ok(())
    }

    async fn create_mailbox(&mut self, mailbox: &str) -> Result<(), SyncError> {
        if !self.mailboxes.iter().any(|m| m.path == mailbox) {
            self.mailboxes.push(Mailbox {
                path: mailbox.to_string(),
                role: None,
            });
        }
        Ok(())
    }

    fn idle_watcher(&self) -> Arc<dyn IdleWatcher> {
        Arc::new(NoopIdleWatcher)
    }
}

const MAX_SERVER_SEARCH_PER_MAILBOX: usize = 200;

/// Summary returned by [`search_server_with_async_provider`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ServerSearchOutcome {
    pub fetched: usize,
    pub inbox_changed: bool,
    pub updated_threads: Vec<String>,
}

/// Selects target mailboxes for server search: Gmail searches `[Gmail]/All Mail` (or `All`);
/// generic IMAP searches all non-Junk, non-Drafts folders (narrowed by `label:` if given).
pub fn search_target_mailboxes(
    caps: Caps,
    mailboxes: &[Mailbox],
    query: &ServerQuery,
) -> Vec<String> {
    if caps.labels {
        if let Some(all) = mailboxes.iter().find(|m| m.role == Some(MailboxRole::All)) {
            return vec![all.path.clone()];
        }
        if let Some(inbox) = mailboxes
            .iter()
            .find(|m| m.role == Some(MailboxRole::Inbox))
        {
            return vec![inbox.path.clone()];
        }
    }
    let candidate_boxes: Vec<&Mailbox> = mailboxes
        .iter()
        .filter(|m| !matches!(m.role, Some(MailboxRole::Junk | MailboxRole::Drafts)))
        .collect();
    if !query.labels.is_empty() && !caps.labels {
        let narrowed: Vec<String> = candidate_boxes
            .iter()
            .filter(|m| {
                query.labels.iter().any(|lbl| {
                    m.path.eq_ignore_ascii_case(lbl)
                        || m.path
                            .rsplit('/')
                            .next()
                            .is_some_and(|leaf| leaf.eq_ignore_ascii_case(lbl))
                })
            })
            .map(|m| m.path.clone())
            .collect();
        if !narrowed.is_empty() {
            return narrowed;
        }
    }
    candidate_boxes
        .into_iter()
        .map(|m| m.path.clone())
        .collect()
}

fn missing_search_uids(
    account_id: &str,
    mailbox: &str,
    hits: &[u32],
    store: &Store,
) -> Result<Vec<u32>, SyncError> {
    if hits.is_empty() {
        return Ok(Vec::new());
    }
    let known: HashSet<u32> = store
        .known_uids(account_id, mailbox, 0)
        .map_err(|e| SyncError::Other(e.to_string()))?
        .into_iter()
        .collect();
    let mut missing: Vec<u32> = hits
        .iter()
        .copied()
        .filter(|u| !known.contains(u))
        .collect();
    missing.sort_unstable_by(|a, b| b.cmp(a));
    missing.truncate(MAX_SERVER_SEARCH_PER_MAILBOX);
    Ok(missing)
}

/// Searches relevant mailboxes via `provider`, fetches missing headers & bodies, and persists them
/// into `store`.
pub async fn search_server_with_async_provider<P: AsyncMailProvider + ?Sized>(
    provider: &mut P,
    account_id: &str,
    mailboxes: &[Mailbox],
    store: &Store,
    query: &ServerQuery,
) -> Result<ServerSearchOutcome, SyncError> {
    if query.is_empty() {
        return Ok(ServerSearchOutcome::default());
    }
    let targets = search_target_mailboxes(provider.caps(), mailboxes, query);
    let now_ms = current_epoch_ms();
    let mut outcome = ServerSearchOutcome::default();
    let mut updated_threads = BTreeSet::new();

    for mailbox in targets {
        let hits = provider.search(&mailbox, query).await?;
        let missing = missing_search_uids(account_id, &mailbox, &hits, store)?;
        if missing.is_empty() {
            continue;
        }
        let headers = provider.headers(&mailbox, &missing).await?;
        let header_count = headers.len();
        if header_count > 0 {
            let apply_res = store
                .apply_changes(
                    account_id,
                    &mailbox,
                    &ApplyChangesBatch {
                        headers,
                        ..Default::default()
                    },
                    now_ms,
                )
                .map_err(|e| SyncError::Other(e.to_string()))?;
            outcome.inbox_changed |= apply_res.inbox_changed;
            updated_threads.extend(apply_res.touched_threads);
        }
        for chunk in missing.chunks(50) {
            let raws = provider.fetch_bodies(&mailbox, chunk).await?;
            let inputs: Vec<BodyInput> = raws
                .into_iter()
                .map(|r| {
                    let text = extract_text(&r.raw);
                    BodyInput {
                        uid: r.uid,
                        raw: r.raw,
                        text,
                    }
                })
                .collect();
            if !inputs.is_empty() {
                let put_res = store
                    .put_bodies(account_id, &mailbox, &inputs)
                    .map_err(|e| SyncError::Other(e.to_string()))?;
                outcome.inbox_changed |= put_res.inbox_changed;
                updated_threads.extend(put_res.thread_keys);
            }
        }
        outcome.fetched += header_count;
    }

    outcome.updated_threads = updated_threads.into_iter().collect();
    Ok(outcome)
}

/// Evaluates a [`ServerQuery`] against raw RFC 5322 message bytes, flags, labels, and date.
pub fn matches_raw_message(
    mailbox: &str,
    raw: &[u8],
    flags: &[String],
    labels: &[String],
    date_ms_override: Option<i64>,
    query: &ServerQuery,
) -> bool {
    let parsed_msg = MessageParser::default().parse(raw);
    let subject = parsed_msg
        .as_ref()
        .and_then(|m| m.subject())
        .unwrap_or("")
        .to_ascii_lowercase();
    let from_text = parsed_msg
        .as_ref()
        .and_then(|m| m.from())
        .map(|l| {
            l.mailboxes()
                .map(|mb| format!("{} {}", mb.name().unwrap_or(""), mb.address().unwrap_or("")))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default()
        .to_ascii_lowercase();
    let to_text = parsed_msg
        .as_ref()
        .and_then(|m| m.to())
        .map(|l| {
            l.mailboxes()
                .map(|mb| format!("{} {}", mb.name().unwrap_or(""), mb.address().unwrap_or("")))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default()
        .to_ascii_lowercase();
    let body_text = extract_text(raw).to_ascii_lowercase();
    let date_ms = date_ms_override.or_else(|| {
        parsed_msg
            .as_ref()
            .and_then(|m| m.date())
            .map(|dt| dt.to_timestamp() * 1000)
    });

    if let Some(want_unread) = query.unread {
        let is_unread = !flags.iter().any(|f| f.eq_ignore_ascii_case("\\Seen"));
        if is_unread != want_unread {
            return false;
        }
    }
    if let Some(want_starred) = query.starred {
        let is_starred = flags.iter().any(|f| f.eq_ignore_ascii_case("\\Flagged"));
        if is_starred != want_starred {
            return false;
        }
    }
    if let Some(want_att) = query.has_attachment {
        let has_att = !extract_attachments(raw).is_empty();
        if has_att != want_att {
            return false;
        }
    }
    if let Some(after) = query.after_ms
        && date_ms.is_none_or(|d| d < after)
    {
        return false;
    }
    if let Some(before) = query.before_ms
        && date_ms.is_none_or(|d| d >= before)
    {
        return false;
    }
    for want_label in &query.labels {
        let matched = mailbox.eq_ignore_ascii_case(want_label)
            || labels.iter().any(|l| l.eq_ignore_ascii_case(want_label));
        if !matched {
            return false;
        }
    }

    let combined = format!("{subject} {from_text} {to_text} {body_text}");
    query.terms.iter().all(|t| {
        let needle = t.text.to_ascii_lowercase();
        match t.field {
            Some(SearchField::From) => from_text.contains(&needle),
            Some(SearchField::To) => to_text.contains(&needle),
            Some(SearchField::Subject) => subject.contains(&needle),
            None => combined.contains(&needle),
        }
    })
}

fn parse_fake_remote_header(
    mailbox: &str,
    uid: u32,
    raw: &[u8],
    gmail: bool,
) -> Option<RemoteHeader> {
    let msg = MessageParser::default().parse_headers(raw)?;
    let subject = msg.subject().unwrap_or("").to_string();
    let from = msg
        .from()
        .and_then(|l| l.mailboxes().next())
        .and_then(|mb| {
            mb.address().map(|addr| Address {
                name: mb.name().map(str::to_string),
                address: addr.to_string(),
            })
        });
    let to: Vec<Address> = msg
        .to()
        .map(|l| {
            l.mailboxes()
                .filter_map(|mb| {
                    mb.address().map(|addr| Address {
                        name: mb.name().map(str::to_string),
                        address: addr.to_string(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let date = msg
        .date()
        .map(|dt| dt.to_timestamp() * 1000)
        .unwrap_or(1_700_000_000_000);
    let message_id = msg.message_id().map(|s| format!("<{s}>"));
    let labels = if gmail {
        Vec::new()
    } else {
        vec![mailbox.to_string()]
    };
    Some(RemoteHeader {
        uid,
        remote_id: format!("{mailbox}:{uid}"),
        thread_id: gmail.then(|| format!("fake-thr-{uid}")),
        message_id,
        in_reply_to: None,
        references: None,
        subject,
        from,
        to,
        date,
        flags: Vec::new(),
        labels,
        is_list: Some(false),
    })
}
