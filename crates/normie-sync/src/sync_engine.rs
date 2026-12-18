//! Per-`Account` background Tokio sync + `IDLE` loop (`src/core/sync-engine.ts` parity).

use crate::mime::extract_text;
use crate::provider::{
    AsyncMailProvider, ChangesOptions, ServerQuery, SyncError, search_server_with_async_provider,
};
use crate::smtp::build_draft_mime;
use normie_core::current_epoch_ms;
use normie_core::domain::{
    AccountId, AccountKind, Address, Caps, ChangeResult, MailEvent, Mailbox, MailboxRole,
    OutgoingMessage, PendingStatus, RemoteHeader, SNOOZED_LABEL, parse_addresses,
};
use normie_core::store::{ApplyChangesBatch, BodyInput, MAX_REJECTIONS, Store};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, Notify, mpsc, watch};

const DAY_MS: i64 = 86_400_000;
const CHUNK_SIZE: usize = 500;

/// Current synchronization state for an `Account`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum AccountSyncStatus {
    #[default]
    Idle,
    Syncing,
    Error(String),
}

/// Notification emitted when a queued triage edit fails permanently and is rolled back locally.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeRollbackNotice {
    pub account_id: AccountId,
    pub thread_key: String,
    pub subject: String,
    pub error: String,
}

/// Summary returned by [`SyncEngine::replay`] / [`SyncEngine::replay_at`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ReplayOutcome {
    pub applied: usize,
    pub rolled_back: usize,
    pub had_rejection: bool,
    pub had_transient_failure: bool,
    pub next_send_at: Option<i64>,
}

/// Summary returned by [`SyncEngine::sync_drafts`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DraftSyncOutcome {
    pub uploaded: usize,
    pub deleted: usize,
}

/// Summary returned by [`SyncEngine::sync_inbox_delta`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InboxDeltaOutcome {
    pub new_mail: usize,
    pub arrived_threads: Vec<String>,
    pub canceled: bool,
}

