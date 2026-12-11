use async_trait::async_trait;
use normie_core::domain::{
    AccountKind, Address, Mailbox, MailboxRole, OutboxState, OutgoingMessage, RemoteHeader,
    SyncState,
};
use normie_core::store::{ApplyChangesBatch, Store};
use normie_sync::scheduler::{
    AccountSmtpRouter, DEFAULT_MAX_ATTEMPTS, MapSmtpRouter, Scheduler, SchedulerConfig,
    SchedulerEvent,
};
use normie_sync::smtp::{BuiltMessage, SmtpError, SmtpSender};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};
use tempfile::TempDir;
use tokio::runtime::{Builder, Runtime};

const BUG: &str = "double-send";
const BASE_NOW_MS: i64 = 1_765_000_000_000;
const ACCOUNT_ID: &str = "gmail:me@example.com";
const ACCOUNT_EMAIL: &str = "me@example.com";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SmtpMode {
    Success,
    Transient4xx,
    Permanent5xx,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum OutboxModelAction {
    Enqueue {
        delay_ms: i64,
        reminder_delay_ms: Option<i64>,
    },
    Cancel {
        outbox_id: i64,
    },
    SetSmtpMode {
        mode: SmtpMode,
    },
    AdvanceClock {
        delta_ms: i64,
    },
    RunDueOutbox,
    RunDueReminders,
    SimulateCrashReopen,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeliveredRecord {
    pub message_id: String,
    pub delivered_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutboxRowView {
    pub id: i64,
    pub message_id: String,
    pub send_at: i64,
    pub state: OutboxState,
    pub attempts: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReminderRowView {
    pub message_id: String,
    pub due_at: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutboxSnapshot {
    pub now_offset_ms: i64,
    pub outbox: Vec<OutboxRowView>,
    pub reminders: Vec<ReminderRowView>,
    pub delivered: Vec<DeliveredRecord>,
    pub fired_reminders: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackedMsg {
    pub message_id: String,
    pub send_at_ms: i64,
    pub reminder_due_ms: Option<i64>,
    pub cancelled: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutboxOracle {
    pub now_ms: i64,
    pub tracked: BTreeMap<String, TrackedMsg>,
    pub outbox_id_to_msg: BTreeMap<i64, String>,
    pub delivered_count: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutboxReply {
    pub enqueued: Option<(i64, String, i64, Option<i64>)>,
    pub cancelled_message_id: Option<String>,
}

struct FakeSmtpState {
    mode: SmtpMode,
    now_ms: i64,
    delivered: Vec<DeliveredRecord>,
}

struct FakeSmtpSender {
    state: Mutex<FakeSmtpState>,
}

impl FakeSmtpSender {
    fn new(now_ms: i64) -> Self {
        Self {
            state: Mutex::new(FakeSmtpState {
                mode: SmtpMode::Success,
                now_ms,
                delivered: Vec::new(),
            }),
        }
    }

    fn set_mode(&self, mode: SmtpMode) {
        self.state.lock().unwrap().mode = mode;
    }

    fn set_now(&self, now_ms: i64) {
        self.state.lock().unwrap().now_ms = now_ms;
    }

    fn delivered(&self) -> Vec<DeliveredRecord> {
        self.state.lock().unwrap().delivered.clone()
    }
}

fn extract_header_message_id(raw: &[u8]) -> String {
    let text = String::from_utf8_lossy(raw);
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("Message-ID:")
            && !rest.trim().is_empty()
        {
            return rest.trim().to_string();
        }
        if let Some(rest) = line.strip_prefix("Message-Id:")
            && !rest.trim().is_empty()
        {
            return rest.trim().to_string();
        }
    }
    String::new()
}

#[async_trait]
impl SmtpSender for FakeSmtpSender {
    async fn send(&self, built: &BuiltMessage) -> Result<(), SmtpError> {
        let mut st = self.state.lock().unwrap();
        match st.mode {
            SmtpMode::Success => {
                let message_id = extract_header_message_id(&built.raw);
                let delivered_at_ms = st.now_ms;
                st.delivered.push(DeliveredRecord {
                    message_id,
                    delivered_at_ms,
                });
                Ok(())
            }
            SmtpMode::Transient4xx => Err(SmtpError::Transient {
                code: Some(421),
                message: "421 try again later".to_string(),
            }),
            SmtpMode::Permanent5xx => Err(SmtpError::Rejected {
                code: 550,
                message: "550 permanent rejection".to_string(),
            }),
        }
    }
}

pub struct OutboxApp {
    rt: Runtime,
    _tmp: TempDir,
    db_path: PathBuf,
    store: Option<Store>,
    sender: Arc<FakeSmtpSender>,
    scheduler: Option<Scheduler>,
    fired_reminders: Arc<Mutex<Vec<String>>>,
    now_ms: i64,
    next_seq: u64,
    bug: Option<String>,
}

fn build_scheduler(
    store: Store,
    sender: Arc<FakeSmtpSender>,
    fired_reminders: Arc<Mutex<Vec<String>>>,
) -> Scheduler {
    let router = Arc::new(MapSmtpRouter::new());
    router.insert(ACCOUNT_ID, sender);
    Scheduler::new(
        store,
        router as Arc<dyn AccountSmtpRouter>,
        SchedulerConfig {
            max_attempts: DEFAULT_MAX_ATTEMPTS,
            retry_backoff: Duration::from_secs(5),
        },
    )
    .with_event_callback(Arc::new(move |ev| {
        if let SchedulerEvent::ReminderFired { thread_key, .. } = ev {
            fired_reminders.lock().unwrap().push(thread_key);
        }
    }))
}

fn seed_sent_message_for_reminder(
    store: &Store,
    seq: u32,
    message_id: &str,
    now_ms: i64,
) -> Result<(), String> {
    let clean_id = message_id.trim_matches(['<', '>']);
    let header = RemoteHeader {
        uid: seq,
        remote_id: format!("gm-{seq}"),
        thread_id: Some(format!("thr-{clean_id}")),
        message_id: Some(message_id.to_string()),
        in_reply_to: None,
        references: None,
        subject: "Sent with reminder".to_string(),
        from: Some(Address {
            name: Some("Me".to_string()),
            address: ACCOUNT_EMAIL.to_string(),
        }),
        to: vec![Address {
            name: None,
            address: "alice@example.com".to_string(),
        }],
        date: now_ms,
        flags: vec!["\\Seen".to_string()],
        labels: Vec::new(),
        is_list: Some(false),
    };
    store
        .apply_changes(
            ACCOUNT_ID,
            "[Gmail]/All Mail",
            &ApplyChangesBatch {
                state: Some(SyncState {
                    uid_validity: "101".to_string(),
                    uid_next: seq + 1,
                    highest_modseq: Some(seq.to_string()),
                }),
                reset: false,
                headers: vec![header],
                ..ApplyChangesBatch::default()
            },
            now_ms,
        )
        .map_err(|e| e.to_string())?;
    Ok(())
}

impl OutboxApp {
    fn store(&self) -> &Store {
        self.store.as_ref().expect("store open")
    }

    fn scheduler(&self) -> &Scheduler {
        self.scheduler.as_ref().expect("scheduler active")
    }

    fn snapshot(&self) -> Result<OutboxSnapshot, String> {
        let outbox = self
            .store()
            .list_outbox()
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(|o| OutboxRowView {
                id: o.id,
                message_id: o.message_id,
                send_at: o.send_at,
                state: o.state,
                attempts: o.attempts,
            })
            .collect();
        let reminders = self
            .store()
            .list_reminders()
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(|r| ReminderRowView {
                message_id: r.message_id,
                due_at: r.due_at,
            })
            .collect();
        Ok(OutboxSnapshot {
            now_offset_ms: self.now_ms - BASE_NOW_MS,
            outbox,
            reminders,
            delivered: self.sender.delivered(),
            fired_reminders: self.fired_reminders.lock().unwrap().clone(),
        })
    }

    fn apply_action(&mut self, action: OutboxModelAction) -> Result<OutboxReply, Failure> {
        let mut reply = OutboxReply::default();
        match action {
            OutboxModelAction::Enqueue {
                delay_ms,
                reminder_delay_ms,
            } => {
                self.next_seq += 1;
                let msg_id = format!("<outbox-{}@normie.test>", self.next_seq);
                let send_at = self.now_ms + delay_ms;
                let remind_at = reminder_delay_ms.map(|d| send_at + d);
                let msg = OutgoingMessage {
                    account_id: ACCOUNT_ID.to_string(),
                    from: Address {
                        name: Some("Me".to_string()),
                        address: ACCOUNT_EMAIL.to_string(),
                    },
                    to: vec![Address {
                        name: Some("Alice".to_string()),
                        address: "alice@example.com".to_string(),
                    }],
                    cc: Vec::new(),
                    bcc: Vec::new(),
                    subject: format!("Subject {}", self.next_seq),
                    body: format!("Body {}", self.next_seq),
                    in_reply_to: None,
                    references: None,
                    attachments: Vec::new(),
                    remind_at,
                };
                let id = self
                    .store()
                    .enqueue_outbox(&msg, &msg_id, send_at, self.now_ms)
                    .map_err(|e| Failure::assert("enqueue-outbox", e.to_string()))?;
                reply.enqueued = Some((id, msg_id, send_at, remind_at));
            }
            OutboxModelAction::Cancel { outbox_id } => {
                let items = self
                    .store()
                    .list_outbox()
                    .map_err(|e| Failure::assert("list-outbox", e.to_string()))?;
                let target_msg_id = items
                    .into_iter()
                    .find(|i| i.id == outbox_id)
                    .map(|i| i.message_id);
                if self
                    .store()
                    .cancel_outbox_item(outbox_id)
                    .map_err(|e| Failure::assert("cancel-outbox", e.to_string()))?
                    .is_some()
                {
                    reply.cancelled_message_id = target_msg_id;
                }
            }
            OutboxModelAction::SetSmtpMode { mode } => {
                self.sender.set_mode(mode);
            }
            OutboxModelAction::AdvanceClock { delta_ms } => {
                self.now_ms += delta_ms;
                self.sender.set_now(self.now_ms);
            }
            OutboxModelAction::RunDueOutbox => {
                let before_len = self.sender.delivered().len();
                let due_before = self
                    .store()
                    .due_outbox(self.now_ms)
                    .map_err(|e| Failure::assert("due-outbox", e.to_string()))?;
                self.rt
                    .block_on(self.scheduler().run_due_outbox(self.now_ms))
                    .map_err(|e| Failure::assert("run-due-outbox", e.to_string()))?;

                let delivered = self.sender.delivered();
                for (idx, rec) in delivered[before_len..].iter().enumerate() {
                    let uid = (before_len + idx + 1) as u32;
                    seed_sent_message_for_reminder(self.store(), uid, &rec.message_id, self.now_ms)
                        .map_err(|e| Failure::assert("seed-sent-msg", e))?;
                }

                // Planted bug: fails to mark the first delivered item sent, re-queuing it for a double send.
                if self.bug.as_deref() == Some(BUG)
                    && delivered.len() > before_len
                    && let Some(first_due) = due_before.first()
                {
                    let _ = self.store().enqueue_outbox(
                        &first_due.message,
                        &first_due.message_id,
                        first_due.send_at,
                        self.now_ms,
                    );
                }
            }
            OutboxModelAction::RunDueReminders => {
                self.scheduler()
                    .run_due_reminders(self.now_ms)
                    .map_err(|e| Failure::assert("run-due-reminders", e.to_string()))?;
            }
            OutboxModelAction::SimulateCrashReopen => {
                drop(self.scheduler.take());
                if let Some(store) = self.store.take() {
                    store
                        .close()
                        .map_err(|e| Failure::assert("close-before-reopen", e.to_string()))?;
                }
                let reopened = Store::open(&self.db_path)
                    .map_err(|e| Failure::assert("reopen-store", e.to_string()))?;
                let sched = build_scheduler(
                    reopened.clone(),
                    Arc::clone(&self.sender),
                    Arc::clone(&self.fired_reminders),
                );
                self.store = Some(reopened);
                self.scheduler = Some(sched);
            }
        }
        Ok(reply)
    }
}

pub struct OutboxHost;

impl Host for OutboxHost {
    type App = OutboxApp;
    type Action = OutboxModelAction;
    type Reply = OutboxReply;
    type Snap = OutboxSnapshot;

    fn open(&self, ctx: &HostCtx) -> Result<OutboxApp, Failure> {
        let rt = Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| Failure::assert("tokio-rt", e.to_string()))?;
        let tmp = TempDir::new().map_err(|e| Failure::assert("tempdir", e.to_string()))?;
        let db_path = tmp.path().join("outbox-tear.sqlite");
        let store =
            Store::open(&db_path).map_err(|e| Failure::assert("open-store", e.to_string()))?;
        store
            .upsert_account(ACCOUNT_ID, AccountKind::Gmail, ACCOUNT_EMAIL)
            .map_err(|e| Failure::assert("upsert-account", e.to_string()))?;
        store
            .set_identities(ACCOUNT_ID, &[ACCOUNT_EMAIL.to_string()])
            .map_err(|e| Failure::assert("set-identities", e.to_string()))?;
        store
            .set_mailboxes(
                ACCOUNT_ID,
                &[Mailbox {
                    path: "[Gmail]/All Mail".to_string(),
                    role: Some(MailboxRole::All),
                }],
            )
            .map_err(|e| Failure::assert("set-mailboxes", e.to_string()))?;
        let sender = Arc::new(FakeSmtpSender::new(BASE_NOW_MS));
        let fired_reminders = Arc::new(Mutex::new(Vec::new()));
        let scheduler = build_scheduler(
            store.clone(),
            Arc::clone(&sender),
            Arc::clone(&fired_reminders),
        );
        Ok(OutboxApp {
            rt,
            _tmp: tmp,
            db_path,
            store: Some(store),
            sender,
            scheduler: Some(scheduler),
            fired_reminders,
            now_ms: BASE_NOW_MS,
            next_seq: 0,
            bug: ctx.bug.clone(),
        })
    }

    fn act(
        &self,
        app: &mut OutboxApp,
        action: OutboxModelAction,
        _ctx: &HostCtx,
    ) -> Result<OutboxReply, Failure> {
        app.apply_action(action)
    }

    fn observe(&self, app: &OutboxApp, _ctx: &HostCtx) -> Option<OutboxSnapshot> {
        app.snapshot().ok()
    }

    fn close(&self, mut app: OutboxApp, _ctx: &HostCtx) {
        drop(app.scheduler.take());
        if let Some(store) = app.store.take() {
            let _ = store.close();
        }
    }
}

pub struct OutboxSchedulerTest;

impl Test for OutboxSchedulerTest {
    type State = OutboxOracle;
    type Action = OutboxModelAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "outbox-scheduler".to_owned(),
            description: Some(
                "Outbox undo-send, Send Later, SMTP retries, crash recovery, and Reminders"
                    .to_owned(),
            ),
            max_steps: Some(24),
            bug: Some(BUG.to_owned()),
            services: None,
            hosts: vec!["outbox".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("outbox", OutboxHost)
    }

    fn state(&self) -> OutboxOracle {
        OutboxOracle {
            now_ms: BASE_NOW_MS,
            ..OutboxOracle::default()
        }
    }

    fn choices(&self, w: &World<'_, OutboxOracle>) -> Vec<Choice<OutboxModelAction>> {
        let app = w.app::<OutboxApp>("outbox");
        let items = app.store().list_outbox().unwrap_or_default();
        let mut out = vec![
            Choice::exact(OutboxModelAction::SetSmtpMode {
                mode: SmtpMode::Success,
            }),
            Choice::exact(OutboxModelAction::SetSmtpMode {
                mode: SmtpMode::Transient4xx,
            }),
            Choice::exact(OutboxModelAction::SetSmtpMode {
                mode: SmtpMode::Permanent5xx,
            }),
            Choice::exact(OutboxModelAction::AdvanceClock { delta_ms: 3_000 }),
            Choice::exact(OutboxModelAction::AdvanceClock { delta_ms: 6_000 }),
            Choice::exact(OutboxModelAction::AdvanceClock { delta_ms: 30_000 }),
            Choice::exact(OutboxModelAction::RunDueOutbox).weight(2),
            Choice::exact(OutboxModelAction::RunDueReminders),
            Choice::exact(OutboxModelAction::SimulateCrashReopen),
        ];

        if items.len() < 3 {
            out.push(
                Choice::exact(OutboxModelAction::Enqueue {
                    delay_ms: 5_000,
                    reminder_delay_ms: None,
                })
                .weight(2),
            );
            out.push(Choice::exact(OutboxModelAction::Enqueue {
                delay_ms: 15_000,
                reminder_delay_ms: Some(10_000),
            }));
        }

        for item in items {
            if matches!(item.state, OutboxState::Queued | OutboxState::Failed) {
                out.push(Choice::exact(OutboxModelAction::Cancel {
                    outbox_id: item.id,
                }));
            }
        }
        out
    }

    fn act(
        &self,
        w: &mut World<'_, OutboxOracle>,
        action: OutboxModelAction,
    ) -> Result<(), Failure> {
        if let OutboxModelAction::AdvanceClock { delta_ms } = action {
            w.state.now_ms += delta_ms;
        }
        w.send("outbox", action);
        Ok(())
    }

    fn reply(
        &self,
        w: &mut World<'_, OutboxOracle>,
        _sent: &Sent,
        reply: Value,
    ) -> Result<(), Failure> {
        let rep: OutboxReply = serde_json::from_value(reply)
            .map_err(|e| Failure::assert("decode-outbox-reply", e.to_string()))?;
        if let Some((id, msg_id, send_at_ms, reminder_due_ms)) = rep.enqueued {
            w.state.outbox_id_to_msg.insert(id, msg_id.clone());
            w.state.tracked.insert(
                msg_id.clone(),
                TrackedMsg {
                    message_id: msg_id,
                    send_at_ms,
                    reminder_due_ms,
                    cancelled: false,
                },
            );
        }
        if let Some(msg_id) = rep.cancelled_message_id
            && let Some(entry) = w.state.tracked.get_mut(&msg_id)
        {
            entry.cancelled = true;
        }
        Ok(())
    }

    fn check(&self, w: &World<'_, OutboxOracle>) -> Result<(), Failure> {
        let Some(snap_val) = w.snapshot("outbox") else {
            return Err(Failure::assert(
                "missing-snapshot",
                "missing outbox snapshot",
            ));
        };
        let snap: OutboxSnapshot = serde_json::from_value(snap_val.clone())
            .map_err(|e| Failure::assert("decode-snapshot", e.to_string()))?;

        let mut seen_delivered = BTreeSet::new();
        for rec in &snap.delivered {
            if !seen_delivered.insert(rec.message_id.clone()) {
                return Err(Failure::assert(
                    "no-double-send",
                    format!("message {} delivered more than once", rec.message_id),
                ));
            }
            if let Some(tracked) = w.state.tracked.get(&rec.message_id) {
                if tracked.cancelled {
                    return Err(Failure::assert(
                        "cancelled-never-sends",
                        format!("cancelled message {} was delivered", rec.message_id),
                    ));
                }
                if rec.delivered_at_ms < tracked.send_at_ms {
                    return Err(Failure::assert(
                        "send-hold-respected",
                        format!(
                            "message {} delivered at {} before send_at {}",
                            rec.message_id, rec.delivered_at_ms, tracked.send_at_ms
                        ),
                    ));
                }
            }
        }

        for row in &snap.outbox {
            if seen_delivered.contains(&row.message_id) {
                return Err(Failure::assert(
                    "delivered-removed-from-outbox",
                    format!(
                        "delivered message {} still present in outbox ({:?})",
                        row.message_id, row.state
                    ),
                ));
            }
            if row.attempts > DEFAULT_MAX_ATTEMPTS {
                return Err(Failure::assert(
                    "max-attempts-bounded",
                    format!(
                        "message {} exceeded DEFAULT_MAX_ATTEMPTS: {}",
                        row.message_id, row.attempts
                    ),
                ));
            }
        }

        for rem in &snap.reminders {
            if let Some(tracked) = w.state.tracked.get(&rem.message_id)
                && tracked.cancelled
            {
                return Err(Failure::assert(
                    "cancelled-drops-reminder",
                    format!("cancelled message {} left reminder behind", rem.message_id),
                ));
            }
        }

        let mut fired_set = BTreeSet::new();
        for thread_key in &snap.fired_reminders {
            if !fired_set.insert(thread_key.clone()) {
                return Err(Failure::assert(
                    "reminder-fires-at-most-once",
                    format!("reminder for {thread_key} fired twice"),
                ));
            }
            let suffix = thread_key.strip_prefix("thr-").unwrap_or("");
            let msg_id = format!("<{suffix}>");
            if let Some(tracked) = w.state.tracked.get(&msg_id)
                && let Some(due_at) = tracked.reminder_due_ms
                && w.state.now_ms < due_at
            {
                return Err(Failure::assert(
                    "reminder-never-fires-early",
                    format!(
                        "reminder for {msg_id} fired at {} before due_at {due_at}",
                        w.state.now_ms
                    ),
                ));
            }
        }

        Ok(())
    }
}
