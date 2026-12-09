//! `MailProvider` trait skeleton and capability flags (ADR-0003).

use async_trait::async_trait;
use normie_core::domain::{
    Caps, ChangeSet, MailEvent, Mailbox, MailboxRole, MessageEdit, RawMessage, RemoteHeader,
    SyncState,
};
use std::collections::HashMap;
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

/// Options constraining a mailbox sync window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChangesOptions {
    /// Only consider messages dated on or after this timestamp (ms since epoch).
    pub window_start: i64,
}

/// Structured search query sent to an IMAP server (`X-GM-RAW` on Gmail; IMAP `SEARCH` elsewhere).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ServerQuery {
    pub raw: String,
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

    fn headers(&self, _mailbox: &str, _uids: &[u32]) -> Result<Vec<RemoteHeader>, SyncError> {
        Ok(Vec::new())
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

    fn search(&self, _mailbox: &str, _query: &ServerQuery) -> Result<Vec<u32>, SyncError> {
        Ok(Vec::new())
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
