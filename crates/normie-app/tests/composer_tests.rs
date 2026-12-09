use normie_app::app::{NormieApp, app_spec};
use normie_core::config::{Appearance, ColorMode};
use normie_core::domain::{Account, AccountKind, AccountStatus};
use normie_core::fake::{FakeSeedOptions, seed_fake_store_if_empty};
use normie_core::store::Store;
use rune::{App, Env, Key, KeyEvent, Mods};
use std::path::PathBuf;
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
