use mail_parser::MessageParser;
use normie_core::domain::{AccountKind, Address, DraftContent};
use normie_core::store::Store;
use normie_sync::imap_provider::{
    ImapAuth, ImapConfig, ImapProvider, ImapSecurity, StaticTokenProvider,
};
use normie_sync::mock_imap::MockImapServer;
use normie_sync::sync_engine::{SyncEngine, SyncEngineConfig, SyncObserver};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World, expect_eq};
use tempfile::TempDir;
use tokio::runtime::{Builder, Runtime};

const BUG: &str = "orphan-server-draft";
const BASE_NOW_MS: i64 = 1_765_000_000_000;
const ACCOUNT_ID: &str = "gmail:me@gmail.com";
const ACCOUNT_EMAIL: &str = "me@gmail.com";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DraftModelAction {
    CreateDraft,
    UpdateDraft { draft_id: i64 },
    DeleteDraft { draft_id: i64 },
    SyncDrafts,
    SyncOnce,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalDraftView {
    pub id: i64,
    pub subject: String,
    pub server_uid: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerDraftView {
    pub uid: u32,
    pub subject: String,
    pub body_marker: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DraftSnapshot {
    pub local_drafts: Vec<LocalDraftView>,
    pub server_drafts: Vec<ServerDraftView>,
    pub pending_uploads: usize,
    pub pending_deletions: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftOracle {
    pub live_draft_revs: BTreeMap<i64, u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DraftReply {
    pub created: Option<(i64, u64)>,
    pub updated: Option<(i64, u64)>,
    pub deleted_id: Option<i64>,
}

pub struct DraftSyncApp {
    rt: Runtime,
    _tmp: TempDir,
    store: Option<Store>,
    server: Option<MockImapServer>,
    engine: Option<SyncEngine>,
    now_ms: i64,
    rev: u64,
    bug: Option<String>,
}

impl DraftSyncApp {
    fn store(&self) -> &Store {
        self.store.as_ref().expect("store open")
    }

    fn server(&self) -> &MockImapServer {
        self.server.as_ref().expect("server running")
    }

    fn engine(&self) -> &SyncEngine {
        self.engine.as_ref().expect("engine running")
    }

    fn make_content(&self, rev: u64) -> DraftContent {
        DraftContent {
            account_id: ACCOUNT_ID.to_string(),
            from: Some(Address {
                name: Some("Me".to_string()),
                address: ACCOUNT_EMAIL.to_string(),
            }),
            to: "alice@example.com".to_string(),
            cc: String::new(),
            bcc: String::new(),
            subject: format!("Draft rev {rev}"),
            body: format!("MARKER_REV_{rev}"),
            in_reply_to: None,
            references: None,
            attachments: Vec::new(),
        }
    }

    fn snapshot(&self) -> Result<DraftSnapshot, String> {
        let summaries = self.store().list_drafts().map_err(|e| e.to_string())?;
        let mut local_drafts = Vec::with_capacity(summaries.len());
        for s in summaries {
            let id = s.id;
            let server_uid = self
                .store()
                .with_reader(move |conn| {
                    conn.query_row(
                        "SELECT server_uid FROM drafts WHERE id = ?1",
                        rusqlite::params![id],
                        |r| r.get::<_, Option<i64>>(0),
                    )
                })
                .map_err(|e| e.to_string())?
                .and_then(|u| u32::try_from(u).ok());
            local_drafts.push(LocalDraftView {
                id: s.id,
                subject: s.subject,
                server_uid,
            });
        }
        local_drafts.sort_by_key(|d| d.id);

        let pending_uploads = self
            .store()
            .drafts_to_sync(ACCOUNT_ID)
            .map_err(|e| e.to_string())?
            .len();
        let pending_deletions = self
            .store()
            .draft_deletions(ACCOUNT_ID)
            .map_err(|e| e.to_string())?
            .len();

        let server_msgs = self
            .rt
            .block_on(self.server().mailbox_messages("[Gmail]/Drafts"));
        let mut server_drafts = Vec::with_capacity(server_msgs.len());
        for m in server_msgs {
            let parsed = MessageParser::default().parse(&m.raw);
            let subject = parsed
                .as_ref()
                .and_then(|p| p.subject())
                .unwrap_or("")
                .to_string();
            let text = parsed
                .as_ref()
                .and_then(|p| p.body_text(0))
                .map(|c| c.into_owned())
                .unwrap_or_default();
            let marker = text
                .split_whitespace()
                .find(|w| w.starts_with("MARKER_REV_"))
                .unwrap_or("")
                .to_string();
            server_drafts.push(ServerDraftView {
                uid: m.uid,
                subject,
                body_marker: marker,
            });
        }
        server_drafts.sort_by_key(|d| d.uid);

        Ok(DraftSnapshot {
            local_drafts,
            server_drafts,
            pending_uploads,
            pending_deletions,
        })
    }

    fn apply_action(&mut self, action: DraftModelAction) -> Result<DraftReply, Failure> {
        let mut reply = DraftReply::default();
        match action {
            DraftModelAction::CreateDraft => {
                self.rev += 1;
                self.now_ms += 1_000;
                let rev = self.rev;
                let content = self.make_content(rev);
                let id = self
                    .store()
                    .save_draft(None, &content, self.now_ms)
                    .map_err(|e| Failure::assert("create-draft", e.to_string()))?;
                reply.created = Some((id, rev));
            }
            DraftModelAction::UpdateDraft { draft_id } => {
                self.rev += 1;
                self.now_ms += 1_000;
                let rev = self.rev;
                let content = self.make_content(rev);
                let id = self
                    .store()
                    .save_draft(Some(draft_id), &content, self.now_ms)
                    .map_err(|e| Failure::assert("update-draft", e.to_string()))?;
                reply.updated = Some((id, rev));
            }
            DraftModelAction::DeleteDraft { draft_id } => {
                let _ = self
                    .store()
                    .delete_draft(draft_id)
                    .map_err(|e| Failure::assert("delete-draft", e.to_string()))?;
                if self.bug.as_deref() == Some(BUG) {
                    // Planted bug: forgets to retain the server deletion entry, leaving an orphan on IMAP.
                    let _ = self.store().with_writer(|conn| {
                        conn.execute("DELETE FROM draft_deletions", [])?;
                        Ok(())
                    });
                }
                reply.deleted_id = Some(draft_id);
            }
            DraftModelAction::SyncDrafts => {
                self.rt
                    .block_on(self.engine().sync_drafts())
                    .map_err(|e| Failure::assert("sync-drafts", e.to_string()))?;
            }
            DraftModelAction::SyncOnce => {
                self.rt
                    .block_on(self.engine().sync_once())
                    .map_err(|e| Failure::assert("sync-once", e.to_string()))?;
            }
        }
        Ok(reply)
    }
}

pub struct DraftSyncHost;

impl Host for DraftSyncHost {
    type App = DraftSyncApp;
    type Action = DraftModelAction;
    type Reply = DraftReply;
    type Snap = DraftSnapshot;

    fn open(&self, ctx: &HostCtx) -> Result<DraftSyncApp, Failure> {
        let rt = Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| Failure::assert("tokio-rt", e.to_string()))?;
        let tmp = TempDir::new().map_err(|e| Failure::assert("tempdir", e.to_string()))?;
        let db_path = tmp.path().join("drafts-tear.sqlite");

        let (server, store, engine) = rt
            .block_on(async {
                let server = MockImapServer::start_gmail()
                    .await
                    .map_err(|e| e.to_string())?;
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

                let engine = SyncEngine::new(
                    SyncEngineConfig::new(ACCOUNT_ID, AccountKind::Gmail, ACCOUNT_EMAIL),
                    Box::new(ImapProvider::new(cfg)),
                    store.clone(),
                    SyncObserver::default(),
                );
                engine.start().await.map_err(|e| e.to_string())?;
                Ok::<_, String>((server, store, engine))
            })
            .map_err(|e| Failure::assert("open-drafts-app", e))?;

        Ok(DraftSyncApp {
            rt,
            _tmp: tmp,
            store: Some(store),
            server: Some(server),
            engine: Some(engine),
            now_ms: BASE_NOW_MS,
            rev: 0,
            bug: ctx.bug.clone(),
        })
    }

    fn act(
        &self,
        app: &mut DraftSyncApp,
        action: DraftModelAction,
        _ctx: &HostCtx,
    ) -> Result<DraftReply, Failure> {
        app.apply_action(action)
    }

    fn observe(&self, app: &DraftSyncApp, _ctx: &HostCtx) -> Option<DraftSnapshot> {
        app.snapshot().ok()
    }

    fn close(&self, mut app: DraftSyncApp, _ctx: &HostCtx) {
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

pub struct DraftSyncTest;

impl Test for DraftSyncTest {
    type State = DraftOracle;
    type Action = DraftModelAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "draft-sync".to_owned(),
            description: Some(
                "Local draft autosave, edits, deletions, and IMAP Drafts sync convergence"
                    .to_owned(),
            ),
            max_steps: Some(20),
            bug: Some(BUG.to_owned()),
            services: None,
            hosts: vec!["drafts".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("drafts", DraftSyncHost)
    }

    fn state(&self) -> DraftOracle {
        DraftOracle::default()
    }

    fn choices(&self, w: &World<'_, DraftOracle>) -> Vec<Choice<DraftModelAction>> {
        let app = w.app::<DraftSyncApp>("drafts");
        let drafts = app.store().list_drafts().unwrap_or_default();
        let mut out = vec![
            Choice::exact(DraftModelAction::SyncDrafts).weight(2),
            Choice::exact(DraftModelAction::SyncOnce),
        ];
        if drafts.len() < 3 {
            out.push(Choice::exact(DraftModelAction::CreateDraft).weight(2));
        }
        for d in drafts {
            out.push(Choice::exact(DraftModelAction::UpdateDraft {
                draft_id: d.id,
            }));
            out.push(Choice::exact(DraftModelAction::DeleteDraft {
                draft_id: d.id,
            }));
        }
        out
    }

    fn act(&self, w: &mut World<'_, DraftOracle>, action: DraftModelAction) -> Result<(), Failure> {
        w.send("drafts", action);
        Ok(())
    }

    fn reply(
        &self,
        w: &mut World<'_, DraftOracle>,
        _sent: &Sent,
        reply: Value,
    ) -> Result<(), Failure> {
        let rep: DraftReply = serde_json::from_value(reply)
            .map_err(|e| Failure::assert("decode-draft-reply", e.to_string()))?;
        if let Some((id, rev)) = rep.created {
            w.state.live_draft_revs.insert(id, rev);
        }
        if let Some((id, rev)) = rep.updated {
            w.state.live_draft_revs.insert(id, rev);
        }
        if let Some(id) = rep.deleted_id {
            w.state.live_draft_revs.remove(&id);
        }
        Ok(())
    }

    fn check(&self, w: &World<'_, DraftOracle>) -> Result<(), Failure> {
        let Some(snap_val) = w.snapshot("drafts") else {
            return Err(Failure::assert(
                "missing-snapshot",
                "missing drafts snapshot",
            ));
        };
        let snap: DraftSnapshot = serde_json::from_value(snap_val.clone())
            .map_err(|e| Failure::assert("decode-snapshot", e.to_string()))?;

        let local_ids: Vec<i64> = snap.local_drafts.iter().map(|d| d.id).collect();
        let oracle_ids: Vec<i64> = w.state.live_draft_revs.keys().copied().collect();
        expect_eq!("local-drafts-match-oracle", local_ids, oracle_ids);

        if snap.pending_uploads == 0 && snap.pending_deletions == 0 {
            expect_eq!(
                "server-draft-count-matches-local",
                snap.server_drafts.len(),
                snap.local_drafts.len()
            );

            for local in &snap.local_drafts {
                let Some(uid) = local.server_uid else {
                    return Err(Failure::assert(
                        "synced-draft-has-server-uid",
                        format!("draft {} has no server_uid after sync", local.id),
                    ));
                };
                let Some(srv) = snap.server_drafts.iter().find(|s| s.uid == uid) else {
                    return Err(Failure::assert(
                        "server-draft-uid-present",
                        format!("server UID {uid} for draft {} missing on IMAP", local.id),
                    ));
                };
                let rev = w.state.live_draft_revs[&local.id];
                expect_eq!(
                    "server-draft-matches-latest-rev",
                    srv.body_marker,
                    format!("MARKER_REV_{rev}")
                );
            }
        }

        Ok(())
    }
}
