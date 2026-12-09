use normie_core::domain::{
    AccountKind, Address, ChangeResult, FlagChange, LabelSet, Mailbox, MailboxRole, RemoteHeader,
    SNOOZED_LABEL, SyncState, ThreadAction,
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

fn folder_header(
    uid: u32,
    mailbox: &str,
    subject: &str,
    message_id: Option<&str>,
    in_reply_to: Option<&str>,
    references: Option<Vec<&str>>,
    date: i64,
) -> RemoteHeader {
    RemoteHeader {
        uid,
        remote_id: format!("{mailbox}:{uid}"),
        thread_id: None,
        message_id: message_id.map(str::to_string),
        in_reply_to: in_reply_to.map(str::to_string),
        references: references.map(|rs| rs.into_iter().map(str::to_string).collect()),
        subject: subject.to_string(),
        from: Some(Address {
            name: Some("Sender".to_string()),
            address: "sender@example.com".to_string(),
        }),
        to: vec![Address {
            name: None,
            address: "me@icloud.com".to_string(),
        }],
        date,
        flags: vec![],
        labels: vec![mailbox.to_string()],
        is_list: Some(false),
    }
}

#[test]
fn local_threading_merges_out_of_order_and_isolates_accounts() {
    let tmp = TempDb::new();
    let store = Store::open(&tmp.db).unwrap();

    let acct1 = "imap:one@icloud.com";
    let acct2 = "imap:two@icloud.com";
    store
        .upsert_account(acct1, AccountKind::Imap, "one@icloud.com")
        .unwrap();
    store
        .set_mailboxes(
            acct1,
            &[Mailbox {
                path: "INBOX".to_string(),
                role: Some(MailboxRole::Inbox),
            }],
        )
        .unwrap();
    store
        .upsert_account(acct2, AccountKind::Imap, "two@icloud.com")
        .unwrap();
    store
        .set_mailboxes(
            acct2,
            &[Mailbox {
                path: "INBOX".to_string(),
                role: Some(MailboxRole::Inbox),
            }],
        )
        .unwrap();

    // First sync on acct1: root A arrives, and C arrives (replying to B which hasn't arrived yet).
    let batch1 = ApplyChangesBatch {
        state: Some(SyncState {
            uid_validity: "200".to_string(),
            uid_next: 3,
            highest_modseq: Some("10".to_string()),
        }),
        reset: true,
        headers: vec![
            folder_header(1, "INBOX", "Plan", Some("a@example.com"), None, None, 1_000),
            folder_header(
                2,
                "INBOX",
                "Re: Re: Plan",
                Some("<c@example.com>"),
                Some("<b@example.com>"),
                None,
                3_000,
            ),
        ],
        flag_changes: vec![],
        vanished: vec![],
    };
    store.apply_changes(acct1, "INBOX", &batch1, 4_000).unwrap();
    assert_eq!(store.unified_inbox(20).unwrap().len(), 2);

    // Second sync on acct1: B arrives (referencing a@example.com without brackets) and bridges A + C.
    // Also D arrives in the same batch replying to C, testing same-batch merge + arrival tracking.
    let batch2 = ApplyChangesBatch {
        state: Some(SyncState {
            uid_validity: "200".to_string(),
            uid_next: 5,
            highest_modseq: Some("12".to_string()),
        }),
        reset: false,
        headers: vec![
            folder_header(
                4,
                "INBOX",
                "Re: Re: Re: Plan",
                Some("<d@example.com>"),
                Some("<c@example.com>"),
                None,
                10_000,
            ),
            folder_header(
                3,
                "INBOX",
                "Re: Plan",
                Some("<b@example.com>"),
                Some("<a@example.com>"),
                Some(vec!["<a@example.com>"]),
                2_000,
            ),
        ],
        flag_changes: vec![],
        vanished: vec![],
    };
    let res2 = store
        .apply_changes(acct1, "INBOX", &batch2, 11_000)
        .unwrap();
    assert!(res2.inbox_changed);

    // Second account receives a message referencing the exact same Message-ID <a@example.com>.
    let batch_acct2 = ApplyChangesBatch {
        state: Some(SyncState {
            uid_validity: "300".to_string(),
            uid_next: 2,
            highest_modseq: Some("1".to_string()),
        }),
        reset: true,
        headers: vec![folder_header(
            1,
            "INBOX",
            "Re: Plan",
            Some("<b@example.com>"),
            Some("<a@example.com>"),
            Some(vec!["<a@example.com>"]),
            5_000,
        )],
        flag_changes: vec![],
        vanished: vec![],
    };
    store
        .apply_changes(acct2, "INBOX", &batch_acct2, 6_000)
        .unwrap();

    let rows = store.unified_inbox(20).unwrap();
    assert_eq!(
        rows.len(),
        2,
        "expected 1 merged thread on acct1 + 1 isolated thread on acct2, got {rows:?}"
    );

    let row1 = rows.iter().find(|r| r.account_id == acct1).unwrap();
    assert_eq!(row1.count, 4);
    assert_eq!(row1.subject, "Plan");
    assert_eq!(res2.arrived_threads, vec![row1.key.clone()]);

    let row2 = rows.iter().find(|r| r.account_id == acct2).unwrap();
    assert_eq!(row2.count, 1);
    assert_eq!(row2.subject, "Re: Plan");
}

#[test]
fn folder_only_done_delete_and_single_label_plan_moves_and_preserve_pending_state() {
    let tmp = TempDb::new();
    let store = Store::open(&tmp.db).unwrap();
    let acct = "imap:me@icloud.com";
    store
        .upsert_account(acct, AccountKind::Imap, "me@icloud.com")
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
                    path: "Sent Messages".to_string(),
                    role: Some(MailboxRole::Sent),
                },
                Mailbox {
                    path: "Archive".to_string(),
                    role: Some(MailboxRole::Archive),
                },
                Mailbox {
                    path: "Deleted Messages".to_string(),
                    role: Some(MailboxRole::Trash),
                },
                Mailbox {
                    path: "Work".to_string(),
                    role: None,
                },
                Mailbox {
                    path: "Personal".to_string(),
                    role: None,
                },
                Mailbox {
                    path: SNOOZED_LABEL.to_string(),
                    role: None,
                },
            ],
        )
        .unwrap();

    assert_eq!(
        store.labels(acct).unwrap(),
        LabelSet {
            moves: true,
            names: vec!["Personal".to_string(), "Work".to_string()],
        }
    );

    // Deliver Trip (INBOX uid 1) + Re: Trip (Sent Messages uid 1) + Lunch (INBOX uid 2)
    store
        .apply_changes(
            acct,
            "INBOX",
            &ApplyChangesBatch {
                state: Some(SyncState {
                    uid_validity: "200".to_string(),
                    uid_next: 3,
                    highest_modseq: Some("10".to_string()),
                }),
                reset: true,
                headers: vec![
                    folder_header(1, "INBOX", "Trip", Some("<a@x>"), None, None, 1_000),
                    folder_header(2, "INBOX", "Lunch", Some("<c@x>"), None, None, 3_000),
                ],
                flag_changes: vec![],
                vanished: vec![],
            },
            4_000,
        )
        .unwrap();
    store
        .apply_changes(
            acct,
            "Sent Messages",
            &ApplyChangesBatch {
                state: Some(SyncState {
                    uid_validity: "201".to_string(),
                    uid_next: 2,
                    highest_modseq: Some("10".to_string()),
                }),
                reset: true,
                headers: vec![folder_header(
                    1,
                    "Sent Messages",
                    "Re: Trip",
                    Some("<b@x>"),
                    Some("<a@x>"),
                    Some(vec!["<a@x>"]),
                    2_000,
                )],
                flag_changes: vec![],
                vanished: vec![],
            },
            4_000,
        )
        .unwrap();

    let inbox = store.unified_inbox(20).unwrap();
    assert_eq!(inbox.len(), 2);
    let trip_row = inbox.iter().find(|r| r.subject == "Trip").unwrap().clone();
    let lunch_row = inbox.iter().find(|r| r.subject == "Lunch").unwrap().clone();
    assert!(trip_row.tags.labels.is_empty());

    // 1. Done moves only INBOX message to Archive; Sent stays untouched.
    let done_res = store
        .record_action(&trip_row.key, &ThreadAction::Done, 5_000, 0)
        .unwrap();
    assert!(done_res.inbox_changed);
    assert_eq!(done_res.changes.len(), 1);
    assert_eq!(done_res.changes[0].mailbox, "INBOX");
    assert_eq!(done_res.changes[0].uids, vec![1]);
    assert_eq!(done_res.changes[0].edit.move_to.as_deref(), Some("Archive"));
    assert_eq!(store.unified_inbox(20).unwrap().len(), 1);

    // Sync lands before replay: pending change overlay keeps Trip out of Inbox.
    store
        .apply_changes(
            acct,
            "INBOX",
            &ApplyChangesBatch {
                state: Some(SyncState {
                    uid_validity: "200".to_string(),
                    uid_next: 3,
                    highest_modseq: Some("11".to_string()),
                }),
                reset: false,
                headers: vec![folder_header(
                    1,
                    "INBOX",
                    "Trip",
                    Some("<a@x>"),
                    None,
                    None,
                    1_000,
                )],
                flag_changes: vec![],
                vanished: vec![],
            },
            5_500,
        )
        .unwrap();
    assert_eq!(store.unified_inbox(20).unwrap().len(), 1);

    // Replay completes with new UID 55 in Archive, then Undo brings Trip back to INBOX.
    store
        .change_applied(
            done_res.changes[0].id,
            Some(&ChangeResult {
                moved_uids: Some(vec![55]),
            }),
        )
        .unwrap();
    let undo_res = store.undo_changes(&[done_res.changes[0].id]).unwrap();
    assert!(undo_res.undone);
    assert!(undo_res.inbox_changed);
    assert_eq!(undo_res.accounts, vec![acct.to_string()]);
    assert_eq!(store.unified_inbox(20).unwrap().len(), 2);
    let undo_pending = store.pending_changes(acct, 6_000).unwrap();
    assert_eq!(undo_pending.len(), 1);
    assert_eq!(undo_pending[0].mailbox, "Archive");
    assert_eq!(undo_pending[0].uids, vec![55]);
    assert_eq!(undo_pending[0].edit.move_to.as_deref(), Some("INBOX"));
    store
        .change_applied(
            undo_pending[0].id,
            Some(&ChangeResult {
                moved_uids: Some(vec![7]),
            }),
        )
        .unwrap();

    // 2. Single-Label semantics: Work replaces Inbox, then Personal replaces Work.
    let work_res = store
        .record_action(
            &trip_row.key,
            &ThreadAction::Label {
                label: "Work".to_string(),
                on: true,
            },
            7_000,
            0,
        )
        .unwrap();
    assert_eq!(work_res.changes.len(), 1);
    assert_eq!(work_res.changes[0].mailbox, "INBOX");
    assert_eq!(work_res.changes[0].uids, vec![7]);
    assert_eq!(work_res.changes[0].edit.move_to.as_deref(), Some("Work"));
    assert_eq!(
        store
            .thread_row(acct, &trip_row.thread_key)
            .unwrap()
            .unwrap()
            .tags
            .labels,
        vec!["Work".to_string()]
    );
    store
        .change_applied(
            work_res.changes[0].id,
            Some(&ChangeResult {
                moved_uids: Some(vec![88]),
            }),
        )
        .unwrap();

    let personal_res = store
        .record_action(
            &trip_row.key,
            &ThreadAction::Label {
                label: "Personal".to_string(),
                on: true,
            },
            8_000,
            0,
        )
        .unwrap();
    assert_eq!(personal_res.changes.len(), 1);
    assert_eq!(personal_res.changes[0].mailbox, "Work");
    assert_eq!(personal_res.changes[0].uids, vec![88]);
    assert_eq!(
        personal_res.changes[0].edit.move_to.as_deref(),
        Some("Personal")
    );
    assert_eq!(
        store
            .thread_row(acct, &trip_row.thread_key)
            .unwrap()
            .unwrap()
            .tags
            .labels,
        vec!["Personal".to_string()]
    );

    // 3. Delete moves Lunch (INBOX) to Deleted Messages; Trip moves both Personal and Sent Messages.
    store
        .change_applied(
            personal_res.changes[0].id,
            Some(&ChangeResult {
                moved_uids: Some(vec![99]),
            }),
        )
        .unwrap();
    let del_trip = store
        .record_action(&trip_row.key, &ThreadAction::Delete, 9_000, 0)
        .unwrap();
    assert_eq!(del_trip.changes.len(), 2);
    assert!(
        del_trip
            .changes
            .iter()
            .all(|c| c.edit.move_to.as_deref() == Some("Deleted Messages"))
    );
    assert!(
        store
            .thread_row(acct, &trip_row.thread_key)
            .unwrap()
            .unwrap()
            .tags
            .labels
            .is_empty()
    );

    for c in &del_trip.changes {
        store
            .change_applied(
                c.id,
                Some(&ChangeResult {
                    moved_uids: Some(vec![100]),
                }),
            )
            .unwrap();
    }

    let del_lunch = store
        .record_action(&lunch_row.key, &ThreadAction::Delete, 9_000, 5_000)
        .unwrap();
    assert_eq!(del_lunch.changes.len(), 1);
    assert_eq!(store.next_send_at(acct).unwrap(), Some(14_000));
    assert!(
        store
            .pending_changes(acct, 10_000)
            .unwrap()
            .iter()
            .all(|c| c.id != del_lunch.changes[0].id)
    );
    assert!(
        store
            .pending_changes(acct, 14_000)
            .unwrap()
            .iter()
            .any(|c| c.id == del_lunch.changes[0].id)
    );
}
