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
    assert_eq!(reopened.to.formatted(), "alice@example.com");
    assert_eq!(reopened.bcc.formatted(), "secret@example.com");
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
    assert_eq!(resumed.to.formatted(), "bob@example.com");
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
fn composer_contacts_autocomplete_chips_and_snippet_expansion() {
    use normie_core::snippets::Snippet;

    let tmp = TempDir::new("autocomplete-snippets");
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
    // Mark Grace Hopper as sent-to so she outranks any seen-only 'gr*' contact, and add a second 'gr*' contact.
    store
        .with_writer_for_test(|conn| {
            conn.execute(
                "INSERT INTO contacts(address, name, sent_count, seen_count, last_at)
                 VALUES ('grace@example.com', 'Grace Hopper', 5, 1, 1700000000000)
                 ON CONFLICT(address) DO UPDATE SET sent_count = 5, last_at = 1700000000000",
                [],
            )?;
            conn.execute(
                "INSERT INTO contacts(address, name, sent_count, seen_count, last_at)
                 VALUES ('greg@example.com', 'Greg Park', 1, 0, 1699990000000)
                 ON CONFLICT(address) DO NOTHING",
                [],
            )?;
            Ok(())
        })
        .unwrap();

    let store_check = store.clone();
    let mut rt = App::new(app_spec(|| unreachable!()))
        .init(move || {
            let mut app = NormieApp::from_store(store, Appearance::default(), ColorMode::Dark)
                .expect("init NormieApp")
                .with_accounts(vec![Account {
                    id: "fake:me@example.com".to_string(),
                    kind: AccountKind::Fake,
                    email: "me@example.com".to_string(),
                    status: AccountStatus::Connected,
                    identities: Vec::new(),
                }]);
            app.snippets = vec![
                Snippet {
                    trigger: "thanks".to_string(),
                    name: "Thanks".to_string(),
                    text: "Thanks so much!".to_string(),
                },
                Snippet {
                    trigger: "sig".to_string(),
                    name: "Signature".to_string(),
                    text: "\n— Me".to_string(),
                },
            ];
            app
        })
        .headless_runtime((1280.0, 820.0), Env::new(true, 2.0));

    rt.frame(0.0);
    send_text(&mut rt, "c");
    assert!(rt.state.composer.is_some());

    // Type "gr" in To -> dropdown appears with Grace Hopper first, Greg Park second
    rt.try_click("composer-to").unwrap();
    send_text(&mut rt, "g");
    send_text(&mut rt, "r");
    assert!(rt.find("composer-suggestions").is_some());
    assert!(rt.find("composer-suggestion-0").is_some());
    assert!(rt.find("composer-suggestion-1").is_some());
    assert_eq!(
        rt.state.composer.as_ref().unwrap().to.suggestions[0].address,
        "grace@example.com"
    );

    // Down + Enter picks Greg Park as a chip and clears input/suggestions
    send_key(&mut rt, Key::Down);
    send_key(&mut rt, Key::Enter);
    {
        let c = rt.state.composer.as_ref().unwrap();
        assert_eq!(c.to.chips.len(), 1);
        assert_eq!(c.to.chips[0].address, "greg@example.com");
        assert!(c.to.input.text.is_empty());
        assert!(c.to.suggestions.is_empty());
    }
    assert!(rt.find("composer-to-chip-0").is_some());

    // Backspace on empty input removes the last chip
    send_key(&mut rt, Key::Backspace);
    assert!(rt.state.composer.as_ref().unwrap().to.chips.is_empty());
    assert!(rt.find("composer-to-chip-0").is_none());

    // Type "gra" and Tab -> inserts Grace Hopper chip
    for ch in "gra".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    assert!(rt.find("composer-suggestions").is_some());
    send_key(&mut rt, Key::Tab);
    {
        let c = rt.state.composer.as_ref().unwrap();
        assert_eq!(
            c.to.chips,
            vec![Address {
                name: Some("Grace Hopper".to_string()),
                address: "grace@example.com".to_string(),
            }]
        );
    }

    // Also test Cc autocomplete + Escape dismissing suggestions without closing Composer
    rt.try_click("composer-copies-btn").unwrap();
    rt.try_click("composer-cc").unwrap();
    send_text(&mut rt, "a");
    send_text(&mut rt, "d");
    assert!(rt.find("composer-suggestions").is_some());
    send_key(&mut rt, Key::Escape);
    assert!(
        rt.state.composer.is_some(),
        "Escape must dismiss dropdown, not close Composer"
    );
    assert!(rt.find("composer-suggestions").is_none());
    // Typing again re-opens suggestions; Tab picks Ada Lovelace chip
    send_key(&mut rt, Key::Backspace);
    send_text(&mut rt, "d");
    assert!(rt.find("composer-suggestions").is_some());
    send_key(&mut rt, Key::Tab);
    assert_eq!(
        rt.state.composer.as_ref().unwrap().cc.chips[0].address,
        "ada@example.com"
    );

    // Body snippet expansion: type "Great work. ;thanks" then Tab -> expands!
    rt.try_click("composer-body").unwrap();
    for ch in "Great work. ;thanks".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    send_key(&mut rt, Key::Tab);
    assert_eq!(
        rt.state.composer.as_ref().unwrap().body.text,
        "Great work. Thanks so much!"
    );

    // Snippet picker button inside Composer inserts selected snippet at cursor
    rt.try_click("composer-snippets-btn").unwrap();
    assert!(rt.find("composer-snippet-picker").is_some());
    rt.try_click("composer-snippet-item-sig").unwrap();
    assert!(rt.find("composer-snippet-picker").is_none());
    assert_eq!(
        rt.state.composer.as_ref().unwrap().body.text,
        "Great work. Thanks so much!\n— Me"
    );

    // Cmd+K Command Palette over Composer lists snippets and inserts on Enter
    rt.key(KeyEvent {
        key: Key::Command('k'),
        mods: Mods {
            cmd: true,
            ..Mods::default()
        },
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.palette.open);
    assert!(rt.find("palette-item-snippet:thanks").is_some());
    send_key(&mut rt, Key::Enter);
    assert!(!rt.state.palette.open);
    assert_eq!(
        rt.state.composer.as_ref().unwrap().body.text,
        "Great work. Thanks so much!\n— MeThanks so much!"
    );

    // Send records recipients into contacts table
    send_cmd_enter(&mut rt);
    assert!(rt.state.composer.is_none());
    let sent_ada = store_check
        .search_contacts("ada", 5, 1_800_000_000_000)
        .unwrap();
    assert_eq!(sent_ada[0].address, "ada@example.com");
}

#[test]
fn address_field_state_commits_separators_dedups_and_validates() {
    use normie_app::ui::composer::AddressFieldState;

    let mut field = AddressFieldState::new();
    field.input.replace_text("Ada <ada@example.com>, gra");
    assert!(field.commit_separators());
    assert_eq!(
        field.chips,
        vec![Address {
            name: Some("Ada".to_string()),
            address: "ada@example.com".to_string(),
        }]
    );
    assert_eq!(field.input.text, "gra");

    // Duplicate chip (case-insensitive) is ignored cleanly
    assert!(!field.add_chip(Address {
        name: None,
        address: "ADA@EXAMPLE.COM".to_string(),
    }));
    assert_eq!(field.chips.len(), 1);
    assert!(field.input.text.is_empty());

    // Invalid partial input is caught by all_addresses()
    field.input.replace_text("not-an-email");
    assert!(field.all_addresses().is_err());

    // Valid input commits cleanly and remove_chip_at deletes by index
    field.input.replace_text("bob@example.com");
    assert!(field.commit_input_if_valid());
    assert_eq!(field.chips.len(), 2);
    assert_eq!(field.remove_chip_at(0).unwrap().address, "ada@example.com");
    assert_eq!(field.chips.len(), 1);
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
        assert_eq!(c.to.formatted(), "Ada Replies <replies@example.com>");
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
            c.to.formatted(),
            "Ada Replies <replies@example.com>, Bob <bob@example.com>"
        );
        assert_eq!(c.cc.formatted(), "Carol <carol@example.com>");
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
        assert!(c.to.formatted().is_empty());
        assert!(c.cc.formatted().is_empty());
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

#[test]
fn composer_modal_centers_in_window_and_fits_footer_buttons_inside_card() {
    let tmp = TempDir::new("composer-geom");
    let db = tmp.0.join("test.sqlite");
    let store = Store::open(&db).unwrap();
    seed_fake_store_if_empty(&store, FakeSeedOptions::default()).unwrap();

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
    send_text(&mut rt, "c");
    assert!(rt.state.composer.is_some());

    let footer_keys = [
        "composer-attach-btn",
        "composer-snippets-btn",
        "composer-discard-btn",
        "composer-remind-btn",
        "composer-send-later-btn",
        "composer-send-btn",
    ];

    for (expected_w, col_width) in [
        (720.0_f32, normie_core::config::ColumnWidth::Standard),
        (600.0_f32, normie_core::config::ColumnWidth::Narrow),
    ] {
        rt.state.appearance.width = col_width;
        rt.invalidate();
        rt.frame(0.05);

        let (modal, _) = rt.presented("composer-modal").expect("composer-modal");
        assert!(
            (modal[2] - expected_w).abs() < 1.0,
            "expected modal width {expected_w}, got {}",
            modal[2]
        );
        let modal_center = modal[0] + modal[2] * 0.5;
        assert!(
            (modal_center - 640.0).abs() < 2.0,
            "expected centered modal (~640), got center {modal_center} ({modal:?})"
        );

        let mut prev_right = modal[0];
        for key in footer_keys {
            let (rect, _) = rt
                .presented(key)
                .unwrap_or_else(|| panic!("missing footer button {key}"));
            assert!(
                rect[0] >= prev_right - 0.5,
                "footer button {key} overlapped previous element: {rect:?} vs prev_right={prev_right}"
            );
            assert!(
                rect[0] + rect[2] <= modal[0] + modal[2] + 0.5,
                "footer button {key} overflowed modal: btn_right={} > modal_right={}",
                rect[0] + rect[2],
                modal[0] + modal[2]
            );
            prev_right = rect[0] + rect[2];
        }
    }
}

#[test]
fn mobile_inbox_floating_compose_button_clears_safe_area_and_opens_composer() {
    let tmp = TempDir::new("mobile-fab");
    let db = tmp.0.join("test.sqlite");
    let store = Store::open(&db).unwrap();
    seed_fake_store_if_empty(&store, FakeSeedOptions::default()).unwrap();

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
        .headless_runtime((393.0, 852.0), Env::new(true, 3.0));

    let safe_area = [59.0, 0.0, 34.0, 0.0];
    rt.set_safe_area(safe_area);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    let (fab_rect, _) = rt
        .presented("tool-compose-btn")
        .expect("floating Compose button on mobile inbox");
    assert!(
        fab_rect[2] >= 44.0 && fab_rect[3] >= 44.0,
        "floating Compose button must be >= 44pt target: {fab_rect:?}"
    );
    assert!(
        fab_rect[0] >= 300.0 && fab_rect[1] >= 700.0,
        "Compose button must float at bottom-right on mobile inbox: {fab_rect:?}"
    );
    assert!(
        fab_rect[1] + fab_rect[3] <= 852.0 - safe_area[2],
        "floating Compose button overlaps bottom safe area: {fab_rect:?}"
    );

    rt.try_click("tool-compose-btn").unwrap();
    assert!(rt.state.composer.is_some());
    assert!(rt.find("composer-modal").is_some());
}

#[test]
fn mobile_composer_respects_safe_area_and_keyboard_inset_with_44pt_targets_and_reply_identity() {
    let tmp = TempDir::new("mobile-composer");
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

    // Seed an incoming message addressed to secondary Identity `work@example.com`
    let acct_id = "fake:me@example.com";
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
                path: "INBOX".to_string(),
                role: Some(MailboxRole::Inbox),
            }],
        )
        .unwrap();
    let raw = concat!(
        "From: Ada <ada@example.com>\r\n",
        "To: Work Alias <work@example.com>\r\n",
        "Subject: Mobile Reply Thread\r\n",
        "Message-ID: <mobile-reply-1@example.com>\r\n",
        "Date: Tue, 14 Nov 2023 22:13:20 +0000\r\n",
        "Content-Type: text/plain; charset=utf-8\r\n",
        "\r\n",
        "Please reply to my work alias.\r\n"
    );
    let batch = ApplyChangesBatch {
        state: Some(SyncState {
            uid_validity: "1".to_string(),
            uid_next: 501,
            highest_modseq: Some("100".to_string()),
        }),
        reset: false,
        headers: vec![RemoteHeader {
            uid: 500,
            remote_id: "500".to_string(),
            thread_id: Some("th-mobile-reply".to_string()),
            message_id: Some("<mobile-reply-1@example.com>".to_string()),
            in_reply_to: None,
            references: None,
            from: Some(Address {
                name: Some("Ada".to_string()),
                address: "ada@example.com".to_string(),
            }),
            to: vec![Address {
                name: Some("Work Alias".to_string()),
                address: "work@example.com".to_string(),
            }],
            subject: "Mobile Reply Thread".to_string(),
            date: 1_700_000_050_000,
            flags: vec![],
            labels: vec!["\\Inbox".to_string()],
            is_list: Some(false),
        }],
        flag_changes: vec![],
        vanished: vec![],
    };
    store
        .apply_changes(acct_id, "INBOX", &batch, 1_700_000_050_000)
        .unwrap();
    store
        .put_bodies(
            acct_id,
            "INBOX",
            &[BodyInput {
                uid: 500,
                raw: raw.as_bytes().to_vec(),
                text: "Please reply to my work alias.".to_string(),
            }],
        )
        .unwrap();

    let mut rt = App::new(app_spec(|| unreachable!()))
        .init(move || {
            NormieApp::from_store(store, Appearance::default(), ColorMode::Dark)
                .expect("init NormieApp")
                .with_accounts(vec![Account {
                    id: acct_id.to_string(),
                    kind: AccountKind::Fake,
                    email: "me@example.com".to_string(),
                    status: AccountStatus::Connected,
                    identities: vec![
                        Identity {
                            account_id: acct_id.to_string(),
                            name: Some("Personal".to_string()),
                            address: "me@example.com".to_string(),
                        },
                        Identity {
                            account_id: acct_id.to_string(),
                            name: Some("Work Alias".to_string()),
                            address: "work@example.com".to_string(),
                        },
                    ],
                }])
        })
        .headless_runtime((393.0, 852.0), Env::new(true, 3.0));

    let safe_area = [59.0, 0.0, 34.0, 0.0];
    rt.set_safe_area(safe_area);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    // 1. Tap floating Compose button and raise 310pt soft keyboard.
    rt.try_click("tool-compose-btn").unwrap();
    rt.set_keyboard_inset(310.0);
    rt.frame(1.0 / 60.0);

    let kb_top = 852.0 - 310.0;
    let (modal_rect, _) = rt
        .presented("composer-modal")
        .expect("missing composer-modal");
    assert!(
        modal_rect[0] <= 0.5 && modal_rect[2] >= 392.0,
        "mobile composer-modal should span full width, got {modal_rect:?}"
    );
    assert!(
        modal_rect[1] <= safe_area[0] + 0.5 && modal_rect[1] + modal_rect[3] >= kb_top - 1.0,
        "mobile composer-modal should fill safe_top={}..kb_top={kb_top}, got {modal_rect:?}",
        safe_area[0]
    );
    let (footer_rect, _) = rt
        .presented("composer-footer")
        .expect("missing composer-footer");
    assert!(
        footer_rect[1] + footer_rect[3] >= kb_top - 1.0
            && footer_rect[1] + footer_rect[3] <= kb_top + 0.5,
        "mobile composer-footer should dock above keyboard_top={kb_top}, got {footer_rect:?}"
    );
    for key in [
        "composer-close-btn",
        "composer-send-btn",
        "composer-from-btn",
        "composer-copies-btn",
        "composer-attach-btn",
        "composer-remind-btn",
        "composer-send-later-btn",
        "composer-discard-btn",
    ] {
        let (rect, _) = rt
            .presented(key)
            .unwrap_or_else(|| panic!("missing presented rect for {key}"));
        assert!(
            rect[3] >= 44.0,
            "mobile composer control {key} height {} < 44pt",
            rect[3]
        );
        assert!(
            rect[1] >= safe_area[0] && rect[1] + rect[3] <= kb_top,
            "mobile composer control {key} rect {rect:?} obscured by safe_top={} or keyboard_top={kb_top}",
            safe_area[0]
        );
    }
    assert!(
        rt.find("composer-snippets-btn").is_none(),
        "mobile composer must hide desktop Snippets button"
    );

    let (body_rect, _) = rt
        .presented("composer-body")
        .expect("missing composer-body");
    assert!(
        body_rect[3] >= 120.0
            && body_rect[1] >= safe_area[0]
            && body_rect[1] + body_rect[3] <= kb_top,
        "composer-body rect {body_rect:?} unusable above keyboard_top={kb_top}"
    );
    let warnings = rt.overflow_warnings();
    assert!(
        warnings.is_empty(),
        "unexpected overflow warnings in mobile composer: {warnings:?}"
    );

    // Expand Cc/Bcc while keyboard is open: Send/Cancel/footer remain above keyboard without overflow.
    rt.try_click("composer-copies-btn").unwrap();
    assert!(rt.find("composer-cc").is_some());
    assert!(rt.find("composer-bcc").is_some());
    for key in ["composer-close-btn", "composer-send-btn", "composer-footer"] {
        let (rect, _) = rt.presented(key).unwrap();
        assert!(
            rect[1] >= safe_area[0] && rect[1] + rect[3] <= kb_top,
            "expanded Cc/Bcc pushed {key} outside [{}, {kb_top}]: {rect:?}",
            safe_area[0]
        );
    }
    let warnings = rt.overflow_warnings();
    assert!(
        warnings.is_empty(),
        "unexpected overflow warnings with Cc/Bcc expanded: {warnings:?}"
    );

    // Type recipient, subject, Markdown body and tap Send.
    rt.try_click("composer-to").unwrap();
    for ch in "alice@example.com".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    rt.try_click("composer-subject").unwrap();
    for ch in "Mobile Hello".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    rt.try_click("composer-body").unwrap();
    for ch in "Hi **mobile**".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    rt.try_click("composer-send-btn").unwrap();
    rt.set_keyboard_inset(0.0);
    rt.frame(1.0 / 60.0);

    assert!(rt.state.composer.is_none());
    let (toast_rect, _) = rt.presented("outbox-toast").expect("outbox-toast");
    let (undo_rect, _) = rt.presented("outbox-undo-btn").expect("outbox-undo-btn");
    let (fab_rect, _) = rt.presented("tool-compose-btn").expect("tool-compose-btn");
    assert!(
        undo_rect[3] >= 44.0,
        "outbox-undo-btn height {} < 44pt",
        undo_rect[3]
    );
    assert!(
        toast_rect[1] + toast_rect[3] <= 852.0 - safe_area[2],
        "outbox-toast obscured by bottom safe area: {toast_rect:?}"
    );
    assert!(
        toast_rect[0] + toast_rect[2] <= fab_rect[0] - 2.0,
        "outbox-toast {toast_rect:?} overlaps Compose FAB {fab_rect:?}"
    );

    // Undo Send restores draft in Composer.
    rt.try_click("outbox-undo-btn").unwrap();
    let restored = rt.state.composer.as_ref().expect("restored composer");
    assert_eq!(restored.body.text, "Hi **mobile**");
    rt.try_click("composer-discard-btn").unwrap();
    assert!(rt.state.composer.is_none());

    // 2. Reply on thread addressed to secondary Identity defaults From to `work@example.com`.
    assert_eq!(rt.state.rows[0].thread_key, "th-mobile-reply");
    rt.state.open_compose_reply(false, None);
    rt.frame(1.0 / 60.0);
    let reply_c = rt.state.composer.as_ref().expect("reply composer");
    assert_eq!(reply_c.from.address, "work@example.com");
    let (reply_modal, _) = rt
        .presented("composer-modal")
        .expect("reply composer-modal");
    assert!(
        reply_modal[0] <= 0.5
            && reply_modal[2] >= 392.0
            && reply_modal[1] <= safe_area[0] + 0.5
            && reply_modal[1] + reply_modal[3] >= 852.0 - safe_area[2] - 1.0,
        "reply composer-modal should fill full screen down to bottom safe area, got {reply_modal:?}"
    );

    rt.try_click("composer-from-btn").unwrap();
    let (opt0_rect, _) = rt
        .presented("composer-identity-option-0")
        .expect("identity option 0");
    assert!(
        opt0_rect[3] >= 44.0,
        "identity option height {} < 44pt",
        opt0_rect[3]
    );
    rt.try_click("composer-identity-option-0").unwrap();
    assert_eq!(
        rt.state.composer.as_ref().unwrap().from.address,
        "me@example.com"
    );
}

