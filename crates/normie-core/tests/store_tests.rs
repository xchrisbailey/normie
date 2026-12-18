use normie_core::domain::{
    AccountKind, Address, AttachmentPayload, CurrentAddressEntry, DraftContent, OutboxState,
    OutgoingMessage, current_address_entry, format_addresses, parse_addresses,
};
use normie_core::store::migrations::{MIGRATIONS, SCHEMA_VERSION, SchemaError};
use normie_core::store::{Store, StoreConfig, StoreError};
use rusqlite::{Connection, params};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

static NEXT_ID: AtomicUsize = AtomicUsize::new(1);

struct TempDb(PathBuf);

impl TempDb {
    fn new(name: &str) -> Self {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "normie-core-test-{name}-{}-{id}.sqlite",
            std::process::id()
        ));
        Self(path)
    }

    fn path(&self) -> &PathBuf {
        &self.0
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        let s = self.0.to_string_lossy();
        let _ = std::fs::remove_file(&self.0);
        let _ = std::fs::remove_file(format!("{s}-wal"));
        let _ = std::fs::remove_file(format!("{s}-shm"));
    }
}

#[test]
fn applies_all_migrations_verbatim_and_enables_wal_pragmas() {
    let db = TempDb::new("migrations");
    let store = Store::open(db.path()).expect("open fresh store");

    assert_eq!(MIGRATIONS.len(), 20);
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION as i64);

    let stats = store.stats().unwrap();
    assert_eq!(stats.journal_mode.to_ascii_lowercase(), "wal");
    assert!(stats.foreign_keys_enabled);
    assert_eq!(stats.synchronous_mode, 1); // NORMAL = 1

    store.close().unwrap();
}

#[test]
fn refuses_future_schema_version_cleanly() {
    let db = TempDb::new("future");
    {
        let conn = Connection::open(db.path()).unwrap();
        conn.pragma_update(None, "user_version", 23).unwrap();
    }

    let err = Store::open(db.path()).expect_err("must refuse future schema version");
    assert!(
        matches!(
            err,
            StoreError::Schema(SchemaError::FutureSchemaVersion {
                stored: 23,
                supported: SCHEMA_VERSION,
            })
        ),
        "unexpected error: {err:?}"
    );

    let conn = Connection::open(db.path()).unwrap();
    let stored: i64 = conn
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(stored, 23);
}

