use normie_core::domain::{
    AccountKind, Address, Mailbox, MailboxRole, OutgoingMessage, RemoteHeader, SyncState,
    ThreadAction, thread_row_key,
};
use normie_core::store::{
    ApplyChangesBatch, DELETE_HOLD_MS, FiredReminder, ScheduledAlertKind, Store,
};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static SEQ: AtomicUsize = AtomicUsize::new(1);

struct TempDb {
    dir: PathBuf,
    db: PathBuf,
}

impl TempDb {
    fn new(name: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "normie-sched-store-{name}-{}-{id}",
            std::process::id()
        ));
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

fn seed_gmail_thread(store: &Store, base_ms: i64) -> (String, String) {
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
    store
        .apply_changes(
            &acct,
            "[Gmail]/All Mail",
            &ApplyChangesBatch {
                state: Some(SyncState {
                    uid_validity: "100".to_string(),
                    uid_next: 3,
                    highest_modseq: Some("2".to_string()),
                }),
                reset: true,
                headers: vec![
                    RemoteHeader {
                        uid: 1,
                        remote_id: "gm-1".to_string(),
                        thread_id: Some("thr-old".to_string()),
                        message_id: Some("<old@example.com>".to_string()),
                        in_reply_to: None,
                        references: None,
                        subject: "Old Thread".to_string(),
                        from: Some(Address {
                            name: Some("Ada".to_string()),
                            address: "ada@example.com".to_string(),
                        }),
                        to: vec![Address {
                            name: None,
                            address: "me@example.com".to_string(),
                        }],
                        date: base_ms - 10_000,
                        flags: vec![],
                        labels: vec!["\\Inbox".to_string()],
                        is_list: Some(false),
                    },
                    RemoteHeader {
                        uid: 2,
                        remote_id: "gm-2".to_string(),
                        thread_id: Some("thr-newer".to_string()),
                        message_id: Some("<newer@example.com>".to_string()),
                        in_reply_to: None,
                        references: None,
                        subject: "Newer Thread".to_string(),
                        from: Some(Address {
                            name: Some("Grace".to_string()),
                            address: "grace@example.com".to_string(),
                        }),
                        to: vec![Address {
                            name: None,
                            address: "me@example.com".to_string(),
                        }],
                        date: base_ms,
                        flags: vec![],
                        labels: vec!["\\Inbox".to_string()],
                        is_list: Some(false),
                    },
                ],
                ..ApplyChangesBatch::default()
            },
            base_ms,
        )
        .unwrap();
    (acct.clone(), thread_row_key(&acct, "thr-old"))
}