#[test]
fn mobile_composer_flushes_dirty_draft_on_background_rest_before_autosave_debounce() {
    let tmp = TempDir::new("mobile-draft-rest");
    let db = tmp.0.join("test.sqlite");
    let store = Store::open(&db).unwrap();
    seed_fake_store_if_empty(&store, FakeSeedOptions::default()).unwrap();
    let store_check = store.clone();

    let drafts_requested = Arc::new(AtomicUsize::new(0));
    let drafts_req_clone = Arc::clone(&drafts_requested);

    let mut rt = App::new(app_spec(|| unreachable!()))
        .on_rest(normie_app::app::on_rest)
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
                .with_drafts_requester(Arc::new(move |_| {
                    drafts_req_clone.fetch_add(1, Ordering::Relaxed);
                }))
        })
        .headless_runtime((393.0, 852.0), Env::new(true, 3.0));

    rt.set_safe_area([59.0, 0.0, 34.0, 0.0]);
    rt.frame(0.0);

    rt.try_click("tool-compose-btn").unwrap();
    rt.try_click("composer-to").unwrap();
    for ch in "sam@example.com".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    rt.try_click("composer-body").unwrap();
    for ch in "Suspend safe draft".chars() {
        send_text(&mut rt, &ch.to_string());
    }

    // Debounce has not elapsed yet -> SQLite is still empty.
    assert!(store_check.list_drafts().unwrap().is_empty());

    // Simulate Rune backgrounding / on_rest flush before suspension.
    let changed = rt.update_if(normie_app::app::on_rest);
    assert!(!changed);

    let drafts = store_check.list_drafts().unwrap();
    assert_eq!(drafts.len(), 1);
    let saved = store_check.get_draft(drafts[0].id).unwrap().unwrap();
    assert_eq!(saved.to, "sam@example.com");
    assert_eq!(saved.body, "Suspend safe draft");
    assert_eq!(drafts_requested.load(Ordering::Relaxed), 1);
    assert!(!rt.state.composer.as_ref().unwrap().dirty);
}

