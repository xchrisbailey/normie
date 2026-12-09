//! `MailProvider` trait skeleton and capability flags (ADR-0003).

use normie_core::domain::{
    Caps, ChangeSet, Mailbox, MailboxRole, MessageEdit, RawMessage, RemoteHeader, SyncState,
};
use std::collections::HashMap;
use thiserror::Error;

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
