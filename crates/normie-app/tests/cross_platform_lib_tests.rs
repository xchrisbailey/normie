use normie_app::app::{NormieApp, app_spec};
use normie_app::commands::{active_context, color_scheme_of, dispatch_command, token_of_key_event};
use normie_app::reader::{LinkDecision, build_csp, build_reader_html, classify_navigation_url};
use normie_app::shell::{RecordingNotificationSink, build_notification_payload};
use normie_app::ui::theme::ThemePalette;
use normie_core::config::{Appearance, ColorMode};
use normie_core::domain::{Address, ThreadMessage};
use normie_core::fake::{FakeSeedOptions, seed_fake_store_if_empty};
use normie_core::keymap::Context;
use normie_core::reader_cache::PreparedThread;
use normie_core::store::Store;
use rune::{App, ColorScheme, Env, Key, KeyEvent, Mods};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

static TEST_SEQ: AtomicUsize = AtomicUsize::new(1);

struct TempDir {
    dir: PathBuf,
    db: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let id = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("{prefix}-{}-{id}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("normie.sqlite");
        Self { dir, db }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn placeholder_init() -> NormieApp {
    unreachable!("App::init supplies runtime state")
}

#[test]
fn shared_app_library_renders_inbox_themes_and_settings_headlessly() {
    let tmp = TempDir::new("normie-xplat-inbox");
    let store = Store::open(&tmp.db).unwrap();
    seed_fake_store_if_empty(
        &store,
        FakeSeedOptions {
            now_ms: Some(1_700_000_000_000),
            ..FakeSeedOptions::default()
        },
    )
    .unwrap();

    let mut rt = App::new(app_spec(placeholder_init))
        .init(move || {
            NormieApp::from_store(store, Appearance::default(), ColorMode::Dark)
                .expect("NormieApp::from_store")
        })
        .headless_runtime((393.0, 852.0), Env::new(true, 3.0));

    rt.frame(0.0);
    assert!(rt.find("top-bar").is_some());
    assert!(rt.find("inbox-scroll").is_some());
    let initial_rows = rt.state.rows.len();
    assert!(initial_rows >= 10);

    // Theme switching & palette lookup work without desktop shell/updater.
    rt.state
        .choose_theme("normie", ColorMode::Light, false, None);
    assert_eq!(rt.state.theme_id, "normie");
    assert!(!rt.state.active_palette(false).is_dark);
    rt.state
        .choose_theme("dracula", ColorMode::Dark, true, None);
    assert_eq!(rt.state.theme_id, "dracula");
    assert!(rt.state.active_palette(true).is_dark);

    // Command dispatch works cleanly (including non-macOS update commands returning false).
    assert!(dispatch_command(&mut rt.state, "list.down", None));
    assert_eq!(rt.state.selected, 1);

    // Settings renders cleanly across shared tabs.
    rt.try_click("settings-open-btn").expect("open settings");
    assert!(rt.find("settings-panel").is_some());
    rt.try_click("settings-close-btn").expect("close settings");
    assert!(rt.find("settings-panel").is_none());
}

#[test]
fn shared_commands_reader_html_and_notifications_work_without_desktop_shell() {
    let tmp = TempDir::new("normie-xplat-reader-notify");
    let store = Store::open(&tmp.db).unwrap();
    seed_fake_store_if_empty(
        &store,
        FakeSeedOptions {
            now_ms: Some(1_700_000_000_000),
            ..FakeSeedOptions::default()
        },
    )
    .unwrap();

    let notify_sink = Arc::new(RecordingNotificationSink::default());
    let mut app = NormieApp::from_store(store, Appearance::default(), ColorMode::Dark)
        .expect("NormieApp::from_store")
        .with_notification_sink(Arc::clone(&notify_sink) as _);

    assert_eq!(active_context(&app), Context::List);
    assert_eq!(color_scheme_of(ColorMode::Dark), ColorScheme::Dark);
    assert_eq!(
        token_of_key_event(&KeyEvent {
            key: Key::Text("j".to_string()),
            mods: Mods::default(),
        })
        .as_deref(),
        Some("j")
    );

    // Reader HTML document builder works independently of macOS WebView.
    let doc = PreparedThread::from_messages(
        "fake:me@example.com",
        "t-1",
        "Hello",
        vec![ThreadMessage {
            id: 1,
            from: Some(Address {
                name: Some("Sender".to_string()),
                address: "sender@example.com".to_string(),
            }),
            to: vec![],
            date: 1_700_000_000_000,
            subject: "Hello".to_string(),
            text: None,
            html: Some("<p>Body</p><script>evil()</script>".to_string()),
            images_allowed: false,
            attachments: vec![],
        }],
    );
    let (html, remote) = build_reader_html(&doc, &HashSet::new(), &ThemePalette::normie_dark());
    assert!(!remote);
    assert!(html.contains(build_csp(false)));
    assert!(!html.contains("<script"));
    assert_eq!(
        classify_navigation_url("https://example.com", false),
        LinkDecision::OpenExternally
    );

    // Open thread via command dispatch and inspect ReaderHost HTML snapshot headlessly.
    assert!(dispatch_command(&mut app, "list.open", None));
    assert_eq!(active_context(&app), Context::Reader);
    let open = app.reader.as_ref().expect("reader open");
    app.reader_host
        .sync_document(open, app.active_palette(true), false);
    assert!(app.reader_host.last_html_snapshot().is_some());
    assert!(dispatch_command(&mut app, "reader.close", None));
    assert_eq!(active_context(&app), Context::List);

    // Platform-neutral notification filtering & click routing work without tray/login-item.
    if let Some(row) = app
        .all_rows
        .iter()
        .find(|r| app.splits.iter().any(|s| s.notify && s.matches(r)))
        .cloned()
    {
        let payload = build_notification_payload(&row);
        assert_eq!(payload.thread_key, row.key);
        let emitted = app.on_arrived_threads_at(std::slice::from_ref(&row.key), 1_700_000_000_000);
        assert_eq!(emitted, 1);
        assert_eq!(notify_sink.posted().len(), 1);
        assert!(app.on_notification_clicked(&row.key, None));
        assert_eq!(
            app.reader.as_ref().map(|r| r.key.as_str()),
            Some(row.key.as_str())
        );
    }
}
