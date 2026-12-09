use normie_core::domain::{
    AccountKind, Address, ChangeResult, FlagChange, LabelSet, Mailbox, MailboxRole, MessageEdit,
    PendingStatus, RemoteHeader, SyncState, ThreadAction, thread_row_key,
};
use normie_core::store::{ApplyChangesBatch, DELETE_HOLD_MS, MAX_REJECTIONS, Store};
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
            std::env::temp_dir().join(format!("normie-triage-test-{}-{id}", std::process::id()));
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

fn seed_gmail_store(store: &Store) -> (String, String, String) {
    let acct = "gmail:me@example.com".to_string();
    store
        .upsert_account(&acct, AccountKind::Gmail, "me@example.com")
        .unwrap();
    store
        .set_identities(&acct, &["me@example.com".to_string()])
        .unwrap();
    store
        .set_mailboxes(
            &acct,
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

    let batch = ApplyChangesBatch {
        state: Some(SyncState {
            uid_validity: "100".to_string(),
            uid_next: 4,
            highest_modseq: Some("10".to_string()),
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
                subject: "Thread One".to_string(),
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
                subject: "Thread Two".to_string(),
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
    store
        .apply_changes(&acct, "[Gmail]/All Mail", &batch, 1_700_000_003_000)
        .unwrap();

    let k1 = thread_row_key(&acct, "thr-1");
    let k2 = thread_row_key(&acct, "thr-2");
    (acct, k1, k2)
}

#[test]
fn optimistic_triage_actions_mutate_sqlite_queue_changes_and_persist_across_reopen() {
    let tmp = TempDb::new();
    let store = Store::open(&tmp.db).unwrap();
    let (acct, k1, k2) = seed_gmail_store(&store);
    let now = 1_700_000_010_000;

    // 1. Star Thread Two -> sets starred = true, queues +\\Flagged.
    let star_res = store
        .record_action(&k2, &ThreadAction::Star { on: true }, now, DELETE_HOLD_MS)
        .unwrap();
    assert_eq!(star_res.changes.len(), 1);
    assert_eq!(
        star_res.changes[0].edit,
        MessageEdit {
            add_flags: Some(vec!["\\Flagged".to_string()]),
            ..MessageEdit::default()
        }
    );
    let rows = store.unified_inbox(10).unwrap();
    let t2 = rows.iter().find(|r| r.key == k2).unwrap();
    assert!(t2.starred);

    // 2. Mark Thread One Read -> unread = false, queues +\\Seen.
    let read_res = store
        .record_action(&k1, &ThreadAction::Read { on: true }, now, DELETE_HOLD_MS)
        .unwrap();
    assert_eq!(read_res.changes.len(), 1);
    assert_eq!(
        read_res.changes[0].edit,
        MessageEdit {
            add_flags: Some(vec!["\\Seen".to_string()]),
            ..MessageEdit::default()
        }
    );
    let rows = store.unified_inbox(10).unwrap();
    let t1 = rows.iter().find(|r| r.key == k1).unwrap();
    assert!(!t1.unread);

    // 3. Mark Thread One Done -> removes from inbox, queues -\\Inbox.
    let done_res = store
        .record_action(&k1, &ThreadAction::Done, now, DELETE_HOLD_MS)
        .unwrap();
    assert!(done_res.inbox_changed);
    assert_eq!(done_res.changes.len(), 1);
    assert_eq!(
        done_res.changes[0].edit,
        MessageEdit {
            remove_labels: Some(vec!["\\Inbox".to_string()]),
            ..MessageEdit::default()
        }
    );
    assert!(!store.unified_inbox(10).unwrap().iter().any(|r| r.key == k1));

    // 4. Mute Thread Two -> removes from inbox and marks muted_threads.
    let mute_res = store
        .record_action(&k2, &ThreadAction::Mute { on: true }, now, DELETE_HOLD_MS)
        .unwrap();
    assert!(mute_res.inbox_changed);
    assert_eq!(mute_res.changes.len(), 1);
    assert!(store.is_thread_muted(&acct, "thr-2").unwrap());
    assert!(store.unified_inbox(10).unwrap().is_empty());

    assert_eq!(
        store.pending_status().unwrap(),
        PendingStatus {
            count: 4,
            waiting: 0
        }
    );

    // Reopen Store and verify mutations and pending_changes survived restart.
    drop(store);
    let reopened = Store::open(&tmp.db).unwrap();
    assert!(reopened.unified_inbox(10).unwrap().is_empty());
    assert!(reopened.is_thread_muted(&acct, "thr-2").unwrap());
    let pending = reopened.pending_changes(&acct, now).unwrap();
    assert_eq!(pending.len(), 4);
}

#[test]
fn delete_hold_window_undo_inflight_cancel_and_folder_moves_work_cleanly() {
    let tmp = TempDb::new();
    let store = Store::open(&tmp.db).unwrap();
    let now = 1_700_000_010_000;

    // Seed an iCloud folder-server account.
    let icloud = "imap:me@icloud.com";
    store
        .upsert_account(icloud, AccountKind::Imap, "me@icloud.com")
        .unwrap();
    store
        .set_identities(icloud, &["me@icloud.com".to_string()])
        .unwrap();
    store
        .set_mailboxes(
            icloud,
            &[
                Mailbox {
                    path: "INBOX".to_string(),
                    role: Some(MailboxRole::Inbox),
                },
                Mailbox {
                    path: "Archive".to_string(),
                    role: Some(MailboxRole::Archive),
                },
                Mailbox {
                    path: "Trash".to_string(),
                    role: Some(MailboxRole::Trash),
                },
            ],
        )
        .unwrap();
    store
        .apply_changes(
            icloud,
            "INBOX",
            &ApplyChangesBatch {
                state: Some(SyncState {
                    uid_validity: "200".to_string(),
                    uid_next: 2,
                    highest_modseq: Some("1".to_string()),
                }),
                reset: true,
                headers: vec![RemoteHeader {
                    uid: 10,
                    remote_id: "INBOX:10".to_string(),
                    thread_id: None,
                    message_id: Some("<ic-10@icloud.com>".to_string()),
                    in_reply_to: None,
                    references: None,
                    subject: "Folder Thread".to_string(),
                    from: Some(Address {
                        name: Some("Bob".to_string()),
                        address: "bob@example.com".to_string(),
                    }),
                    to: vec![Address {
                        name: None,
                        address: "me@icloud.com".to_string(),
                    }],
                    date: 1_700_000_005_000,
                    flags: vec![],
                    labels: vec!["INBOX".to_string()],
                    is_list: Some(false),
                }],
                ..ApplyChangesBatch::default()
            },
            now,
        )
        .unwrap();

    let rows = store.unified_inbox(10).unwrap();
    assert_eq!(rows.len(), 1);
    let key = rows[0].key.clone();

    // Delete is held for DELETE_HOLD_MS and blocks later changes on the same Thread.
    let del = store
        .record_action(&key, &ThreadAction::Delete, now, DELETE_HOLD_MS)
        .unwrap();
    assert_eq!(del.changes.len(), 1);
    assert_eq!(del.changes[0].edit.move_to.as_deref(), Some("Trash"));
    assert!(store.unified_inbox(10).unwrap().is_empty());

    let star_after_del = store
        .record_action(
            &key,
            &ThreadAction::Star { on: true },
            now + 100,
            DELETE_HOLD_MS,
        )
        .unwrap();
    assert_eq!(star_after_del.changes.len(), 1);

    // Before hold expires, neither Delete nor Star is released.
    assert!(
        store
            .pending_changes(icloud, now + 5_000)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        store.next_send_at(icloud).unwrap(),
        Some(now + DELETE_HOLD_MS)
    );

    // Undo star + delete while still pending: both cancelled locally and never reach server.
    let undo_star = store.undo_changes(&[star_after_del.changes[0].id]).unwrap();
    assert!(undo_star.undone);
    let undo_del = store.undo_changes(&[del.changes[0].id]).unwrap();
    assert!(undo_del.undone);
    assert!(undo_del.accounts.is_empty());
    assert_eq!(store.unified_inbox(10).unwrap().len(), 1);
    assert!(
        store
            .pending_changes(icloud, now + DELETE_HOLD_MS + 1)
            .unwrap()
            .is_empty()
    );

    // Mark Done -> moves to Archive. Replay applies it with new moved UID 77.
    let done = store
        .record_action(&key, &ThreadAction::Done, now + 1_000, DELETE_HOLD_MS)
        .unwrap();
    let done_id = done.changes[0].id;
    assert_eq!(done.changes[0].edit.move_to.as_deref(), Some("Archive"));
    assert!(store.unified_inbox(10).unwrap().is_empty());
    assert_eq!(
        store
            .change_applied(
                done_id,
                Some(&ChangeResult {
                    moved_uids: Some(vec![77]),
                }),
            )
            .unwrap(),
        None
    );

    // Undo after Done was already applied -> queues move from Archive UID 77 back to INBOX.
    let undo_done = store.undo_changes(&[done_id]).unwrap();
    assert!(undo_done.undone);
    assert_eq!(undo_done.accounts, vec![icloud.to_string()]);
    assert_eq!(store.unified_inbox(10).unwrap().len(), 1);
    let replay_undo = store.pending_changes(icloud, now + 2_000).unwrap();
    assert_eq!(replay_undo.len(), 1);
    assert_eq!(replay_undo[0].mailbox, "Archive");
    assert_eq!(replay_undo[0].uids, vec![77]);
    assert_eq!(replay_undo[0].edit.move_to.as_deref(), Some("INBOX"));
    store.change_applied(replay_undo[0].id, None).unwrap();

    // Cancel while in-flight: change_applied sees state='cancelled' and queues inverse immediately.
    let star = store
        .record_action(
            &key,
            &ThreadAction::Star { on: true },
            now + 3_000,
            DELETE_HOLD_MS,
        )
        .unwrap();
    let star_id = star.changes[0].id;
    let _in_flight = store.pending_changes(icloud, now + 3_000).unwrap();
    store.undo_changes(&[star_id]).unwrap();
    assert!(!store.unified_inbox(10).unwrap()[0].starred);
    let replay_again = store.change_applied(star_id, None).unwrap();
    assert_eq!(replay_again.as_deref(), Some(icloud));
    let inv = store.pending_changes(icloud, now + 3_000).unwrap();
    assert_eq!(inv.len(), 1);
    assert_eq!(
        inv[0].edit.remove_flags,
        Some(vec!["\\Flagged".to_string()])
    );
}

#[test]
fn transient_vs_permanent_failures_rollback_and_muted_arrivals_auto_done() {
    let tmp = TempDb::new();
    let store = Store::open(&tmp.db).unwrap();
    let (acct, k1, k2) = seed_gmail_store(&store);
    let now = 1_700_000_020_000;

    // Star k1, then fail transiently (rejected=false) -> attempts stays 0, waiting == 1.
    let star = store
        .record_action(&k1, &ThreadAction::Star { on: true }, now, DELETE_HOLD_MS)
        .unwrap();
    let id = star.changes[0].id;
    assert_eq!(store.change_failed(id, "network reset", false).unwrap(), 0);
    assert_eq!(
        store.pending_status().unwrap(),
        PendingStatus {
            count: 1,
            waiting: 1
        }
    );

    // While pending, server sync reports old unflagged state; apply_changes preserves pending Star!
    store
        .apply_changes(
            &acct,
            "[Gmail]/All Mail",
            &ApplyChangesBatch {
                state: Some(SyncState {
                    uid_validity: "100".to_string(),
                    uid_next: 4,
                    highest_modseq: Some("11".to_string()),
                }),
                flag_changes: vec![FlagChange {
                    uid: 1,
                    flags: vec![],
                    labels: Some(vec!["\\Inbox".to_string()]),
                }],
                ..ApplyChangesBatch::default()
            },
            now + 500,
        )
        .unwrap();
    let row_k1 = store.thread_row(&acct, "thr-1").unwrap().unwrap();
    assert!(row_k1.starred);

    // Permanent rejections accumulate until MAX_REJECTIONS, then rollback restores local state.
    for expected_attempt in 1..=MAX_REJECTIONS {
        let attempts = store.change_failed(id, "NO cannot set flag", true).unwrap();
        assert_eq!(attempts, expected_attempt);
    }
    let rb = store.rollback_change(id).unwrap().expect("rollback result");
    assert_eq!(rb.subject, "Thread One");
    assert!(!store.thread_row(&acct, "thr-1").unwrap().unwrap().starred);
    assert_eq!(
        store.pending_status().unwrap(),
        PendingStatus {
            count: 0,
            waiting: 0
        }
    );

    // Mute k2, then deliver a new message in thr-2 -> auto-marked Done and replay_needed=true.
    store
        .record_action(
            &k2,
            &ThreadAction::Mute { on: true },
            now + 1_000,
            DELETE_HOLD_MS,
        )
        .unwrap();
    let res = store
        .apply_changes(
            &acct,
            "[Gmail]/All Mail",
            &ApplyChangesBatch {
                state: Some(SyncState {
                    uid_validity: "100".to_string(),
                    uid_next: 5,
                    highest_modseq: Some("12".to_string()),
                }),
                headers: vec![RemoteHeader {
                    uid: 3,
                    remote_id: "gm-3".to_string(),
                    thread_id: Some("thr-2".to_string()),
                    message_id: Some("<3@example.com>".to_string()),
                    in_reply_to: Some("<2@example.com>".to_string()),
                    references: Some(vec!["<2@example.com>".to_string()]),
                    subject: "Re: Thread Two".to_string(),
                    from: Some(Address {
                        name: Some("Grace".to_string()),
                        address: "grace@example.com".to_string(),
                    }),
                    to: vec![Address {
                        name: None,
                        address: "me@example.com".to_string(),
                    }],
                    date: now + 2_000,
                    flags: vec![],
                    labels: vec!["\\Inbox".to_string()],
                    is_list: Some(false),
                }],
                ..ApplyChangesBatch::default()
            },
            now + 2_000,
        )
        .unwrap();
    assert!(res.replay_needed);
    assert!(res.arrived_threads.is_empty());
    assert!(!store.unified_inbox(10).unwrap().iter().any(|r| r.key == k2));
}

#[test]
fn labels_query_gmail_multi_label_folder_single_label_and_undo() {
    let tmp = TempDb::new();
    let store = Store::open(&tmp.db).unwrap();
    let (gmail_acct, k1, _) = seed_gmail_store(&store);
    let now = 1_700_000_030_000;

    // Seed existing labels on Gmail alongside system mailboxes.
    store
        .set_mailboxes(
            &gmail_acct,
            &[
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
                    path: "Snoozed".to_string(),
                    role: None,
                },
                Mailbox {
                    path: "Travel".to_string(),
                    role: None,
                },
                Mailbox {
                    path: "Receipts".to_string(),
                    role: None,
                },
            ],
        )
        .unwrap();

    assert_eq!(
        store.labels(&gmail_acct).unwrap(),
        LabelSet {
            moves: false,
            names: vec!["Receipts".to_string(), "Travel".to_string()],
        }
    );

    // Apply existing label "Receipts" and brand-new label "Urgent" on Gmail -> multi-label.
    let add_receipts = store
        .record_action(
            &k1,
            &ThreadAction::Label {
                label: "Receipts".to_string(),
                on: true,
            },
            now,
            DELETE_HOLD_MS,
        )
        .unwrap();
    assert_eq!(add_receipts.changes.len(), 1);
    assert_eq!(
        add_receipts.changes[0].edit.add_labels.as_deref(),
        Some(&["Receipts".to_string()][..])
    );

    let add_urgent = store
        .record_action(
            &k1,
            &ThreadAction::Label {
                label: "Urgent".to_string(),
                on: true,
            },
            now + 10,
            DELETE_HOLD_MS,
        )
        .unwrap();
    assert_eq!(add_urgent.changes.len(), 1);
    assert_eq!(
        store.labels(&gmail_acct).unwrap().names,
        vec![
            "Receipts".to_string(),
            "Travel".to_string(),
            "Urgent".to_string(),
        ]
    );
    let row = store.thread_row(&gmail_acct, "thr-1").unwrap().unwrap();
    assert_eq!(
        row.tags.labels,
        vec!["Receipts".to_string(), "Urgent".to_string()]
    );

    // Undo "Urgent" -> removes "Urgent" while keeping "Receipts".
    let undo_urgent = store.undo_changes(&[add_urgent.changes[0].id]).unwrap();
    assert!(undo_urgent.undone);
    let row_after_undo = store.thread_row(&gmail_acct, "thr-1").unwrap().unwrap();
    assert_eq!(row_after_undo.tags.labels, vec!["Receipts".to_string()]);

    // Seed a folder-only account (iCloud-shaped): single-label move semantics.
    let icloud = "imap:me@icloud.com";
    store
        .upsert_account(icloud, AccountKind::Imap, "me@icloud.com")
        .unwrap();
    store
        .set_identities(icloud, &["me@icloud.com".to_string()])
        .unwrap();
    store
        .set_mailboxes(
            icloud,
            &[
                Mailbox {
                    path: "INBOX".to_string(),
                    role: Some(MailboxRole::Inbox),
                },
                Mailbox {
                    path: "Archive".to_string(),
                    role: Some(MailboxRole::Archive),
                },
                Mailbox {
                    path: "Receipts".to_string(),
                    role: None,
                },
            ],
        )
        .unwrap();
    store
        .apply_changes(
            icloud,
            "INBOX",
            &ApplyChangesBatch {
                state: Some(SyncState {
                    uid_validity: "200".to_string(),
                    uid_next: 2,
                    highest_modseq: Some("1".to_string()),
                }),
                reset: true,
                headers: vec![RemoteHeader {
                    uid: 10,
                    remote_id: "INBOX:10".to_string(),
                    thread_id: None,
                    message_id: Some("<f-10@icloud.com>".to_string()),
                    in_reply_to: None,
                    references: None,
                    subject: "Folder Label".to_string(),
                    from: Some(Address {
                        name: None,
                        address: "bob@example.com".to_string(),
                    }),
                    to: vec![Address {
                        name: None,
                        address: "me@icloud.com".to_string(),
                    }],
                    date: now,
                    flags: vec![],
                    labels: vec!["INBOX".to_string()],
                    is_list: Some(false),
                }],
                ..ApplyChangesBatch::default()
            },
            now,
        )
        .unwrap();

    assert_eq!(
        store.labels(icloud).unwrap(),
        LabelSet {
            moves: true,
            names: vec!["Receipts".to_string()],
        }
    );
    let icloud_row = store
        .unified_inbox(10)
        .unwrap()
        .into_iter()
        .find(|r| r.account_id == icloud)
        .unwrap();
    let icloud_key = icloud_row.key.clone();
    let icloud_thr = icloud_row.thread_key.clone();
    assert!(icloud_row.tags.labels.is_empty());

    // Apply "Receipts" -> moves out of INBOX and sets single folder Label ["Receipts"].
    let move_receipts = store
        .record_action(
            &icloud_key,
            &ThreadAction::Label {
                label: "Receipts".to_string(),
                on: true,
            },
            now + 20,
            DELETE_HOLD_MS,
        )
        .unwrap();
    assert_eq!(
        move_receipts.changes[0].edit.move_to.as_deref(),
        Some("Receipts")
    );
    assert!(
        !store
            .unified_inbox(10)
            .unwrap()
            .iter()
            .any(|r| r.key == icloud_key)
    );
    let moved_row = store.thread_row(icloud, &icloud_thr).unwrap().unwrap();
    assert_eq!(moved_row.tags.labels, vec!["Receipts".to_string()]);

    // Mark applied with moved_uids=[55], then apply new label "Travel" -> moves from "Receipts" UID 55 to "Travel" and replaces label!
    store
        .change_applied(
            move_receipts.changes[0].id,
            Some(&ChangeResult {
                moved_uids: Some(vec![55]),
            }),
        )
        .unwrap();
    let move_travel = store
        .record_action(
            &icloud_key,
            &ThreadAction::Label {
                label: "Travel".to_string(),
                on: true,
            },
            now + 30,
            DELETE_HOLD_MS,
        )
        .unwrap();
    assert_eq!(move_travel.changes[0].mailbox, "Receipts");
    assert_eq!(move_travel.changes[0].uids, vec![55]);
    assert_eq!(
        move_travel.changes[0].edit.move_to.as_deref(),
        Some("Travel")
    );
    let travel_row = store.thread_row(icloud, &icloud_thr).unwrap().unwrap();
    assert_eq!(travel_row.tags.labels, vec!["Travel".to_string()]);
    assert!(
        store
            .labels(icloud)
            .unwrap()
            .names
            .contains(&"Travel".to_string())
    );

    // Undo "Travel" -> restores prior folder label "Receipts", then undo "Receipts" -> restores to INBOX with no labels.
    store.undo_changes(&[move_travel.changes[0].id]).unwrap();
    let back_to_receipts = store.thread_row(icloud, &icloud_thr).unwrap().unwrap();
    assert_eq!(back_to_receipts.tags.labels, vec!["Receipts".to_string()]);

    store.undo_changes(&[move_receipts.changes[0].id]).unwrap();
    let back_to_inbox = store.thread_row(icloud, &icloud_thr).unwrap().unwrap();
    assert!(back_to_inbox.tags.labels.is_empty());
    assert!(
        store
            .unified_inbox(10)
            .unwrap()
            .iter()
            .any(|r| r.key == icloud_key)
    );
}