struct ProviderDoc {
    bytes: Vec<u8>,
    mime: &'static str,
}

impl rune::FileHandleProvider for ProviderDoc {
    fn reader(&self) -> std::io::Result<Box<dyn std::io::Read + Send>> {
        Ok(Box::new(std::io::Cursor::new(self.bytes.clone())))
    }

    fn mime(&self) -> Option<&str> {
        Some(self.mime)
    }

    fn size(&self) -> Option<u64> {
        Some(self.bytes.len() as u64)
    }
}

#[test]
fn attachment_service_materializes_file_handles_into_staging_dir_and_cleans_stale_files() {
    use base64::Engine as _;
    use normie_app::attachments::{MAX_ATTACHMENT_BYTES, staged_attachment_cleanup_needed};
    use normie_core::domain::{DraftContent, OutgoingMessage};

    let tmp = TempDir::new("staging");
    let staging_dir = tmp.0.join("composer-attachments");
    let external_file = tmp.0.join("external.txt");
    std::fs::write(&external_file, b"keep external file").unwrap();

    let db = tmp.0.join("test.sqlite");
    let store = Store::open(&db).unwrap();

    let service = AttachmentService::default().with_staging_dir(staging_dir.clone());

    // 1. Materialize a pathless security-scoped style FileHandle and an ephemeral photo FileHandle.
    let doc_bytes = b"%PDF-1.4\nsecurity-scoped-doc".to_vec();
    let doc_handle = rune::FileHandle::from_provider(
        "../../report:final.pdf",
        ProviderDoc {
            bytes: doc_bytes.clone(),
            mime: "application/pdf",
        },
    );
    let photo_bytes = b"\xff\xd8\xff\xe0jpeg-photo-bytes".to_vec();
    let photo_handle =
        rune::FileHandle::from_bytes("IMG_0001.jpeg", photo_bytes.clone()).with_mime("image/jpeg");

    let doc_payload = service.stage_composer_handle(&doc_handle).unwrap();
    let photo_payload = service.stage_composer_handle(&photo_handle).unwrap();

    assert_eq!(doc_payload.filename, "report_final.pdf");
    assert_eq!(doc_payload.content_type, "application/pdf");
    assert_eq!(doc_payload.size_bytes, Some(doc_bytes.len() as u64));
    assert_eq!(
        base64::engine::general_purpose::STANDARD
            .decode(&doc_payload.content_base64)
            .unwrap(),
        doc_bytes
    );
    let doc_staged = PathBuf::from(doc_payload.path.as_deref().unwrap());
    assert!(doc_staged.starts_with(&staging_dir));
    assert_eq!(std::fs::read(&doc_staged).unwrap(), doc_bytes);

    assert_eq!(photo_payload.filename, "IMG_0001.jpeg");
    assert_eq!(photo_payload.content_type, "image/jpeg");
    let photo_staged = PathBuf::from(photo_payload.path.as_deref().unwrap());
    assert!(photo_staged.starts_with(&staging_dir));
    assert_eq!(std::fs::read(&photo_staged).unwrap(), photo_bytes);

    // Dropping original FileHandles leaves materialized staged copies intact across suspension.
    drop(doc_handle);
    drop(photo_handle);
    assert!(doc_staged.is_file());
    assert!(photo_staged.is_file());

    // 2. Oversized FileHandle (> 25 MB) is refused without leaving a staged file behind.
    let huge_handle = rune::FileHandle::from_provider(
        "huge.bin",
        ProviderDoc {
            bytes: vec![0u8; MAX_ATTACHMENT_BYTES + 1],
            mime: "application/octet-stream",
        },
    );
    assert!(service.stage_composer_handle(&huge_handle).is_err());

    // 3. Stale staged files are cleaned up while active composer, draft, and outbox files stay.
    let stale_handle = rune::FileHandle::from_bytes("stale.txt", b"old".to_vec());
    let stale_payload = service.stage_composer_handle(&stale_handle).unwrap();
    let stale_path = PathBuf::from(stale_payload.path.as_deref().unwrap());
    assert!(stale_path.is_file());

    let draft_handle = rune::FileHandle::from_bytes("draft.txt", b"draft".to_vec());
    let draft_payload = service.stage_composer_handle(&draft_handle).unwrap();
    let draft_path = PathBuf::from(draft_payload.path.as_deref().unwrap());
    store
        .save_draft(
            None,
            &DraftContent {
                account_id: "fake:me@example.com".to_string(),
                attachments: vec![draft_payload],
                ..DraftContent::default()
            },
            1_700_000_000_000,
        )
        .unwrap();

    store
        .enqueue_outbox(
            &OutgoingMessage {
                account_id: "fake:me@example.com".to_string(),
                from: Address {
                    name: None,
                    address: "me@example.com".to_string(),
                },
                to: vec![Address {
                    name: None,
                    address: "alice@example.com".to_string(),
                }],
                cc: Vec::new(),
                bcc: Vec::new(),
                subject: "Outbox".to_string(),
                body: "Body".to_string(),
                in_reply_to: None,
                references: None,
                attachments: vec![photo_payload.clone()],
                remind_at: None,
            },
            "<outbox-stage@example.com>",
            1_700_000_005_000,
            1_700_000_000_000,
        )
        .unwrap();

    assert!(staged_attachment_cleanup_needed(&staging_dir));
    service.cleanup_stale_staged_files(&store, std::slice::from_ref(&doc_payload));

    assert!(!stale_path.exists(), "stale staged file must be removed");
    assert!(
        doc_staged.is_file(),
        "active composer staged file must stay"
    );
    assert!(photo_staged.is_file(), "outbox staged file must stay");
    assert!(draft_path.is_file(), "draft staged file must stay");
    assert!(
        external_file.is_file(),
        "external file must never be touched"
    );

    // 4. remove_staged_file deletes staged files inside staging_dir, never external files.
    service.remove_staged_file(&doc_payload);
    assert!(!doc_staged.exists());
    service.remove_staged_file(&normie_core::domain::AttachmentPayload {
        filename: "external.txt".to_string(),
        content_type: "text/plain".to_string(),
        content_base64: String::new(),
        path: Some(external_file.to_string_lossy().to_string()),
        size_bytes: Some(18),
    });
    assert!(external_file.is_file());
}