#[test]
fn resets_interrupted_outbox_rows_from_sending_to_queued_on_startup() {
    let db = TempDb::new("outbox");
    {
        let store = Store::open(db.path()).unwrap();
        store
            .with_writer_for_test(move |conn| {
                conn.execute(
                    "INSERT INTO outbox(account_id, message_id, message_json, send_at, state, created_at)
                     VALUES (?1, ?2, '{}', 1000, 'sending', 1000)",
                    params!["gmail:a@example.com", "<m1@test>"],
                )?;
                conn.execute(
                    "INSERT INTO outbox(account_id, message_id, message_json, send_at, state, created_at)
                     VALUES (?1, ?2, '{}', 1000, 'failed', 1000)",
                    params!["gmail:a@example.com", "<m2@test>"],
                )?;
                Ok(())
            })
            .unwrap();
        store.close().unwrap();
    }

    let reopened = Store::open(db.path()).unwrap();
    let states = reopened
        .with_writer_for_test(move |conn| {
            let mut stmt = conn.prepare("SELECT message_id, state FROM outbox ORDER BY id ASC")?;
            let rows = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
        .unwrap();

    assert_eq!(
        states,
        vec![
            (
                "<m1@test>".to_string(),
                OutboxState::Queued.as_str().to_string()
            ),
            (
                "<m2@test>".to_string(),
                OutboxState::Failed.as_str().to_string()
            ),
        ]
    );
    reopened.close().unwrap();
}

#[test]
fn unified_inbox_interleaves_accounts_and_marks_done() {
    let db = TempDb::new("inbox");
    let store = Store::open(db.path()).unwrap();

    store
        .upsert_account("gmail:a@example.com", AccountKind::Gmail, "a@example.com")
        .unwrap();
    store
        .upsert_account("imap:b@example.com", AccountKind::Imap, "b@example.com")
        .unwrap();

    store
        .with_writer_for_test(move |conn| {
            conn.execute("INSERT INTO vip(address) VALUES ('alice@example.com')", [])?;
            conn.execute(
                "INSERT INTO contacts(address, name, sent_count, seen_count, last_at)
                 VALUES ('bob@example.com', 'Bob', 2, 5, 1000)",
                [],
            )?;
            // Normal inbox thread on gmail (t-1)
            conn.execute(
                "INSERT INTO threads(account_id, thread_key, subject, from_label, last_date, snippet, unread, count, in_inbox, starred, is_list, sender, labels_json)
                 VALUES ('gmail:a@example.com', 't-1', 'Design review', 'Alice', 2000, 'Looks good', 1, 2, 1, 1, 0, 'alice@example.com', '[\"Work\"]')",
                [],
            )?;
            // Newer normal inbox thread on imap (t-2)
            conn.execute(
                "INSERT INTO threads(account_id, thread_key, subject, from_label, last_date, snippet, unread, count, in_inbox, starred, is_list, sender, labels_json)
                 VALUES ('imap:b@example.com', 't-2', 'Weekly digest', 'Bob', 3000, 'Issue 42', 0, 1, 1, 0, 1, 'bob@example.com', '[]')",
                [],
            )?;
            // Woken thread (t-3) older last_date=500, woke_at=4000 -> should sort first!
            conn.execute(
                "INSERT INTO threads(account_id, thread_key, subject, from_label, last_date, snippet, unread, count, in_inbox, starred, is_list, sender, labels_json, woke_at)
                 VALUES ('gmail:a@example.com', 't-3', 'Woken thread', 'Carol', 500, 'Back again', 1, 1, 1, 0, 0, 'carol@example.com', '[]', 4000)",
                [],
            )?;
            // Snoozed thread (t-4) out of inbox, in snoozes table
            conn.execute(
                "INSERT INTO threads(account_id, thread_key, subject, from_label, last_date, snippet, unread, count, in_inbox, starred, is_list, sender, labels_json)
                 VALUES ('gmail:a@example.com', 't-4', 'Snoozed thread', 'Dan', 2500, 'Later', 0, 1, 0, 0, 0, 'dan@example.com', '[]')",
                [],
            )?;
            conn.execute(
                "INSERT INTO snoozes(account_id, thread_key, wake_at, change_ids_json)
                 VALUES ('gmail:a@example.com', 't-4', 9999, '[]')",
                [],
            )?;
            // Reminded thread (t-5) out of inbox, reminded_at set
            conn.execute(
                "INSERT INTO threads(account_id, thread_key, subject, from_label, last_date, snippet, unread, count, in_inbox, starred, is_list, sender, labels_json, reminded_at)
                 VALUES ('imap:b@example.com', 't-5', 'Reminder thread', 'Eve', 1500, 'Follow up', 0, 1, 0, 0, 0, 'eve@example.com', '[]', 1600)",
                [],
            )?;
            // Archived thread (t-6) out of inbox, not snoozed or reminded -> excluded
            conn.execute(
                "INSERT INTO threads(account_id, thread_key, subject, from_label, last_date, snippet, unread, count, in_inbox, starred, is_list, sender, labels_json)
                 VALUES ('gmail:a@example.com', 't-6', 'Archived thread', 'Frank', 5000, 'Done', 0, 1, 0, 0, 0, 'frank@example.com', '[]')",
                [],
            )?;
            Ok(())
        })
        .unwrap();

    let rows = store.unified_inbox(100).unwrap();
    let subjects: Vec<&str> = rows.iter().map(|r| r.subject.as_str()).collect();
    assert_eq!(
        subjects,
        vec![
            "Woken thread",
            "Weekly digest",
            "Snoozed thread",
            "Design review",
            "Reminder thread",
        ]
    );

    assert_eq!(rows[0].date, 4000);
    assert!(rows[1].tags.newsletter);
    assert!(rows[1].tags.known);
    assert_eq!(rows[2].tags.snoozed_until, Some(9999));
    assert!(rows[3].tags.vip);
    assert_eq!(rows[3].tags.labels, vec!["Work"]);
    assert!(rows[3].starred);
    assert!(rows[4].tags.reminder);

    assert!(store.mark_done("gmail:a@example.com", "t-1").unwrap());
    let after = store.unified_inbox(100).unwrap();
    assert!(!after.iter().any(|r| r.thread_key == "t-1"));
    store.close().unwrap();
}

#[test]
fn writer_and_reader_actors_shrink_memory_after_idle() {
    let db = TempDb::new("shrink");
    let store = Store::open_with_config(
        db.path(),
        StoreConfig {
            idle_shrink_after: Duration::from_millis(30),
        },
    )
    .unwrap();

    let _ = store.unified_inbox(10).unwrap();
    store
        .upsert_account("fake:a@example.com", AccountKind::Fake, "a@example.com")
        .unwrap();

    std::thread::sleep(Duration::from_millis(90));
    let stats = store.stats().unwrap();
    assert!(
        stats.writer_shrink_count >= 1,
        "expected writer shrink_memory after idle, got {stats:?}"
    );
    assert!(
        stats.reader_shrink_count >= 1,
        "expected reader shrink_memory after idle, got {stats:?}"
    );
    store.close().unwrap();
}

#[test]
fn migrates_v1_database_forward_to_v20_and_triggers_fts5() {
    let db = TempDb::new("v1_upgrade");
    {
        let conn = Connection::open(db.path()).unwrap();
        conn.execute_batch(MIGRATIONS[0]).unwrap();
        conn.pragma_update(None, "user_version", 1).unwrap();
        conn.execute(
            "INSERT INTO accounts(id, kind, email) VALUES ('gmail:me@example.com', 'gmail', 'me@example.com')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages(account_id, mailbox, uid, remote_id, thread_key, subject, from_json, to_json, date, flags_json, labels_json, in_inbox, unread)
             VALUES ('gmail:me@example.com', '[Gmail]/All Mail', 1, 'gm-1', 't-1', 'Old mail', '{\"name\":\"Ada\",\"address\":\"ada@example.com\"}', '[]', 1000, '[\"\\\\Flagged\"]', '[\"\\\\Inbox\"]', 1, 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO threads(account_id, thread_key, subject, from_label, last_date, snippet, unread, count, in_inbox)
             VALUES ('gmail:me@example.com', 't-1', 'Old mail', 'Ada', 1000, 'hello', 1, 1, 1)",
            [],
        )
        .unwrap();
    }

    let store = Store::open(db.path()).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION as i64);

    // Migration 4 should have backfilled starred = 1 from \\Flagged
    let rows = store.unified_inbox(10).unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].starred);

    // Migration 20 FTS5 triggers should index newly inserted messages
    store
        .with_writer_for_test(move |conn| {
            conn.execute(
                "INSERT INTO messages(account_id, mailbox, uid, remote_id, thread_key, subject, from_json, to_json, date, flags_json, labels_json, in_inbox, unread)
                 VALUES ('gmail:me@example.com', '[Gmail]/All Mail', 2, 'gm-2', 't-2', 'Rust migration', '{\"name\":\"Grace\",\"address\":\"grace@example.com\"}', '[]', 2000, '[]', '[\"\\\\Inbox\"]', 1, 1)",
                [],
            )?;
            let count: i64 = conn.query_row(
                "SELECT count(*) FROM search WHERE search MATCH 'Rust'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(count, 1);
            Ok(())
        })
        .unwrap();

    store.close().unwrap();
}

#[test]
fn remove_account_cleans_all_tables_for_target_account_only() {
    let db = TempDb::new("remove_account");
    let store = Store::open(db.path()).unwrap();
    let victim = "imap:victim@example.com";
    let survivor = "gmail:keep@example.com";

    store
        .upsert_account(victim, AccountKind::Imap, "victim@example.com")
        .unwrap();
    store
        .upsert_account(survivor, AccountKind::Gmail, "keep@example.com")
        .unwrap();
    store
        .set_identities(victim, &["victim@example.com".to_string()])
        .unwrap();
    store
        .set_identities(survivor, &["keep@example.com".to_string()])
        .unwrap();

    store
        .with_writer_for_test(move |conn| {
            for (acct, uid, msg_id) in [(victim, 1i64, "<v1@ex>"), (survivor, 1i64, "<s1@ex>")] {
                conn.execute(
                    "INSERT INTO mailboxes(account_id, path, role) VALUES (?1, 'INBOX', 'inbox')",
                    params![acct],
                )?;
                conn.execute(
                    "INSERT INTO messages(account_id, mailbox, uid, remote_id, thread_key, message_id, subject, from_json, to_json, date, flags_json, labels_json, in_inbox, unread, has_body)
                     VALUES (?1, 'INBOX', ?2, 'r1', 't-1', ?3, 'Subject', '{\"address\":\"a@b.com\"}', '[]', 1000, '[]', '[\"\\\\Inbox\"]', 1, 1, 1)",
                    params![acct, uid, msg_id],
                )?;
                let mid = conn.last_insert_rowid();
                conn.execute(
                    "INSERT INTO bodies(message_id, raw, text) VALUES (?1, X'41', 'hello')",
                    params![mid],
                )?;
                conn.execute(
                    "INSERT INTO threads(account_id, thread_key, subject, from_label, last_date, snippet, unread, count, in_inbox)
                     VALUES (?1, 't-1', 'Subject', 'A', 1000, 'hello', 1, 1, 1)",
                    params![acct],
                )?;
                conn.execute(
                    "INSERT INTO pending_changes(account_id, thread_key, mailbox, uids_json, edit_json, created_at)
                     VALUES (?1, 't-1', 'INBOX', '[1]', '{}', 1000)",
                    params![acct],
                )?;
                conn.execute(
                    "INSERT INTO muted_threads(account_id, thread_key) VALUES (?1, 't-1')",
                    params![acct],
                )?;
                conn.execute(
                    "INSERT INTO outbox(account_id, message_id, message_json, send_at, created_at)
                     VALUES (?1, ?2, '{}', 1000, 1000)",
                    params![acct, msg_id],
                )?;
                conn.execute(
                    "INSERT INTO drafts(account_id, content_json, updated_at) VALUES (?1, '{}', 1000)",
                    params![acct],
                )?;
                conn.execute(
                    "INSERT INTO draft_deletions(account_id, mailbox, uid) VALUES (?1, 'Drafts', 1)",
                    params![acct],
                )?;
                conn.execute(
                    "INSERT INTO thread_refs(account_id, message_id, thread_key) VALUES (?1, ?2, 't-1')",
                    params![acct, msg_id],
                )?;
                conn.execute(
                    "INSERT INTO snoozes(account_id, thread_key, wake_at, change_ids_json)
                     VALUES (?1, 't-1', 2000, '[]')",
                    params![acct],
                )?;
                conn.execute(
                    "INSERT INTO reminders(account_id, message_id, due_at) VALUES (?1, ?2, 3000)",
                    params![acct, msg_id],
                )?;
            }
            Ok(())
        })
        .unwrap();

    assert_eq!(store.unified_inbox(10).unwrap().len(), 2);

    store.remove_account(victim).unwrap();

    let inbox = store.unified_inbox(10).unwrap();
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0].account_id, survivor);

    store
        .with_reader(move |conn| {
            let tables = [
                ("accounts", "id"),
                ("mailboxes", "account_id"),
                ("messages", "account_id"),
                ("threads", "account_id"),
                ("pending_changes", "account_id"),
                ("muted_threads", "account_id"),
                ("outbox", "account_id"),
                ("drafts", "account_id"),
                ("draft_deletions", "account_id"),
                ("thread_refs", "account_id"),
                ("identities", "account_id"),
                ("snoozes", "account_id"),
                ("reminders", "account_id"),
            ];
            for (table, col) in tables {
                let victim_cnt: i64 = conn.query_row(
                    &format!("SELECT count(*) FROM {table} WHERE {col} = ?1"),
                    params![victim],
                    |r| r.get(0),
                )?;
                let survivor_cnt: i64 = conn.query_row(
                    &format!("SELECT count(*) FROM {table} WHERE {col} = ?1"),
                    params![survivor],
                    |r| r.get(0),
                )?;
                assert_eq!(victim_cnt, 0, "{table} still has rows for removed account");
                assert_eq!(survivor_cnt, 1, "{table} lost row for surviving account");
            }
            let body_cnt: i64 = conn.query_row("SELECT count(*) FROM bodies", [], |r| r.get(0))?;
            assert_eq!(body_cnt, 1);
            Ok(())
        })
        .unwrap();

    store.close().unwrap();
}