#[test]
fn snooze_wakes_to_top_of_inbox_and_undo_drops_snooze() {
    let tmp = TempDb::new("snooze");
    let store = Store::open(&tmp.db).unwrap();
    let base_ms = 1_700_000_000_000;
    let (acct, old_key) = seed_gmail_thread(&store, base_ms);
    let wake_at = base_ms + 60_000;

    // Snooze the older thread
    let snooze = store
        .record_action(
            &old_key,
            &ThreadAction::Snooze { until: wake_at },
            base_ms + 1_000,
            DELETE_HOLD_MS,
        )
        .unwrap();
    assert_eq!(snooze.changes.len(), 1);
    assert_eq!(store.next_snooze_wake_at().unwrap(), Some(wake_at));
    assert!(store.due_snoozes(wake_at - 1).unwrap().is_empty());

    // Undo drops snooze row and restores thread to inbox
    let change_ids: Vec<i64> = snooze.changes.iter().map(|c| c.id).collect();
    let undo = store.undo_changes(&change_ids).unwrap();
    assert!(undo.undone);
    assert_eq!(store.next_snooze_wake_at().unwrap(), None);
    let inbox_after_undo = store.unified_inbox(10).unwrap();
    let restored = inbox_after_undo.iter().find(|r| r.key == old_key).unwrap();
    assert_eq!(restored.tags.snoozed_until, None);

    // Re-snooze and let it apply on server, then wake via wake_snooze
    let snooze2 = store
        .record_action(
            &old_key,
            &ThreadAction::Snooze { until: wake_at },
            base_ms + 2_000,
            DELETE_HOLD_MS,
        )
        .unwrap();
    store.change_applied(snooze2.changes[0].id, None).unwrap();

    let due = store.due_snoozes(wake_at).unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].account_id, acct);
    assert_eq!(due[0].thread_key, "thr-old");

    let replay_accts = store
        .wake_snooze(&acct, "thr-old", wake_at)
        .unwrap()
        .expect("snooze should wake");
    assert_eq!(replay_accts, vec![acct.clone()]);
    assert_eq!(store.next_snooze_wake_at().unwrap(), None);

    // Woken thread is now at the top of the Unified Inbox (above thr-newer)
    let rows = store.unified_inbox(10).unwrap();
    assert_eq!(rows[0].key, old_key);
    assert_eq!(rows[0].date, wake_at);
    assert_eq!(rows[0].tags.snoozed_until, None);
    // And inverse server replay (+\\Inbox, -Snoozed) was queued
    let pending = store.pending_changes(&acct, wake_at).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(
        pending[0].edit.add_labels.as_deref(),
        Some(&["\\Inbox".to_string()][..])
    );
    assert_eq!(
        pending[0].edit.remove_labels.as_deref(),
        Some(&["Snoozed".to_string()][..])
    );
}

