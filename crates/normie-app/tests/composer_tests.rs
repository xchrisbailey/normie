use normie_app::app::{NormieApp, app_spec};
use normie_app::attachments::{AttachmentOpenChooser, AttachmentService};
use normie_core::config::{Appearance, ColorMode};
use normie_core::domain::{Account, AccountKind, AccountStatus};
use normie_core::fake::{FakeSeedOptions, seed_fake_store_if_empty};
use normie_core::store::Store;
use rune::{App, Env, Key, KeyEvent, Mods};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

static SEQ: AtomicUsize = AtomicUsize::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "normie-composer-test-{name}-{}-{id}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn send_text(rt: &mut rune::Runtime<NormieApp>, ch: &str) {
    rt.key(KeyEvent {
        key: Key::Text(ch.to_string()),
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
}

fn send_key(rt: &mut rune::Runtime<NormieApp>, key: Key) {
    rt.key(KeyEvent {
        key,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
}

fn send_cmd_enter(rt: &mut rune::Runtime<NormieApp>) {
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
}

#[test]
fn compose_send_outbox_hold_and_undo_restores_draft_and_unmounts_webview() {
    let tmp = TempDir::new("ui");
    let db = tmp.0.join("test.sqlite");
    let store = Store::open(&db).unwrap();
    seed_fake_store_if_empty(
        &store,
        FakeSeedOptions {
            now_ms: Some(1_700_000_000_000),
            ..FakeSeedOptions::default()
        },
    )
    .unwrap();
    let store_check = store.clone();

    let mut rt = App::new(app_spec(|| unreachable!()))
        .init(move || {
            NormieApp::from_store(store, Appearance::default(), ColorMode::Dark)
                .expect("init NormieApp")
                .with_accounts(vec![Account {
                    id: "fake:me@example.com".to_string(),
                    kind: AccountKind::Fake,
                    email: "me@example.com".to_string(),
                    status: AccountStatus::Connected,
                    identities: Vec::new(),
                }])
        })
        .headless_runtime((1280.0, 820.0), Env::new(true, 2.0));

    rt.frame(0.0);

    // Open Reader first so we also verify Composer unmounts WKWebView NativeView cleanly.
    send_key(&mut rt, Key::Enter);
    assert!(rt.state.reader.is_some());
    assert_eq!(rt.native_views().len(), 1);

    // Pressing 'c' opens pure Rune TextEdit Composer above Reader and unmounts NativeView.
    send_text(&mut rt, "c");
    assert!(rt.state.composer.is_some());
    assert!(rt.state.has_modal_overlay());
    assert!(rt.native_views().is_empty());
    assert!(rt.find("composer-modal").is_some());
    assert!(rt.find("composer-to").is_some());
    assert!(rt.find("composer-subject").is_some());
    assert!(rt.find("composer-body").is_some());

    // Show Cc/Bcc fields
    rt.try_click("composer-copies-btn").unwrap();
    assert!(rt.find("composer-cc").is_some());
    assert!(rt.find("composer-bcc").is_some());

    // Type To, Bcc, Subject, Body via Rune TextEdit
    rt.try_click("composer-to").unwrap();
    for ch in "alice@example.com".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    rt.try_click("composer-bcc").unwrap();
    for ch in "secret@example.com".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    rt.try_click("composer-subject").unwrap();
    for ch in "Hello".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    rt.try_click("composer-body").unwrap();
    for ch in "Hi **Alice**".chars() {
        send_text(&mut rt, &ch.to_string());
    }

    // Send with Cmd+Enter -> queues in Outbox, closes Composer, restores Reader NativeView, shows outbox-toast
    send_cmd_enter(&mut rt);
    assert!(rt.state.composer.is_none());
    assert!(!rt.state.has_modal_overlay());
    assert_eq!(rt.native_views().len(), 1);
    assert!(rt.find("outbox-toast").is_some());
    assert!(rt.find("outbox-undo-btn").is_some());

    let outbox = store_check.list_outbox().unwrap();
    assert_eq!(outbox.len(), 1);
    assert_eq!(outbox[0].message.subject, "Hello");
    assert_eq!(outbox[0].message.body, "Hi **Alice**");
    assert_eq!(outbox[0].message.to[0].address, "alice@example.com");
    assert_eq!(outbox[0].message.bcc[0].address, "secret@example.com");

    // Click Undo within hold window -> cancels Outbox item and reopens draft in Composer
    rt.try_click("outbox-undo-btn").unwrap();
    assert!(store_check.list_outbox().unwrap().is_empty());
    assert!(rt.find("outbox-toast").is_none());
    let reopened = rt.state.composer.as_ref().expect("composer reopened");
    assert_eq!(reopened.to.text, "alice@example.com");
    assert_eq!(reopened.bcc.text, "secret@example.com");
    assert_eq!(reopened.subject.text, "Hello");
    assert_eq!(reopened.body.text, "Hi **Alice**");
    assert!(rt.native_views().is_empty());

    // Escape closes Composer cleanly
    send_key(&mut rt, Key::Escape);
    assert!(rt.state.composer.is_none());
    assert_eq!(rt.native_views().len(), 1);
}

#[test]
fn composer_debounced_draft_autosave_resume_from_palette_send_cleanup_and_discard() {
    let tmp = TempDir::new("drafts");
    let db = tmp.0.join("test.sqlite");
    let store = Store::open(&db).unwrap();
    seed_fake_store_if_empty(
        &store,
        FakeSeedOptions {
            now_ms: Some(1_700_000_000_000),
            ..FakeSeedOptions::default()
        },
    )
    .unwrap();
    let store_check = store.clone();

    let mut rt = App::new(app_spec(|| unreachable!()))
        .init(move || {
            NormieApp::from_store(store, Appearance::default(), ColorMode::Dark)
                .expect("init NormieApp")
                .with_accounts(vec![Account {
                    id: "fake:me@example.com".to_string(),
                    kind: AccountKind::Fake,
                    email: "me@example.com".to_string(),
                    status: AccountStatus::Connected,
                    identities: Vec::new(),
                }])
                .with_draft_save_ms(800)
        })
        .headless_runtime((1280.0, 820.0), Env::new(true, 2.0));

    rt.frame(0.0);

    // Open Composer and type without advancing past debounce -> nothing saved yet
    send_text(&mut rt, "c");
    assert!(store_check.list_drafts().unwrap().is_empty());

    rt.try_click("composer-to").unwrap();
    for ch in "bob@example.com".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    rt.try_click("composer-subject").unwrap();
    for ch in "Draft Alpha".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    assert!(
        store_check.list_drafts().unwrap().is_empty(),
        "draft must not save synchronously on every keystroke before debounce expires"
    );

    // Advance past 800ms debounce -> autosaves once to SQLite
    rt.frame(0.9);
    let drafts = store_check.list_drafts().unwrap();
    assert_eq!(drafts.len(), 1);
    assert_eq!(drafts[0].subject, "Draft Alpha");
    assert_eq!(drafts[0].to, "bob@example.com");
    let draft_id = drafts[0].id;

    // Type body and press Escape immediately -> flushes dirty edit to same draft row
    rt.try_click("composer-body").unwrap();
    for ch in "Saved on close".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    send_key(&mut rt, Key::Escape);
    assert!(rt.state.composer.is_none());

    let drafts_after_close = store_check.list_drafts().unwrap();
    assert_eq!(drafts_after_close.len(), 1);
    assert_eq!(drafts_after_close[0].id, draft_id);
    let saved = store_check.get_draft(draft_id).unwrap().unwrap();
    assert_eq!(saved.body, "Saved on close");

    // Reopen saved draft from Command Palette
    rt.key(KeyEvent {
        key: Key::Command('k'),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.palette.open);
    for ch in "Draft Alpha".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    let palette_item_key = format!("palette-item-draft:{draft_id}");
    assert!(
        rt.find(&palette_item_key).is_some(),
        "saved draft must appear in Command Palette"
    );
    rt.try_click(&palette_item_key).unwrap();
    let resumed = rt.state.composer.as_ref().expect("draft reopened");
    assert_eq!(resumed.draft_id, Some(draft_id));
    assert_eq!(resumed.to.text, "bob@example.com");
    assert_eq!(resumed.subject.text, "Draft Alpha");
    assert_eq!(resumed.body.text, "Saved on close");

    // Sending deletes the local draft and queues Outbox
    send_cmd_enter(&mut rt);
    assert!(rt.state.composer.is_none());
    assert!(store_check.list_drafts().unwrap().is_empty());
    assert_eq!(store_check.list_outbox().unwrap().len(), 1);
    rt.try_click("outbox-undo-btn").unwrap();
    send_key(&mut rt, Key::Escape);
    // Closing undone message saved a fresh draft; now reopen and discard it via Discard button
    let drafts_for_discard = store_check.list_drafts().unwrap();
    assert_eq!(drafts_for_discard.len(), 1);
    let discard_id = drafts_for_discard[0].id;
    assert!(rt.state.open_draft(discard_id, None));
    rt.frame(1.0 / 60.0);
    rt.try_click("composer-discard-btn").unwrap();
    assert!(rt.state.composer.is_none());
    assert!(store_check.list_drafts().unwrap().is_empty());
}

struct StubOpenChooser {
    paths: Vec<PathBuf>,
}

impl AttachmentOpenChooser for StubOpenChooser {
    fn choose_open_paths(&self, _default_dir: Option<&Path>) -> Result<Vec<PathBuf>, String> {
        Ok(self.paths.clone())
    }
}

#[test]
fn composer_attaches_via_picker_and_drag_drop_displays_removes_persists_and_sends() {
    use base64::Engine as _;

    let tmp = TempDir::new("attachments");
    let db = tmp.0.join("test.sqlite");
    let txt_path = tmp.0.join("notes.txt");
    let png_path = tmp.0.join("photo.png");
    let txt_bytes = b"hello attachment text";
    let png_bytes = b"\x89PNG\r\n\x1a\nfake-png-bytes";
    std::fs::write(&txt_path, txt_bytes).unwrap();
    std::fs::write(&png_path, png_bytes).unwrap();

    let store = Store::open(&db).unwrap();
    seed_fake_store_if_empty(
        &store,
        FakeSeedOptions {
            now_ms: Some(1_700_000_000_000),
            ..FakeSeedOptions::default()
        },
    )
    .unwrap();
    let store_check = store.clone();
    let chooser = Arc::new(StubOpenChooser {
        paths: vec![txt_path.clone()],
    });

    let mut rt = App::new(app_spec(|| unreachable!()))
        .init(move || {
            NormieApp::from_store(store, Appearance::default(), ColorMode::Dark)
                .expect("init NormieApp")
                .with_accounts(vec![Account {
                    id: "fake:me@example.com".to_string(),
                    kind: AccountKind::Fake,
                    email: "me@example.com".to_string(),
                    status: AccountStatus::Connected,
                    identities: Vec::new(),
                }])
                .with_attachment_service(AttachmentService::default().with_open_chooser(chooser))
        })
        .headless_runtime((1280.0, 820.0), Env::new(true, 2.0));

    rt.frame(0.0);
    send_text(&mut rt, "c");

    // 1. Attach via native picker trait (clicking composer-attach-btn)
    rt.try_click("composer-attach-btn").unwrap();
    assert!(rt.find("composer-attachments").is_some());
    assert!(rt.find("composer-attachment-0").is_some());
    assert_eq!(rt.state.composer.as_ref().unwrap().attachments.len(), 1);
    assert_eq!(
        rt.state.composer.as_ref().unwrap().attachments[0].filename,
        "notes.txt"
    );

    // 2. Attach via Rune drag-and-drop onto composer-modal (hover then drop)
    let drop_pt = rt.find("composer-modal").expect("composer-modal");
    rt.drag_files(vec![png_path.clone()], Some(drop_pt));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.composer.as_ref().unwrap().drop_hover);
    assert!(rt.find("composer-drop-hint").is_some());
    rt.drop_files(vec![png_path.clone()], Some(drop_pt));
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.composer.as_ref().unwrap().drop_hover);
    assert_eq!(rt.state.composer.as_ref().unwrap().attachments.len(), 2);
    assert!(rt.find("composer-attachment-1").is_some());

    // 3. Remove first attachment (notes.txt) via UI remove button
    rt.try_click("composer-attachment-remove-0").unwrap();
    assert_eq!(rt.state.composer.as_ref().unwrap().attachments.len(), 1);
    assert_eq!(
        rt.state.composer.as_ref().unwrap().attachments[0].filename,
        "photo.png"
    );
    assert!(rt.find("composer-attachment-1").is_none());

    // 4. Fill recipient & subject, close to persist draft, reopen, and verify attachment survived
    rt.try_click("composer-to").unwrap();
    for ch in "alice@example.com".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    rt.try_click("composer-subject").unwrap();
    for ch in "With Attachment".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    send_key(&mut rt, Key::Escape);
    let drafts = store_check.list_drafts().unwrap();
    assert_eq!(drafts.len(), 1);
    assert!(rt.state.open_draft(drafts[0].id, None));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.composer.as_ref().unwrap().attachments.len(), 1);

    // 5. Send via Cmd+Enter -> Outbox item carries the MIME attachment payload
    send_cmd_enter(&mut rt);
    let outbox = store_check.list_outbox().unwrap();
    assert_eq!(outbox.len(), 1);
    assert_eq!(outbox[0].message.attachments.len(), 1);
    let sent_att = &outbox[0].message.attachments[0];
    assert_eq!(sent_att.filename, "photo.png");
    assert_eq!(sent_att.content_type, "image/png");
    assert_eq!(
        base64::engine::general_purpose::STANDARD
            .decode(&sent_att.content_base64)
            .unwrap(),
        png_bytes
    );
    assert_eq!(
        sent_att.path.as_deref(),
        Some(png_path.to_string_lossy().as_ref())
    );
    assert_eq!(sent_att.size_bytes, Some(png_bytes.len() as u64));
}