#[test]
fn mobile_composer_attaches_files_and_photos_via_rune_pickers_and_removes_staged_files() {
    let tmp = TempDir::new("mobile-pickers");
    let db = tmp.0.join("test.sqlite");
    let staging_dir = tmp.0.join("composer-attachments");
    let staging_dir_init = staging_dir.clone();
    let store = Store::open(&db).unwrap();
    seed_fake_store_if_empty(&store, FakeSeedOptions::default()).unwrap();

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
                .with_attachment_service(
                    AttachmentService::default()
                        .with_staging_dir(staging_dir_init.clone())
                        .with_rune_file_picker(true),
                )
        })
        .headless_runtime((393.0, 852.0), Env::new(true, 3.0));

    let safe_area = [59.0, 0.0, 34.0, 0.0];
    rt.set_safe_area(safe_area);
    rt.frame(0.0);

    rt.try_click("tool-compose-btn").unwrap();
    rt.set_keyboard_inset(310.0);
    rt.frame(1.0 / 60.0);

    let kb_top = 852.0 - 310.0;
    let (photo_btn_rect, _) = rt
        .presented("composer-attach-photo-btn")
        .expect("mobile composer-attach-photo-btn");
    assert!(
        photo_btn_rect[3] >= 44.0
            && photo_btn_rect[1] >= safe_area[0]
            && photo_btn_rect[1] + photo_btn_rect[3] <= kb_top,
        "composer-attach-photo-btn geometry invalid: {photo_btn_rect:?}"
    );
    assert!(rt.overflow_warnings().is_empty());

    // 1. Tap Attach Files -> triggers Tx::pick_files -> resolve with pathless security-scoped FileHandle.
    rt.try_click("composer-attach-btn").unwrap();
    assert!(rt.file_dialog().is_some(), "expected Rune file picker open");
    assert!(rt.file_dialog_handles());
    assert!(rt.file_dialog_multiple());
    let file_bytes = b"%PDF-1.4\nmobile-agenda".to_vec();
    let doc_handle = rune::FileHandle::from_provider(
        "agenda.pdf",
        ProviderDoc {
            bytes: file_bytes.clone(),
            mime: "application/pdf",
        },
    );
    rt.resolve_file_dialog_handles(Some(vec![doc_handle]))
        .unwrap();
    rt.frame(1.0 / 60.0);

    let c = rt.state.composer.as_ref().unwrap();
    assert_eq!(c.attachments.len(), 1);
    assert_eq!(c.attachments[0].filename, "agenda.pdf");
    let staged_doc = PathBuf::from(c.attachments[0].path.as_deref().unwrap());
    assert!(staged_doc.starts_with(&staging_dir));
    assert_eq!(std::fs::read(&staged_doc).unwrap(), file_bytes);

    // 2. Tap Attach Photos -> triggers Tx::pick_photos -> resolve with photo FileHandle.
    rt.try_click("composer-attach-photo-btn").unwrap();
    assert!(
        rt.file_dialog().is_some(),
        "expected Rune photo picker open"
    );
    assert!(rt.file_dialog_handles());
    assert!(rt.file_dialog_multiple());
    let photo_bytes = b"\xff\xd8\xff\xe0mobile-jpeg-bytes".to_vec();
    let photo_handle =
        rune::FileHandle::from_bytes("IMG_0042.jpeg", photo_bytes.clone()).with_mime("image/jpeg");
    rt.resolve_file_dialog_handles(Some(vec![photo_handle]))
        .unwrap();
    rt.frame(1.0 / 60.0);

    let c = rt.state.composer.as_ref().unwrap();
    assert_eq!(c.attachments.len(), 2);
    assert_eq!(c.attachments[1].filename, "IMG_0042.jpeg");
    let staged_photo = PathBuf::from(c.attachments[1].path.as_deref().unwrap());
    assert!(staged_photo.starts_with(&staging_dir));
    assert_eq!(std::fs::read(&staged_photo).unwrap(), photo_bytes);

    // 3. Cancelling photo picker preserves existing attachments and sets no error.
    rt.try_click("composer-attach-photo-btn").unwrap();
    rt.resolve_file_dialog_handles(None).unwrap();
    rt.frame(1.0 / 60.0);
    let c = rt.state.composer.as_ref().unwrap();
    assert_eq!(c.attachments.len(), 2);
    assert!(c.error.is_none());

    // 4. Mobile attachment chips and remove buttons must be >= 44 pt and have no overflow warnings.
    for idx in 0..2 {
        let (chip_rect, _) = rt
            .presented(&format!("composer-attachment-{idx}"))
            .expect("attachment chip");
        let (rem_rect, _) = rt
            .presented(&format!("composer-attachment-remove-{idx}"))
            .expect("attachment remove button");
        assert!(
            chip_rect[3] >= 44.0,
            "attachment chip {idx} height {} < 44pt",
            chip_rect[3]
        );
        assert!(
            rem_rect[2] >= 44.0 && rem_rect[3] >= 44.0,
            "attachment remove button {idx} size {:?} < 44x44pt",
            &rem_rect[2..4]
        );
    }
    let warnings = rt.overflow_warnings();
    assert!(
        warnings.is_empty(),
        "unexpected overflow warnings with mobile attachment chips: {warnings:?}"
    );

    // 5. Remove first attachment -> removed from Composer and its staged file is cleaned up.
    rt.try_click("composer-attachment-remove-0").unwrap();
    let c = rt.state.composer.as_ref().unwrap();
    assert_eq!(c.attachments.len(), 1);
    assert_eq!(c.attachments[0].filename, "IMG_0042.jpeg");
    assert!(
        !staged_doc.exists(),
        "removed staged file should be deleted"
    );
    assert!(staged_photo.is_file(), "remaining staged file must stay");
}