#[test]
fn reminder_resurfaces_unanswered_thread_and_auto_cancels_on_inbound_reply() {
    let tmp = TempDb::new("reminder");
    let store = Store::open(&tmp.db).unwrap();
    let base_ms = 1_700_000_000_000;
    let (acct, _) = seed_gmail_thread(&store, base_ms);

    let msg_id = "<sent-rem@example.com>";
    let due_at = base_ms + 120_000;
    let out = OutgoingMessage {
        account_id: acct.clone(),
        from: Address {
            name: Some("Me".to_string()),
            address: "me@example.com".to_string(),
        },
        to: vec![Address {
            name: Some("Ada".to_string()),
            address: "ada@example.com".to_string(),
        }],
        cc: Vec::new(),
        bcc: Vec::new(),
        subject: "Follow up".to_string(),
        body: "Ping".to_string(),
        in_reply_to: None,
        references: None,
        attachments: Vec::new(),
        remind_at: Some(due_at),
    };

    let outbox_id = store
        .enqueue_outbox(&out, msg_id, base_ms + 5_000, base_ms)
        .unwrap();
    assert_eq!(store.next_reminder_due_at().unwrap(), Some(due_at));

    // Cancelling outbox item also deletes its reminder
    let cancelled = store.cancel_outbox_item(outbox_id).unwrap().unwrap();
    assert_eq!(cancelled.remind_at, Some(due_at));
    assert_eq!(store.next_reminder_due_at().unwrap(), None);

    // Re-enqueue and mark sent
    let outbox_id2 = store
        .enqueue_outbox(&out, msg_id, base_ms + 5_000, base_ms)
        .unwrap();
    store.mark_outbox_sent(outbox_id2).unwrap();
    assert_eq!(store.next_reminder_due_at().unwrap(), Some(due_at));

    // If sent message hasn't synced yet when due, fire_reminders defers by 10 minutes
    let fired_early = store.fire_reminders(due_at).unwrap();
    assert!(fired_early.is_empty());
    assert_eq!(
        store.next_reminder_due_at().unwrap(),
        Some(due_at + 10 * 60_000)
    );

    // Sync the sent message into Sent (not in Inbox)
    store
        .apply_changes(
            &acct,
            "[Gmail]/All Mail",
            &ApplyChangesBatch {
                state: Some(SyncState {
                    uid_validity: "100".to_string(),
                    uid_next: 4,
                    highest_modseq: Some("3".to_string()),
                }),
                reset: false,
                headers: vec![RemoteHeader {
                    uid: 3,
                    remote_id: "gm-3".to_string(),
                    thread_id: Some("thr-sent".to_string()),
                    message_id: Some(msg_id.to_string()),
                    in_reply_to: None,
                    references: None,
                    subject: "Follow up".to_string(),
                    from: Some(Address {
                        name: Some("Me".to_string()),
                        address: "me@example.com".to_string(),
                    }),
                    to: vec![Address {
                        name: Some("Ada".to_string()),
                        address: "ada@example.com".to_string(),
                    }],
                    date: base_ms + 6_000,
                    flags: vec!["\\Seen".to_string()],
                    labels: vec!["\\Sent".to_string()],
                    is_list: Some(false),
                }],
                ..ApplyChangesBatch::default()
            },
            base_ms + 7_000,
        )
        .unwrap();

    // Now fire at the deferred due time -> resurfaces at top of Unified Inbox with tags.reminder = true
    let fire_at = due_at + 10 * 60_000;
    let fired = store.fire_reminders(fire_at).unwrap();
    assert_eq!(
        fired,
        vec![FiredReminder {
            account_id: acct.clone(),
            thread_key: "thr-sent".to_string(),
        }]
    );
    assert_eq!(store.next_reminder_due_at().unwrap(), None);

    let rows = store.unified_inbox(10).unwrap();
    assert_eq!(rows[0].thread_key, "thr-sent");
    assert!(rows[0].tags.reminder);
    assert_eq!(rows[0].date, fire_at);

    // Second reminder: an inbound reply arrives BEFORE due_at -> auto-cancels reminder!
    let msg_id2 = "<sent-rem2@example.com>";
    let due_at2 = fire_at + 120_000;
    store.add_reminder(&acct, msg_id2, due_at2).unwrap();
    store
        .apply_changes(
            &acct,
            "[Gmail]/All Mail",
            &ApplyChangesBatch {
                state: Some(SyncState {
                    uid_validity: "100".to_string(),
                    uid_next: 5,
                    highest_modseq: Some("4".to_string()),
                }),
                reset: false,
                headers: vec![RemoteHeader {
                    uid: 4,
                    remote_id: "gm-4".to_string(),
                    thread_id: Some("thr-replied".to_string()),
                    message_id: Some(msg_id2.to_string()),
                    in_reply_to: None,
                    references: None,
                    subject: "Waiting for reply".to_string(),
                    from: Some(Address {
                        name: Some("Me".to_string()),
                        address: "me@example.com".to_string(),
                    }),
                    to: vec![Address {
                        name: Some("Ada".to_string()),
                        address: "ada@example.com".to_string(),
                    }],
                    date: fire_at + 1_000,
                    flags: vec!["\\Seen".to_string()],
                    labels: vec!["\\Sent".to_string()],
                    is_list: Some(false),
                }],
                ..ApplyChangesBatch::default()
            },
            fire_at + 2_000,
        )
        .unwrap();
    assert_eq!(store.next_reminder_due_at().unwrap(), Some(due_at2));

    // Inbound reply arrives before due_at2
    store
        .apply_changes(
            &acct,
            "[Gmail]/All Mail",
            &ApplyChangesBatch {
                state: Some(SyncState {
                    uid_validity: "100".to_string(),
                    uid_next: 6,
                    highest_modseq: Some("5".to_string()),
                }),
                reset: false,
                headers: vec![RemoteHeader {
                    uid: 5,
                    remote_id: "gm-5".to_string(),
                    thread_id: Some("thr-replied".to_string()),
                    message_id: Some("<reply-from-ada@example.com>".to_string()),
                    in_reply_to: Some(msg_id2.to_string()),
                    references: None,
                    subject: "Re: Waiting for reply".to_string(),
                    from: Some(Address {
                        name: Some("Ada".to_string()),
                        address: "ada@example.com".to_string(),
                    }),
                    to: vec![Address {
                        name: None,
                        address: "me@example.com".to_string(),
                    }],
                    date: fire_at + 5_000,
                    flags: vec![],
                    labels: vec!["\\Inbox".to_string()],
                    is_list: Some(false),
                }],
                ..ApplyChangesBatch::default()
            },
            fire_at + 6_000,
        )
        .unwrap();

    // Reminder was cancelled automatically when the inbound reply arrived!
    assert_eq!(store.next_reminder_due_at().unwrap(), None);
    assert!(store.fire_reminders(due_at2 + 1_000).unwrap().is_empty());
}