#[test]
fn parses_and_formats_address_lists_with_quotes_and_display_names() {
    let parsed = parse_addresses(
        r#""Ada, Lovelace" <ada@example.com>, grace@example.com; Bob <bob@example.com>, bad-addr"#,
    );
    assert_eq!(
        parsed.addresses,
        vec![
            Address {
                name: Some("Ada, Lovelace".to_string()),
                address: "ada@example.com".to_string(),
            },
            Address {
                name: None,
                address: "grace@example.com".to_string(),
            },
            Address {
                name: Some("Bob".to_string()),
                address: "bob@example.com".to_string(),
            },
        ]
    );
    assert_eq!(parsed.invalid, vec!["bad-addr"]);
    assert_eq!(
        format_addresses(&parsed.addresses),
        r#""Ada, Lovelace" <ada@example.com>, grace@example.com, Bob <bob@example.com>"#
    );
}

#[test]
fn outbox_enqueue_list_cancel_sending_fail_and_sent_lifecycle() {
    let db = TempDb::new("outbox_lifecycle");
    let store = Store::open(db.path()).unwrap();

    let msg = OutgoingMessage {
        account_id: "gmail:me@example.com".to_string(),
        from: Address {
            name: Some("Me".to_string()),
            address: "me@example.com".to_string(),
        },
        to: vec![Address {
            name: Some("Alice".to_string()),
            address: "alice@example.com".to_string(),
        }],
        cc: vec![Address {
            name: None,
            address: "cc@example.com".to_string(),
        }],
        bcc: vec![Address {
            name: None,
            address: "secret@example.com".to_string(),
        }],
        subject: "Hello".to_string(),
        body: "Body **markdown**".to_string(),
        in_reply_to: Some("<orig@example.com>".to_string()),
        references: Some(vec!["<orig@example.com>".to_string()]),
        attachments: Vec::new(),
        remind_at: None,
    };

    let id1 = store
        .enqueue_outbox(&msg, "<m1@example.com>", 5_000, 1_000)
        .unwrap();
    let id2 = store
        .enqueue_outbox(&msg, "<m2@example.com>", 3_000, 1_000)
        .unwrap();

    let list = store.list_outbox().unwrap();
    assert_eq!(list.len(), 2);
    // Ordered by send_at ASC
    assert_eq!(list[0].id, id2);
    assert_eq!(list[0].send_at, 3_000);
    assert_eq!(list[0].state, OutboxState::Queued);
    assert_eq!(list[0].message.bcc.len(), 1);
    assert_eq!(list[1].id, id1);

    assert_eq!(store.next_outbox_send_at().unwrap(), Some(3_000));

    // Cancel id2 while queued -> returns original OutgoingMessage and removes row
    let cancelled = store.cancel_outbox_item(id2).unwrap();
    assert_eq!(cancelled.as_ref(), Some(&msg));
    assert_eq!(store.cancel_outbox_item(id2).unwrap(), None);
    assert_eq!(store.next_outbox_send_at().unwrap(), Some(5_000));

    // Transition id1 to sending -> cannot be cancelled while sending
    assert!(store.mark_outbox_sending(id1).unwrap());
    assert!(!store.mark_outbox_sending(id1).unwrap());
    assert_eq!(store.cancel_outbox_item(id1).unwrap(), None);

    // Transient failure keeps it queued with last_error until max_attempts
    let permanent_fail = store
        .mark_outbox_failed(id1, "451 temporary", false, 3)
        .unwrap();
    assert!(!permanent_fail);
    let after_transient = store.list_outbox().unwrap();
    assert_eq!(after_transient[0].state, OutboxState::Queued);
    assert_eq!(after_transient[0].attempts, 1);
    assert_eq!(
        after_transient[0].last_error.as_deref(),
        Some("451 temporary")
    );

    // Permanent failure marks state = failed, which CAN be cancelled/reopened by user
    assert!(store.mark_outbox_sending(id1).unwrap());
    let permanent_fail = store
        .mark_outbox_failed(id1, "550 user unknown", true, 3)
        .unwrap();
    assert!(permanent_fail);
    let after_perm = store.list_outbox().unwrap();
    assert_eq!(after_perm[0].state, OutboxState::Failed);

    // Enqueue another and mark sent -> deletes it
    let id3 = store
        .enqueue_outbox(&msg, "<m3@example.com>", 6_000, 1_500)
        .unwrap();
    assert!(store.mark_outbox_sending(id3).unwrap());
    store.mark_outbox_sent(id3).unwrap();
    assert!(!store.list_outbox().unwrap().iter().any(|i| i.id == id3));

    // Failed item can be cancelled and reopened
    assert_eq!(store.cancel_outbox_item(id1).unwrap(), Some(msg));
    assert!(store.list_outbox().unwrap().is_empty());

    store.close().unwrap();
}