#[test]
fn mobile_composer_file_and_photo_attachments_send_multipart_mime_over_mock_smtp_and_exclude_removed()
 {
    use normie_core::mime::{extract_attachment_content, extract_attachments};
    use normie_sync::mock_smtp::{MockSmtpAuthMode, MockSmtpConfig, MockSmtpServer};
    use normie_sync::scheduler::{MapSmtpRouter, Scheduler, SchedulerConfig, SchedulerEvent};
    use normie_sync::smtp::{MailSendTransport, SmtpAuth, SmtpConfig, SmtpSecurity};

    let tmp = TempDir::new("mobile-smtp-mime");
    let db = tmp.0.join("test.sqlite");
    let staging_dir = tmp.0.join("composer-attachments");
    let staging_dir_init = staging_dir.clone();
    let store = Store::open(&db).unwrap();
    let acct_id = "imap:me@example.com";
    store
        .upsert_account(acct_id, AccountKind::Imap, "me@example.com")
        .unwrap();
    store
        .set_identities(acct_id, &["me@example.com".to_string()])
        .unwrap();
    store
        .set_mailboxes(
            acct_id,
            &[Mailbox {
                path: "INBOX".to_string(),
                role: Some(MailboxRole::Inbox),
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
                    kind: AccountKind::Imap,
                    email: "me@example.com".to_string(),
                    status: AccountStatus::Connected,
                    identities: Vec::new(),
                }])
                .with_undo_send_ms(20)
                .with_attachment_service(
                    AttachmentService::default()
                        .with_staging_dir(staging_dir_init.clone())
                        .with_rune_file_picker(true),
                )
        })
        .headless_runtime((393.0, 852.0), Env::new(true, 3.0));

    rt.set_safe_area([59.0, 0.0, 34.0, 0.0]);
    rt.frame(0.0);

    rt.try_click("tool-compose-btn").unwrap();
    rt.try_click("composer-to").unwrap();
    for ch in "recipient@example.com".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    rt.try_click("composer-subject").unwrap();
    for ch in "iPhone Attachments".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    rt.try_click("composer-body").unwrap();
    for ch in "See attached **files**.".chars() {
        send_text(&mut rt, &ch.to_string());
    }

    // Attach document via Tx::pick_files
    let pdf_bytes = b"%PDF-1.4\niPhone-document-bytes".to_vec();
    rt.try_click("composer-attach-btn").unwrap();
    rt.resolve_file_dialog_handles(Some(vec![rune::FileHandle::from_provider(
        "report.pdf",
        ProviderDoc {
            bytes: pdf_bytes.clone(),
            mime: "application/pdf",
        },
    )]))
    .unwrap();
    rt.frame(1.0 / 60.0);

    // Attach two photos via Tx::pick_photos
    let removed_jpg = b"\xff\xd8\xff\xe0removed-photo".to_vec();
    let kept_png = b"\x89PNG\r\n\x1a\nkept-photo".to_vec();
    rt.try_click("composer-attach-photo-btn").unwrap();
    rt.resolve_file_dialog_handles(Some(vec![
        rune::FileHandle::from_bytes("IMG_0001.jpeg", removed_jpg).with_mime("image/jpeg"),
        rune::FileHandle::from_bytes("IMG_0002.png", kept_png.clone()).with_mime("image/png"),
    ]))
    .unwrap();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.composer.as_ref().unwrap().attachments.len(), 3);

    // Remove the middle photo before sending
    rt.try_click("composer-attachment-remove-1").unwrap();
    assert_eq!(rt.state.composer.as_ref().unwrap().attachments.len(), 2);

    // Send -> queues Outbox in SQLite
    rt.try_click("composer-send-btn").unwrap();
    assert!(rt.state.composer.is_none());
    let outbox = store_check.list_outbox().unwrap();
    assert_eq!(outbox.len(), 1);
    assert_eq!(outbox[0].message.attachments.len(), 2);
    let staged_paths: Vec<PathBuf> = outbox[0]
        .message
        .attachments
        .iter()
        .map(|a| PathBuf::from(a.path.as_deref().unwrap()))
        .collect();
    assert!(
        staged_paths
            .iter()
            .all(|p| p.starts_with(&staging_dir) && p.is_file())
    );

    // Drop UI runtime to simulate app suspension/handle drop; send from SQLite Outbox via Scheduler + MockSmtpServer.
    drop(rt);

    let tokio_rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(2)
        .build()
        .unwrap();
    let _guard = tokio_rt.enter();
    let smtp_srv = tokio_rt
        .block_on(MockSmtpServer::start(MockSmtpConfig {
            auth: MockSmtpAuthMode::None,
        }))
        .unwrap();

    let router = Arc::new(MapSmtpRouter::new());
    router.insert(
        acct_id,
        Arc::new(MailSendTransport::new(SmtpConfig {
            host: "127.0.0.1".to_string(),
            port: smtp_srv.port(),
            security: SmtpSecurity::Plaintext,
            auth: SmtpAuth::None,
            tls_config: None,
            timeout: std::time::Duration::from_secs(5),
        })),
    );
    let sent_events = Arc::new(std::sync::Mutex::new(Vec::<SchedulerEvent>::new()));
    let sent_events_cb = Arc::clone(&sent_events);
    let sched = Arc::new(
        Scheduler::new(store_check.clone(), router, SchedulerConfig::default())
            .with_event_callback(Arc::new(move |ev| {
                sent_events_cb.lock().unwrap().push(ev);
            })),
    );
    let sched_handle = sched.spawn();

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while std::time::Instant::now() < deadline {
        if sent_events
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, SchedulerEvent::OutboxSent { .. }))
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    tokio_rt.block_on(sched_handle.stop());

    let received = tokio_rt.block_on(async { smtp_srv.state().lock().await.received.clone() });
    assert_eq!(received.len(), 1, "expected 1 SMTP message");
    let raw = &received[0].raw_data;
    let parsed_atts = extract_attachments(raw);
    let names: Vec<&str> = parsed_atts.iter().map(|a| a.filename.as_str()).collect();
    assert_eq!(names, vec!["report.pdf", "IMG_0002.png"]);

    let att0 = extract_attachment_content(raw, 0).unwrap();
    assert_eq!(att0.filename, "report.pdf");
    assert_eq!(att0.content_type, "application/pdf");
    assert_eq!(att0.content, pdf_bytes);

    let att1 = extract_attachment_content(raw, 1).unwrap();
    assert_eq!(att1.filename, "IMG_0002.png");
    assert_eq!(att1.content_type, "image/png");
    assert_eq!(att1.content, kept_png);

    // Refreshing Outbox after send cleans up now-sent staged files.
    let app_after = NormieApp::from_store(store_check, Appearance::default(), ColorMode::Dark)
        .unwrap()
        .with_attachment_staging_dir(staging_dir);
    for p in staged_paths {
        assert!(
            !p.exists(),
            "sent staged attachment {} should be cleaned",
            p.display()
        );
    }
    drop(app_after);
}