#[test]
fn sent_thread_reminder_lookup_upsert_and_fire_returns_to_inbox() {
    let tmp = TempDb::new("sent_thread_rem");
    let store = Store::open(&tmp.db).unwrap();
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
    let base_ms = 1_700_000_000_000i64;

    // Seed: (1) an inbound-only thread (not sent by me), (2) a sent thread waiting for reply,
    // (3) a sent thread that already received an external reply.
    store
        .apply_changes(
            &acct,
            "[Gmail]/All Mail",
            &ApplyChangesBatch {
                state: Some(SyncState {
                    uid_validity: "100".to_string(),
                    uid_next: 10,
                    highest_modseq: Some("10".to_string()),
                }),
                reset: false,
                headers: vec![
                    RemoteHeader {
                        uid: 1,
                        remote_id: "gm-1".to_string(),
                        thread_id: Some("thr-inbound".to_string()),
                        message_id: Some("<in-1@example.com>".to_string()),
                        in_reply_to: None,
                        references: None,
                        subject: "Inbound".to_string(),
                        from: Some(Address {
                            name: Some("Ada".to_string()),
                            address: "ada@example.com".to_string(),
                        }),
                        to: vec![Address {
                            name: None,
                            address: "me@example.com".to_string(),
                        }],
                        date: base_ms + 1_000,
                        flags: vec![],
                        labels: vec!["\\Inbox".to_string()],
                        is_list: Some(false),
                    },
                    RemoteHeader {
                        uid: 2,
                        remote_id: "gm-2".to_string(),
                        thread_id: Some("thr-sent-waiting".to_string()),
                        message_id: Some("<sent-wait@example.com>".to_string()),
                        in_reply_to: None,
                        references: None,
                        subject: "Proposal".to_string(),
                        from: Some(Address {
                            name: Some("Me".to_string()),
                            address: "me@example.com".to_string(),
                        }),
                        to: vec![Address {
                            name: Some("Ada".to_string()),
                            address: "ada@example.com".to_string(),
                        }],
                        date: base_ms + 2_000,
                        flags: vec!["\\Seen".to_string()],
                        labels: vec!["\\Sent".to_string()],
                        is_list: Some(false),
                    },
                    RemoteHeader {
                        uid: 3,
                        remote_id: "gm-3".to_string(),
                        thread_id: Some("thr-already-replied".to_string()),
                        message_id: Some("<sent-old@example.com>".to_string()),
                        in_reply_to: None,
                        references: None,
                        subject: "Old".to_string(),
                        from: Some(Address {
                            name: Some("Me".to_string()),
                            address: "me@example.com".to_string(),
                        }),
                        to: vec![Address {
                            name: None,
                            address: "ada@example.com".to_string(),
                        }],
                        date: base_ms + 3_000,
                        flags: vec!["\\Seen".to_string()],
                        labels: vec!["\\Sent".to_string()],
                        is_list: Some(false),
                    },
                    RemoteHeader {
                        uid: 4,
                        remote_id: "gm-4".to_string(),
                        thread_id: Some("thr-already-replied".to_string()),
                        message_id: Some("<ada-re@example.com>".to_string()),
                        in_reply_to: Some("<sent-old@example.com>".to_string()),
                        references: None,
                        subject: "Re: Old".to_string(),
                        from: Some(Address {
                            name: None,
                            address: "ada@example.com".to_string(),
                        }),
                        to: vec![Address {
                            name: None,
                            address: "me@example.com".to_string(),
                        }],
                        date: base_ms + 4_000,
                        flags: vec![],
                        labels: vec![],
                        is_list: Some(false),
                    },
                ],
                ..ApplyChangesBatch::default()
            },
            base_ms + 5_000,
        )
        .unwrap();

    assert_eq!(
        store.latest_sent_message_id(&acct, "thr-inbound").unwrap(),
        None
    );
    assert_eq!(
        store
            .latest_sent_message_id(&acct, "thr-already-replied")
            .unwrap(),
        None
    );
    assert_eq!(
        store
            .latest_sent_message_id(&acct, "thr-sent-waiting")
            .unwrap()
            .as_deref(),
        Some("<sent-wait@example.com>")
    );

    // Upserting twice updates due_at without creating duplicate reminder rows.
    let due1 = base_ms + 60_000;
    let due2 = base_ms + 120_000;
    store
        .upsert_reminder(&acct, "<sent-wait@example.com>", due1)
        .unwrap();
    store
        .upsert_reminder(&acct, "<sent-wait@example.com>", due2)
        .unwrap();
    assert_eq!(store.list_reminders().unwrap().len(), 1);
    assert_eq!(
        store
            .reminder_due_for_thread(&acct, "thr-sent-waiting")
            .unwrap(),
        Some(due2)
    );

    // Sent thread is NOT in Unified Inbox before due2.
    assert!(
        !store
            .unified_inbox(10)
            .unwrap()
            .iter()
            .any(|r| r.thread_key == "thr-sent-waiting")
    );
    assert!(store.fire_reminders(due1).unwrap().is_empty());

    // Firing at due2 returns the sent Thread to Unified Inbox with reminder flag.
    let fired = store.fire_reminders(due2).unwrap();
    assert_eq!(
        fired,
        vec![FiredReminder {
            account_id: acct.clone(),
            thread_key: "thr-sent-waiting".to_string(),
        }]
    );
    let inbox = store.unified_inbox(10).unwrap();
    assert_eq!(inbox[0].thread_key, "thr-sent-waiting");
    assert!(inbox[0].tags.reminder);
    assert_eq!(
        store
            .reminder_due_for_thread(&acct, "thr-sent-waiting")
            .unwrap(),
        None
    );
}

