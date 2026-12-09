//! Unified Tokio background scheduler (`sleep_until` + `Notify`) for `Outbox`, `Snooze`,
//! and `Reminder` jobs.

use crate::smtp::{SmtpSender, build_mime};
use async_trait::async_trait;
use normie_core::store::{Store, StoreError};
use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{Mutex, Notify, watch};
use tokio::time::Instant;

/// Default undo-send hold window before an `Outbox` item leaves the computer (5 seconds).
pub const DEFAULT_UNDO_SEND_HOLD: Duration = Duration::from_secs(5);
/// Default maximum send attempts before marking an `Outbox` item `'failed'`.
pub const DEFAULT_MAX_ATTEMPTS: i64 = 3;
/// Default backoff before retrying a transient `4xx`/network SMTP error.
pub const DEFAULT_RETRY_BACKOFF: Duration = Duration::from_secs(5);

/// Kind of scheduled job managed by [`Scheduler`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScheduledJobKind {
    Outbox,
    Snooze,
    Reminder,
}

/// Lifecycle events emitted by [`Scheduler`] for UI reactivity and tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SchedulerEvent {
    OutboxSent {
        id: i64,
        account_id: String,
        message_id: String,
    },
    OutboxRetrying {
        id: i64,
        account_id: String,
        error: String,
    },
    OutboxFailed {
        id: i64,
        account_id: String,
        error: String,
        permanent: bool,
    },
    SnoozeWoke {
        account_id: String,
        thread_key: String,
    },
    ReminderFired {
        account_id: String,
        thread_key: String,
    },
}

/// Resolves the active [`SmtpSender`] for an `AccountId`.
#[async_trait]
pub trait AccountSmtpRouter: Send + Sync {
    async fn sender_for(&self, account_id: &str) -> Option<Arc<dyn SmtpSender>>;
}

/// Appends a sent message copy to the `Account`'s `Sent` mailbox when `!caps.saves_sent`.
#[async_trait]
pub trait SentAppender: Send + Sync {
    async fn append_sent(&self, account_id: &str, raw: &[u8]) -> Result<(), String>;
}

/// Thread-safe in-memory [`AccountSmtpRouter`] keyed by `AccountId`.
#[derive(Default)]
pub struct MapSmtpRouter {
    senders: RwLock<HashMap<String, Arc<dyn SmtpSender>>>,
}

impl MapSmtpRouter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&self, account_id: impl Into<String>, sender: Arc<dyn SmtpSender>) {
        if let Ok(mut guard) = self.senders.write() {
            guard.insert(account_id.into(), sender);
        }
    }

    pub fn remove(&self, account_id: &str) {
        if let Ok(mut guard) = self.senders.write() {
            guard.remove(account_id);
        }
    }
}

#[async_trait]
impl AccountSmtpRouter for MapSmtpRouter {
    async fn sender_for(&self, account_id: &str) -> Option<Arc<dyn SmtpSender>> {
        self.senders
            .read()
            .ok()
            .and_then(|guard| guard.get(account_id).cloned())
    }
}

/// Configuration for [`Scheduler`].
#[derive(Debug, Clone)]
pub struct SchedulerConfig {
    pub max_attempts: i64,
    pub retry_backoff: Duration,
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        Self {
            max_attempts: DEFAULT_MAX_ATTEMPTS,
            retry_backoff: DEFAULT_RETRY_BACKOFF,
        }
    }
}

/// Handle controlling a running [`Scheduler`] task.
#[derive(Clone)]
pub struct SchedulerHandle {
    stop_tx: watch::Sender<bool>,
    wake: Arc<Notify>,
    task: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
}

impl SchedulerHandle {
    /// Wakes the scheduler immediately (for example after enqueuing or cancelling an `Outbox` item).
    pub fn notify(&self) {
        self.wake.notify_one();
    }

    /// Returns the shared [`Notify`] handle so UI layers can wake the scheduler synchronously.
    pub fn notifier(&self) -> Arc<Notify> {
        Arc::clone(&self.wake)
    }

    /// Gracefully stops the scheduler loop and awaits task completion.
    pub async fn stop(self) {
        let _ = self.stop_tx.send(true);
        self.wake.notify_waiters();
        if let Some(handle) = self.task.lock().await.take() {
            let _ = handle.await;
        }
    }
}

fn current_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(1_700_000_000_000)
}

/// Unified Tokio scheduler waking via `sleep_until` + `Notify` at the earliest scheduled job.
pub struct Scheduler {
    store: Store,
    router: Arc<dyn AccountSmtpRouter>,
    config: SchedulerConfig,
    on_event: Arc<dyn Fn(SchedulerEvent) + Send + Sync>,
    on_replay: Arc<dyn Fn(&str) + Send + Sync>,
    sent_appender: Option<Arc<dyn SentAppender>>,
}