struct StubPhotoChooser {
    handles: Vec<rune::FileHandle>,
}

impl normie_app::attachments::AttachmentPhotoChooser for StubPhotoChooser {
    fn choose_photo_handles(&self) -> Result<Vec<rune::FileHandle>, String> {
        Ok(self.handles.clone())
    }
}

#[test]
fn mobile_reply_attaches_photo_via_injected_photo_chooser_seam_and_stages_cleanly() {
    let tmp = TempDir::new("photo-chooser-seam");
    let db = tmp.0.join("test.sqlite");
    let staging_dir = tmp.0.join("composer-attachments");
    let staging_dir_init = staging_dir.clone();
    let store = Store::open(&db).unwrap();
    seed_fake_store_if_empty(&store, FakeSeedOptions::default()).unwrap();

    let photo_bytes = b"\x89PNG\r\n\x1a\nreply-photo".to_vec();
    let photo_chooser = Arc::new(StubPhotoChooser {
        handles: vec![
            rune::FileHandle::from_bytes("reply_pic.png", photo_bytes.clone())
                .with_mime("image/png"),
        ],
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
                .with_attachment_service(
                    AttachmentService::default()
                        .with_staging_dir(staging_dir_init.clone())
                        .with_photo_chooser(photo_chooser),
                )
        })
        .headless_runtime((393.0, 852.0), Env::new(true, 3.0));

    rt.set_safe_area([59.0, 0.0, 34.0, 0.0]);
    rt.frame(0.0);

    // Open first thread and tap Reply
    let row_key = format!(
        "row-{}-{}",
        rt.state.rows[0].account_id, rt.state.rows[0].thread_key
    );
    rt.try_click(&row_key).unwrap();
    rt.try_click("reader-reply").unwrap();
    assert!(rt.state.composer.is_some());

    // Tap Photos -> uses StubPhotoChooser synchronously without modal dialog
    rt.try_click("composer-attach-photo-btn").unwrap();
    assert!(rt.file_dialog().is_none());
    let c = rt.state.composer.as_ref().unwrap();
    assert_eq!(c.attachments.len(), 1);
    assert_eq!(c.attachments[0].filename, "reply_pic.png");
    let staged_path = PathBuf::from(c.attachments[0].path.as_deref().unwrap());
    assert!(staged_path.starts_with(&staging_dir));
    assert_eq!(std::fs::read(&staged_path).unwrap(), photo_bytes);

    // Discarding Composer cleans up the staged photo file
    rt.try_click("composer-discard-btn").unwrap();
    assert!(rt.state.composer.is_none());
    assert!(!staged_path.exists());
}