#[test]
fn list_future_scheduled_alerts_merges_snoozes_and_reminders_sorted_with_outbox_fallback() {
    let tmp = TempDb::new("scheduled_alerts");
    let store = Store::open(&tmp.db).unwrap();
    let base_ms = 1_700_000_000_000i64;
    let (acct, old_key) = seed_gmail_thread(&store, base_ms);

    // 1. Seed a sent message in a thread for a synced Reminder.
    store
        .apply_changes(
            &acct,
            "[Gmail]/All Mail",
            &ApplyChangesBatch {
                state: Some(SyncState {
                    uid_validity: "100".to_string(),
                    uid_next: 4,
                    highest_modseq: Some("3".to_string()),
                }),
                reset: false,
                headers: vec![RemoteHeader {
                    uid: 3,
                    remote_id: "gm-3".to_string(),
                    thread_id: Some("thr-sent-rem".to_string()),
                    message_id: Some("<sent-synced@example.com>".to_string()),
                    in_reply_to: None,
                    references: None,
                    subject: "Synced Follow-up".to_string(),
                    from: Some(Address {
                        name: Some("Me".to_string()),
                        address: "me@example.com".to_string(),
                    }),
                    to: vec![Address {
                        name: Some("Grace".to_string()),
                        address: "grace@example.com".to_string(),
                    }],
                    date: base_ms - 5_000,
                    flags: vec!["\\Seen".to_string()],
                    labels: vec!["\\Sent".to_string()],
                    is_list: Some(false),
                }],
                ..ApplyChangesBatch::default()
            },
            base_ms,
        )
        .unwrap();

    // Past snooze (due <= base_ms) must be excluded.
    store
        .record_action(
            &thread_row_key(&acct, "thr-newer"),
            &ThreadAction::Snooze {
                until: base_ms - 1_000,
            },
            base_ms,
            DELETE_HOLD_MS,
        )
        .unwrap();

    // Future snooze on thr-old at base_ms + 30_000.
    store
        .record_action(
            &old_key,
            &ThreadAction::Snooze {
                until: base_ms + 30_000,
            },
            base_ms,
            DELETE_HOLD_MS,
        )
        .unwrap();

    // Future synced reminder at base_ms + 20_000.
    store
        .upsert_reminder(&acct, "<sent-synced@example.com>", base_ms + 20_000)
        .unwrap();

    // Past reminder (<= base_ms) must be excluded.
    store
        .add_reminder(&acct, "<past-rem@example.com>", base_ms)
        .unwrap();

    // Future outbox reply reminder (not yet in `messages`, but `in_reply_to` links via `thread_refs` to `thr-old`).
    let outbox_reply = OutgoingMessage {
        account_id: acct.clone(),
        from: Address {
            name: Some("Me".to_string()),
            address: "me@example.com".to_string(),
        },
        to: vec![Address {
            name: Some("Ada".to_string()),
            address: "ada@example.com".to_string(),
        }],
        cc: Vec::new(),
        bcc: Vec::new(),
        subject: "Re: Old Thread".to_string(),
        body: "Checking back".to_string(),
        in_reply_to: Some("<old@example.com>".to_string()),
        references: None,
        attachments: Vec::new(),
        remind_at: Some(base_ms + 10_000),
    };
    store
        .enqueue_outbox(
            &outbox_reply,
            "<outbox-reply@example.com>",
            base_ms + 5_000,
            base_ms,
        )
        .unwrap();

    // Future fallback reminder (neither in `messages` nor `outbox`).
    store
        .add_reminder(&acct, "<orphan-rem@example.com>", base_ms + 40_000)
        .unwrap();

    let all = store.list_future_scheduled_alerts(base_ms, 64).unwrap();
    assert_eq!(all.len(), 4);

    // 1. Outbox reply reminder (nearest: +10s) resolves subject, recipient label, and parent thread_key.
    assert_eq!(all[0].kind, ScheduledAlertKind::Reminder);
    assert_eq!(all[0].due_at_ms, base_ms + 10_000);
    assert_eq!(all[0].subject, "Re: Old Thread");
    assert_eq!(all[0].participant, "Ada");
    assert_eq!(all[0].thread_key.as_deref(), Some(old_key.as_str()));

    // 2. Synced reminder (+20s) resolves thread_key and subject.
    assert_eq!(all[1].kind, ScheduledAlertKind::Reminder);
    assert_eq!(all[1].due_at_ms, base_ms + 20_000);
    assert_eq!(all[1].subject, "Synced Follow-up");
    assert_eq!(
        all[1].thread_key.as_deref(),
        Some(thread_row_key(&acct, "thr-sent-rem").as_str())
    );

    // 3. Future snooze (+30s) resolves subject, sender, and thread_key.
    assert_eq!(all[2].kind, ScheduledAlertKind::Snooze);
    assert_eq!(all[2].due_at_ms, base_ms + 30_000);
    assert_eq!(all[2].subject, "Old Thread");
    assert_eq!(all[2].participant, "Ada");
    assert_eq!(all[2].thread_key.as_deref(), Some(old_key.as_str()));

    // 4. Orphan reminder (+40s) still surfaces with empty fallback metadata.
    assert_eq!(all[3].kind, ScheduledAlertKind::Reminder);
    assert_eq!(all[3].due_at_ms, base_ms + 40_000);
    assert_eq!(all[3].thread_key, None);

    // Limit truncates to the nearest N.
    let top2 = store.list_future_scheduled_alerts(base_ms, 2).unwrap();
    assert_eq!(top2.len(), 2);
    assert_eq!(top2[0].due_at_ms, base_ms + 10_000);
    assert_eq!(top2[1].due_at_ms, base_ms + 20_000);
}