#[test]
fn extracts_cid_inline_images_and_attachment_bytes_from_raw_and_stores_fetched_bodies() {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;

    let db = TempDb::new("mime_store");
    let store = Store::open(db.path()).unwrap();
    store
        .upsert_account("gmail:me@example.com", AccountKind::Gmail, "me@example.com")
        .unwrap();

    let png_bytes: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0xF8,
        0xCF, 0xC0, 0xF0, 0x1F, 0x00, 0x05, 0x00, 0x01, 0xFF, 0x89, 0x99, 0x3D, 0x1D, 0x00, 0x00,
        0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];
    let raw_mime = format!(
        "From: Ada <ada@example.com>\r\n\
         To: Me <me@example.com>\r\n\
         Subject: MIME Store\r\n\
         MIME-Version: 1.0\r\n\
         Content-Type: multipart/mixed; boundary=\"mix\"\r\n\
         \r\n\
         --mix\r\n\
         Content-Type: multipart/related; boundary=\"rel\"\r\n\
         \r\n\
         --rel\r\n\
         Content-Type: text/html; charset=\"utf-8\"\r\n\
         \r\n\
         <p>Hello</p><img src=\"cid:sig@example\">\r\n\
         --rel\r\n\
         Content-Type: image/png\r\n\
         Content-Transfer-Encoding: base64\r\n\
         Content-ID: <sig@example>\r\n\
         Content-Disposition: inline\r\n\
         \r\n\
         {}\r\n\
         --rel--\r\n\
         --mix\r\n\
         Content-Type: application/pdf; name=\"notes.pdf\"\r\n\
         Content-Transfer-Encoding: base64\r\n\
         Content-Disposition: attachment; filename=\"notes.pdf\"\r\n\
         \r\n\
         {}\r\n\
         --mix--\r\n",
        STANDARD.encode(png_bytes),
        STANDARD.encode(b"%PDF-1.4\nhello")
    )
    .into_bytes();

    let (msg_local_id, msg_remote_id) = store
        .with_writer_for_test({
            let raw_mime = raw_mime.clone();
            move |conn| {
                conn.execute(
                    "INSERT INTO threads(account_id, thread_key, subject, from_label, last_date, snippet, unread, count, in_inbox)
                     VALUES ('gmail:me@example.com', 't-mime', 'MIME Store', 'Ada', 1000, 'hi', 1, 2, 1)",
                    [],
                )?;
                conn.execute(
                    "INSERT INTO messages(account_id, mailbox, uid, remote_id, thread_key, subject, from_json, to_json, date, flags_json, labels_json, in_inbox, unread, has_body)
                     VALUES ('gmail:me@example.com', '[Gmail]/All Mail', 101, 'gm-101', 't-mime', 'MIME Store', '{\"address\":\"ada@example.com\"}', '[]', 1000, '[]', '[]', 1, 1, 1)",
                    [],
                )?;
                let id1 = conn.last_insert_rowid();
                conn.execute(
                    "INSERT INTO bodies(message_id, raw, text) VALUES (?1, ?2, 'Hello')",
                    params![id1, raw_mime],
                )?;

                conn.execute(
                    "INSERT INTO messages(account_id, mailbox, uid, remote_id, thread_key, subject, from_json, to_json, date, flags_json, labels_json, in_inbox, unread, has_body)
                     VALUES ('gmail:me@example.com', '[Gmail]/All Mail', 102, 'gm-102', 't-mime', 'MIME Store', '{\"address\":\"ada@example.com\"}', '[]', 2000, '[]', '[]', 1, 1, 0)",
                    [],
                )?;
                let id2 = conn.last_insert_rowid();
                Ok((id1, id2))
            }
        })
        .unwrap();

    // Message 1 had html=NULL, attachments_json=NULL: thread_messages extracts from raw.
    let msgs = store
        .thread_messages("gmail:me@example.com", "t-mime")
        .unwrap();
    assert_eq!(msgs.len(), 2);
    let m1 = &msgs[0];
    assert_eq!(m1.id, msg_local_id);
    let html1 = m1.html.as_deref().expect("extracted HTML");
    assert!(html1.contains("data:image/png;base64,"));
    assert!(!html1.contains("cid:sig@example"));
    assert_eq!(m1.attachments.len(), 1);
    assert_eq!(m1.attachments[0].filename, "notes.pdf");

    let att = store
        .message_attachment(msg_local_id, m1.attachments[0].index)
        .unwrap()
        .expect("attachment bytes from local bodies.raw");
    assert_eq!(att.filename, "notes.pdf");
    assert_eq!(att.content, b"%PDF-1.4\nhello");

    // Message 2 has no local body yet: locator gives mailbox + uid; storing raw makes it readable.
    let loc = store
        .message_locator(msg_remote_id)
        .unwrap()
        .expect("locator for remote message");
    assert_eq!(loc.account_id, "gmail:me@example.com");
    assert_eq!(loc.mailbox, "[Gmail]/All Mail");
    assert_eq!(loc.uid, 102);
    assert!(
        store
            .message_attachment(msg_remote_id, 1)
            .unwrap()
            .is_none()
    );

    let parsed = store
        .store_message_body_raw(msg_remote_id, &raw_mime)
        .unwrap();
    assert_eq!(parsed.attachments.len(), 1);
    let fetched_att = store
        .message_attachment(msg_remote_id, parsed.attachments[0].index)
        .unwrap()
        .expect("attachment bytes after store_message_body_raw");
    assert_eq!(fetched_att.content, b"%PDF-1.4\nhello");

    store.close().unwrap();
}