#[test]
fn mobile_send_later_picker_shows_best_effort_copy_and_respects_safe_area_and_keyboard() {
    let tmp = TempDir::new("mobile-send-later-picker");
    let db = tmp.0.join("test.sqlite");
    let store = Store::open(&db).unwrap();
    seed_fake_store_if_empty(&store, FakeSeedOptions::default()).unwrap();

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
        .headless_runtime((393.0, 852.0), Env::new(true, 3.0));

    let safe_area = [59.0, 0.0, 34.0, 0.0];
    rt.set_safe_area(safe_area);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    rt.try_click("tool-compose-btn").unwrap();
    rt.set_keyboard_inset(310.0);
    rt.frame(1.0 / 60.0);

    // Reminder mode should NOT display the Send Later best-effort note.
    rt.try_click("composer-remind-btn").unwrap();
    assert!(rt.find("when-picker-modal").is_some());
    assert!(rt.find("when-picker-send-later-note").is_none());
    rt.try_click("when-picker-close-btn").unwrap();

    // Send Later mode MUST display honest ADR-0002 best-effort copy.
    rt.try_click("composer-send-later-btn").unwrap();
    assert!(rt.find("when-picker-modal").is_some());
    assert!(
        rt.find("when-picker-send-later-note").is_some(),
        "Send Later picker must render when-picker-send-later-note on mobile"
    );
    let a11y = rt.accessibility_json().to_string();
    assert!(
        a11y.contains("Sends on next refresh or when Normie opens"),
        "expected best-effort Send Later copy in accessibility tree, got: {a11y}"
    );

    let kb_top = 852.0 - 310.0;
    let (modal_rect, _) = rt.presented("when-picker-modal").unwrap();
    assert!(
        modal_rect[1] >= safe_area[0] && modal_rect[1] + modal_rect[3] <= kb_top,
        "when-picker-modal {modal_rect:?} obscured by safe_top={} or kb_top={kb_top}",
        safe_area[0]
    );
    for key in [
        "when-picker-close-btn",
        "when-picker-input",
        "when-picker-choice-0",
    ] {
        let (rect, _) = rt
            .presented(key)
            .unwrap_or_else(|| panic!("missing presented rect for {key}"));
        assert!(
            rect[3] >= 44.0,
            "mobile WhenPicker control {key} height {} < 44pt",
            rect[3]
        );
        assert!(
            rect[1] >= safe_area[0] && rect[1] + rect[3] <= kb_top,
            "mobile WhenPicker control {key} rect {rect:?} obscured by safe_top or keyboard"
        );
    }
    let warnings = rt.overflow_warnings();
    assert!(
        warnings.is_empty(),
        "unexpected overflow warnings in mobile Send Later picker: {warnings:?}"
    );
}

