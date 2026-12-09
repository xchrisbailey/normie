use mail_parser::MessageParser;
use normie_core::domain::{AccountKind, Address, DraftContent};
use normie_core::store::Store;
use normie_sync::imap_provider::{
    ImapAuth, ImapConfig, ImapProvider, ImapSecurity, StaticTokenProvider,
};
use normie_sync::mock_imap::MockImapServer;
use normie_sync::sync_engine::{SyncEngine, SyncEngineConfig, SyncObserver};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

static SEQ: AtomicUsize = AtomicUsize::new(1);

struct TempDb {
    dir: PathBuf,
    db: PathBuf,
}

impl TempDb {
    fn new() -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("normie-sync-drafts-{}-{id}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("normie.sqlite");
        Self { dir, db }
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[tokio::test]
async fn gmail_draft_sync_appends_updates_with_appenduid_and_expunges_on_discard() {
    let server = MockImapServer::start_gmail().await.unwrap();
    let tmp = TempDb::new();
    let store = Store::open(&tmp.db).unwrap();
    let acct_id = "gmail:me@gmail.com";

    let cfg = ImapConfig {
        host: "127.0.0.1".to_string(),
        port: server.port(),
        security: ImapSecurity::Plaintext,
        user: "me@gmail.com".to_string(),
        auth: ImapAuth::XOAuth2(Arc::new(StaticTokenProvider("tok".to_string()))),
        saves_sent: true,
        tls_config: None,
        idle_timeout: Duration::from_secs(60),
    };

    let engine = SyncEngine::new(
        SyncEngineConfig::new(acct_id, AccountKind::Gmail, "me@gmail.com"),
        Box::new(ImapProvider::new(cfg)),
        store.clone(),
        SyncObserver::default(),
    );
    engine.start().await.unwrap();

    // Save initial draft even before To is populated
    let mut content = DraftContent {
        account_id: acct_id.to_string(),
        from: Some(Address {
            name: Some("Me".to_string()),
            address: "me@gmail.com".to_string(),
        }),
        to: String::new(),
        cc: String::new(),
        bcc: String::new(),
        subject: "Draft v1".to_string(),
        body: "First paragraph".to_string(),
        in_reply_to: None,
        references: None,
        attachments: Vec::new(),
    };
    let draft_id = store.save_draft(None, &content, 1_000).unwrap();

    let out1 = engine.sync_drafts().await.unwrap();
    assert_eq!(out1.uploaded, 1);
    assert_eq!(out1.deleted, 0);
    assert!(store.drafts_to_sync(acct_id).unwrap().is_empty());

    let uids1 = server.mailbox_uids("[Gmail]/Drafts").await;
    assert_eq!(uids1.len(), 1);
    let uid1 = uids1[0];
    let msg1 = server
        .message_snapshot("[Gmail]/Drafts", uid1)
        .await
        .unwrap();
    assert!(msg1.flags.iter().any(|f| f == "\\Draft"));
    assert!(msg1.flags.iter().any(|f| f == "\\Seen"));
    let parsed = MessageParser::default().parse(&msg1.raw).unwrap();
    assert_eq!(parsed.subject(), Some("Draft v1"));

    // Edit draft -> sync_drafts appends new copy and expunges uid1
    content.to = "alice@example.com".to_string();
    content.subject = "Draft v2".to_string();
    content.body = "Updated paragraph".to_string();
    store.save_draft(Some(draft_id), &content, 2_000).unwrap();

    let out2 = engine.sync_drafts().await.unwrap();
    assert_eq!(out2.uploaded, 1);
    assert_eq!(out2.deleted, 1);
    assert!(store.draft_deletions(acct_id).unwrap().is_empty());

    let uids2 = server.mailbox_uids("[Gmail]/Drafts").await;
    assert_eq!(uids2.len(), 1);
    let uid2 = uids2[0];
    assert_ne!(uid2, uid1);
    let msg2 = server
        .message_snapshot("[Gmail]/Drafts", uid2)
        .await
        .unwrap();
    let parsed = MessageParser::default().parse(&msg2.raw).unwrap();
    assert_eq!(parsed.subject(), Some("Draft v2"));

    // Discard/delete draft -> sync_drafts expunges uid2 from [Gmail]/Drafts
    let acct_to_tidy = store.delete_draft(draft_id).unwrap();
    assert_eq!(acct_to_tidy.as_deref(), Some(acct_id));

    let out3 = engine.sync_drafts().await.unwrap();
    assert_eq!(out3.uploaded, 0);
    assert_eq!(out3.deleted, 1);
    assert!(store.draft_deletions(acct_id).unwrap().is_empty());
    let uids3 = server.mailbox_uids("[Gmail]/Drafts").await;
    assert!(
        uids3.is_empty(),
        "discarded draft must be expunged from server Drafts, got {uids3:?}"
    );

    store.close().unwrap();
}

#[tokio::test]
async fn spawn_live_debounces_trigger_drafts_on_icloud_drafts_mailbox() {
    let server = MockImapServer::start_icloud().await.unwrap();
    let tmp = TempDb::new();
    let store = Store::open(&tmp.db).unwrap();
    let acct_id = "imap:me@icloud.com";

    let cfg = ImapConfig {
        host: "127.0.0.1".to_string(),
        port: server.port(),
        security: ImapSecurity::Plaintext,
        user: "me@icloud.com".to_string(),
        auth: ImapAuth::Password("pw".to_string()),
        saves_sent: false,
        tls_config: None,
        idle_timeout: Duration::from_secs(60),
    };

    let mut eng_cfg = SyncEngineConfig::new(acct_id, AccountKind::Imap, "me@icloud.com");
    eng_cfg.draft_debounce = Duration::from_millis(60);

    let engine = Arc::new(SyncEngine::new(
        eng_cfg,
        Box::new(ImapProvider::new(cfg)),
        store.clone(),
        SyncObserver::default(),
    ));
    let handle = engine.spawn_live();

    let draft_id = store
        .save_draft(
            None,
            &DraftContent {
                account_id: acct_id.to_string(),
                from: None,
                to: "bob@example.com".to_string(),
                cc: String::new(),
                bcc: String::new(),
                subject: "Live debounce".to_string(),
                body: "First".to_string(),
                in_reply_to: None,
                references: None,
                attachments: Vec::new(),
            },
            1_000,
        )
        .unwrap();
    handle.trigger_drafts();

    // Update quickly before debounce fires -> only one upload should occur
    tokio::time::sleep(Duration::from_millis(20)).await;
    store
        .save_draft(
            Some(draft_id),
            &DraftContent {
                account_id: acct_id.to_string(),
                from: None,
                to: "bob@example.com".to_string(),
                cc: String::new(),
                bcc: String::new(),
                subject: "Live debounce final".to_string(),
                body: "Final".to_string(),
                in_reply_to: None,
                references: None,
                attachments: Vec::new(),
            },
            1_020,
        )
        .unwrap();
    handle.trigger_drafts();

    // Poll until server Drafts receives the synced draft
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let uids = server.mailbox_uids("Drafts").await;
        if let Some(&uid) = uids.first() {
            let msg = server.message_snapshot("Drafts", uid).await.unwrap();
            let parsed = MessageParser::default().parse(&msg.raw).unwrap();
            assert_eq!(parsed.subject(), Some("Live debounce final"));
            assert_eq!(uids.len(), 1);
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for debounced draft sync"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    handle.stop().await;
    store.close().unwrap();
}