#[test]
fn drafts_crud_sync_tracking_and_deletions_round_trip() {
    let db = TempDb::new("drafts");
    let store = Store::open(db.path()).unwrap();
    let acct = "gmail:me@example.com";

    let mut draft1 = DraftContent {
        account_id: acct.to_string(),
        from: Some(Address {
            name: Some("Me".to_string()),
            address: "me@example.com".to_string(),
        }),
        to: "alice@example.com".to_string(),
        cc: String::new(),
        bcc: String::new(),
        subject: "First draft".to_string(),
        body: "Hello".to_string(),
        in_reply_to: None,
        references: None,
        attachments: vec![AttachmentPayload {
            filename: "report.pdf".to_string(),
            content_type: "application/pdf".to_string(),
            content_base64: "JVBERi0xLjQ=".to_string(),
            path: Some("/tmp/report.pdf".to_string()),
            size_bytes: Some(8),
        }],
    };

    let id1 = store.save_draft(None, &draft1, 1_000).unwrap();
    assert!(id1 > 0);
    let loaded = store.get_draft(id1).unwrap().expect("saved draft");
    assert_eq!(loaded, draft1);

    // Second draft saved later appears first in list_drafts
    let draft2 = DraftContent {
        account_id: acct.to_string(),
        from: None,
        to: "bob@example.com".to_string(),
        cc: String::new(),
        bcc: String::new(),
        subject: "Second draft".to_string(),
        body: "Later".to_string(),
        in_reply_to: None,
        references: None,
        attachments: Vec::new(),
    };
    let id2 = store.save_draft(None, &draft2, 2_000).unwrap();
    let list = store.list_drafts().unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].id, id2);
    assert_eq!(list[0].subject, "Second draft");
    assert_eq!(list[1].id, id1);

    // Updating draft1 bumps updated_at and moves it to the top
    draft1.body = "Hello updated".to_string();
    let same_id = store.save_draft(Some(id1), &draft1, 3_000).unwrap();
    assert_eq!(same_id, id1);
    assert_eq!(store.list_drafts().unwrap()[0].id, id1);

    // Both drafts need sync initially
    let to_sync = store.drafts_to_sync(acct).unwrap();
    assert_eq!(to_sync.len(), 2);

    // Mark id1 synced at UID 10 -> no longer pending sync
    store
        .mark_draft_synced(id1, acct, 3_000, "[Gmail]/Drafts", Some(10))
        .unwrap();
    let to_sync = store.drafts_to_sync(acct).unwrap();
    assert_eq!(to_sync.len(), 1);
    assert_eq!(to_sync[0].id, id2);
    assert!(store.draft_deletions(acct).unwrap().is_empty());

    // Edit id1 again and mark synced at UID 11 -> UID 10 is queued for server deletion
    draft1.subject = "First draft v2".to_string();
    store.save_draft(Some(id1), &draft1, 4_000).unwrap();
    store
        .mark_draft_synced(id1, acct, 4_000, "[Gmail]/Drafts", Some(11))
        .unwrap();
    let deletions = store.draft_deletions(acct).unwrap();
    assert_eq!(deletions.len(), 1);
    assert_eq!(deletions[0].mailbox, "[Gmail]/Drafts");
    assert_eq!(deletions[0].uid, 10);
    store.mark_draft_deleted(deletions[0].id).unwrap();
    assert!(store.draft_deletions(acct).unwrap().is_empty());

    // Deleting a synced draft deletes local row and queues UID 11 for deletion
    let acct_to_tidy = store.delete_draft(id1).unwrap();
    assert_eq!(acct_to_tidy.as_deref(), Some(acct));
    assert_eq!(store.get_draft(id1).unwrap(), None);
    let deletions = store.draft_deletions(acct).unwrap();
    assert_eq!(deletions.len(), 1);
    assert_eq!(deletions[0].uid, 11);

    // Deleting an unsynced draft deletes local row without queueing a server deletion
    let unsynced_acct = store.delete_draft(id2).unwrap();
    assert_eq!(unsynced_acct, None);
    assert_eq!(store.draft_deletions(acct).unwrap().len(), 1);

    // If a draft was deleted while an APPEND was in flight, mark_draft_synced queues the orphaned UID
    store
        .mark_draft_synced(9999, acct, 5_000, "[Gmail]/Drafts", Some(77))
        .unwrap();
    let deletions = store.draft_deletions(acct).unwrap();
    assert_eq!(deletions.len(), 2);
    assert_eq!(deletions[1].uid, 77);

    store.close().unwrap();
}

