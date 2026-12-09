use normie_core::domain::{
    AccountKind, Address, FlagChange, Mailbox, MailboxRole, RemoteHeader, SyncState,
};
use normie_core::store::{ApplyChangesBatch, BodyInput, Store};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static SEQ: AtomicUsize = AtomicUsize::new(1);

struct TempDb {
    dir: PathBuf,
    db: PathBuf,
}

impl TempDb {
    fn new() -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("normie-store-sync-{}-{id}", std::process::id()));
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

#[test]
fn apply_changes_put_bodies_flags_and_vanished_update_unified_inbox() {
    let tmp = TempDb::new();
    let store = Store::open(&tmp.db).unwrap();
    let acct = "gmail:me@example.com";
    store
        .upsert_account(acct, AccountKind::Gmail, "me@example.com")
        .unwrap();
    store
        .set_identities(acct, &["me@example.com".to_string()])
        .unwrap();
    store
        .set_mailboxes(
            acct,
            &[
                Mailbox {
                    path: "INBOX".to_string(),
                    role: Some(MailboxRole::Inbox),
                },
                Mailbox {
                    path: "[Gmail]/All Mail".to_string(),
                    role: Some(MailboxRole::All),
                },
            ],
        )
        .unwrap();

    assert!(
        store
            .mailbox_state(acct, "[Gmail]/All Mail")
            .unwrap()
            .is_none()
    );

    let batch = ApplyChangesBatch {
        state: Some(SyncState {
            uid_validity: "100".to_string(),
            uid_next: 3,
            highest_modseq: Some("50".to_string()),
        }),
        reset: true,
        headers: vec![
            RemoteHeader {
                uid: 1,
                remote_id: "gm-1".to_string(),
                thread_id: Some("thr-1".to_string()),
                message_id: Some("<1@example.com>".to_string()),
                in_reply_to: None,
                references: None,
                subject: "First subject".to_string(),
                from: Some(Address {
                    name: Some("Ada".to_string()),
                    address: "ada@example.com".to_string(),
                }),
                to: vec![Address {
                    name: None,
                    address: "me@example.com".to_string(),
                }],
                date: 1_700_000_001_000,
                flags: vec![],
                labels: vec!["\\Inbox".to_string()],
                is_list: Some(false),
            },
            RemoteHeader {
                uid: 2,
                remote_id: "gm-2".to_string(),
                thread_id: Some("thr-2".to_string()),
                message_id: Some("<2@example.com>".to_string()),
                in_reply_to: None,
                references: None,
                subject: "Second subject".to_string(),
                from: Some(Address {
                    name: Some("Grace".to_string()),
                    address: "grace@example.com".to_string(),
                }),
                to: vec![Address {
                    name: None,
                    address: "me@example.com".to_string(),
                }],
                date: 1_700_000_002_000,
                flags: vec!["\\Seen".to_string()],
                labels: vec!["\\Inbox".to_string()],
                is_list: Some(false),
            },
        ],
        flag_changes: vec![],
        vanished: vec![],
    };

    let res = store
        .apply_changes(acct, "[Gmail]/All Mail", &batch, 1_700_000_003_000)
        .unwrap();
    assert!(res.inbox_changed);

    let state = store
        .mailbox_state(acct, "[Gmail]/All Mail")
        .unwrap()
        .unwrap();
    assert_eq!(state.uid_validity, "100");
    assert_eq!(state.uid_next, 3);
    assert_eq!(state.highest_modseq.as_deref(), Some("50"));

    assert_eq!(
        store.known_uids(acct, "[Gmail]/All Mail", 0).unwrap(),
        vec![1, 2]
    );
    assert_eq!(
        store
            .uids_needing_bodies(acct, "[Gmail]/All Mail", 0, 10)
            .unwrap(),
        vec![2, 1]
    );

    store
        .put_bodies(
            acct,
            "[Gmail]/All Mail",
            &[BodyInput {
                uid: 1,
                raw: b"raw-1".to_vec(),
                text: "Hello Ada body".to_string(),
            }],
        )
        .unwrap();
    assert_eq!(
        store
            .uids_needing_bodies(acct, "[Gmail]/All Mail", 0, 10)
            .unwrap(),
        vec![2]
    );

    let rows = store.unified_inbox(10).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].subject, "Second subject");
    assert!(!rows[0].unread);
    assert_eq!(rows[1].subject, "First subject");
    assert!(rows[1].unread);
    assert_eq!(rows[1].snippet, "Hello Ada body");

    // Incremental CONDSTORE flag change + UID deletion
    let delta = ApplyChangesBatch {
        state: Some(SyncState {
            uid_validity: "100".to_string(),
            uid_next: 3,
            highest_modseq: Some("55".to_string()),
        }),
        reset: false,
        headers: vec![],
        flag_changes: vec![FlagChange {
            uid: 1,
            flags: vec!["\\Seen".to_string(), "\\Flagged".to_string()],
            labels: Some(vec!["\\Inbox".to_string()]),
        }],
        vanished: vec![2],
    };
    store
        .apply_changes(acct, "[Gmail]/All Mail", &delta, 1_700_000_004_000)
        .unwrap();

    let rows_after = store.unified_inbox(10).unwrap();
    assert_eq!(rows_after.len(), 1);
    assert_eq!(rows_after[0].thread_key, "thr-1");
    assert!(!rows_after[0].unread);
    assert!(rows_after[0].starred);
}
