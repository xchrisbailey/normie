use normie_core::domain::{AccountKind, SNOOZED_LABEL, TRASH_LABEL, ThreadAction, thread_row_key};
use normie_core::store::{DELETE_HOLD_MS, MAX_REJECTIONS, Store};
use normie_sync::imap_provider::{
    ImapAuth, ImapConfig, ImapProvider, ImapSecurity, StaticTokenProvider,
};
use normie_sync::mock_imap::{MockFault, MockImapServer};
use normie_sync::sync_engine::{SyncEngine, SyncEngineConfig, SyncObserver};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World, expect_eq};
use tempfile::TempDir;
use tokio::runtime::{Builder, Runtime};

const BUG: &str = "skip-undo-cancel";
const BASE_NOW_MS: i64 = 1_797_000_000_000;
const ACCOUNT_ID: &str = "gmail:me@gmail.com";
const ACCOUNT_EMAIL: &str = "me@gmail.com";
const THREAD_IDS: [&str; 2] = ["9001", "9002"];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TriageModelAction {
    MarkDone {
        thread: usize,
    },
    Star {
        thread: usize,
        on: bool,
    },
    Read {
        thread: usize,
        on: bool,
    },
    Trash {
        thread: usize,
    },
    Label {
        thread: usize,
        label: String,
        on: bool,
    },
    Snooze {
        thread: usize,
        delay_ms: i64,
    },
    UndoLast,
    AdvanceClock {
        delta_ms: i64,
    },
    WakeDueSnoozes,
    RemoteToggleStar {
        thread: usize,
    },
    QueueFault {
        permanent: bool,
    },
    Replay,
    SyncOnce,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadView {
    pub in_inbox: bool,
    pub unread: bool,
    pub starred: bool,
    pub trashed: bool,
    pub labels: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TriageSnapshot {
    pub now_offset_ms: i64,
    pub pending_count: usize,
    pub waiting_count: usize,
    pub max_attempts: i64,
    pub synced_clean: bool,
    pub local: Vec<ThreadView>,
    pub remote: Vec<ThreadView>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UndoEntry {
    pub ids: Vec<i64>,
    pub trashed_thread: Option<usize>,
    pub hold_until_ms: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TriageOracle {
    pub now_ms: i64,
    pub undone_trash_before_expiry: [bool; 2],
    pub ever_retrashed_after_undo: [bool; 2],
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TriageReply {
    pub ok: bool,
    pub applied: usize,
    pub rolled_back: usize,
    pub undone_trashed_thread: Option<usize>,
    pub was_held_trash_undo: bool,
}

pub struct TriageSyncApp {
    rt: Runtime,
    _tmp: TempDir,
    store: Option<Store>,
    server: Option<MockImapServer>,
    engine: Option<SyncEngine>,
    now_ms: i64,
    thread_keys: Vec<String>,
    uids: Vec<u32>,
    undo_stack: Vec<UndoEntry>,
    synced_clean: bool,
    bug: Option<String>,
}

fn sample_rfc5322(from: &str, to: &str, subject: &str, msg_id: &str, body: &str) -> Vec<u8> {
    format!(
        "From: {from}\r\nTo: {to}\r\nSubject: {subject}\r\nDate: Tue, 08 Dec 2026 12:00:00 +0000\r\nMessage-ID: {msg_id}\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{body}\r\n"
    )
    .into_bytes()
}

fn clean_user_labels<'a>(labels: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut set = BTreeSet::new();
    for l in labels {
        if !l.starts_with('\\') && l != SNOOZED_LABEL {
            set.insert(l.to_string());
        }
    }
    set.into_iter().collect()
}

impl TriageSyncApp {
    fn store(&self) -> &Store {
        self.store.as_ref().expect("store open")
    }

    fn server(&self) -> &MockImapServer {
        self.server.as_ref().expect("server running")
    }

    fn engine(&self) -> &SyncEngine {
        self.engine.as_ref().expect("engine running")
    }

    fn local_thread_view(&self, idx: usize) -> Result<ThreadView, String> {
        let row = self
            .store()
            .thread_row(ACCOUNT_ID, THREAD_IDS[idx])
            .map_err(|e| e.to_string())?;
        let key = THREAD_IDS[idx].to_string();
        let trashed = self
            .store()
            .with_reader(move |conn| {
                let mut stmt = conn.prepare_cached(
                    "SELECT labels_json FROM messages WHERE account_id = ?1 AND thread_key = ?2",
                )?;
                let mut rows = stmt.query(rusqlite::params![ACCOUNT_ID, key])?;
                while let Some(r) = rows.next()? {
                    let raw: String = r.get(0)?;
                    let labels: Vec<String> = serde_json::from_str(&raw).unwrap_or_default();
                    if labels.iter().any(|l| l == TRASH_LABEL) {
                        return Ok(true);
                    }
                }
                Ok(false)
            })
            .map_err(|e| e.to_string())?;

        let Some(row) = row else {
            return Ok(ThreadView::default());
        };
        let in_inbox = self
            .store()
            .with_reader({
                let tk = THREAD_IDS[idx].to_string();
                move |conn| {
                    conn.query_row(
                        "SELECT in_inbox FROM threads WHERE account_id = ?1 AND thread_key = ?2",
                        rusqlite::params![ACCOUNT_ID, tk],
                        |r| r.get::<_, i64>(0),
                    )
                }
            })
            .map_err(|e| e.to_string())?
            != 0;
        Ok(ThreadView {
            in_inbox,
            unread: row.unread,
            starred: row.starred,
            trashed,
            labels: clean_user_labels(row.tags.labels.iter().map(String::as_str)),
        })
    }

    fn remote_thread_view(&self, idx: usize) -> ThreadView {
        let uid = self.uids[idx];
        let snap = self
            .rt
            .block_on(self.server().message_snapshot("[Gmail]/All Mail", uid));
        let Some(msg) = snap else {
            return ThreadView::default();
        };
        ThreadView {
            in_inbox: msg.labels.iter().any(|l| l == "\\Inbox"),
            unread: !msg.flags.iter().any(|f| f == "\\Seen"),
            starred: msg.flags.iter().any(|f| f == "\\Flagged"),
            trashed: msg.labels.iter().any(|l| l == TRASH_LABEL),
            labels: clean_user_labels(msg.labels.iter().map(String::as_str)),
        }
    }

    fn snapshot(&self) -> Result<TriageSnapshot, String> {
        let pending = self.store().pending_status().map_err(|e| e.to_string())?;
        let max_attempts = self
            .store()
            .with_reader(|conn| {
                conn.query_row(
                    "SELECT coalesce(max(attempts), 0) FROM pending_changes WHERE account_id = ?1",
                    rusqlite::params![ACCOUNT_ID],
                    |r| r.get::<_, i64>(0),
                )
            })
            .map_err(|e| e.to_string())?;
        let mut local = Vec::with_capacity(THREAD_IDS.len());
        let mut remote = Vec::with_capacity(THREAD_IDS.len());
        for i in 0..THREAD_IDS.len() {
            local.push(self.local_thread_view(i)?);
            remote.push(self.remote_thread_view(i));
        }
        Ok(TriageSnapshot {
            now_offset_ms: self.now_ms - BASE_NOW_MS,
            pending_count: pending.count,
            waiting_count: pending.waiting,
            max_attempts,
            synced_clean: self.synced_clean && pending.count == 0 && pending.waiting == 0,
            local,
            remote,
        })
    }

    fn apply_action(&mut self, action: TriageModelAction) -> Result<TriageReply, Failure> {
        let mut reply = TriageReply {
            ok: true,
            ..TriageReply::default()
        };
        match action {
            TriageModelAction::MarkDone { thread } => {
                let key = self.thread_keys[thread].clone();
                let res = self
                    .store()
                    .record_action(&key, &ThreadAction::Done, self.now_ms, DELETE_HOLD_MS)
                    .map_err(|e| Failure::assert("record-done", e.to_string()))?;
                if !res.changes.is_empty() {
                    self.undo_stack.push(UndoEntry {
                        ids: res.changes.iter().map(|c| c.id).collect(),
                        trashed_thread: None,
                        hold_until_ms: 0,
                    });
                }
                self.synced_clean = false;
            }
            TriageModelAction::Star { thread, on } => {
                let key = self.thread_keys[thread].clone();
                let res = self
                    .store()
                    .record_action(
                        &key,
                        &ThreadAction::Star { on },
                        self.now_ms,
                        DELETE_HOLD_MS,
                    )
                    .map_err(|e| Failure::assert("record-star", e.to_string()))?;
                if !res.changes.is_empty() {
                    self.undo_stack.push(UndoEntry {
                        ids: res.changes.iter().map(|c| c.id).collect(),
                        trashed_thread: None,
                        hold_until_ms: 0,
                    });
                }
                self.synced_clean = false;
            }
            TriageModelAction::Read { thread, on } => {
                let key = self.thread_keys[thread].clone();
                let res = self
                    .store()
                    .record_action(
                        &key,
                        &ThreadAction::Read { on },
                        self.now_ms,
                        DELETE_HOLD_MS,
                    )
                    .map_err(|e| Failure::assert("record-read", e.to_string()))?;
                if !res.changes.is_empty() {
                    self.undo_stack.push(UndoEntry {
                        ids: res.changes.iter().map(|c| c.id).collect(),
                        trashed_thread: None,
                        hold_until_ms: 0,
                    });
                }
                self.synced_clean = false;
            }
            TriageModelAction::Trash { thread } => {
                let key = self.thread_keys[thread].clone();
                let res = self
                    .store()
                    .record_action(&key, &ThreadAction::Delete, self.now_ms, DELETE_HOLD_MS)
                    .map_err(|e| Failure::assert("record-trash", e.to_string()))?;
                if !res.changes.is_empty() {
                    self.undo_stack.push(UndoEntry {
                        ids: res.changes.iter().map(|c| c.id).collect(),
                        trashed_thread: Some(thread),
                        hold_until_ms: self.now_ms + DELETE_HOLD_MS,
                    });
                }
                self.synced_clean = false;
            }
            TriageModelAction::Label { thread, label, on } => {
                let key = self.thread_keys[thread].clone();
                let res = self
                    .store()
                    .record_action(
                        &key,
                        &ThreadAction::Label { label, on },
                        self.now_ms,
                        DELETE_HOLD_MS,
                    )
                    .map_err(|e| Failure::assert("record-label", e.to_string()))?;
                if !res.changes.is_empty() {
                    self.undo_stack.push(UndoEntry {
                        ids: res.changes.iter().map(|c| c.id).collect(),
                        trashed_thread: None,
                        hold_until_ms: 0,
                    });
                }
                self.synced_clean = false;
            }
            TriageModelAction::Snooze { thread, delay_ms } => {
                let key = self.thread_keys[thread].clone();
                let res = self
                    .store()
                    .record_action(
                        &key,
                        &ThreadAction::Snooze {
                            until: self.now_ms + delay_ms,
                        },
                        self.now_ms,
                        DELETE_HOLD_MS,
                    )
                    .map_err(|e| Failure::assert("record-snooze", e.to_string()))?;
                if !res.changes.is_empty() {
                    self.undo_stack.push(UndoEntry {
                        ids: res.changes.iter().map(|c| c.id).collect(),
                        trashed_thread: None,
                        hold_until_ms: 0,
                    });
                }
                self.synced_clean = false;
            }
            TriageModelAction::UndoLast => {
                if let Some(entry) = self.undo_stack.pop() {
                    let was_held = entry
                        .trashed_thread
                        .is_some_and(|_| self.now_ms < entry.hold_until_ms);
                    if self.bug.as_deref() == Some(BUG) {
                        // Planted bug: drops the undo from stack without cancelling pending_changes.
                        reply.undone_trashed_thread = entry.trashed_thread;
                        reply.was_held_trash_undo = was_held;
                    } else {
                        let undo_res = self
                            .store()
                            .undo_changes(&entry.ids)
                            .map_err(|e| Failure::assert("undo-changes", e.to_string()))?;
                        if undo_res.undone {
                            reply.undone_trashed_thread = entry.trashed_thread;
                            reply.was_held_trash_undo = was_held;
                        }
                    }
                    self.synced_clean = false;
                }
            }
            TriageModelAction::AdvanceClock { delta_ms } => {
                self.now_ms += delta_ms;
            }
            TriageModelAction::WakeDueSnoozes => {
                let due = self
                    .store()
                    .due_snoozes(self.now_ms)
                    .map_err(|e| Failure::assert("due-snoozes", e.to_string()))?;
                for d in due {
                    self.store()
                        .wake_snooze(&d.account_id, &d.thread_key, self.now_ms)
                        .map_err(|e| Failure::assert("wake-snooze", e.to_string()))?;
                    self.synced_clean = false;
                }
            }
            TriageModelAction::RemoteToggleStar { thread } => {
                let uid = self.uids[thread];
                let snap = self
                    .rt
                    .block_on(self.server().message_snapshot("[Gmail]/All Mail", uid));
                if let Some(msg) = snap {
                    let mut flags = msg.flags;
                    if let Some(pos) = flags.iter().position(|f| f == "\\Flagged") {
                        flags.remove(pos);
                    } else {
                        flags.push("\\Flagged".to_string());
                    }
                    self.rt.block_on(self.server().update_flags(
                        "[Gmail]/All Mail",
                        uid,
                        flags,
                        None,
                    ));
                    self.synced_clean = false;
                }
            }
            TriageModelAction::QueueFault { permanent } => {
                let faults = if permanent {
                    (0..MAX_REJECTIONS)
                        .map(|i| MockFault::Reject(format!("denied-{i}")))
                        .collect()
                } else {
                    vec![MockFault::DropConnection]
                };
                self.rt
                    .block_on(self.server().queue_store_or_move_faults(faults));
                self.synced_clean = false;
            }
            TriageModelAction::Replay => {
                let out = self
                    .rt
                    .block_on(self.engine().replay_at(self.now_ms))
                    .map_err(|e| Failure::assert("replay-at", e.to_string()))?;
                reply.applied = out.applied;
                reply.rolled_back = out.rolled_back;
                self.synced_clean = false;
            }
            TriageModelAction::SyncOnce => match self.rt.block_on(self.engine().sync_once()) {
                Ok(_) => {
                    let pending = self
                        .store()
                        .pending_status()
                        .map_err(|e| Failure::assert("pending-status", e.to_string()))?;
                    self.synced_clean = pending.count == 0 && pending.waiting == 0;
                }
                Err(_) => {
                    reply.ok = false;
                    self.synced_clean = false;
                }
            },
        }
        Ok(reply)
    }
}

pub struct TriageSyncHost;

impl Host for TriageSyncHost {
    type App = TriageSyncApp;
    type Action = TriageModelAction;
    type Reply = TriageReply;
    type Snap = TriageSnapshot;

    fn open(&self, ctx: &HostCtx) -> Result<TriageSyncApp, Failure> {
        let rt = Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| Failure::assert("tokio-rt", e.to_string()))?;
        let tmp = TempDir::new().map_err(|e| Failure::assert("tempdir", e.to_string()))?;
        let db_path = tmp.path().join("triage-tear.sqlite");

        let (server, uids, store, engine) = rt
            .block_on(async {
                let server = MockImapServer::start_gmail()
                    .await
                    .map_err(|e| e.to_string())?;
                let mut uids = Vec::with_capacity(THREAD_IDS.len());
                for (i, thr_str) in THREAD_IDS.iter().enumerate() {
                    let thr_num: u64 = thr_str.parse().unwrap();
                    let uid = server
                        .deliver_message(
                            "[Gmail]/All Mail",
                            sample_rfc5322(
                                &format!("Sender {i} <sender{i}@example.com>"),
                                ACCOUNT_EMAIL,
                                &format!("Thread {thr_str}"),
                                &format!("<msg-{thr_str}@example.com>"),
                                &format!("Body {thr_str}"),
                            ),
                            vec![],
                            vec!["\\Inbox".to_string()],
                            Some(thr_num),
                            BASE_NOW_MS - 60_000 + (i as i64) * 1_000,
                        )
                        .await;
                    uids.push(uid);
                }

                let store = Store::open(&db_path).map_err(|e| e.to_string())?;
                store
                    .set_identities(ACCOUNT_ID, &[ACCOUNT_EMAIL.to_string()])
                    .map_err(|e| e.to_string())?;

                let cfg = ImapConfig {
                    host: "127.0.0.1".to_string(),
                    port: server.port(),
                    security: ImapSecurity::Plaintext,
                    user: ACCOUNT_EMAIL.to_string(),
                    auth: ImapAuth::XOAuth2(Arc::new(StaticTokenProvider("tok".to_string()))),
                    saves_sent: true,
                    tls_config: None,
                    idle_timeout: Duration::from_secs(60),
                };

                let mut eng_cfg =
                    SyncEngineConfig::new(ACCOUNT_ID, AccountKind::Gmail, ACCOUNT_EMAIL);
                eng_cfg.window_days = 36_500;
                let engine = SyncEngine::new(
                    eng_cfg,
                    Box::new(ImapProvider::new(cfg)),
                    store.clone(),
                    SyncObserver::default(),
                );
                engine.start().await.map_err(|e| e.to_string())?;
                engine.sync_once().await.map_err(|e| e.to_string())?;
                Ok::<_, String>((server, uids, store, engine))
            })
            .map_err(|e| Failure::assert("open-triage-app", e))?;

        let thread_keys = THREAD_IDS
            .iter()
            .map(|thr| thread_row_key(ACCOUNT_ID, thr))
            .collect();

        Ok(TriageSyncApp {
            rt,
            _tmp: tmp,
            store: Some(store),
            server: Some(server),
            engine: Some(engine),
            now_ms: BASE_NOW_MS,
            thread_keys,
            uids,
            undo_stack: Vec::new(),
            synced_clean: true,
            bug: ctx.bug.clone(),
        })
    }

    fn act(
        &self,
        app: &mut TriageSyncApp,
        action: TriageModelAction,
        _ctx: &HostCtx,
    ) -> Result<TriageReply, Failure> {
        app.apply_action(action)
    }

    fn observe(&self, app: &TriageSyncApp, _ctx: &HostCtx) -> Option<TriageSnapshot> {
        app.snapshot().ok()
    }

    fn close(&self, mut app: TriageSyncApp, _ctx: &HostCtx) {
        let engine = app.engine.take();
        let server = app.server.take();
        app.rt.block_on(async move {
            drop(engine);
            drop(server);
        });
        if let Some(store) = app.store.take() {
            let _ = store.close();
        }
    }
}

pub struct TriageSyncTest;

impl Test for TriageSyncTest {
    type State = TriageOracle;
    type Action = TriageModelAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "triage-sync".to_owned(),
            description: Some(
                "Optimistic local triage, undo, delete hold, snooze, and IMAP fault/sync convergence"
                    .to_owned(),
            ),
            max_steps: Some(24),
            bug: Some(BUG.to_owned()),
            services: None,
            hosts: vec!["triage".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("triage", TriageSyncHost)
    }

    fn state(&self) -> TriageOracle {
        TriageOracle {
            now_ms: BASE_NOW_MS,
            undone_trash_before_expiry: [false; 2],
            ever_retrashed_after_undo: [false; 2],
        }
    }

    fn choices(&self, w: &World<'_, TriageOracle>) -> Vec<Choice<TriageModelAction>> {
        let app = w.app::<TriageSyncApp>("triage");
        let mut out = vec![
            Choice::exact(TriageModelAction::MarkDone { thread: 0 }),
            Choice::exact(TriageModelAction::Star {
                thread: 0,
                on: true,
            }),
            Choice::exact(TriageModelAction::Star {
                thread: 0,
                on: false,
            }),
            Choice::exact(TriageModelAction::Read {
                thread: 0,
                on: true,
            }),
            Choice::exact(TriageModelAction::Read {
                thread: 0,
                on: false,
            }),
            Choice::exact(TriageModelAction::Label {
                thread: 0,
                label: "Work".to_string(),
                on: true,
            }),
            Choice::exact(TriageModelAction::Label {
                thread: 0,
                label: "Work".to_string(),
                on: false,
            }),
            Choice::exact(TriageModelAction::Label {
                thread: 1,
                label: "VIP".to_string(),
                on: true,
            }),
            Choice::exact(TriageModelAction::Snooze {
                thread: 1,
                delay_ms: 60_000,
            }),
            Choice::exact(TriageModelAction::AdvanceClock { delta_ms: 10_000 }),
            Choice::exact(TriageModelAction::AdvanceClock { delta_ms: 70_000 }),
            Choice::exact(TriageModelAction::WakeDueSnoozes),
            Choice::exact(TriageModelAction::RemoteToggleStar { thread: 1 }),
            Choice::exact(TriageModelAction::QueueFault { permanent: false }),
            Choice::exact(TriageModelAction::QueueFault { permanent: true }),
            Choice::exact(TriageModelAction::Replay).weight(2),
        ];
        for thread in 0..THREAD_IDS.len() {
            if app.local_thread_view(thread).is_ok_and(|v| !v.trashed) {
                out.push(Choice::exact(TriageModelAction::Trash { thread }));
            }
        }
        if app.store().pending_status().is_ok_and(|p| p.waiting == 0) {
            out.push(Choice::exact(TriageModelAction::SyncOnce).weight(2));
        }
        if !app.undo_stack.is_empty() {
            out.push(Choice::exact(TriageModelAction::UndoLast).weight(2));
        }
        out
    }

    fn act(
        &self,
        w: &mut World<'_, TriageOracle>,
        action: TriageModelAction,
    ) -> Result<(), Failure> {
        match &action {
            TriageModelAction::AdvanceClock { delta_ms } => {
                w.state.now_ms += *delta_ms;
            }
            TriageModelAction::Trash { thread } if w.state.undone_trash_before_expiry[*thread] => {
                w.state.ever_retrashed_after_undo[*thread] = true;
            }
            _ => {}
        }
        w.send("triage", action);
        Ok(())
    }

    fn reply(
        &self,
        w: &mut World<'_, TriageOracle>,
        _sent: &Sent,
        reply: Value,
    ) -> Result<(), Failure> {
        let rep: TriageReply = serde_json::from_value(reply)
            .map_err(|e| Failure::assert("decode-triage-reply", e.to_string()))?;
        if let Some(t) = rep.undone_trashed_thread
            && rep.was_held_trash_undo
        {
            w.state.undone_trash_before_expiry[t] = true;
            w.state.ever_retrashed_after_undo[t] = false;
        }
        Ok(())
    }

    fn check(&self, w: &World<'_, TriageOracle>) -> Result<(), Failure> {
        let Some(snap_val) = w.snapshot("triage") else {
            return Err(Failure::assert(
                "missing-snapshot",
                "missing triage snapshot",
            ));
        };
        let snap: TriageSnapshot = serde_json::from_value(snap_val.clone())
            .map_err(|e| Failure::assert("decode-snapshot", e.to_string()))?;

        if snap.waiting_count > snap.pending_count {
            return Err(Failure::assert(
                "waiting-le-pending",
                format!(
                    "waiting_count ({}) > pending_count ({})",
                    snap.waiting_count, snap.pending_count
                ),
            ));
        }

        if snap.max_attempts >= MAX_REJECTIONS {
            return Err(Failure::assert(
                "no-wedged-pending-change",
                format!(
                    "pending change wedged at {} >= MAX_REJECTIONS ({MAX_REJECTIONS})",
                    snap.max_attempts
                ),
            ));
        }

        for idx in 0..THREAD_IDS.len() {
            if w.state.undone_trash_before_expiry[idx]
                && !w.state.ever_retrashed_after_undo[idx]
                && snap.remote[idx].trashed
            {
                return Err(Failure::assert(
                    "undone-held-trash-never-reaches-server",
                    format!(
                        "thread {} reached server Trash despite undo before hold expiry",
                        idx
                    ),
                ));
            }
        }

        if snap.synced_clean {
            expect_eq!("local-remote-convergence", snap.local, snap.remote);
        }

        Ok(())
    }
}