#[test]
fn contacts_search_ranks_sent_frequent_and_recent_contacts() {
    let db = TempDb::new("contacts");
    let store = Store::open(db.path()).unwrap();
    let now = 1_700_000_000_000_i64;
    let day = 86_400_000_i64;

    store
        .upsert_account("gmail:me@example.com", AccountKind::Gmail, "me@example.com")
        .unwrap();
    store
        .set_identities("gmail:me@example.com", &["alias@example.com".to_string()])
        .unwrap();

    // Seed contacts via synced messages + sent contacts
    store
        .with_writer_for_test(move |conn| {
            // Seen-only contact (many received, never written to)
            conn.execute(
                "INSERT INTO contacts(address, name, sent_count, seen_count, last_at)
                 VALUES ('alan.seen@example.com', 'Alan Turing', 0, 20, ?1)",
                params![now],
            )?;
            // Sent-to contact, older & less frequent
            conn.execute(
                "INSERT INTO contacts(address, name, sent_count, seen_count, last_at)
                 VALUES ('ada.old@example.com', 'Ada Lovelace', 1, 0, ?1)",
                params![now - 45 * day],
            )?;
            // Sent-to contact, recent & frequent
            conn.execute(
                "INSERT INTO contacts(address, name, sent_count, seen_count, last_at)
                 VALUES ('alex.freq@example.com', 'Alex Rivera', 4, 2, ?1)",
                params![now - day],
            )?;
            // Middle-name / last-name match
            conn.execute(
                "INSERT INTO contacts(address, name, sent_count, seen_count, last_at)
                 VALUES ('grace@example.com', 'Grace Alverez', 2, 1, ?1)",
                params![now - 2 * day],
            )?;
            Ok(())
        })
        .unwrap();

    // Empty or whitespace query returns empty
    assert!(store.search_contacts("   ", 8, now).unwrap().is_empty());

    // Prefix 'al' matches address start ('alex.freq@', 'alan.seen@') and name word starts ('Ada Lovelace' -> no, 'Alex Rivera', 'Alan Turing', 'Grace Alverez')
    let matches = store.search_contacts("al", 8, now).unwrap();
    let addrs: Vec<&str> = matches.iter().map(|a| a.address.as_str()).collect();
    assert_eq!(
        addrs,
        vec![
            "alex.freq@example.com",
            "grace@example.com",
            "alan.seen@example.com"
        ],
        "sent-to contacts rank before seen-only, ordered by frequency/recency"
    );

    // SQL LIKE wildcards in query are sanitized safely
    assert!(store.search_contacts("%", 8, now).unwrap().is_empty());
    assert!(store.search_contacts("___", 8, now).unwrap().is_empty());

    // record_sent_contacts records new recipients, updates existing, and excludes own Account/Identity addresses
    store
        .record_sent_contacts(
            &[
                Address {
                    name: Some("Me".to_string()),
                    address: "ME@example.com".to_string(),
                },
                Address {
                    name: Some("Alias".to_string()),
                    address: "alias@example.com".to_string(),
                },
                Address {
                    name: Some("Ada Lovelace".to_string()),
                    address: "ada.old@example.com".to_string(),
                },
                Address {
                    name: Some("Alice Lin".to_string()),
                    address: "alice@example.com".to_string(),
                },
            ],
            now + 1000,
        )
        .unwrap();

    assert!(
        store
            .search_contacts("me@", 8, now + 1000)
            .unwrap()
            .is_empty()
    );
    assert!(
        store
            .search_contacts("alias@", 8, now + 1000)
            .unwrap()
            .is_empty()
    );
    let ada = store.search_contacts("ada", 8, now + 1000).unwrap();
    assert_eq!(ada.len(), 1);
    assert_eq!(ada[0].name.as_deref(), Some("Ada Lovelace"));

    let al_after = store.search_contacts("ali", 8, now + 1000).unwrap();
    assert_eq!(al_after.len(), 1);
    assert_eq!(al_after[0].address, "alice@example.com");

    store.close().unwrap();
}