impl Scheduler {
    pub fn new(store: Store, router: Arc<dyn AccountSmtpRouter>, config: SchedulerConfig) -> Self {
        Self {
            store,
            router,
            config,
            on_event: Arc::new(|_| {}),
            on_replay: Arc::new(|_| {}),
            sent_appender: None,
        }
    }

    /// Installs an observer callback invoked whenever a scheduled job fires, retries, or fails.
    pub fn with_event_callback(mut self, cb: Arc<dyn Fn(SchedulerEvent) + Send + Sync>) -> Self {
        self.on_event = cb;
        self
    }

    /// Installs a replay callback invoked when waking a `Snooze` queues server-side changes.
    pub fn with_replay_callback(mut self, cb: Arc<dyn Fn(&str) + Send + Sync>) -> Self {
        self.on_replay = cb;
        self
    }

    /// Installs a [`SentAppender`] used to `APPEND` `\Seen` copies to `Sent` when `!saves_sent`.
    pub fn with_sent_appender(mut self, appender: Arc<dyn SentAppender>) -> Self {
        self.sent_appender = Some(appender);
        self
    }

    /// Returns the earliest due job across `Outbox`, `Snooze`, and `Reminder`.
    pub fn next_due_at_ms(&self) -> Result<Option<(ScheduledJobKind, i64)>, StoreError> {
        let candidates = [
            self.store
                .next_outbox_send_at()?
                .map(|at| (ScheduledJobKind::Outbox, at)),
            self.store
                .next_snooze_wake_at()?
                .map(|at| (ScheduledJobKind::Snooze, at)),
            self.store
                .next_reminder_due_at()?
                .map(|at| (ScheduledJobKind::Reminder, at)),
        ];
        Ok(candidates.into_iter().flatten().min_by_key(|(_, at)| *at))
    }

    /// Wakes all `Snooze`d `Thread`s due at `now_ms`, returning how many woke.
    pub fn run_due_snoozes(&self, now_ms: i64) -> Result<usize, StoreError> {
        let due = self.store.due_snoozes(now_ms)?;
        let mut woke = 0usize;
        for d in due {
            if let Some(accounts) = self
                .store
                .wake_snooze(&d.account_id, &d.thread_key, now_ms)?
            {
                for acct in accounts {
                    (self.on_replay)(&acct);
                }
                (self.on_event)(SchedulerEvent::SnoozeWoke {
                    account_id: d.account_id,
                    thread_key: d.thread_key,
                });
                woke += 1;
            }
        }
        Ok(woke)
    }

    /// Fires all `Reminder`s due at `now_ms`, returning how many `Thread`s resurfaced.
    pub fn run_due_reminders(&self, now_ms: i64) -> Result<usize, StoreError> {
        let fired = self.store.fire_reminders(now_ms)?;
        let count = fired.len();
        for f in fired {
            (self.on_event)(SchedulerEvent::ReminderFired {
                account_id: f.account_id,
                thread_key: f.thread_key,
            });
        }
        Ok(count)
    }

    /// Processes all due `Outbox` items at `now_ms`.
    ///
    /// Returns `(sent_count, had_transient_retry)`.
    pub async fn run_due_outbox(&self, now_ms: i64) -> Result<(usize, bool), StoreError> {
        let due = self.store.due_outbox(now_ms)?;
        let mut sent = 0usize;
        let mut had_retry = false;

        for item in due {
            if !self.store.mark_outbox_sending(item.id)? {
                continue;
            }
            let Some(sender) = self.router.sender_for(&item.account_id).await else {
                let err = format!("no SMTP transport configured for {}", item.account_id);
                let _ =
                    self.store
                        .mark_outbox_failed(item.id, &err, true, self.config.max_attempts);
                (self.on_event)(SchedulerEvent::OutboxFailed {
                    id: item.id,
                    account_id: item.account_id,
                    error: err,
                    permanent: true,
                });
                continue;
            };

            let built = match build_mime(&item.message, &item.message_id, Some(now_ms / 1000)) {
                Ok(b) => b,
                Err(err) => {
                    let msg = err.to_string();
                    let _ = self.store.mark_outbox_failed(
                        item.id,
                        &msg,
                        true,
                        self.config.max_attempts,
                    );
                    (self.on_event)(SchedulerEvent::OutboxFailed {
                        id: item.id,
                        account_id: item.account_id,
                        error: msg,
                        permanent: true,
                    });
                    continue;
                }
            };

            match sender.send(&built).await {
                Ok(()) => {
                    self.store.mark_outbox_sent(item.id)?;
                    if let Some(ref appender) = self.sent_appender
                        && let Err(err) = appender.append_sent(&item.account_id, &built.raw).await
                    {
                        eprintln!(
                            "[normie-scheduler] couldn't file a copy in Sent for {}: {err}",
                            item.account_id
                        );
                    }
                    sent += 1;
                    (self.on_event)(SchedulerEvent::OutboxSent {
                        id: item.id,
                        account_id: item.account_id,
                        message_id: item.message_id,
                    });
                }
                Err(err) => {
                    let msg = err.to_string();
                    let permanent = err.is_permanent();
                    let gave_up = self.store.mark_outbox_failed(
                        item.id,
                        &msg,
                        permanent,
                        self.config.max_attempts,
                    )?;
                    if gave_up {
                        (self.on_event)(SchedulerEvent::OutboxFailed {
                            id: item.id,
                            account_id: item.account_id,
                            error: msg,
                            permanent,
                        });
                    } else {
                        had_retry = true;
                        (self.on_event)(SchedulerEvent::OutboxRetrying {
                            id: item.id,
                            account_id: item.account_id,
                            error: msg,
                        });
                    }
                }
            }
        }

        Ok((sent, had_retry))
    }

