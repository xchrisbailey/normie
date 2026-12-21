use normie_core::domain::ThreadMessage;
use normie_core::fake::{FakeSeedOptions, seed_fake_store_if_empty};
use normie_core::reader_cache::{
    PreparedThread, READER_CACHE_CAPACITY, ReaderCache, ReaderPrefetcher,
};
use normie_core::store::Store;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

static NEXT_ID: AtomicUsize = AtomicUsize::new(1);

struct TempDb(PathBuf);

impl TempDb {
    fn new(name: &str) -> Self {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "normie-reader-cache-{name}-{}-{id}.sqlite",
            std::process::id()
        ));
        Self(path)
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

fn make_doc(i: usize, sender: &str) -> PreparedThread {
    let msg = ThreadMessage {
        id: i as i64,
        from: Some(normie_core::domain::Address {
            name: Some(format!("Sender {i}")),
            address: sender.to_string(),
        }),
        to: Vec::new(),
        date: 1_700_000_000_000 + i as i64,
        subject: format!("Subject {i}"),
        text: Some(format!("Plain {i}")),
        html: Some(format!(
            "<p>Hello {i}</p><script>alert({i})</script><img src=\"https://cdn.example/{i}.png\">"
        )),
        images_allowed: false,
        attachments: Vec::new(),
    };
    PreparedThread::from_messages(
        "fake:me@example.com",
        format!("t-{i}"),
        format!("Subject {i}"),
        vec![msg],
    )
}

#[test]
fn lru_cache_evicts_least_recently_used_at_32_threads() {
    assert_eq!(READER_CACHE_CAPACITY, 32);
    let mut cache = ReaderCache::new();
    assert_eq!(cache.capacity(), 32);

    for i in 0..32 {
        cache.insert(make_doc(i, &format!("s{i}@example.com")));
    }
    assert_eq!(cache.len(), 32);

    // Touch thread 0 so it becomes MRU; thread 1 is now LRU.
    let hit0 = cache.get(&normie_core::domain::thread_row_key(
        "fake:me@example.com",
        "t-0",
    ));
    assert!(hit0.is_some());
    assert!(
        !hit0.unwrap().messages[0]
            .sanitized_blocked
            .as_ref()
            .unwrap()
            .html
            .contains("<script")
    );

    // Insert 33rd thread: should evict t-1, keep t-0 and t-32.
    cache.insert(make_doc(32, "s32@example.com"));
    assert_eq!(cache.len(), 32);
    assert!(cache.contains(&normie_core::domain::thread_row_key(
        "fake:me@example.com",
        "t-0"
    )));
    assert!(!cache.contains(&normie_core::domain::thread_row_key(
        "fake:me@example.com",
        "t-1"
    )));
    assert!(cache.contains(&normie_core::domain::thread_row_key(
        "fake:me@example.com",
        "t-32"
    )));

    // Invalidate by sender removes matching threads case-insensitively.
    let removed = cache.invalidate_sender("S32@EXAMPLE.COM");
    assert_eq!(removed, 1);
    assert!(!cache.contains(&normie_core::domain::thread_row_key(
        "fake:me@example.com",
        "t-32"
    )));
}

#[test]
fn prefetcher_loads_adjacent_threads_in_background_and_respects_sender_allowlist() {
    let db = TempDb::new("prefetch");
    let store = Store::open(&db.0).unwrap();
    seed_fake_store_if_empty(
        &store,
        FakeSeedOptions {
            now_ms: Some(1_700_000_000_000),
            ..FakeSeedOptions::default()
        },
    )
    .unwrap();

    let rows = store.unified_inbox(50).unwrap();
    assert!(rows.len() >= 5);

    let prefetcher = ReaderPrefetcher::new(store.clone());
    let (tx, rx) = mpsc::channel::<String>();
    prefetcher.set_on_ready(Arc::new(move |key| {
        let _ = tx.send(key.to_string());
    }));

    // Selection at index 1 with radius 1 should prefetch rows 1, 2, 0.
    prefetcher.prefetch_adjacent(&rows, 1, 1);

    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while prefetcher.cache_len() < 3 && std::time::Instant::now() < deadline {
        let _ = rx.recv_timeout(Duration::from_millis(50));
    }

    assert!(prefetcher.get(&rows[0].key).is_some());
    assert!(prefetcher.get(&rows[1].key).is_some());
    assert!(prefetcher.get(&rows[2].key).is_some());

    // The Normie Weekly (row 0) should have pre-sanitized HTML with blocked remote pixel and stripped <script>.
    let mut weekly = prefetcher.get(&rows[0].key).unwrap();
    let msg = &mut weekly.messages[0];
    assert!(!msg.images_allowed_by_sender);
    assert_eq!(msg.remote_image_count(), 1);
    let sanitized = msg.sanitized_html(false).unwrap();
    assert!(!sanitized.html.contains("<script"));
    assert!(!sanitized.html.contains("tracker.example"));

    // Allow sender permanently in SQLite, invalidate sender in cache, and re-open.
    store.allow_images_from("WEEKLY@EXAMPLE.COM").unwrap();
    assert!(store.is_image_sender_allowed("weekly@example.com").unwrap());
    prefetcher.invalidate_sender("weekly@example.com");
    assert!(!prefetcher.contains(&rows[0].key));

    let mut reloaded = prefetcher
        .open_sync(&rows[0].account_id, &rows[0].thread_key, &rows[0].subject)
        .unwrap();
    assert!(reloaded.messages[0].images_allowed_by_sender);
    let html_allowed = reloaded.messages[0].sanitized_html(false).unwrap();
    assert!(html_allowed.html.contains("tracker.example"));
}

