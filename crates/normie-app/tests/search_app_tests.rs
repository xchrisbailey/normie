use normie_app::app::{NormieApp, app_spec};
use normie_core::config::{Appearance, ColorMode};
use normie_core::domain::{Account, AccountKind, AccountStatus};
use normie_core::fake::{FakeSeedOptions, seed_fake_store_if_empty};
use normie_core::store::Store;
use normie_sync::provider::{FakeMailProvider, MailProvider};
use rune::{App, Env, Key, KeyEvent, Mods};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static SEQ: AtomicUsize = AtomicUsize::new(1);

struct TempDir {
    dir: PathBuf,
    db: PathBuf,
}

impl TempDir {
    fn new() -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("normie-app-search-{}-{id}", std::process::id()));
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

fn placeholder_init() -> NormieApp {
    unreachable!("App::init overrides AppSpec::init")
}

#[test]
fn slash_opens_search_filters_fts5_selects_opens_reader_and_searches_server() {
    let tmp = TempDir::new();
    let store = Store::open(&tmp.db).unwrap();
    seed_fake_store_if_empty(
        &store,
        FakeSeedOptions {
            now_ms: Some(1_700_000_000_000),
            ..FakeSeedOptions::default()
        },
    )
    .unwrap();

    // Register an older message on FakeMailProvider not yet in SQLite.
    let older_raw = b"From: Katherine Johnson <katherine@example.com>\r\n\
Subject: Orbital Telemetry 2024\r\n\
Date: Mon, 01 Jan 2024 10:00:00 +0000\r\n\
Message-ID: <old-orbit@normie.test>\r\n\
Content-Type: text/plain; charset=utf-8\r\n\r\n\
Archived orbital trajectory calculations.\r\n"
        .to_vec();

    let fake_provider = FakeMailProvider::gmail("me@example.com")
        .with_account_id("fake:me@example.com")
        .with_raw_message("[Gmail]/All Mail", 999, older_raw);

    let mut rt = App::new(app_spec(placeholder_init))
        .init(move || {
            let providers: Vec<Box<dyn MailProvider>> = vec![Box::new(fake_provider)];
            NormieApp::from_store_with_providers(
                store,
                providers,
                Appearance::default(),
                ColorMode::Dark,
            )
            .unwrap()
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

    // 1. Pressing '/' opens Search modal with search-input focused.
    send_text(&mut rt, "/");
    assert!(rt.state.search.open, "pressing '/' must open Search");
    assert!(
        rt.find("search-modal").is_some() && rt.find("search-input").is_some(),
        "search-modal and search-input must render"
    );

    // 2. Typing live FTS5 query updates results immediately.
    for ch in ["b", "u", "d", "g", "e", "t"] {
        send_text(&mut rt, ch);
    }
    assert_eq!(rt.state.search.query.text, "budget");
    assert!(
        !rt.state.search.results.is_empty(),
        "expected FTS5 results for 'budget'"
    );

    // 3. ArrowDown/Up and Tab + j/k move selection cleanly, Enter opens Thread in Reader.
    if rt.state.search.results.len() > 1 {
        send_key(&mut rt, Key::Down);
        assert_eq!(rt.state.search.selected, 1);
        send_key(&mut rt, Key::Up);
        assert_eq!(rt.state.search.selected, 0);

        send_key(&mut rt, Key::Tab);
        send_text(&mut rt, "j");
        assert_eq!(rt.state.search.selected, 1);
        send_text(&mut rt, "k");
        assert_eq!(rt.state.search.selected, 0);
    }
    let target_key = rt.state.search.results[0].key.clone();
    send_key(&mut rt, Key::Enter);
    assert!(!rt.state.search.open, "Enter must close Search overlay");
    assert_eq!(
        rt.state.reader.as_ref().map(|r| r.key.as_str()),
        Some(target_key.as_str()),
        "Enter must open the selected search result in Reader"
    );

    // 4. Pressing '/' inside Reader opens Search above Reader and unmounts NativeView; Escape restores.
    send_text(&mut rt, "/");
    assert!(rt.state.search.open);
    assert!(rt.native_views().is_empty());
    send_key(&mut rt, Key::Escape);
    assert!(!rt.state.search.open);
    assert_eq!(rt.native_views().len(), 1);

    // Return to Inbox and open Search to test "Search older mail on server".
    send_key(&mut rt, Key::Escape);
    assert!(rt.state.reader.is_none());

    send_text(&mut rt, "/");
    for ch in ["t", "e", "l", "e", "m", "e", "t", "r", "y"] {
        send_text(&mut rt, ch);
    }
    assert!(
        rt.state.search.results.is_empty(),
        "older server-only message must not be in SQLite yet"
    );
    rt.try_click("search-server-btn")
        .expect("click search-server-btn");
    assert_eq!(
        rt.state.search.results.len(),
        1,
        "server search must pull older message into SQLite and merge into search results"
    );
    assert_eq!(rt.state.search.results[0].subject, "Orbital Telemetry 2024");

    // Opening the older server-fetched Thread (outside Inbox) loads it in the Reader cleanly.
    send_key(&mut rt, Key::Enter);
    assert!(!rt.state.search.open);
    let reader = rt
        .state
        .reader
        .as_ref()
        .expect("server-fetched Thread must open in Reader");
    assert_eq!(reader.subject, "Orbital Telemetry 2024");
    let doc = reader.doc.as_ref().expect("Reader document must load");
    assert!(
        doc.messages[0]
            .text
            .as_deref()
            .is_some_and(|t| t.contains("Archived orbital trajectory calculations"))
    );
}