#[test]
fn outgoing_message_deserializes_legacy_attachment_json_without_path_or_size() {
    let legacy_json = r#"{
        "accountId":"gmail:me@example.com",
        "from":{"address":"me@example.com"},
        "to":[{"address":"alice@example.com"}],
        "cc":[],
        "bcc":[],
        "subject":"Legacy",
        "body":"Hi",
        "attachments":[
            {"filename":"a.txt","contentType":"text/plain","contentBase64":"aGk="},
            {"filename":"b.txt","contentType":"text/plain","content":"aGk="}
        ]
    }"#;
    let msg: OutgoingMessage = serde_json::from_str(legacy_json).unwrap();
    assert_eq!(msg.attachments.len(), 2);
    assert_eq!(msg.attachments[0].path, None);
    assert_eq!(msg.attachments[0].size_bytes, None);
    assert_eq!(msg.attachments[1].content_base64, "aGk=");
}

#[test]
fn current_address_entry_respects_quotes_and_angle_brackets() {
    assert_eq!(
        current_address_entry(r#""Lovelace, Ada" <ada@example.com>, gra"#),
        CurrentAddressEntry {
            head: r#""Lovelace, Ada" <ada@example.com>,"#.to_string(),
            entry: "gra".to_string(),
        }
    );
    assert_eq!(
        current_address_entry("ada@example.com; bob"),
        CurrentAddressEntry {
            head: "ada@example.com;".to_string(),
            entry: "bob".to_string(),
        }
    );
    assert_eq!(
        current_address_entry("grace"),
        CurrentAddressEntry {
            head: String::new(),
            entry: "grace".to_string(),
        }
    );
}

#[test]
fn migration_21_repairs_double_escaped_and_utf7_gmail_labels_and_restores_inbox() {
    let db = TempDb::new("migration_21");
    {
        let mut conn = Connection::open(db.path()).unwrap();
        for (idx, sql) in MIGRATIONS.iter().enumerate() {
            let tx = conn.transaction().unwrap();
            tx.execute_batch(sql).unwrap();
            tx.pragma_update(None, "user_version", (idx + 1) as i64)
                .unwrap();
            tx.commit().unwrap();
        }
        conn.execute(
            "INSERT INTO accounts(id, kind, email) VALUES
             ('gmail:me@example.com', 'gmail', 'me@example.com'),
             ('icloud:me@icloud.com', 'imap', 'me@icloud.com')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO mailboxes(account_id, path, role) VALUES
             ('gmail:me@example.com', '[Gmail]/All Mail', 'all'),
             ('icloud:me@icloud.com', 'INBOX', 'inbox')",
            [],
        )
        .unwrap();

        // Corrupted Gmail Inbox messages (double-escaped \\Inbox, \\Important, UTF-7 labels)
        conn.execute(
            "INSERT INTO messages(account_id, mailbox, uid, remote_id, thread_key, subject, from_json, to_json, date, flags_json, labels_json, in_inbox, unread)
             VALUES
             ('gmail:me@example.com', '[Gmail]/All Mail', 1, 'gm-1', 't-1', 'Double inbox', '{\"name\":\"Ada\",\"address\":\"ada@example.com\"}', '[]', 4000, '[]', '[\"\\\\\\\\Inbox\"]', 0, 1),
             ('gmail:me@example.com', '[Gmail]/All Mail', 2, 'gm-2', 't-2', 'Important + UTF-7', '{\"name\":\"Grace\",\"address\":\"grace@example.com\"}', '[]', 3000, '[]', '[\"\\\\\\\\Important\",\"\\\\\\\\Inbox\",\"Ads &- newsletters\",\"Caf&AOk-\"]', 0, 1),
             ('gmail:me@example.com', '[Gmail]/All Mail', 3, 'gm-3', 't-3', 'Archived UTF-7', '{\"name\":\"Bob\",\"address\":\"bob@example.com\"}', '[]', 2000, '[]', '[\"Ads &- newsletters\"]', 0, 0),
             ('gmail:me@example.com', '[Gmail]/All Mail', 4, 'gm-4', 't-4', 'Already clean', '{\"name\":\"Cara\",\"address\":\"cara@example.com\"}', '[]', 1000, '[]', '[\"\\\\Inbox\",\"Ads & newsletters\"]', 1, 1),
             ('icloud:me@icloud.com', 'INBOX', 1, 'INBOX:1', 'ic-1', 'iCloud folder', '{\"name\":\"Dan\",\"address\":\"dan@example.com\"}', '[]', 500, '[]', '[\"Ads &- newsletters\"]', 1, 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO threads(account_id, thread_key, subject, from_label, last_date, snippet, unread, count, in_inbox, labels_json)
             VALUES
             ('gmail:me@example.com', 't-1', 'Double inbox', 'Ada', 4000, '', 1, 1, 0, '[]'),
             ('gmail:me@example.com', 't-2', 'Important + UTF-7', 'Grace', 3000, '', 1, 1, 0, '[\"Ads &- newsletters\",\"Caf&AOk-\"]'),
             ('gmail:me@example.com', 't-3', 'Archived UTF-7', 'Bob', 2000, '', 0, 1, 0, '[\"Ads &- newsletters\"]'),
             ('gmail:me@example.com', 't-4', 'Already clean', 'Cara', 1000, '', 1, 1, 1, '[\"Ads & newsletters\"]'),
             ('icloud:me@icloud.com', 'ic-1', 'iCloud folder', 'Dan', 500, '', 1, 1, 1, '[\"Ads &- newsletters\"]')",
            [],
        )
        .unwrap();
    }

    let store = Store::open(db.path()).unwrap();
    assert_eq!(store.schema_version().unwrap(), SCHEMA_VERSION as i64);

    let inbox = store.unified_inbox(20).unwrap();
    let keys: Vec<&str> = inbox.iter().map(|t| t.thread_key.as_str()).collect();
    assert_eq!(keys, vec!["t-1", "t-2", "t-4", "ic-1"]);

    let t2 = inbox.iter().find(|t| t.thread_key == "t-2").unwrap();
    assert_eq!(
        t2.tags.labels,
        vec!["Ads & newsletters".to_string(), "Café".to_string()]
    );

    store
        .with_reader(|conn| {
            let m1_labels: String = conn.query_row(
                "SELECT labels_json FROM messages WHERE account_id = 'gmail:me@example.com' AND uid = 1",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(m1_labels, r#"["\\Inbox"]"#);

            let t3_labels: String = conn.query_row(
                "SELECT labels_json FROM threads WHERE account_id = 'gmail:me@example.com' AND thread_key = 't-3'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(t3_labels, r#"["Ads & newsletters"]"#);

            // Non-Gmail account row must not be touched by Gmail label repair.
            let ic_labels: String = conn.query_row(
                "SELECT labels_json FROM messages WHERE account_id = 'icloud:me@icloud.com' AND uid = 1",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(ic_labels, r#"["Ads &- newsletters"]"#);
            Ok(())
        })
        .unwrap();

    store.close().unwrap();
}

#[test]
fn migration_22_unescapes_quoted_envelope_subjects_and_updates_fts5() {
    let db = TempDb::new("migration_22");
    {
        let mut conn = Connection::open(db.path()).unwrap();
        for (idx, sql) in MIGRATIONS.iter().enumerate() {
            let tx = conn.transaction().unwrap();
            tx.execute_batch(sql).unwrap();
            tx.pragma_update(None, "user_version", (idx + 1) as i64)
                .unwrap();
            tx.commit().unwrap();
        }
        conn.pragma_update(None, "user_version", 21).unwrap();
        conn.execute(
            "INSERT INTO accounts(id, kind, email) VALUES ('gmail:me@example.com', 'gmail', 'me@example.com')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages(account_id, mailbox, uid, remote_id, thread_key, subject, from_json, to_json, date, flags_json, labels_json, in_inbox, unread)
             VALUES
             ('gmail:me@example.com', '[Gmail]/All Mail', 1, 'gm-1', 't-1', 'Re: \\\"Quarterly\\\" Review', '{\"name\":\"Ada\",\"address\":\"ada@example.com\"}', '[]', 2000, '[]', '[\"\\\\Inbox\"]', 1, 1),
             ('gmail:me@example.com', '[Gmail]/All Mail', 2, 'gm-2', 't-2', 'Path C:\\temp\\notes', '{\"name\":\"Bob\",\"address\":\"bob@example.com\"}', '[]', 1000, '[]', '[\"\\\\Inbox\"]', 1, 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO threads(account_id, thread_key, subject, from_label, last_date, snippet, unread, count, in_inbox)
             VALUES
             ('gmail:me@example.com', 't-1', 'Re: \\\"Quarterly\\\" Review', 'Ada', 2000, '', 1, 1, 1),
             ('gmail:me@example.com', 't-2', 'Path C:\\temp\\notes', 'Bob', 1000, '', 1, 1, 1)",
            [],
        )
        .unwrap();
    }

    let store = Store::open(db.path()).unwrap();
    assert_eq!(store.schema_version().unwrap(), 22);

    let inbox = store.unified_inbox(10).unwrap();
    assert_eq!(inbox[0].subject, r#"Re: "Quarterly" Review"#);
    assert_eq!(inbox[1].subject, r"Path C:\temp\notes");

    store
        .with_reader(|conn| {
            let msg_subj: String = conn.query_row(
                "SELECT subject FROM messages WHERE account_id = 'gmail:me@example.com' AND uid = 1",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(msg_subj, r#"Re: "Quarterly" Review"#);

            let fts_subj: String = conn.query_row(
                "SELECT subject FROM search WHERE search MATCH 'Quarterly'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(fts_subj, r#"Re: "Quarterly" Review"#);
            Ok(())
        })
        .unwrap();

    store.close().unwrap();
}

#[test]
fn store_flush_checkpoints_wal_without_error() {
    let db = TempDb::new("wal_flush");
    let store = Store::open(db.path()).unwrap();
    store
        .upsert_account("gmail:a@example.com", AccountKind::Gmail, "a@example.com")
        .unwrap();
    store.flush().unwrap();
    store.close().unwrap();
}