#[test]
fn prefetcher_does_not_cache_pending_body_threads_and_serves_body_once_stored() {
    use normie_core::domain::{
        AccountKind, Address, Mailbox, MailboxRole, RemoteHeader, SyncState,
    };
    use normie_core::store::{ApplyChangesBatch, BodyInput};

    let db = TempDb::new("pending-body");
    let store = Store::open(&db.0).unwrap();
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
            &[Mailbox {
                path: "[Gmail]/All Mail".to_string(),
                role: Some(MailboxRole::All),
            }],
        )
        .unwrap();

    store
        .apply_changes(
            acct,
            "[Gmail]/All Mail",
            &ApplyChangesBatch {
                state: Some(SyncState {
                    uid_validity: "1".to_string(),
                    uid_next: 2,
                    highest_modseq: Some("10".to_string()),
                }),
                reset: true,
                headers: vec![RemoteHeader {
                    uid: 101,
                    remote_id: "gm-101".to_string(),
                    thread_id: Some("thr-pending".to_string()),
                    message_id: Some("<pending-101@example.com>".to_string()),
                    in_reply_to: None,
                    references: None,
                    subject: "Pending Body Subject".to_string(),
                    from: Some(Address {
                        name: Some("Ada".to_string()),
                        address: "ada@example.com".to_string(),
                    }),
                    to: vec![Address {
                        name: None,
                        address: "me@example.com".to_string(),
                    }],
                    date: 1_700_000_000_000,
                    flags: vec![],
                    labels: vec!["\\Inbox".to_string()],
                    is_list: Some(false),
                }],
                flag_changes: vec![],
                vanished: vec![],
            },
            1_700_000_001_000,
        )
        .unwrap();

    let rows = store.unified_inbox(50).unwrap();
    assert_eq!(rows.len(), 1);
    let thread_key = rows[0].thread_key.clone();

    let prefetcher = ReaderPrefetcher::new(store.clone());

    // 1. Open while body has not been downloaded yet: returns placeholder without text/html.
    let pending_doc = prefetcher
        .open_sync(acct, &thread_key, "Pending Body Subject")
        .unwrap();
    assert_eq!(pending_doc.messages.len(), 1);
    assert!(pending_doc.messages[0].text.is_none());
    assert!(pending_doc.messages[0].raw_html.is_none());

    // Also drive background prefetch while header-only.
    prefetcher.prefetch_adjacent(&rows, 0, 1);
    std::thread::sleep(Duration::from_millis(80));

    // 2. Body download completes and persists to SQLite.
    let raw = b"From: Ada <ada@example.com>\r\nSubject: Pending Body Subject\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nDownloaded body content.\r\n".to_vec();
    store
        .put_bodies(
            acct,
            "[Gmail]/All Mail",
            &[BodyInput {
                uid: 101,
                raw,
                text: "Downloaded body content.".to_string(),
            }],
        )
        .unwrap();

    // 3. Subsequent open_sync must see the downloaded body, not a stale bodyless cache entry.
    let loaded_doc = prefetcher
        .open_sync(acct, &thread_key, "Pending Body Subject")
        .unwrap();
    assert_eq!(loaded_doc.messages.len(), 1);
    assert_eq!(
        loaded_doc.messages[0].text.as_deref(),
        Some("Downloaded body content.")
    );
}
