use normie_app::app::{NormieApp, app_spec};
use normie_app::attachments::{AttachmentOpenChooser, AttachmentService};
use normie_core::config::{Appearance, ColorMode};
use normie_core::domain::{
    Account, AccountKind, AccountStatus, Address, ChangeSet, Identity, Mailbox, MailboxRole,
    RemoteHeader, SyncState,
};
use normie_core::fake::{FakeSeedOptions, seed_fake_store_if_empty};
use normie_core::store::{ApplyChangesBatch, BodyInput, Store};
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

#[test]
fn reply_reply_all_forward_auto_select_secondary_identity_and_switch_in_composer() {
    let tmp = TempDir::new("reply-flow");
    let db = tmp.0.join("test.sqlite");
    let store = Store::open(&db).unwrap();
    let acct_id = "gmail:me@example.com";
    store
        .upsert_account(acct_id, AccountKind::Gmail, "me@example.com")
        .unwrap();
    store
        .set_identities(
            acct_id,
            &["me@example.com".to_string(), "work@example.com".to_string()],
        )
        .unwrap();
    store
        .set_mailboxes(
            acct_id,
            &[Mailbox {
                path: "[Gmail]/All Mail".to_string(),
                role: Some(MailboxRole::All),
            }],
        )
        .unwrap();

    let raw = concat!(
        "From: Ada Lovelace <ada@example.com>\r\n",
        "Reply-To: Ada Replies <replies@example.com>\r\n",
        "To: Chris Work <work@example.com>, Bob <bob@example.com>\r\n",
        "Cc: Primary <me@example.com>, Carol <carol@example.com>\r\n",
        "Subject: Spec Review\r\n",
        "Message-ID: <msg-2@example.com>\r\n",
        "References: <msg-1@example.com>\r\n",
        "Date: Tue, 14 Nov 2023 22:13:20 +0000\r\n",
        "MIME-Version: 1.0\r\n",
        "Content-Type: multipart/mixed; boundary=\"m\"\r\n",
        "\r\n",
        "--m\r\n",
        "Content-Type: text/plain; charset=utf-8\r\n",
        "\r\n",
        "Original message body.\r\n",
        "--m\r\n",
        "Content-Type: text/plain; name=\"brief.txt\"\r\n",
        "Content-Disposition: attachment; filename=\"brief.txt\"\r\n",
        "\r\n",
        "brief\r\n",
        "--m--\r\n"
    );

    let batch = ApplyChangesBatch {
        state: Some(SyncState {
            uid_validity: "1".to_string(),
            uid_next: 2,
            highest_modseq: None,
        }),
        reset: true,
        headers: vec![RemoteHeader {
            uid: 1,
            remote_id: "gm-1".to_string(),
            thread_id: Some("th-1".to_string()),
            message_id: Some("<msg-2@example.com>".to_string()),
            in_reply_to: Some("<msg-1@example.com>".to_string()),
            references: Some(vec!["<msg-1@example.com>".to_string()]),
            subject: "Spec Review".to_string(),
            from: Some(Address {
                name: Some("Ada Lovelace".to_string()),
                address: "ada@example.com".to_string(),
            }),
            to: vec![
                Address {
                    name: Some("Chris Work".to_string()),
                    address: "work@example.com".to_string(),
                },
                Address {
                    name: Some("Bob".to_string()),
                    address: "bob@example.com".to_string(),
                },
            ],
            date: 1_700_000_000_000,
            flags: vec![],
            labels: vec!["\\Inbox".to_string()],
            is_list: Some(false),
        }],
        flag_changes: vec![],
        vanished: vec![],
    };
    let _ = ChangeSet {
        state: batch.state.clone().unwrap(),
        reset: true,
        headers: vec![],
        flag_changes: vec![],
        vanished: vec![],
    };
    store
        .apply_changes(acct_id, "[Gmail]/All Mail", &batch, 1_700_000_000_000)
        .unwrap();
    store
        .put_bodies(
            acct_id,
            "[Gmail]/All Mail",
            &[BodyInput {
                uid: 1,
                raw: raw.as_bytes().to_vec(),
                text: "Original message body.".to_string(),
            }],
        )
        .unwrap();
    let store_check = store.clone();

    let mut rt = App::new(app_spec(|| unreachable!()))
        .init(move || {
            NormieApp::from_store(store, Appearance::default(), ColorMode::Dark)
                .expect("init NormieApp")
                .with_accounts(vec![Account {
                    id: acct_id.to_string(),
                    kind: AccountKind::Gmail,
                    email: "me@example.com".to_string(),
                    status: AccountStatus::Connected,
                    identities: vec![
                        Identity {
                            account_id: acct_id.to_string(),
                            address: "me@example.com".to_string(),
                            name: Some("Chris Primary".to_string()),
                        },
                        Identity {
                            account_id: acct_id.to_string(),
                            address: "work@example.com".to_string(),
                            name: Some("Chris Work".to_string()),
                        },
                    ],
                }])
        })
        .headless_runtime((1280.0, 820.0), Env::new(true, 2.0));

    rt.frame(0.0);

    // 1. Reply ('r') auto-selects secondary Identity (work@example.com), uses Reply-To, sets threading headers, and puts caret at 0.
    send_text(&mut rt, "r");
    {
        let c = rt.state.composer.as_ref().expect("reply composer");
        assert_eq!(c.title, "Reply");
        assert_eq!(c.from.address, "work@example.com");
        assert_eq!(c.from.name.as_deref(), Some("Chris Work"));
        assert_eq!(c.to.text, "Ada Replies <replies@example.com>");
        assert_eq!(c.subject.text, "Re: Spec Review");
        assert_eq!(c.in_reply_to.as_deref(), Some("<msg-2@example.com>"));
        assert_eq!(
            c.references.as_deref(),
            Some(
                [
                    "<msg-1@example.com>".to_string(),
                    "<msg-2@example.com>".to_string()
                ]
                .as_slice()
            )
        );
        assert!(c.body.text.contains("> Original message body."));
        assert_eq!(c.body.focus, 0);
    }

    // Typing inserts above the quoted block.
    send_text(&mut rt, "L");
    send_text(&mut rt, "G");
    send_text(&mut rt, "T");
    send_text(&mut rt, "M");
    assert!(
        rt.state
            .composer
            .as_ref()
            .unwrap()
            .body
            .text
            .starts_with("LGTM\n\nOn ")
    );

    // Switch Identity manually using the Composer Identity picker.
    rt.try_click("composer-from-btn").unwrap();
    assert!(rt.find("composer-identity-picker").is_some());
    rt.try_click("composer-identity-option-0").unwrap();
    assert!(rt.find("composer-identity-picker").is_none());
    assert_eq!(
        rt.state.composer.as_ref().unwrap().from.address,
        "me@example.com"
    );

    send_cmd_enter(&mut rt);
    let outbox = store_check.list_outbox().unwrap();
    assert_eq!(outbox.len(), 1);
    assert_eq!(outbox[0].message.from.address, "me@example.com");
    assert_eq!(
        outbox[0].message.in_reply_to.as_deref(),
        Some("<msg-2@example.com>")
    );
    assert_eq!(
        outbox[0].message.references.as_deref(),
        Some(
            [
                "<msg-1@example.com>".to_string(),
                "<msg-2@example.com>".to_string()
            ]
            .as_slice()
        )
    );

    // 2. Reply All ('a') includes To + Cc minus all owned Identities (me@ and work@).
    send_text(&mut rt, "a");
    {
        let c = rt.state.composer.as_ref().expect("reply all composer");
        assert_eq!(c.title, "Reply All");
        assert_eq!(c.from.address, "work@example.com");
        assert_eq!(
            c.to.text,
            "Ada Replies <replies@example.com>, Bob <bob@example.com>"
        );
        assert_eq!(c.cc.text, "Carol <carol@example.com>");
        assert!(c.show_copies);
    }
    send_key(&mut rt, Key::Escape);

    // 3. Forward ('f') from Reader clears recipients, uses Fwd: prefix, preserves attachments, and clears threading headers.
    send_key(&mut rt, Key::Enter);
    assert!(rt.state.reader.is_some());
    send_text(&mut rt, "f");
    {
        let c = rt.state.composer.as_ref().expect("forward composer");
        assert_eq!(c.title, "Forward");
        assert_eq!(c.from.address, "work@example.com");
        assert!(c.to.text.is_empty());
        assert!(c.cc.text.is_empty());
        assert_eq!(c.subject.text, "Fwd: Spec Review");
        assert!(c.in_reply_to.is_none());
        assert!(c.references.is_none());
        assert!(
            c.body
                .text
                .contains("---------- Forwarded message ---------")
        );
        assert!(c.body.text.contains("Original message body."));
        assert_eq!(c.attachments.len(), 1);
        assert_eq!(c.attachments[0].filename, "brief.txt");
    }
    send_key(&mut rt, Key::Escape);
}