    /// Spawns the unified background scheduler loop on the active Tokio runtime.
    pub fn spawn(self: Arc<Self>) -> SchedulerHandle {
        let (stop_tx, mut stop_rx) = watch::channel(false);
        let wake = Arc::new(Notify::new());
        let wake_bg = Arc::clone(&wake);
        let sched = Arc::clone(&self);

        let task = tokio::spawn(async move {
            let mut retry_until: Option<Instant> = None;

            loop {
                if *stop_rx.borrow() {
                    break;
                }

                let now_ms = current_epoch_ms();
                if let Err(err) = sched.run_due_snoozes(now_ms) {
                    eprintln!("[normie-scheduler] snooze error: {err}");
                }
                if let Err(err) = sched.run_due_reminders(now_ms) {
                    eprintln!("[normie-scheduler] reminder error: {err}");
                }

                let outbox_due = sched.store.next_outbox_send_at().ok().flatten();
                if outbox_due.is_some_and(|due_ms| due_ms <= now_ms)
                    && retry_until.is_none_or(|until| Instant::now() >= until)
                {
                    retry_until = None;
                    match sched.run_due_outbox(now_ms).await {
                        Ok((_, true)) => {
                            retry_until = Some(Instant::now() + sched.config.retry_backoff);
                        }
                        Ok((_, false)) => {}
                        Err(err) => {
                            eprintln!("[normie-scheduler] outbox error: {err}");
                            retry_until = Some(Instant::now() + sched.config.retry_backoff);
                        }
                    }
                    continue;
                }

                let now_instant = Instant::now();
                let mut deadlines: Vec<Instant> = Vec::with_capacity(3);
                if let Some(due_ms) = sched.store.next_outbox_send_at().ok().flatten() {
                    if due_ms <= now_ms {
                        if let Some(until) = retry_until {
                            deadlines.push(until);
                        }
                    } else {
                        let wait_ms = ((due_ms - now_ms).max(0) as u64).min(60_000);
                        deadlines.push(now_instant + Duration::from_millis(wait_ms));
                    }
                }
                for due_ms in [
                    sched.store.next_snooze_wake_at().ok().flatten(),
                    sched.store.next_reminder_due_at().ok().flatten(),
                ]
                .into_iter()
                .flatten()
                {
                    let wait_ms = ((due_ms - now_ms).max(0) as u64).min(60_000);
                    deadlines.push(now_instant + Duration::from_millis(wait_ms));
                }

                let deadline = deadlines.into_iter().min();

                match deadline {
                    Some(until) => {
                        tokio::select! {
                            _ = stop_rx.changed() => {
                                if *stop_rx.borrow() {
                                    break;
                                }
                            }
                            _ = wake_bg.notified() => {
                                retry_until = None;
                            }
                            _ = tokio::time::sleep_until(until) => {}
                        }
                    }
                    None => {
                        tokio::select! {
                            _ = stop_rx.changed() => {
                                if *stop_rx.borrow() {
                                    break;
                                }
                            }
                            _ = wake_bg.notified() => {
                                retry_until = None;
                            }
                        }
                    }
                }
            }
        });

        SchedulerHandle {
            stop_tx,
            wake,
            task: Arc::new(Mutex::new(Some(task))),
        }
    }
}
