use normie_core::domain::{AccountKind, OutboxState};
use normie_core::store::migrations::{MIGRATIONS, SchemaError};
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
    assert_eq!(store.schema_version().unwrap(), 20);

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
        conn.pragma_update(None, "user_version", 21).unwrap();
    }

    let err = Store::open(db.path()).expect_err("must refuse future schema version");
    assert!(
        matches!(
            err,
            StoreError::Schema(SchemaError::FutureSchemaVersion {
                stored: 21,
                supported: 20,
            })
        ),
        "unexpected error: {err:?}"
    );

    let conn = Connection::open(db.path()).unwrap();
    let stored: i64 = conn
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(stored, 21);
}

#[test]
fn resets_interrupted_outbox_rows_from_sending_to_queued_on_startup() {
    let db = TempDb::new("outbox");
    {
        let store = Store::open(db.path()).unwrap();
        store
            .with_writer_for_test(|conn| {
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
        .with_writer_for_test(|conn| {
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
        .with_writer_for_test(|conn| {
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
    assert_eq!(store.schema_version().unwrap(), 20);

    // Migration 4 should have backfilled starred = 1 from \\Flagged
    let rows = store.unified_inbox(10).unwrap();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].starred);

    // Migration 20 FTS5 triggers should index newly inserted messages
    store
        .with_writer_for_test(|conn| {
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