#[test]
fn mobile_sent_thread_reminder_from_reader_more_schedules_and_returns_to_inbox() {
    let tmp = TempDir::new("mobile-sent-reminder");
    let db = tmp.0.join("test.sqlite");
    let store = Store::open(&db).unwrap();
    let base_ms = 1_700_000_000_000i64;
    seed_fake_store_if_empty(
        &store,
        FakeSeedOptions {
            now_ms: Some(base_ms),
            ..FakeSeedOptions::default()
        },
    )
    .unwrap();

    let acct_id = "fake:me@example.com";
    store
        .apply_changes(
            acct_id,
            "[Gmail]/All Mail",
            &ApplyChangesBatch {
                state: Some(SyncState {
                    uid_validity: "1".to_string(),
                    uid_next: 901,
                    highest_modseq: Some("900".to_string()),
                }),
                reset: false,
                headers: vec![RemoteHeader {
                    uid: 900,
                    remote_id: "900".to_string(),
                    thread_id: Some("th-sent-followup".to_string()),
                    message_id: Some("<sent-followup@example.com>".to_string()),
                    in_reply_to: None,
                    references: None,
                    from: Some(Address {
                        name: Some("Me".to_string()),
                        address: "me@example.com".to_string(),
                    }),
                    to: vec![Address {
                        name: Some("Ada".to_string()),
                        address: "ada@example.com".to_string(),
                    }],
                    subject: "Sent Followup Proposal".to_string(),
                    date: base_ms - 60_000,
                    flags: vec!["\\Seen".to_string()],
                    labels: vec!["\\Sent".to_string()],
                    is_list: Some(false),
                }],
                flag_changes: vec![],
                vanished: vec![],
            },
            base_ms,
        )
        .unwrap();
    store
        .put_bodies(
            acct_id,
            "[Gmail]/All Mail",
            &[BodyInput {
                uid: 900,
                raw: b"From: Me <me@example.com>\r\nTo: Ada <ada@example.com>\r\nSubject: Sent Followup Proposal\r\nMessage-ID: <sent-followup@example.com>\r\n\r\nLet me know your thoughts.\r\n".to_vec(),
                text: "Let me know your thoughts.".to_string(),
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
                    kind: AccountKind::Fake,
                    email: "me@example.com".to_string(),
                    status: AccountStatus::Connected,
                    identities: Vec::new(),
                }])
        })
        .headless_runtime((393.0, 852.0), Env::new(true, 3.0));

    rt.set_safe_area([59.0, 0.0, 34.0, 0.0]);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    // Sent thread is NOT in Unified Inbox initially.
    assert!(
        !rt.state
            .rows
            .iter()
            .any(|r| r.thread_key == "th-sent-followup")
    );

    // Inbound-only thread should NOT offer reader-more-remind.
    let first_row = rt.state.rows[0].clone();
    rt.try_click(&format!(
        "row-{}-{}",
        first_row.account_id, first_row.thread_key
    ))
    .unwrap();
    rt.try_click("reader-more").unwrap();
    assert!(rt.find("reader-more-remind").is_none());
    rt.try_click("reader-more-cancel").unwrap();
    rt.try_click("reader-back").unwrap();

    // Search for the sent Thread and open it in Reader.
    rt.try_click("tool-search-btn").unwrap();
    for ch in "Followup".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    rt.try_click(&format!("search-result-{acct_id}-th-sent-followup"))
        .unwrap();
    assert_eq!(
        rt.state.reader.as_ref().map(|r| r.thread_key.as_str()),
        Some("th-sent-followup")
    );

    // Reader More sheet offers Reminder… with >= 44pt target.
    rt.try_click("reader-more").unwrap();
    let (rem_rect, _) = rt
        .presented("reader-more-remind")
        .expect("expected reader-more-remind on sent Thread");
    assert!(
        rem_rect[3] >= 44.0,
        "reader-more-remind height {} < 44pt",
        rem_rect[3]
    );
    rt.try_click("reader-more-remind").unwrap();

    assert!(rt.state.when_picker.open);
    assert!(rt.find("when-picker-modal").is_some());
    assert!(rt.find("when-picker-send-later-note").is_none());

    rt.try_click("when-picker-input").unwrap();
    for ch in "in 2 hours".chars() {
        send_text(&mut rt, &ch.to_string());
    }
    send_key(&mut rt, Key::Enter);
    assert!(!rt.state.when_picker.open);

    let reminders = store_check.list_reminders().unwrap();
    assert_eq!(reminders.len(), 1);
    assert_eq!(reminders[0].message_id, "<sent-followup@example.com>");
    let due_at = reminders[0].due_at;
    assert_eq!(
        rt.state.reader.as_ref().and_then(|r| r.reminder_due_at),
        Some(due_at)
    );

    // Close Reader; when Reminder fires, Thread returns to Unified Inbox with Reminder badge.
    rt.try_click("reader-back").unwrap();
    let fired = store_check.fire_reminders(due_at + 1_000).unwrap();
    assert_eq!(fired.len(), 1);
    rt.state.refresh_inbox().unwrap();
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.rows[0].thread_key, "th-sent-followup");
    assert!(rt.state.rows[0].tags.reminder);
    assert!(
        rt.accessibility_json().to_string().contains("Reminder"),
        "expected Reminder badge in Unified Inbox"
    );
}

#[test]
fn mobile_toasts_stack_clears_outbox_toast_and_compose_fab_393x852() {
    let tmp = TempDir::new("mobile-toasts-overlap");
    let store = Store::open(tmp.0.join("test.sqlite")).unwrap();
    seed_fake_store_if_empty(
        &store,
        FakeSeedOptions {
            now_ms: Some(1_700_000_000_000),
            ..FakeSeedOptions::default()
        },
    )
    .unwrap();
    let app = App::new(app_spec(|| unreachable!("App::init overrides")));
    let handle = app.handle();
    let mut rt = app
        .init(move || {
            NormieApp::from_store(store, Appearance::default(), ColorMode::System)
                .expect("init mobile NormieApp")
                .with_app_handle(handle)
                .with_accounts(vec![Account {
                    id: "fake:me@example.com".to_string(),
                    kind: AccountKind::Fake,
                    email: "me@example.com".to_string(),
                    status: AccountStatus::Connected,
                    identities: Vec::new(),
                }])
        })
        .headless_runtime((393.0, 852.0), Env::new(true, 3.0));

    let safe_area = [59.0, 0.0, 34.0, 0.0];
    rt.set_safe_area(safe_area);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    // Queue an Outbox message so outbox-toast is visible at bottom-left, then push a triage Undo toast.
    rt.try_click("tool-compose-btn").unwrap();
    rt.try_click("composer-to").unwrap();
    send_text(&mut rt, "bob@example.com");
    rt.try_click("composer-subject").unwrap();
    send_text(&mut rt, "Overlap check");
    rt.try_click("composer-send-btn").unwrap();
    rt.frame(1.0 / 60.0);

    assert!(rt.state.mark_selected_done(None));
    let toast_id = rt.state.push_undo_toast("Marked Done");
    rt.invalidate();
    rt.frame(1.0 / 60.0);

    let (fab_rect, _) = rt.presented("tool-compose-btn").expect("tool-compose-btn");
    let (outbox_rect, _) = rt.presented("outbox-toast").expect("outbox-toast");
    let (toast_rect, _) = rt
        .presented(&format!("toast-{toast_id}"))
        .expect("toast card");

    assert!(
        toast_rect[0] + toast_rect[2] <= fab_rect[0] - 2.0,
        "toasts-region {toast_rect:?} overlaps Compose FAB {fab_rect:?}"
    );
    assert!(
        toast_rect[1] + toast_rect[3] <= outbox_rect[1] - 2.0,
        "toasts-region {toast_rect:?} overlaps outbox-toast {outbox_rect:?}"
    );
    assert!(
        toast_rect[1] + toast_rect[3] <= 852.0 - safe_area[2],
        "toasts-region {toast_rect:?} violates bottom safe area"
    );
}
