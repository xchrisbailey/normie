use normie_app::app::NormieApp;
use normie_app::attachments::{
    AttachmentOpener, AttachmentSaveChooser, AttachmentService, is_risky_filename, safe_filename,
};
use normie_core::config::{Appearance, ColorMode};
use normie_core::domain::AccountKind;
use normie_core::store::Store;
use normie_sync::provider::{FakeMailProvider, MailProvider};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

static TEST_SEQ: AtomicUsize = AtomicUsize::new(1);

struct TempDir {
    dir: PathBuf,
}

impl TempDir {
    fn new(name: &str) -> Self {
        let id = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "normie-attachment-test-{name}-{}-{id}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        Self { dir }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[derive(Default)]
struct RecordingOpener {
    opened: Mutex<Vec<(PathBuf, Vec<u8>)>>,
}

impl AttachmentOpener for RecordingOpener {
    fn open_file(&self, path: &Path) -> Result<(), String> {
        let bytes = std::fs::read(path).map_err(|e| format!("read opened file: {e}"))?;
        self.opened
            .lock()
            .unwrap()
            .push((path.to_path_buf(), bytes));
        Ok(())
    }
}

struct FixedSaveChooser {
    dest: Option<PathBuf>,
    seen_suggested: Mutex<Vec<String>>,
}

impl AttachmentSaveChooser for FixedSaveChooser {
    fn choose_save_path(
        &self,
        suggested_filename: &str,
        _default_dir: Option<&Path>,
    ) -> Result<Option<PathBuf>, String> {
        self.seen_suggested
            .lock()
            .unwrap()
            .push(suggested_filename.to_string());
        Ok(self.dest.clone())
    }
}

#[test]
fn sanitizes_untrusted_attachment_filenames_and_flags_executables() {
    assert_eq!(safe_filename("../../etc/passwd"), "passwd");
    assert_eq!(safe_filename(r"C:\evil\..\payload.txt"), "payload.txt");
    assert_eq!(
        safe_filename("...hidden\x00file:*.txt"),
        "hidden_file__.txt"
    );
    assert_eq!(safe_filename("   ...  "), "attachment");

    let long_name = format!("{}.pdf", "a".repeat(160));
    let shortened = safe_filename(&long_name);
    assert!(shortened.len() <= 120);
    assert!(shortened.ends_with(".pdf"));

    assert!(is_risky_filename("installer.pkg"));
    assert!(is_risky_filename("run.command"));
    assert!(is_risky_filename("Evil.SH"));
    assert!(!is_risky_filename("report.pdf"));
    assert!(!is_risky_filename("agenda.txt"));
}

#[test]
fn reader_attachment_open_and_save_fetch_on_demand_and_enforce_safety() {
    let tmp = TempDir::new("roundtrip");
    let db = tmp.dir.join("test.sqlite");
    let store = Store::open(&db).unwrap();
    store
        .upsert_account("gmail:me@example.com", AccountKind::Gmail, "me@example.com")
        .unwrap();

    let safe_b64 = "SGVsbG8gZnJvbSBBdHRhY2htZW50IQ=="; // "Hello from Attachment!"
    let risky_b64 = "IyEvYmluL3NoCmVjaG8gaGkK"; // "#!/bin/sh\necho hi\n"
    let raw_mime = format!(
        "From: Ada <ada@example.com>\r\n\
         To: Me <me@example.com>\r\n\
         Subject: Remote Attachments\r\n\
         MIME-Version: 1.0\r\n\
         Content-Type: multipart/mixed; boundary=\"mix\"\r\n\
         \r\n\
         --mix\r\n\
         Content-Type: text/plain; charset=\"utf-8\"\r\n\
         \r\n\
         Body text\r\n\
         --mix\r\n\
         Content-Type: text/plain; name=\"../../notes:v1?.txt\"\r\n\
         Content-Transfer-Encoding: base64\r\n\
         Content-Disposition: attachment; filename=\"../../notes:v1?.txt\"\r\n\
         \r\n\
         {safe_b64}\r\n\
         --mix\r\n\
         Content-Type: application/x-sh; name=\"evil.sh\"\r\n\
         Content-Transfer-Encoding: base64\r\n\
         Content-Disposition: attachment; filename=\"evil.sh\"\r\n\
         \r\n\
         {risky_b64}\r\n\
         --mix--\r\n"
    )
    .into_bytes();

    // Seed header + metadata without bodies.raw so MailProvider fetch_bodies is exercised on demand.
    let msg_id = store
        .with_writer_for_test(|conn| {
            conn.execute(
                "INSERT INTO threads(account_id, thread_key, subject, from_label, last_date, snippet, unread, count, in_inbox)
                 VALUES ('gmail:me@example.com', 't-att', 'Remote Attachments', 'Ada', 1000, 'Body text', 1, 1, 1)",
                [],
            )?;
            conn.execute(
                "INSERT INTO messages(account_id, mailbox, uid, remote_id, thread_key, subject, from_json, to_json, date, flags_json, labels_json, in_inbox, unread, has_body)
                 VALUES ('gmail:me@example.com', '[Gmail]/All Mail', 501, 'gm-501', 't-att', 'Remote Attachments', '{\"address\":\"ada@example.com\"}', '[]', 1000, '[]', '[]', 1, 1, 0)",
                [],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .unwrap();

    let provider = FakeMailProvider::gmail("me@example.com")
        .with_account_id("gmail:me@example.com")
        .with_raw_message("[Gmail]/All Mail", 501, raw_mime);
    let providers: Vec<Box<dyn MailProvider>> = vec![Box::new(provider)];

    let opener = Arc::new(RecordingOpener::default());
    let saved_dest = tmp.dir.join("saved-evil.sh");
    let chooser = Arc::new(FixedSaveChooser {
        dest: Some(saved_dest.clone()),
        seen_suggested: Mutex::new(Vec::new()),
    });

    let service = AttachmentService::new(opener.clone(), chooser.clone())
        .with_temp_root(tmp.dir.join("tmp-open"));

    let mut app = NormieApp::from_store_with_providers(
        store.clone(),
        providers,
        Appearance::default(),
        ColorMode::Dark,
    )
    .unwrap()
    .with_attachment_service(service);

    assert!(app.open_thread_at(0, None));

    // 1. Open safe attachment (index 0): triggers on-demand MailProvider fetch, caches locally,
    // sanitizes filename against traversal, and invokes opener on temp file.
    app.handle_reader_attachment("open", msg_id, 0);
    {
        let opened = opener.opened.lock().unwrap();
        assert_eq!(opened.len(), 1);
        assert_eq!(
            opened[0].0.file_name().and_then(|s| s.to_str()),
            Some("notes_v1_.txt")
        );
        assert_eq!(opened[0].1, b"Hello from Attachment!");
    }
    assert!(store.message_raw_bytes(msg_id).unwrap().is_some());

    // 2. Open risky executable attachment (index 1): must be refused!
    app.handle_reader_attachment("open", msg_id, 1);
    assert_eq!(opener.opened.lock().unwrap().len(), 1);
    let note = app
        .reader
        .as_ref()
        .and_then(|r| r.status_note.as_deref())
        .unwrap_or("");
    assert!(note.contains("could run code"), "unexpected note: {note}");

    // 3. Save risky executable attachment (index 1): saving is allowed and writes exact bytes.
    app.handle_reader_attachment("save", msg_id, 1);
    assert_eq!(
        chooser.seen_suggested.lock().unwrap().as_slice(),
        ["evil.sh"]
    );
    assert_eq!(std::fs::read(&saved_dest).unwrap(), b"#!/bin/sh\necho hi\n");
}

#[test]
fn reader_attachment_resolves_and_caches_missing_raw_via_wired_fetcher_when_providers_empty() {
    use normie_app::attachments::RawMessageFetcher;

    let tmp = TempDir::new("wired_fetcher");
    let db = tmp.dir.join("test.sqlite");
    let store = Store::open(&db).unwrap();
    store
        .upsert_account("imap:ada@example.com", AccountKind::Imap, "ada@example.com")
        .unwrap();

    let payload_b64 = "SGVsbG8gdmlhIGZldGNoZXIh"; // "Hello via fetcher!"
    let raw_mime = format!(
        "From: Ada <ada@example.com>\r\n\
         To: Me <me@example.com>\r\n\
         Subject: Wired Fetcher\r\n\
         MIME-Version: 1.0\r\n\
         Content-Type: multipart/mixed; boundary=\"mix\"\r\n\
         \r\n\
         --mix\r\n\
         Content-Type: text/plain; charset=\"utf-8\"\r\n\
         \r\n\
         Body text\r\n\
         --mix\r\n\
         Content-Type: text/plain; name=\"hello.txt\"\r\n\
         Content-Transfer-Encoding: base64\r\n\
         Content-Disposition: attachment; filename=\"hello.txt\"\r\n\
         \r\n\
         {payload_b64}\r\n\
         --mix--\r\n"
    )
    .into_bytes();

    let msg_id = store
        .with_writer_for_test(|conn| {
            conn.execute(
                "INSERT INTO threads(account_id, thread_key, subject, from_label, last_date, snippet, unread, count, in_inbox)
                 VALUES ('imap:ada@example.com', 't-wf', 'Wired Fetcher', 'Ada', 1000, 'Body text', 1, 1, 1)",
                [],
            )?;
            conn.execute(
                "INSERT INTO messages(account_id, mailbox, uid, remote_id, thread_key, subject, from_json, to_json, date, flags_json, labels_json, in_inbox, unread, has_body)
                 VALUES ('imap:ada@example.com', 'INBOX', 77, 'im-77', 't-wf', 'Wired Fetcher', '{\"address\":\"ada@example.com\"}', '[]', 1000, '[]', '[]', 1, 1, 0)",
                [],
            )?;
            Ok(conn.last_insert_rowid())
        })
        .unwrap();

    let opener = Arc::new(RecordingOpener::default());
    let chooser = Arc::new(FixedSaveChooser {
        dest: None,
        seen_suggested: Mutex::new(Vec::new()),
    });
    let service =
        AttachmentService::new(opener.clone(), chooser).with_temp_root(tmp.dir.join("tmp-open"));

    let fetch_calls = Arc::new(AtomicUsize::new(0));
    let fetch_calls_c = Arc::clone(&fetch_calls);
    let raw_clone = raw_mime.clone();
    let fetcher: RawMessageFetcher = Arc::new(move |account_id, mailbox, uid| {
        assert_eq!(account_id, "imap:ada@example.com");
        assert_eq!(mailbox, "INBOX");
        assert_eq!(uid, 77);
        fetch_calls_c.fetch_add(1, Ordering::Relaxed);
        Ok(Some(raw_clone.clone()))
    });

    // Empty providers slice (live app mode) + wired fetcher via NormieApp::with_attachment_fetcher
    let mut app = NormieApp::from_store_with_providers(
        store.clone(),
        Vec::new(),
        Appearance::default(),
        ColorMode::Dark,
    )
    .unwrap()
    .with_attachment_service(service)
    .with_attachment_fetcher(fetcher);

    assert!(app.open_thread_at(0, None));
    app.handle_reader_attachment("open", msg_id, 0);

    assert_eq!(fetch_calls.load(Ordering::Relaxed), 1);
    {
        let opened = opener.opened.lock().unwrap();
        assert_eq!(opened.len(), 1);
        assert_eq!(
            opened[0].0.file_name().and_then(|s| s.to_str()),
            Some("hello.txt")
        );
        assert_eq!(opened[0].1, b"Hello via fetcher!");
    }
    // Cached in SQLite bodies.raw so a second open doesn't re-fetch remotely
    assert!(store.message_raw_bytes(msg_id).unwrap().is_some());
    app.handle_reader_attachment("open", msg_id, 0);
    assert_eq!(fetch_calls.load(Ordering::Relaxed), 1);
}