async fn wait_cancelled(cancel: &watch::Receiver<bool>) {
    if *cancel.borrow() {
        return;
    }
    let mut rx = cancel.clone();
    while !*rx.borrow() {
        if rx.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

async fn run_cancellable<T>(
    cancel: Option<&watch::Receiver<bool>>,
    fut: impl std::future::Future<Output = T>,
) -> Option<T> {
    let Some(cancel) = cancel else {
        return Some(fut.await);
    };
    if *cancel.borrow() {
        return None;
    }
    tokio::select! {
        biased;
        _ = wait_cancelled(cancel) => None,
        res = fut => Some(res),
    }
}

fn is_canceled(cancel: Option<&watch::Receiver<bool>>) -> bool {
    cancel.is_some_and(|c| *c.borrow())
}

/// Callback invoked when an `Account`'s sync status changes.
pub type StatusCallback = Arc<dyn Fn(&str, AccountSyncStatus) + Send + Sync>;
/// Callback invoked when synced changes alter the `Unified Inbox`.
pub type InboxChangedCallback = Arc<dyn Fn(&str) + Send + Sync>;
/// Callback invoked with newly arrived `Thread` keys (`"account_id:thread_key"`) after incremental sync.
pub type ArrivedThreadsCallback = Arc<dyn Fn(Vec<String>) + Send + Sync>;
/// Callback invoked when the pending triage/outbox status changes.
pub type PendingStatusCallback = Arc<dyn Fn(PendingStatus) + Send + Sync>;
/// Callback invoked when a change fails permanently and is rolled back locally.
pub type ChangeFailedCallback = Arc<dyn Fn(ChangeRollbackNotice) + Send + Sync>;

/// Observability callbacks emitted by [`SyncEngine`] to the UI layer.
#[derive(Clone)]
pub struct SyncObserver {
    pub on_status: StatusCallback,
    pub on_inbox_changed: InboxChangedCallback,
    pub on_arrived_threads: ArrivedThreadsCallback,
    pub on_pending_changed: PendingStatusCallback,
    pub on_change_failed: ChangeFailedCallback,
}

impl Default for SyncObserver {
    fn default() -> Self {
        Self {
            on_status: Arc::new(|_, _| {}),
            on_inbox_changed: Arc::new(|_| {}),
            on_arrived_threads: Arc::new(|_| {}),
            on_pending_changed: Arc::new(|_| {}),
            on_change_failed: Arc::new(|_| {}),
        }
    }
}

/// Configuration for a per-`Account` [`SyncEngine`].
#[derive(Debug, Clone)]
pub struct SyncEngineConfig {
    pub account_id: AccountId,
    pub kind: AccountKind,
    pub email: String,
    pub identities: Vec<String>,
    pub window_days: i64,
    pub body_batch: usize,
    pub poll_interval: Duration,
    pub debounce: Duration,
    pub draft_debounce: Duration,
    pub backoff_base: Duration,
}

impl SyncEngineConfig {
    pub fn new(account_id: impl Into<String>, kind: AccountKind, email: impl Into<String>) -> Self {
        let email = email.into();
        Self {
            account_id: account_id.into(),
            kind,
            identities: vec![email.clone()],
            email,
            window_days: 90,
            body_batch: 25,
            poll_interval: Duration::from_secs(120),
            debounce: Duration::from_millis(250),
            draft_debounce: Duration::from_millis(3000),
            backoff_base: Duration::from_secs(1),
        }
    }
}

/// Handle controlling a running background [`SyncEngine`] live loop.
pub struct SyncEngineHandle {
    stop_tx: watch::Sender<bool>,
    wake: Arc<Notify>,
    wake_replay: Arc<Notify>,
    wake_drafts: Arc<Notify>,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl SyncEngineHandle {
    /// Requests an immediate incremental sync pass.
    pub fn trigger_sync(&self) {
        self.wake.notify_one();
    }

    /// Requests an immediate replay pass for queued `pending_changes`.
    pub fn trigger_replay(&self) {
        self.wake_replay.notify_one();
    }

    /// Requests a debounced Drafts mailbox sync (`APPEND` + `UID EXPUNGE`) for this `Account`.
    pub fn trigger_drafts(&self) {
        self.wake_drafts.notify_one();
    }

    /// Gracefully stops the background sync and `IDLE` watcher tasks.
    pub async fn stop(self) {
        let _ = self.stop_tx.send(true);
        self.wake.notify_waiters();
        self.wake_replay.notify_waiters();
        self.wake_drafts.notify_waiters();
        if let Some(handle) = self.task.lock().await.take() {
            let _ = handle.await;
        }
    }
}

/// Coordinates initial sync, `CONDSTORE` incremental sync, UID deletion diffing,
/// `mail-parser` body ingestion, and live `IDLE` updates for one [`Account`](normie_core::domain::Account).
pub struct SyncEngine {
    cfg: SyncEngineConfig,
    provider: Mutex<Box<dyn AsyncMailProvider>>,
    store: Store,
    observer: SyncObserver,
    state: Mutex<EngineMeta>,
}

#[derive(Default)]
struct EngineMeta {
    caps: Caps,
    mailboxes: Vec<Mailbox>,
    primary: Option<Mailbox>,
    inbox: Option<Mailbox>,
    started: bool,
}

impl SyncEngine {
    pub fn new(
        cfg: SyncEngineConfig,
        provider: Box<dyn AsyncMailProvider>,
        store: Store,
        observer: SyncObserver,
    ) -> Self {
        Self {
            cfg,
            provider: Mutex::new(provider),
            store,
            observer,
            state: Mutex::new(EngineMeta::default()),
        }
    }

    pub fn account_id(&self) -> &str {
        &self.cfg.account_id
    }

    pub fn provider_caps(&self) -> Caps {
        self.state.try_lock().map(|m| m.caps).unwrap_or_default()
    }

    fn window_start_ms(&self) -> i64 {
        current_epoch_ms() - self.cfg.window_days * DAY_MS
    }

    fn emit_status(&self, status: AccountSyncStatus) {
        (self.observer.on_status)(&self.cfg.account_id, status);
    }

    fn emit_inbox_changed(&self) {
        (self.observer.on_inbox_changed)(&self.cfg.account_id);
    }

    fn emit_pending_changed(&self) {
        if let Ok(status) = self.store.pending_status() {
            (self.observer.on_pending_changed)(status);
        }
    }

    async fn ensure_mailbox_cancellable(
        &self,
        path: &str,
        cancel: Option<&watch::Receiver<bool>>,
    ) -> Result<bool, SyncError> {
        if is_canceled(cancel) {
            return Ok(false);
        }
        let exists = {
            let meta = self.state.lock().await;
            meta.mailboxes.iter().any(|m| m.path == path)
        };
        if exists {
            return Ok(true);
        }
        let Some(res) = run_cancellable(cancel, async {
            let mut prov = self.provider.lock().await;
            prov.create_mailbox(path).await?;
            let boxes = prov.list_mailboxes().await?;
            let caps = prov.caps();
            Ok::<_, SyncError>((boxes, caps))
        })
        .await
        else {
            return Ok(false);
        };
        let (mut boxes, caps) = res?;
        if !caps.labels {
            if path.eq_ignore_ascii_case("Archive")
                && !boxes.iter().any(|m| m.role == Some(MailboxRole::Archive))
                && let Some(mb) = boxes.iter_mut().find(|m| m.path == path)
            {
                mb.role = Some(MailboxRole::Archive);
            } else if path.eq_ignore_ascii_case("Trash")
                && !boxes.iter().any(|m| m.role == Some(MailboxRole::Trash))
                && let Some(mb) = boxes.iter_mut().find(|m| m.path == path)
            {
                mb.role = Some(MailboxRole::Trash);
            }
        }
        self.store
            .set_mailboxes(&self.cfg.account_id, &boxes)
            .map_err(|e| SyncError::Other(e.to_string()))?;
        self.state.lock().await.mailboxes = boxes;
        Ok(true)
    }

    /// Replays queued `pending_changes` to `MailProvider` using the current wall clock.
    pub async fn replay(&self) -> Result<ReplayOutcome, SyncError> {
        self.replay_at(current_epoch_ms()).await
    }

    /// Replays queued `pending_changes` ready at `now_ms`, retrying transient failures and rolling
    /// back permanently rejected edits (`attempts >= MAX_REJECTIONS`).
    pub async fn replay_at(&self, now_ms: i64) -> Result<ReplayOutcome, SyncError> {
        let (outcome, _) = self.replay_at_inner(now_ms, None).await?;
        Ok(outcome)
    }

    async fn replay_at_inner(
        &self,
        now_ms: i64,
        cancel: Option<&watch::Receiver<bool>>,
    ) -> Result<(ReplayOutcome, bool), SyncError> {
        let mut outcome = ReplayOutcome::default();
        let mut canceled = false;

        loop {
            if is_canceled(cancel) {
                canceled = true;
                break;
            }
            let pending = self
                .store
                .pending_changes(&self.cfg.account_id, now_ms)
                .map_err(|e| SyncError::Other(e.to_string()))?;
            if pending.is_empty() {
                break;
            }

            let mut replay_again = false;
            for change in pending {
                if is_canceled(cancel) {
                    canceled = true;
                    break;
                }
                let res: Result<Option<ChangeResult>, SyncError> =
                    if let Some(dest) = change.edit.move_to.as_deref() {
                        match self.ensure_mailbox_cancellable(dest, cancel).await {
                            Ok(false) => {
                                canceled = true;
                                break;
                            }
                            Ok(true) => {
                                let Some(move_res) = run_cancellable(cancel, async {
                                    let mut prov = self.provider.lock().await;
                                    prov.move_messages(&change.mailbox, &change.uids, dest)
                                        .await
                                        .map(|moved_uids| {
                                            Some(ChangeResult {
                                                moved_uids: Some(moved_uids),
                                            })
                                        })
                                })
                                .await
                                else {
                                    canceled = true;
                                    break;
                                };
                                move_res
                            }
                            Err(err) => Err(err),
                        }
                    } else {
                        let mut ensure_err = None;
                        if let Some(labels) = change.edit.add_labels.as_deref() {
                            for label in labels {
                                if !label.starts_with('\\') {
                                    match self.ensure_mailbox_cancellable(label, cancel).await {
                                        Ok(true) => {}
                                        Ok(false) => {
                                            canceled = true;
                                            break;
                                        }
                                        Err(err) => {
                                            ensure_err = Some(err);
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                        if canceled {
                            break;
                        }
                        if let Some(err) = ensure_err {
                            Err(err)
                        } else {
                            let Some(edit_res) = run_cancellable(cancel, async {
                                let mut prov = self.provider.lock().await;
                                prov.edit(&change.mailbox, &change.uids, &change.edit)
                                    .await
                                    .map(|()| None)
                            })
                            .await
                            else {
                                canceled = true;
                                break;
                            };
                            edit_res
                        }
                    };

                match res {
                    Ok(change_res) => {
                        let inverse_queued = self
                            .store
                            .change_applied(change.id, change_res.as_ref())
                            .map_err(|e| SyncError::Other(e.to_string()))?;
                        outcome.applied += 1;
                        if inverse_queued.is_some() {
                            replay_again = true;
                        }
                        self.emit_pending_changed();
                    }
                    Err(err) => {
                        let rejected = matches!(err, SyncError::Rejected(_));
                        let msg = err.to_string();
                        let attempts = self
                            .store
                            .change_failed(change.id, &msg, rejected)
                            .map_err(|e| SyncError::Other(e.to_string()))?;
                        if rejected
                            && attempts >= MAX_REJECTIONS
                            && let Some(rb) = self
                                .store
                                .rollback_change(change.id)
                                .map_err(|e| SyncError::Other(e.to_string()))?
                        {
                            outcome.rolled_back += 1;
                            if rb.inbox_changed {
                                self.emit_inbox_changed();
                            }
                            (self.observer.on_change_failed)(ChangeRollbackNotice {
                                account_id: rb.account_id,
                                thread_key: rb.thread_key,
                                subject: rb.subject,
                                error: msg,
                            });
                        }
                        self.emit_pending_changed();
                        if !rejected {
                            outcome.had_transient_failure = true;
                            break;
                        }
                        outcome.had_rejection = true;
                    }
                }
            }

            if canceled || outcome.had_transient_failure || outcome.had_rejection || !replay_again {
                break;
            }
        }

        outcome.next_send_at = self
            .store
            .next_send_at(&self.cfg.account_id)
            .map_err(|e| SyncError::Other(e.to_string()))?;
        self.emit_pending_changed();
        Ok((outcome, canceled))
    }

    /// Returns the mailboxes kept in sync for this `Account`.
    ///
    /// Gmail syncs `All Mail`; folder-only servers sync `Inbox`, `Sent`, `Archive`, `Trash`, user label folders, and `Snoozed`.
    pub async fn synced_mailboxes(&self) -> Vec<String> {
        let meta = self.state.lock().await;
        let Some(ref primary) = meta.primary else {
            return Vec::new();
        };
        if meta.caps.labels {
            return vec![primary.path.clone()];
        }
        let mut out = vec![primary.path.clone()];
        for role in [MailboxRole::Sent, MailboxRole::Archive, MailboxRole::Trash] {
            if let Some(path) = meta
                .mailboxes
                .iter()
                .find(|m| m.role == Some(role))
                .map(|m| m.path.clone())
                && !out.contains(&path)
            {
                out.push(path);
            }
        }
        for mb in &meta.mailboxes {
            if mb.role.is_none() && !out.contains(&mb.path) {
                out.push(mb.path.clone());
            }
        }
        if let Some(snoozed) = meta
            .mailboxes
            .iter()
            .find(|m| m.path == SNOOZED_LABEL)
            .map(|m| m.path.clone())
            && !out.contains(&snoozed)
        {
            out.push(snoozed);
        }
        out
    }

    /// Syncs dirty local drafts to the server Drafts mailbox (`APPEND` + `APPENDUID`) and
    /// expunges superseded or discarded server draft copies (`UID EXPUNGE`).
    pub async fn sync_drafts(&self) -> Result<DraftSyncOutcome, SyncError> {
        let drafts_mailbox = {
            let meta = self.state.lock().await;
            meta.mailboxes
                .iter()
                .find(|m| m.role == Some(MailboxRole::Drafts))
                .map(|m| m.path.clone())
        };
        let Some(drafts_path) = drafts_mailbox else {
            return Ok(DraftSyncOutcome::default());
        };

        let mut outcome = DraftSyncOutcome::default();
        let to_sync = self
            .store
            .drafts_to_sync(&self.cfg.account_id)
            .map_err(|e| SyncError::Other(e.to_string()))?;

        let draft_flags = vec!["\\Draft".to_string(), "\\Seen".to_string()];
        let now_secs = current_epoch_ms() / 1000;
        for draft in to_sync {
            let c = &draft.content;
            let message = OutgoingMessage {
                account_id: self.cfg.account_id.clone(),
                from: c.from.clone().unwrap_or_else(|| Address {
                    name: None,
                    address: self.cfg.email.clone(),
                }),
                to: parse_addresses(&c.to).addresses,
                cc: parse_addresses(&c.cc).addresses,
                bcc: parse_addresses(&c.bcc).addresses,
                subject: c.subject.clone(),
                body: c.body.clone(),
                in_reply_to: c.in_reply_to.clone(),
                references: c.references.clone(),
                attachments: c.attachments.clone(),
                remind_at: None,
            };
            let built = build_draft_mime(&message, &draft.message_id, Some(now_secs))
                .map_err(|e| SyncError::Other(e.to_string()))?;
            let uid = {
                let mut prov = self.provider.lock().await;
                prov.append(&drafts_path, &built.raw, &draft_flags).await?
            };
            self.store
                .mark_draft_synced(
                    draft.id,
                    &self.cfg.account_id,
                    draft.updated_at,
                    &drafts_path,
                    uid,
                )
                .map_err(|e| SyncError::Other(e.to_string()))?;
            outcome.uploaded += 1;
        }

        let deletions = self
            .store
            .draft_deletions(&self.cfg.account_id)
            .map_err(|e| SyncError::Other(e.to_string()))?;
        for del in deletions {
            {
                let mut prov = self.provider.lock().await;
                prov.delete_messages(&del.mailbox, &[del.uid]).await?;
            }
            self.store
                .mark_draft_deleted(del.id)
                .map_err(|e| SyncError::Other(e.to_string()))?;
            outcome.deleted += 1;
        }

        Ok(outcome)
    }

    /// Connects the provider, records the `Account`, identities, and mailboxes in SQLite,
    /// and selects the primary mailbox (`All Mail` on Gmail, `Inbox` elsewhere).
    pub async fn start(&self) -> Result<(), SyncError> {
        let _ = self.start_inner(None).await?;
        Ok(())
    }

    async fn start_inner(&self, cancel: Option<&watch::Receiver<bool>>) -> Result<bool, SyncError> {
        self.emit_status(AccountSyncStatus::Syncing);
        let result: Result<bool, SyncError> = async {
            let Some(conn_res) = run_cancellable(cancel, async {
                let mut prov = self.provider.lock().await;
                prov.connect().await?;
                let caps = prov.caps();
                let boxes = prov.list_mailboxes().await?;
                Ok::<_, SyncError>((caps, boxes))
            })
            .await
            else {
                return Ok(true);
            };
            let (caps, boxes) = conn_res?;

            self.store
                .upsert_account(&self.cfg.account_id, self.cfg.kind, &self.cfg.email)
                .map_err(|e| SyncError::Other(e.to_string()))?;
            let idents = if self.cfg.identities.is_empty() {
                vec![self.cfg.email.clone()]
            } else {
                self.cfg.identities.clone()
            };
            self.store
                .set_identities(&self.cfg.account_id, &idents)
                .map_err(|e| SyncError::Other(e.to_string()))?;
            self.store
                .set_mailboxes(&self.cfg.account_id, &boxes)
                .map_err(|e| SyncError::Other(e.to_string()))?;

            let primary = if caps.labels {
                boxes
                    .iter()
                    .find(|m| m.role == Some(MailboxRole::All))
                    .cloned()
            } else {
                boxes
                    .iter()
                    .find(|m| m.role == Some(MailboxRole::Inbox))
                    .cloned()
            };
            let primary = primary.ok_or_else(|| {
                SyncError::Other(format!(
                    "no {} mailbox found by special-use flag",
                    if caps.labels { "All Mail" } else { "Inbox" }
                ))
            })?;
            let inbox = boxes
                .iter()
                .find(|m| m.role == Some(MailboxRole::Inbox))
                .cloned();

            let mut meta = self.state.lock().await;
            meta.caps = caps;
            meta.mailboxes = boxes;
            meta.primary = Some(primary);
            meta.inbox = inbox;
            meta.started = true;
            Ok(false)
        }
        .await;

        match result {
            Ok(canceled) => {
                self.emit_status(AccountSyncStatus::Idle);
                Ok(canceled)
            }
            Err(err) => {
                self.emit_status(AccountSyncStatus::Error(err.to_string()));
                Err(err)
            }
        }
    }

    /// Runs one full sync pass (replaying pending edits first, then headers + `CONDSTORE`
    /// deltas + UID-diff deletions, then bodies). Returns the number of newly arrived Inbox messages.
    pub async fn sync_once(&self) -> Result<usize, SyncError> {
        self.emit_status(AccountSyncStatus::Syncing);
        let res = async {
            let replay_out = self.replay().await?;
            if replay_out.had_transient_failure {
                return Err(SyncError::Other(
                    "transient error while replaying pending changes".to_string(),
                ));
            }
            self.sync_all_mailboxes().await
        }
        .await;
        match res {
            Ok(new_mail) => {
                self.emit_status(AccountSyncStatus::Idle);
                Ok(new_mail)
            }
            Err(err) => {
                self.emit_status(AccountSyncStatus::Error(err.to_string()));
                Err(err)
            }
        }
    }

    /// Runs an Inbox-first, header-only, cancellation-aware one-shot refresh pass:
    /// 1. Connects/discovers mailboxes if not yet started.
    /// 2. Replays queued `pending_changes`.
    /// 3. Syncs Inbox headers (`CONDSTORE` / UID delta) without syncing secondary folders or bodies.
    ///
    /// Stops promptly when `cancel` becomes `true`, preserving any partial progress already
    /// committed to SQLite and resetting `started` if a network command was aborted mid-stream.
    pub async fn sync_inbox_delta(
        &self,
        cancel: &watch::Receiver<bool>,
    ) -> Result<InboxDeltaOutcome, SyncError> {
        if *cancel.borrow() {
            return Ok(InboxDeltaOutcome {
                canceled: true,
                ..Default::default()
            });
        }
        if !self.state.lock().await.started {
            let canceled = self.start_inner(Some(cancel)).await?;
            if canceled {
                return Ok(InboxDeltaOutcome {
                    canceled: true,
                    ..Default::default()
                });
            }
        }

        self.emit_status(AccountSyncStatus::Syncing);
        let res: Result<InboxDeltaOutcome, SyncError> = async {
            let (replay_out, replay_canceled) = self
                .replay_at_inner(current_epoch_ms(), Some(cancel))
                .await?;
            if replay_canceled || *cancel.borrow() {
                if replay_canceled {
                    self.state.lock().await.started = false;
                }
                return Ok(InboxDeltaOutcome {
                    canceled: true,
                    ..Default::default()
                });
            }
            if replay_out.had_transient_failure {
                return Err(SyncError::Other(
                    "transient error while replaying pending changes".to_string(),
                ));
            }

            let primary_path = {
                let meta = self.state.lock().await;
                meta.primary
                    .as_ref()
                    .or(meta.inbox.as_ref())
                    .map(|m| m.path.clone())
            };
            let Some(mailbox) = primary_path else {
                return Ok(InboxDeltaOutcome::default());
            };
            let (new_mail, arrived_threads, headers_canceled) =
                self.sync_headers_inner(&mailbox, Some(cancel)).await?;
            if headers_canceled {
                self.state.lock().await.started = false;
            }
            Ok(InboxDeltaOutcome {
                new_mail,
                arrived_threads,
                canceled: headers_canceled,
            })
        }
        .await;

        match res {
            Ok(outcome) => {
                self.emit_status(AccountSyncStatus::Idle);
                Ok(outcome)
            }
            Err(err) => {
                self.emit_status(AccountSyncStatus::Error(err.to_string()));
                Err(err)
            }
        }
    }

    /// Closes the underlying provider connection (bounded briefly so canceled sessions drop cleanly).
    pub async fn close(&self) {
        self.state.lock().await.started = false;
        let mut prov = self.provider.lock().await;
        let _ = tokio::time::timeout(Duration::from_millis(250), prov.close()).await;
    }

    async fn ensure_started(&self) -> Result<(), SyncError> {
        if self.state.lock().await.started {
            return Ok(());
        }
        self.start().await
    }

    /// Searches the server on demand for older or un-synced messages matching `query`, persists
    /// them into `Store`, and returns the number of newly fetched messages.
    pub async fn search_server(&self, query: &ServerQuery) -> Result<usize, SyncError> {
        if query.is_empty() {
            return Ok(0);
        }
        self.ensure_started().await?;
        let cached_boxes = {
            let meta = self.state.lock().await;
            meta.mailboxes.clone()
        };
        let outcome = {
            let mut prov = self.provider.lock().await;
            let boxes = if cached_boxes.is_empty() {
                prov.list_mailboxes().await?
            } else {
                cached_boxes
            };
            search_server_with_async_provider(
                prov.as_mut(),
                &self.cfg.account_id,
                &boxes,
                &self.store,
                query,
            )
            .await?
        };
        if outcome.inbox_changed {
            self.emit_inbox_changed();
        }
        Ok(outcome.fetched)
    }

    /// Fetches raw RFC 5322 bytes for a single `(mailbox, uid)` on demand.
    pub async fn fetch_message_raw(
        &self,
        mailbox: &str,
        uid: u32,
    ) -> Result<Option<Vec<u8>>, SyncError> {
        self.ensure_started().await?;
        let mut prov = self.provider.lock().await;
        let fetched = prov.fetch_bodies(mailbox, &[uid]).await?;
        Ok(fetched.into_iter().find(|m| m.uid == uid).map(|m| m.raw))
    }

    /// Appends `raw` with `\Seen` to this `Account`'s `Sent` mailbox when `!caps.saves_sent`.
    /// Returns `Ok(true)` if appended, `Ok(false)` if skipped (`saves_sent == true` or no `Sent` mailbox).
    pub async fn append_sent_if_needed(&self, raw: &[u8]) -> Result<bool, SyncError> {
        self.ensure_started().await?;
        let (saves_sent, sent_mailbox) = {
            let meta = self.state.lock().await;
            let sent = meta
                .mailboxes
                .iter()
                .find(|m| m.role == Some(MailboxRole::Sent))
                .map(|m| m.path.clone());
            (meta.caps.saves_sent, sent)
        };
        if saves_sent {
            return Ok(false);
        }
        let Some(sent_path) = sent_mailbox else {
            return Ok(false);
        };
        let flags = vec!["\\Seen".to_string()];
        let mut prov = self.provider.lock().await;
        prov.append(&sent_path, raw, &flags).await?;
        Ok(true)
    }

    async fn sync_all_mailboxes(&self) -> Result<usize, SyncError> {
        let mailboxes = self.synced_mailboxes().await;
        let mut new_mail = 0usize;
        for m in &mailboxes {
            new_mail += self.sync_headers(m).await?;
        }
        for m in &mailboxes {
            self.sync_bodies(m).await?;
        }
        Ok(new_mail)
    }

    async fn sync_headers(&self, mailbox: &str) -> Result<usize, SyncError> {
        let (new_mail, _, _) = self.sync_headers_inner(mailbox, None).await?;
        Ok(new_mail)
    }

    async fn sync_headers_inner(
        &self,
        mailbox: &str,
        cancel: Option<&watch::Receiver<bool>>,
    ) -> Result<(usize, Vec<String>, bool), SyncError> {
        if is_canceled(cancel) {
            return Ok((0, Vec::new(), true));
        }
        let window_start = self.window_start_ms();
        let since = self
            .store
            .mailbox_state(&self.cfg.account_id, mailbox)
            .map_err(|e| SyncError::Other(e.to_string()))?;

        let Some(net_res) = run_cancellable(cancel, async {
            let mut prov = self.provider.lock().await;
            let caps = prov.caps();
            let cs = prov
                .changes(mailbox, since.as_ref(), ChangesOptions { window_start })
                .await?;
            let server_uids = if since.is_some() && !cs.reset && !caps.qresync {
                Some(prov.uids(mailbox, ChangesOptions { window_start }).await?)
            } else {
                None
            };
            Ok::<_, SyncError>((cs, caps, server_uids))
        })
        .await
        else {
            return Ok((0, Vec::new(), true));
        };
        let (cs, caps, server_uids_for_diff) = net_res?;

        let inbox_path = {
            let meta = self.state.lock().await;
            meta.inbox.as_ref().map(|m| m.path.clone())
        };
        let is_inbox_header = |h: &RemoteHeader| -> bool {
            if caps.labels {
                h.labels.iter().any(|l| l == "\\Inbox")
            } else {
                inbox_path.as_deref() == Some(mailbox)
            }
        };
        let new_mail = if since.is_some() && !cs.reset {
            cs.headers.iter().filter(|h| is_inbox_header(h)).count()
        } else {
            0
        };

        let mut vanished = cs.vanished.clone();
        if let Some(on_server) = server_uids_for_diff {
            let server_set: HashSet<u32> = on_server.into_iter().collect();
            let new_set: HashSet<u32> = cs.headers.iter().map(|h| h.uid).collect();
            let known = self
                .store
                .known_uids(&self.cfg.account_id, mailbox, window_start)
                .map_err(|e| SyncError::Other(e.to_string()))?;
            for uid in known {
                if !server_set.contains(&uid) && !new_set.contains(&uid) {
                    vanished.push(uid);
                }
            }
        }

        let now_ms = current_epoch_ms();
        let mut any_inbox_changed = false;
        let mut any_replay_needed = false;
        let mut arrived_threads = Vec::new();

        if cs.headers.is_empty() {
            let batch = ApplyChangesBatch {
                state: Some(cs.state),
                reset: cs.reset,
                headers: Vec::new(),
                flag_changes: cs.flag_changes,
                vanished,
            };
            let res = self
                .store
                .apply_changes(&self.cfg.account_id, mailbox, &batch, now_ms)
                .map_err(|e| SyncError::Other(e.to_string()))?;
            any_inbox_changed |= res.inbox_changed;
            any_replay_needed |= res.replay_needed;
            arrived_threads.extend(res.arrived_threads);
        } else {
            let total = cs.headers.len();
            let mut flag_changes = Some(cs.flag_changes);
            let mut vanished_opt = Some(vanished);
            let mut state_opt = Some(cs.state);

            for (idx, chunk) in cs.headers.chunks(CHUNK_SIZE).enumerate() {
                let is_first = idx == 0;
                let is_last = (idx + 1) * CHUNK_SIZE >= total;
                let batch = ApplyChangesBatch {
                    state: if is_last { state_opt.take() } else { None },
                    reset: is_first && cs.reset,
                    headers: chunk.to_vec(),
                    flag_changes: if is_last {
                        flag_changes.take().unwrap_or_default()
                    } else {
                        Vec::new()
                    },
                    vanished: if is_last {
                        vanished_opt.take().unwrap_or_default()
                    } else {
                        Vec::new()
                    },
                };
                let res = self
                    .store
                    .apply_changes(&self.cfg.account_id, mailbox, &batch, now_ms)
                    .map_err(|e| SyncError::Other(e.to_string()))?;
                any_inbox_changed |= res.inbox_changed;
                any_replay_needed |= res.replay_needed;
                arrived_threads.extend(res.arrived_threads);
            }
        }

        if any_inbox_changed {
            self.emit_inbox_changed();
        }
        if !arrived_threads.is_empty() {
            (self.observer.on_arrived_threads)(arrived_threads.clone());
        }
        if any_replay_needed {
            self.emit_pending_changed();
        }
        Ok((new_mail, arrived_threads, false))
    }

    async fn sync_bodies(&self, mailbox: &str) -> Result<(), SyncError> {
        let window_start = self.window_start_ms();
        loop {
            let uids = self
                .store
                .uids_needing_bodies(
                    &self.cfg.account_id,
                    mailbox,
                    window_start,
                    self.cfg.body_batch,
                )
                .map_err(|e| SyncError::Other(e.to_string()))?;
            if uids.is_empty() {
                return Ok(());
            }
            let raws = {
                let mut prov = self.provider.lock().await;
                prov.fetch_bodies(mailbox, &uids).await?
            };
            let mut got = HashSet::new();
            let mut inputs = Vec::with_capacity(uids.len());
            for raw_msg in raws {
                got.insert(raw_msg.uid);
                let text = extract_text(&raw_msg.raw);
                inputs.push(BodyInput {
                    uid: raw_msg.uid,
                    raw: raw_msg.raw,
                    text,
                });
            }
            for &uid in &uids {
                if !got.contains(&uid) {
                    inputs.push(BodyInput {
                        uid,
                        raw: Vec::new(),
                        text: String::new(),
                    });
                }
            }
            let put_res = self
                .store
                .put_bodies(&self.cfg.account_id, mailbox, &inputs)
                .map_err(|e| SyncError::Other(e.to_string()))?;
            if put_res.inbox_changed {
                self.emit_inbox_changed();
            }
        }
    }

    async fn reconnect(&self, cancel: &watch::Receiver<bool>) -> bool {
        let mut attempt = 0u32;
        while !*cancel.borrow() {
            let res = {
                let mut prov = self.provider.lock().await;
                let _ = prov.close().await;
                prov.connect().await
            };
            match res {
                Ok(()) => return true,
                Err(err) => {
                    let sign_in_required = err.is_sign_in_required();
                    self.emit_status(AccountSyncStatus::Error(err.to_string()));
                    if sign_in_required {
                        return false;
                    }
                    let shift = attempt.min(6);
                    attempt = attempt.saturating_add(1);
                    let delay = self
                        .cfg
                        .backoff_base
                        .saturating_mul(1u32 << shift)
                        .min(Duration::from_secs(60));
                    tokio::time::sleep(delay).await;
                }
            }
        }
        false
    }

    /// Spawns the background Tokio sync + `IDLE` + replay watch loop for this `Account`.
    pub fn spawn_live(self: Arc<Self>) -> SyncEngineHandle {
        let (stop_tx, mut stop_rx) = watch::channel(false);
        let task_stop_tx = stop_tx.clone();
        let wake = Arc::new(Notify::new());
        let wake_replay = Arc::new(Notify::new());
        let wake_drafts = Arc::new(Notify::new());
        let wake_loop = Arc::clone(&wake);
        let wake_replay_loop = Arc::clone(&wake_replay);
        let wake_drafts_loop = Arc::clone(&wake_drafts);
        let engine = Arc::clone(&self);

        let task = tokio::spawn(async move {
            // Ensure initial start() + sync_once() has completed if not yet started.
            loop {
                if *stop_rx.borrow() {
                    return;
                }
                let started = engine.state.lock().await.started;
                if started {
                    break;
                }
                match engine.start().await {
                    Ok(()) => {
                        if let Err(err) = engine.sync_once().await
                            && err.is_sign_in_required()
                        {
                            return;
                        }
                        break;
                    }
                    Err(err) if err.is_sign_in_required() => {
                        return;
                    }
                    Err(_) => {}
                }
                tokio::select! {
                    res = stop_rx.changed() => {
                        if res.is_err() || *stop_rx.borrow() {
                            return;
                        }
                    }
                    _ = tokio::time::sleep(engine.cfg.backoff_base) => {}
                }
            }

            let watch_mailbox = {
                let meta = engine.state.lock().await;
                meta.inbox
                    .as_ref()
                    .or(meta.primary.as_ref())
                    .map(|m| m.path.clone())
                    .unwrap_or_else(|| "INBOX".to_string())
            };

            let watcher = {
                let prov = engine.provider.lock().await;
                prov.idle_watcher()
            };
            let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<MailEvent>();
            let idle_engine = Arc::clone(&engine);
            let mut idle_cancel = stop_rx.clone();
            let idle_handle = tokio::spawn(async move {
                let mut attempt = 0u32;
                while !*idle_cancel.borrow() {
                    let res = watcher
                        .watch_idle(&watch_mailbox, idle_cancel.clone(), ev_tx.clone())
                        .await;
                    if *idle_cancel.borrow() {
                        break;
                    }
                    match res {
                        Ok(()) => {
                            attempt = 0;
                            continue;
                        }
                        Err(err) if err.is_sign_in_required() => {
                            break;
                        }
                        Err(_) => {}
                    }
                    let shift = attempt.min(6);
                    attempt = attempt.saturating_add(1);
                    let delay = idle_engine
                        .cfg
                        .backoff_base
                        .saturating_mul(1u32 << shift)
                        .min(Duration::from_secs(60));
                    tokio::select! {
                        _ = idle_cancel.changed() => break,
                        _ = tokio::time::sleep(delay) => {}
                    }
                }
            });

            let mut poll_interval = tokio::time::interval(engine.cfg.poll_interval);
            poll_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            // Skip immediate first tick since initial sync just ran or will run via IDLE/trigger.
            poll_interval.tick().await;

            let mut replay_failures = 0u32;
            let mut replay_deadline: Option<tokio::time::Instant> = None;
            let mut drafts_deadline: Option<tokio::time::Instant> = {
                let has_pending_drafts = !engine
                    .store
                    .drafts_to_sync(&engine.cfg.account_id)
                    .unwrap_or_default()
                    .is_empty()
                    || !engine
                        .store
                        .draft_deletions(&engine.cfg.account_id)
                        .unwrap_or_default()
                        .is_empty();
                has_pending_drafts.then(|| tokio::time::Instant::now() + engine.cfg.draft_debounce)
            };

            let arm_next_hold =
                |engine: &SyncEngine, deadline: &mut Option<tokio::time::Instant>| {
                    if let Ok(Some(send_at)) = engine.store.next_send_at(&engine.cfg.account_id) {
                        let wait_ms = (send_at - current_epoch_ms()).max(0) as u64;
                        *deadline =
                            Some(tokio::time::Instant::now() + Duration::from_millis(wait_ms));
                    }
                };
            arm_next_hold(&engine, &mut replay_deadline);

            loop {
                let sleep_until_replay = async {
                    match replay_deadline {
                        Some(dl) => tokio::time::sleep_until(dl).await,
                        None => std::future::pending::<()>().await,
                    }
                };
                let sleep_until_drafts = async {
                    match drafts_deadline {
                        Some(dl) => tokio::time::sleep_until(dl).await,
                        None => std::future::pending::<()>().await,
                    }
                };

                tokio::select! {
                    res = stop_rx.changed() => {
                        if res.is_err() || *stop_rx.borrow() {
                            break;
                        }
                    }
                    maybe_ev = ev_rx.recv() => {
                        let Some(_ev) = maybe_ev else {
                            break;
                        };
                        // Debounce bursts of IDLE notifications into one sync pass.
                        tokio::time::sleep(engine.cfg.debounce).await;
                        while ev_rx.try_recv().is_ok() {}
                        if let Err(err) = engine.sync_once().await {
                            if err.is_sign_in_required() || !engine.reconnect(&stop_rx).await {
                                let _ = task_stop_tx.send(true);
                                break;
                            }
                            if let Err(err2) = engine.sync_once().await
                                && err2.is_sign_in_required()
                            {
                                let _ = task_stop_tx.send(true);
                                break;
                            }
                        }
                        if replay_deadline.is_none() {
                            arm_next_hold(&engine, &mut replay_deadline);
                        }
                    }
                    _ = wake_loop.notified() => {
                        if let Err(err) = engine.sync_once().await {
                            if err.is_sign_in_required() || !engine.reconnect(&stop_rx).await {
                                let _ = task_stop_tx.send(true);
                                break;
                            }
                            if let Err(err2) = engine.sync_once().await
                                && err2.is_sign_in_required()
                            {
                                let _ = task_stop_tx.send(true);
                                break;
                            }
                        }
                        if replay_deadline.is_none() {
                            arm_next_hold(&engine, &mut replay_deadline);
                        }
                    }
                    _ = wake_replay_loop.notified() => {
                        if !run_replay_step(&engine, &stop_rx, &mut replay_failures, &mut replay_deadline).await {
                            let _ = task_stop_tx.send(true);
                            break;
                        }
                    }
                    _ = wake_drafts_loop.notified() => {
                        drafts_deadline = Some(tokio::time::Instant::now() + engine.cfg.draft_debounce);
                    }
                    _ = sleep_until_drafts => {
                        drafts_deadline = None;
                        if let Err(err) = engine.sync_drafts().await
                            && !*stop_rx.borrow()
                        {
                            if err.is_sign_in_required() || !engine.reconnect(&stop_rx).await {
                                let _ = task_stop_tx.send(true);
                                break;
                            }
                            if engine.sync_drafts().await.is_err() {
                                drafts_deadline = Some(tokio::time::Instant::now() + engine.cfg.backoff_base);
                            }
                        }
                    }
                    _ = sleep_until_replay => {
                        replay_deadline = None;
                        if !run_replay_step(&engine, &stop_rx, &mut replay_failures, &mut replay_deadline).await {
                            let _ = task_stop_tx.send(true);
                            break;
                        }
                    }
                    _ = poll_interval.tick() => {
                        if let Err(err) = engine.sync_once().await {
                            if err.is_sign_in_required() || !engine.reconnect(&stop_rx).await {
                                let _ = task_stop_tx.send(true);
                                break;
                            }
                            if let Err(err2) = engine.sync_once().await
                                && err2.is_sign_in_required()
                            {
                                let _ = task_stop_tx.send(true);
                                break;
                            }
                        }
                        let _ = engine.sync_drafts().await;
                        if replay_deadline.is_none() {
                            arm_next_hold(&engine, &mut replay_deadline);
                        }
                    }
                }
            }

            let _ = idle_handle.await;
            let mut prov = engine.provider.lock().await;
            let _ = prov.close().await;
        });

        SyncEngineHandle {
            stop_tx,
            wake,
            wake_replay,
            wake_drafts,
            task: Mutex::new(Some(task)),
        }
    }
}

async fn run_replay_step(
    engine: &SyncEngine,
    stop_rx: &watch::Receiver<bool>,
    replay_failures: &mut u32,
    replay_deadline: &mut Option<tokio::time::Instant>,
) -> bool {
    match engine.replay().await {
        Ok(out) if !out.had_transient_failure && !out.had_rejection => {
            *replay_failures = 0;
            *replay_deadline = out.next_send_at.map(|send_at| {
                let wait_ms = (send_at - current_epoch_ms()).max(0) as u64;
                tokio::time::Instant::now() + Duration::from_millis(wait_ms)
            });
            true
        }
        Ok(out) => {
            if out.had_transient_failure && !*stop_rx.borrow() && !engine.reconnect(stop_rx).await {
                return false;
            }
            let has_pending = engine
                .store
                .pending_status()
                .map(|s| s.count > 0)
                .unwrap_or(false);
            if has_pending {
                let shift = (*replay_failures).min(6);
                *replay_failures = replay_failures.saturating_add(1);
                let delay = engine
                    .cfg
                    .backoff_base
                    .saturating_mul(1u32 << shift)
                    .min(Duration::from_secs(60));
                *replay_deadline = Some(tokio::time::Instant::now() + delay);
            } else {
                *replay_failures = 0;
                *replay_deadline = out.next_send_at.map(|send_at| {
                    let wait_ms = (send_at - current_epoch_ms()).max(0) as u64;
                    tokio::time::Instant::now() + Duration::from_millis(wait_ms)
                });
            }
            true
        }
        Err(err) => {
            if err.is_sign_in_required() {
                return false;
            }
            if !*stop_rx.borrow() && !engine.reconnect(stop_rx).await {
                return false;
            }
            let shift = (*replay_failures).min(6);
            *replay_failures = replay_failures.saturating_add(1);
            let delay = engine
                .cfg
                .backoff_base
                .saturating_mul(1u32 << shift)
                .min(Duration::from_secs(60));
            *replay_deadline = Some(tokio::time::Instant::now() + delay);
            true
        }
    }
}
