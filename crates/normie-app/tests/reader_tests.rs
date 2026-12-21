use normie_app::app::NormieApp;
use normie_app::commands::dispatch_command;
use normie_app::reader::{
    LinkDecision, build_csp, build_reader_html, classify_navigation_url, is_forwarded_reader_key,
};
use normie_app::ui::palette::filtered_items;
use normie_app::ui::theme::ThemePalette;
use normie_core::config::{Appearance, ColorMode, ColumnWidth};
use normie_core::domain::{Address, AttachmentInfo, ThreadMessage};
use normie_core::fake::{FakeSeedOptions, seed_fake_store_if_empty};
use normie_core::keymap::Context;
use normie_core::reader_cache::PreparedThread;
use normie_core::store::Store;
use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};

#[test]
fn csp_and_link_policy_enforce_strict_isolation() {
    assert_eq!(
        build_csp(false),
        "default-src 'none'; style-src 'unsafe-inline'; img-src data:; font-src data:; media-src 'none'"
    );
    assert_eq!(
        build_csp(true),
        "default-src 'none'; style-src 'unsafe-inline'; img-src data: https: http:; font-src data:; media-src 'none'"
    );

    assert_eq!(
        classify_navigation_url("about:blank", true),
        LinkDecision::AllowInitialAboutBlank
    );
    assert_eq!(
        classify_navigation_url("about:blank", false),
        LinkDecision::BlockAndLog
    );
    assert_eq!(
        classify_navigation_url("https://example.com/path", false),
        LinkDecision::OpenExternally
    );
    assert_eq!(
        classify_navigation_url("http://example.com", false),
        LinkDecision::OpenExternally
    );
    assert_eq!(
        classify_navigation_url("mailto:ada@example.com", false),
        LinkDecision::OpenExternally
    );
    for bad in [
        "file:///etc/passwd",
        "javascript:alert(1)",
        "vbscript:msgbox(1)",
        "data:text/html,<script>alert(1)</script>",
        "normie://internal",
    ] {
        assert_eq!(
            classify_navigation_url(bad, false),
            LinkDecision::BlockAndLog,
            "expected BlockAndLog for {bad}"
        );
    }
}

#[test]
fn reader_key_handoff_forwards_shortcuts_and_keeps_copy_select_all_native() {
    for (key, shift, meta) in [
        ("j", false, false),
        ("k", false, false),
        ("i", false, false),
        ("I", true, false),
        ("e", false, false),
        ("r", false, false),
        ("a", false, false),
        ("f", false, false),
        ("Escape", false, false),
        (" ", false, false),
        (" ", true, false),
        ("k", false, true),
    ] {
        assert!(
            is_forwarded_reader_key(key, shift, meta, false, false),
            "expected forwarded key ({key}, shift={shift}, meta={meta})"
        );
    }

    assert!(!is_forwarded_reader_key("c", false, true, false, false));
    assert!(!is_forwarded_reader_key("a", false, true, false, false));
}

#[test]
fn reader_html_embeds_shadow_templates_attachments_and_csp() {
    let mut doc = PreparedThread::from_messages(
        "fake:me@example.com",
        "t-1",
        "Subject",
        vec![ThreadMessage {
            id: 42,
            from: Some(Address {
                name: Some("Ada".to_string()),
                address: "ada@example.com".to_string(),
            }),
            to: vec![Address {
                name: None,
                address: "me@example.com".to_string(),
            }],
            date: 1_700_000_000_000,
            subject: "Subject".to_string(),
            text: None,
            html: Some(
                "<p>Hello</p><script>alert(1)</script><img src=\"https://tracker.example/p.gif\">"
                    .to_string(),
            ),
            images_allowed: false,
            attachments: vec![AttachmentInfo {
                index: 1,
                filename: "report.pdf".to_string(),
                content_type: "application/pdf".to_string(),
                size: 2048,
                part_id: None,
                content_id: None,
            }],
        }],
    );

    let session = HashSet::new();
    let palette = ThemePalette::normie_dark();
    let (html, remote) = build_reader_html(&doc, &session, &palette);
    assert!(!remote);
    assert!(html.contains(build_csp(false)));
    assert!(html.contains(r#"<template class="msg-html-template">"#));
    assert!(html.contains(r#"data-attachment="open:42:1""#));
    assert!(html.contains(r#"data-attachment="save:42:1""#));
    assert!(!html.contains("<script"));
    assert!(!html.contains("tracker.example"));

    // Unlocking message 42 enables remote images in both CSP and Shadow DOM body.
    let mut allowed = HashSet::new();
    allowed.insert(42);
    doc.messages[0].sanitized_html(true);
    let (html2, remote2) = build_reader_html(&doc, &allowed, &palette);
    assert!(remote2);
    assert!(html2.contains(build_csp(true)));
    assert!(html2.contains("tracker.example/p.gif"));
}

static TEST_SEQ: AtomicUsize = AtomicUsize::new(1);

#[test]
fn reader_uses_central_command_registry_context_and_palette() {
    let id = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "normie-reader-cmd-test-{}-{id}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let db = dir.join("reader.sqlite");
    let store = Store::open(&db).expect("open store");
    seed_fake_store_if_empty(
        &store,
        FakeSeedOptions {
            now_ms: Some(1_700_000_000_000),
            ..FakeSeedOptions::default()
        },
    )
    .expect("seed fake store");

    let mut app =
        NormieApp::from_store(store, Appearance::default(), ColorMode::Dark).expect("init app");
    assert_eq!(app.active_context(), Context::List);

    assert!(dispatch_command(&mut app, "list.open", None));
    assert_eq!(app.active_context(), Context::Reader);

    let items = filtered_items(&app);
    assert!(items.iter().any(|i| i.id == "reader.close"));
    assert!(items.iter().any(|i| i.id == "reader.images"));
    assert!(items.iter().any(|i| i.id == "reader.imagesAlways"));
    assert!(items.iter().any(|i| i.id == "compose.reply"));

    assert!(dispatch_command(&mut app, "reader.images", None));
    assert!(!app.reader.as_ref().unwrap().has_blocked_remote_images());

    assert!(dispatch_command(&mut app, "reader.close", None));
    assert_eq!(app.active_context(), Context::List);
    assert!(app.reader.is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reader_preserves_resolved_cid_data_images_and_attachment_metadata_when_remote_blocked() {
    use normie_core::mime::parse_message_body;

    let png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
    let pdf_b64 = "JVBERi0xLjQKYm9keQ=="; // "%PDF-1.4\nbody" (13 bytes)
    let raw = format!(
        "From: Ada <ada@example.com>\r\n\
         Subject: CID & Attachment\r\n\
         MIME-Version: 1.0\r\n\
         Content-Type: multipart/mixed; boundary=\"mix\"\r\n\
         \r\n\
         --mix\r\n\
         Content-Type: multipart/related; boundary=\"rel\"\r\n\
         \r\n\
         --rel\r\n\
         Content-Type: text/html; charset=utf-8\r\n\
         \r\n\
         <img src=\"cid:logo@normie\"><img src=\"https://tracker.example/x.gif\">\r\n\
         --rel\r\n\
         Content-Type: image/png\r\n\
         Content-Transfer-Encoding: base64\r\n\
         Content-ID: <logo@normie>\r\n\
         Content-Disposition: inline\r\n\
         \r\n\
         {png_b64}\r\n\
         --rel--\r\n\
         --mix\r\n\
         Content-Type: application/pdf; name=\"report.pdf\"\r\n\
         Content-Transfer-Encoding: base64\r\n\
         Content-Disposition: attachment; filename=\"report.pdf\"\r\n\
         Content-ID: <doc-1@normie>\r\n\
         \r\n\
         {pdf_b64}\r\n\
         --mix--\r\n"
    );
    let parsed = parse_message_body(raw.as_bytes());
    let doc = PreparedThread::from_messages(
        "fake:me@example.com",
        "t-cid",
        "CID & Attachment",
        vec![ThreadMessage {
            id: 77,
            from: None,
            to: Vec::new(),
            date: 1_700_000_000_000,
            subject: "CID & Attachment".to_string(),
            text: parsed.text,
            html: parsed.html,
            images_allowed: false,
            attachments: parsed.attachments,
        }],
    );

    let (html, remote) = build_reader_html(&doc, &HashSet::new(), &ThemePalette::normie_dark());
    assert!(!remote);
    assert!(html.contains(build_csp(false)));
    assert!(html.contains(&format!("data:image/png;base64,{png_b64}")));
    assert!(!html.contains("tracker.example"));
    assert!(html.contains("report.pdf"));
    assert!(html.contains(r#"data-mime-type="application/pdf""#));
    assert!(html.contains(r#"data-size-bytes="13""#));
    assert!(html.contains(r#"data-content-id="doc-1@normie""#));
    assert!(html.contains(r#"data-part-id=""#));
    assert!(html.contains(r#"data-attachment="open:77:1""#));
    assert!(html.contains(r#"data-attachment="save:77:1""#));
}

#[test]
fn open_thread_row_tracks_system_dark_for_initial_reader_snapshot() {
    use normie_app::app::app_spec;
    use rune::{App, Env};

    let id = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "normie-reader-dark-test-{}-{id}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let db = dir.join("reader-dark.sqlite");
    let store = Store::open(&db).expect("open store");
    seed_fake_store_if_empty(
        &store,
        FakeSeedOptions {
            now_ms: Some(1_700_000_000_000),
            ..FakeSeedOptions::default()
        },
    )
    .expect("seed fake store");

    // 1. Direct NormieApp test with ColorMode::System + last_system_dark = true
    let mut app = NormieApp::from_store(store.clone(), Appearance::default(), ColorMode::System)
        .expect("init app")
        .with_last_system_dark(true);
    let row = app.rows[0].clone();
    assert!(app.open_thread_row(row.clone(), None));
    let dark_html = app
        .reader_host
        .last_html_snapshot()
        .expect("dark html snapshot");
    assert!(
        dark_html.contains("color-scheme: dark;"),
        "expected dark palette in initial snapshot when last_system_dark=true"
    );

    // Light check when last_system_dark = false
    app.set_last_system_dark(false);
    assert!(app.open_thread_row(row, None));
    let light_html = app
        .reader_host
        .last_html_snapshot()
        .expect("light html snapshot");
    assert!(
        light_html.contains("color-scheme: light;"),
        "expected light palette in initial snapshot when last_system_dark=false"
    );

    // 2. Headless Rune runtime test: view() receives cx.system_dark() == true and updates last_system_dark
    let mut rt = App::new(app_spec(|| unreachable!()))
        .init(move || {
            NormieApp::from_store(store, Appearance::default(), ColorMode::System)
                .expect("init runtime app")
        })
        .headless_runtime((1280.0, 820.0), Env::new(true, 2.0));

    rt.frame(0.0);
    assert!(rt.state.last_system_dark());
    let rt_row = rt.state.rows[0].clone();
    assert!(rt.state.open_thread_row(rt_row, None));
    let rt_html = rt
        .state
        .reader_host
        .last_html_snapshot()
        .expect("runtime dark html snapshot");
    assert!(
        rt_html.contains("color-scheme: dark;"),
        "expected dark palette in open_thread_row after render with system_dark=true"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reader_images_bar_fits_buttons_within_standard_and_narrow_columns() {
    use normie_app::app::app_spec;
    use rune::{App, Env};

    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("normie-reader-imgbar-{}-{seq}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let db = dir.join("reader-imgbar.sqlite");
    let store = Store::open(&db).expect("open store");
    seed_fake_store_if_empty(
        &store,
        FakeSeedOptions {
            now_ms: Some(1_700_000_000_000),
            ..FakeSeedOptions::default()
        },
    )
    .expect("seed fake store");

    let mut rt = App::new(app_spec(|| unreachable!()))
        .init(move || {
            NormieApp::from_store(store, Appearance::default(), ColorMode::Dark).expect("init app")
        })
        .headless_runtime((1280.0, 820.0), Env::new(true, 2.0));

    rt.frame(0.0);
    let newsletter_row = rt
        .state
        .rows
        .iter()
        .find(|r| r.subject.contains("Weekly"))
        .cloned()
        .expect("seeded newsletter with remote image");
    assert!(rt.state.open_thread_row(newsletter_row, None));

    for (expected_w, col_width) in [
        (720.0_f32, ColumnWidth::Standard),
        (600.0_f32, ColumnWidth::Narrow),
    ] {
        rt.state.appearance.width = col_width;
        rt.invalidate();
        rt.frame(0.05);

        let (bar, _) = rt.presented("images-bar").expect("images-bar");
        let (load_btn, _) = rt.presented("load-images-btn").expect("load-images-btn");
        let (always_btn, _) = rt
            .presented("always-images-btn")
            .expect("always-images-btn");

        assert!(
            (bar[2] - expected_w).abs() < 1.0,
            "{col_width:?}: expected images-bar width {expected_w}, got {}",
            bar[2]
        );
        assert!(
            load_btn[0] >= bar[0] && always_btn[0] >= load_btn[0] + load_btn[2] - 0.5,
            "{col_width:?}: buttons overlapped or left bar ({load_btn:?} vs {always_btn:?} in {bar:?})"
        );
        assert!(
            always_btn[0] + always_btn[2] <= bar[0] + bar[2] + 0.5,
            "{col_width:?}: always-images-btn overflowed images-bar: btn_right={} > bar_right={}",
            always_btn[0] + always_btn[2],
            bar[0] + bar[2]
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reader_html_includes_mobile_viewport_allowing_pinch_zoom_and_mobile_css() {
    let doc = PreparedThread::from_messages(
        "fake:me@example.com",
        "t-vp",
        "Viewport",
        vec![ThreadMessage {
            id: 9,
            from: Some(Address {
                name: Some("Ada".to_string()),
                address: "ada@example.com".to_string(),
            }),
            to: vec![Address {
                name: None,
                address: "me@example.com".to_string(),
            }],
            date: 1_700_000_000_000,
            subject: "Viewport".to_string(),
            text: None,
            html: Some("<p>Mobile body</p>".to_string()),
            images_allowed: false,
            attachments: Vec::new(),
        }],
    );

    let (html, _) = build_reader_html(&doc, &HashSet::new(), &ThemePalette::normie_dark());
    assert!(
        html.contains(r#"<meta name="viewport" content="width=device-width, initial-scale=1.0">"#),
        "Reader HTML must include mobile viewport meta tag: {html}"
    );
    assert!(
        !html.contains("user-scalable=no") && !html.contains("maximum-scale=1"),
        "Reader viewport must allow pinch-zoom"
    );
    assert!(
        html.contains("@media (max-width: 600px)"),
        "Reader HTML must include responsive mobile padding/typography CSS"
    );
}

#[test]
fn reader_rebuilds_html_when_theme_changes_within_same_color_mode() {
    use normie_app::app::app_spec;
    use rune::{App, Env};

    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("normie-reader-theme-{}-{seq}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let db = dir.join("reader-theme.sqlite");
    let store = Store::open(&db).expect("open store");
    seed_fake_store_if_empty(
        &store,
        FakeSeedOptions {
            now_ms: Some(1_700_000_000_000),
            ..FakeSeedOptions::default()
        },
    )
    .expect("seed fake store");

    let mut rt = App::new(app_spec(|| unreachable!()))
        .init(move || {
            NormieApp::from_store(store, Appearance::default(), ColorMode::Dark).expect("init app")
        })
        .headless_runtime((1280.0, 820.0), Env::new(true, 2.0));

    rt.frame(0.0);
    let row = rt.state.rows[0].clone();
    assert!(rt.state.open_thread_row(row, None));
    rt.frame(0.05);

    let normie_html = rt
        .state
        .reader_host
        .last_html_snapshot()
        .expect("initial theme snapshot");
    assert!(normie_html.contains("background: #1a1725;"));

    rt.state
        .choose_theme("dracula", ColorMode::Dark, true, None);
    rt.invalidate();
    rt.frame(0.05);

    let dracula_html = rt
        .state
        .reader_host
        .last_html_snapshot()
        .expect("updated theme snapshot");
    assert_ne!(
        dracula_html, normie_html,
        "changing Theme within same ColorMode must rebuild Reader HTML CSS"
    );
    assert!(dracula_html.contains("color-scheme: dark;"));

    rt.state
        .choose_theme("normie-light", ColorMode::Light, false, None);
    rt.invalidate();
    rt.frame(0.05);
    let light_html = rt
        .state
        .reader_host
        .last_html_snapshot()
        .expect("light mode snapshot");
    assert!(light_html.contains("color-scheme: light;"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ios_webview_ops_dispatch_callbacks_scrolls_to_top_and_safe_drop() {
    use normie_app::app::app_spec;
    use normie_app::reader::webview_ios::{
        IosWebViewOps, WebViewBridge, dispatch_bridge_message, dispatch_edge_back,
        dispatch_open_url, register_webview_ops,
    };
    use rune::{App, Env};
    use std::ffi::CStr;
    use std::os::raw::{c_char, c_void};
    use std::sync::{Mutex, OnceLock};

    #[derive(Default)]
    struct Log {
        attached: usize,
        last_ctx: u64,
        loaded_html: Vec<String>,
        scroll_dirs: Vec<i32>,
        scrolls_to_top: Vec<bool>,
        resigned: usize,
        destroyed: usize,
    }

    static LOG: OnceLock<Mutex<Log>> = OnceLock::new();
    fn log() -> &'static Mutex<Log> {
        LOG.get_or_init(|| Mutex::new(Log::default()))
    }

    unsafe extern "C" fn attach(_container: *mut c_void, ctx_id: u64) -> *mut c_void {
        let mut g = log().lock().unwrap();
        g.attached += 1;
        g.last_ctx = ctx_id;
        0x1234usize as *mut c_void
    }
    unsafe extern "C" fn load_html(_bridge: *mut c_void, html: *const c_char) {
        let s = unsafe { CStr::from_ptr(html) }
            .to_string_lossy()
            .into_owned();
        log().lock().unwrap().loaded_html.push(s);
    }
    unsafe extern "C" fn scroll_page(_bridge: *mut c_void, dir: i32) {
        log().lock().unwrap().scroll_dirs.push(dir);
    }
    unsafe extern "C" fn resign_focus(_bridge: *mut c_void) {
        log().lock().unwrap().resigned += 1;
    }
    unsafe extern "C" fn set_scrolls_to_top(_bridge: *mut c_void, active: bool) {
        log().lock().unwrap().scrolls_to_top.push(active);
    }
    unsafe extern "C" fn destroy(_bridge: *mut c_void) {
        log().lock().unwrap().destroyed += 1;
    }

    register_webview_ops(IosWebViewOps {
        attach,
        load_html,
        scroll_page,
        resign_focus,
        set_scrolls_to_top,
        destroy,
    });

    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("normie-ios-wv-test-{}-{seq}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let store = Store::open(dir.join("db.sqlite")).expect("open store");
    seed_fake_store_if_empty(
        &store,
        FakeSeedOptions {
            now_ms: Some(1_700_000_000_000),
            ..FakeSeedOptions::default()
        },
    )
    .expect("seed");

    let app = App::new(app_spec(|| unreachable!()));
    let app_handle = app.handle();
    let mut rt = app
        .init(move || {
            NormieApp::from_store(store, Appearance::default(), ColorMode::Dark)
                .expect("init")
                .with_app_handle(app_handle)
        })
        .headless_runtime((393.0, 852.0), Env::new(true, 3.0));
    rt.frame(0.0);
    let row = rt.state.rows[0].clone();
    assert!(rt.state.open_thread_row(row, None));

    let handle = rt.state.app_handle.clone();
    let bridge = unsafe { WebViewBridge::attach_uikit_ptr(0x9999usize as *mut c_void, handle) }
        .expect("attach iOS WebViewBridge");
    let ctx_id = log().lock().unwrap().last_ctx;
    assert_ne!(ctx_id, 0);

    bridge.load_html("<html><body>ok</body></html>");
    bridge.set_scrolls_to_top(true);
    bridge.scroll_page(1);
    bridge.resign_focus();

    // Unsafe URLs must be blocked; https:// must update last_opened_url.
    dispatch_open_url(ctx_id, "javascript:alert(1)");
    rt.frame(0.02);
    assert!(rt.state.last_opened_url.is_none());

    dispatch_open_url(ctx_id, "https://example.com/reader-link");
    rt.frame(0.02);
    assert_eq!(
        rt.state.last_opened_url.as_deref(),
        Some("https://example.com/reader-link")
    );

    // Bridge key 'i' unlocks remote images via NormieApp::handle_key.
    dispatch_bridge_message(ctx_id, r#"{"type":"key","key":"i"}"#);
    rt.frame(0.02);
    assert!(
        !rt.state
            .reader
            .as_ref()
            .unwrap()
            .has_blocked_remote_images()
    );

    // Edge-swipe back closes Reader.
    dispatch_edge_back(ctx_id);
    rt.frame(0.02);
    assert!(rt.state.reader.is_none());

    drop(bridge);
    // Post-drop callbacks must be ignored safely without panicking.
    dispatch_edge_back(ctx_id);
    dispatch_open_url(ctx_id, "https://example.com/after-drop");
    rt.frame(0.02);
    assert_eq!(
        rt.state.last_opened_url.as_deref(),
        Some("https://example.com/reader-link")
    );

    let g = log().lock().unwrap();
    assert_eq!(g.attached, 1);
    assert_eq!(g.loaded_html, vec!["<html><body>ok</body></html>"]);
    assert_eq!(g.scrolls_to_top, vec![true, false]);
    assert_eq!(g.scroll_dirs, vec![1]);
    assert_eq!(g.resigned, 1);
    assert_eq!(g.destroyed, 1);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn opening_unread_thread_marks_read_in_ui_store_badge_and_replay_without_clobbering_undo() {
    use normie_app::app::app_spec;
    use normie_core::domain::{
        AccountKind, Mailbox, MailboxRole, RemoteHeader, SyncState, thread_row_key,
    };
    use normie_core::store::ApplyChangesBatch;
    use rune::{App, Env, Key, KeyEvent, Mods};
    use std::sync::{Arc, Mutex};

    let id = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "normie-reader-mark-read-{}-{id}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let db = dir.join("mark-read.sqlite");
    let store = Store::open(&db).expect("open store");
    let acct = "gmail:me@example.com";
    let now_ms = 1_700_000_000_000_i64;
    store
        .upsert_account(acct, AccountKind::Gmail, "me@example.com")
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
    let header = |uid: u32, tid: &str, subject: &str, flags: Vec<String>| RemoteHeader {
        uid,
        remote_id: format!("msg-{uid}"),
        thread_id: Some(tid.to_string()),
        message_id: Some(format!("<{tid}@example.com>")),
        in_reply_to: None,
        references: None,
        subject: subject.to_string(),
        from: Some(Address {
            name: Some("Sender".to_string()),
            address: "sender@example.com".to_string(),
        }),
        to: vec![Address {
            name: None,
            address: "me@example.com".to_string(),
        }],
        date: now_ms - (uid as i64) * 1_000,
        flags,
        labels: vec!["\\Inbox".to_string()],
        is_list: Some(false),
    };
    store
        .apply_changes(
            acct,
            "[Gmail]/All Mail",
            &ApplyChangesBatch {
                state: Some(SyncState {
                    uid_validity: "1".to_string(),
                    uid_next: 10,
                    highest_modseq: Some("1".to_string()),
                }),
                reset: false,
                headers: vec![
                    header(1, "t-1", "Unread One", vec![]),
                    header(2, "t-2", "Unread Two", vec![]),
                    header(3, "t-3", "Unread Three", vec![]),
                    header(4, "t-4", "Already Read Four", vec!["\\Seen".to_string()]),
                ],
                ..ApplyChangesBatch::default()
            },
            now_ms,
        )
        .unwrap();

    let replays: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let replays_cb = Arc::clone(&replays);
    let store_check = store.clone();

    let mut rt = App::new(app_spec(|| unreachable!()))
        .init(move || {
            NormieApp::from_store(store, Appearance::default(), ColorMode::System)
                .expect("init app")
                .with_replay_requester(Arc::new(move |acct_id| {
                    replays_cb.lock().unwrap().push(acct_id.to_string());
                }))
        })
        .headless_runtime((1280.0, 820.0), Env::new(false, 2.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.rows.len(), 4);
    assert_eq!(rt.state.unread_badge_count(), 3);
    assert_eq!(rt.state.tray_unread_count(), 3);

    // 1. Open unread t-1 with Enter -> marked read in UI, SQLite, badge/tray, and replay queued; NOT on undo stack.
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.reader.is_some());
    assert!(
        !rt.state.rows[0].unread,
        "opening unread Thread must clear rows[0].unread"
    );
    assert!(
        !rt.state.all_rows[0].unread,
        "opening unread Thread must clear all_rows[0].unread"
    );
    assert!(
        !store_check.thread_row(acct, "t-1").unwrap().unwrap().unread,
        "opening unread Thread must persist unread=false in SQLite"
    );
    assert_eq!(rt.state.unread_badge_count(), 2);
    assert_eq!(rt.state.tray_unread_count(), 2);
    assert_eq!(replays.lock().unwrap().as_slice(), &[acct]);
    let pending = store_check.pending_changes(acct, i64::MAX).unwrap();
    assert!(
        pending.iter().any(|c| {
            c.thread_key == "t-1"
                && c.edit
                    .add_flags
                    .as_ref()
                    .is_some_and(|fs| fs.iter().any(|f| f == "\\Seen"))
        }),
        "opening unread Thread must queue \\Seen pending change: {pending:?}"
    );
    assert!(
        rt.state.undo_stack.is_empty(),
        "opening a Thread must not push onto undo_stack"
    );

    let send_text = |rt: &mut rune::Runtime<NormieApp>, ch: &str| {
        rt.key(KeyEvent {
            key: Key::Text(ch.to_string()),
            mods: Mods::default(),
        });
        rt.frame(1.0 / 60.0);
    };

    // 2. Press 'e' (Done) while Reader is open on t-1 -> auto-advances to unread t-2 and marks t-2 read;
    // pressing 'z' must still undo Done on t-1 (auto-read of t-2 must not clobber undo_stack).
    send_text(&mut rt, "e");
    assert_eq!(
        rt.state.reader.as_ref().map(|r| r.thread_key.as_str()),
        Some("t-2")
    );
    assert!(!rt.state.rows[0].unread, "auto-advanced t-2 must be read");
    assert!(!store_check.thread_row(acct, "t-2").unwrap().unwrap().unread);
    assert_eq!(rt.state.unread_badge_count(), 1);

    send_text(&mut rt, "z");
    assert!(
        rt.state.rows.iter().any(|r| r.thread_key == "t-1"),
        "pressing 'z' after Done must restore t-1 rather than undoing auto-read"
    );
    assert_eq!(
        rt.state.reader.as_ref().map(|r| r.thread_key.as_str()),
        Some("t-1")
    );

    // 3. With Reader open on t-1 (read), press 'u' -> marks unread; press 'u' -> marks read; press 'z' -> undoes back to unread and stays unread.
    send_text(&mut rt, "u");
    assert!(rt.state.rows[0].unread);
    send_text(&mut rt, "u");
    assert!(!rt.state.rows[0].unread);
    send_text(&mut rt, "z");
    assert!(
        rt.state.rows[0].unread,
        "undoing Mark Read while Reader is open on the same Thread must keep it unread"
    );
    assert!(
        store_check.thread_row(acct, "t-1").unwrap().unwrap().unread,
        "SQLite must stay unread after undoing Mark Read on active Reader Thread"
    );

    // 4. Opening already-read t-4 must NOT queue another replay or change.
    let replay_count_before = replays.lock().unwrap().len();
    let pending_count_before = store_check.pending_changes(acct, i64::MAX).unwrap().len();
    let t4_idx = rt
        .state
        .rows
        .iter()
        .position(|r| r.thread_key == "t-4")
        .unwrap();
    let t4_key = thread_row_key(acct, "t-4");
    assert!(rt.state.open_thread_at(t4_idx, None));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.reader.as_ref().unwrap().key, t4_key);
    assert_eq!(replays.lock().unwrap().len(), replay_count_before);
    assert_eq!(
        store_check.pending_changes(acct, i64::MAX).unwrap().len(),
        pending_count_before
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reader_reloads_when_pending_body_arrives_while_open_and_on_reopen() {
    use normie_core::domain::{AccountKind, Mailbox, MailboxRole, RemoteHeader, SyncState};
    use normie_core::store::{ApplyChangesBatch, BodyInput};

    let id = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "normie-reader-pending-body-{}-{id}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let db = dir.join("reader-pending.sqlite");
    let store = Store::open(&db).expect("open store");
    let acct = "gmail:me@example.com";
    let now_ms = 1_700_000_000_000_i64;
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

    let header = |uid: u32, tid: &str, subject: &str| RemoteHeader {
        uid,
        remote_id: format!("gm-{uid}"),
        thread_id: Some(tid.to_string()),
        message_id: Some(format!("<{tid}@example.com>")),
        in_reply_to: None,
        references: None,
        subject: subject.to_string(),
        from: Some(Address {
            name: Some("Ada".to_string()),
            address: "ada@example.com".to_string(),
        }),
        to: vec![Address {
            name: None,
            address: "me@example.com".to_string(),
        }],
        date: now_ms - (uid as i64) * 1_000,
        flags: vec![],
        labels: vec!["\\Inbox".to_string()],
        is_list: Some(false),
    };

    store
        .apply_changes(
            acct,
            "[Gmail]/All Mail",
            &ApplyChangesBatch {
                state: Some(SyncState {
                    uid_validity: "1".to_string(),
                    uid_next: 105,
                    highest_modseq: Some("10".to_string()),
                }),
                reset: true,
                headers: vec![
                    header(101, "t-pending-1", "Pending One"),
                    header(102, "t-pending-2", "Pending Two"),
                ],
                ..ApplyChangesBatch::default()
            },
            now_ms,
        )
        .unwrap();

    let mut app = NormieApp::from_store(store.clone(), Appearance::default(), ColorMode::Dark)
        .expect("init app");
    // Allow background prefetcher to cache adjacent rows while header-only.
    std::thread::sleep(std::time::Duration::from_millis(80));

    assert_eq!(app.rows.len(), 2);
    let row1 = app.rows[0].clone();
    let row2 = app.rows[1].clone();

    // 1. Open thread 1 while header-only: renders placeholder "Downloading this message…".
    assert!(app.open_thread_row(row1.clone(), None));
    let pending_html = app
        .reader_host
        .last_html_snapshot()
        .expect("pending html snapshot");
    assert!(
        pending_html.contains("Downloading this message…"),
        "expected pending placeholder before body download: {pending_html}"
    );

    // 2. Bodies finish downloading into SQLite and refresh_inbox() fires.
    let raw1 = b"From: Ada <ada@example.com>\r\nSubject: Pending One\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<p>Body One Arrived</p>\r\n".to_vec();
    let raw2 = b"From: Ada <ada@example.com>\r\nSubject: Pending Two\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<p>Body Two Arrived</p>\r\n".to_vec();
    store
        .put_bodies(
            acct,
            "[Gmail]/All Mail",
            &[
                BodyInput {
                    uid: 101,
                    raw: raw1,
                    text: "Body One Arrived".to_string(),
                },
                BodyInput {
                    uid: 102,
                    raw: raw2,
                    text: "Body Two Arrived".to_string(),
                },
            ],
        )
        .unwrap();
    app.refresh_inbox().unwrap();

    // Active open Reader must immediately reload with the downloaded body.
    let live_html = app
        .reader_host
        .last_html_snapshot()
        .expect("live html snapshot");
    assert!(
        !live_html.contains("Downloading this message…"),
        "open Reader stayed stuck on Downloading this message…: {live_html}"
    );
    assert!(
        live_html.contains("Body One Arrived"),
        "open Reader missing downloaded body: {live_html}"
    );

    // Closing and re-opening thread 1 must also show the downloaded body.
    app.close_reader(None);
    assert!(app.open_thread_row(row1, None));
    let reopened_html = app
        .reader_host
        .last_html_snapshot()
        .expect("reopened html snapshot");
    assert!(
        !reopened_html.contains("Downloading this message…")
            && reopened_html.contains("Body One Arrived"),
        "reopened Reader stayed stuck or missing body: {reopened_html}"
    );

    // Opening thread 2 (which was prefetched while header-only) must also show the downloaded body.
    assert!(app.open_thread_row(row2, None));
    let html2 = app
        .reader_host
        .last_html_snapshot()
        .expect("thread 2 html snapshot");
    assert!(
        !html2.contains("Downloading this message…") && html2.contains("Body Two Arrived"),
        "prefetched thread 2 stayed stuck on Downloading this message…: {html2}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reader_reloads_archived_thread_on_threads_changed_and_skips_unchanged_flag_sync() {
    use normie_core::domain::{
        AccountKind, Mailbox, MailboxRole, RemoteHeader, SyncState, thread_row_key,
    };
    use normie_core::store::{ApplyChangesBatch, BodyInput};

    let id = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "normie-reader-archived-body-{}-{id}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let db = dir.join("reader-archived.sqlite");
    let store = Store::open(&db).expect("open store");
    let acct = "gmail:me@example.com";
    let now_ms = 1_700_000_000_000_i64;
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

    // Insert an archived (non-Inbox) header-only thread.
    store
        .apply_changes(
            acct,
            "[Gmail]/All Mail",
            &ApplyChangesBatch {
                state: Some(SyncState {
                    uid_validity: "1".to_string(),
                    uid_next: 202,
                    highest_modseq: Some("10".to_string()),
                }),
                reset: true,
                headers: vec![RemoteHeader {
                    uid: 201,
                    remote_id: "gm-201".to_string(),
                    thread_id: Some("t-archived".to_string()),
                    message_id: Some("<archived-201@example.com>".to_string()),
                    in_reply_to: None,
                    references: None,
                    subject: "Archived Subject".to_string(),
                    from: Some(Address {
                        name: Some("Ada".to_string()),
                        address: "ada@example.com".to_string(),
                    }),
                    to: vec![Address {
                        name: None,
                        address: "me@example.com".to_string(),
                    }],
                    date: now_ms,
                    flags: vec![],
                    labels: vec![],
                    is_list: Some(false),
                }],
                ..ApplyChangesBatch::default()
            },
            now_ms,
        )
        .unwrap();

    let mut app = NormieApp::from_store(store.clone(), Appearance::default(), ColorMode::Dark)
        .expect("init app");
    assert!(app.rows.is_empty(), "archived thread must not be in Inbox");

    let archived_row = store
        .thread_row(acct, "t-archived")
        .unwrap()
        .expect("archived thread_row");
    assert!(app.open_thread_row(archived_row, None));
    assert!(
        app.reader_host
            .last_html_snapshot()
            .unwrap()
            .contains("Downloading this message…")
    );

    // 1. Body arrives for archived thread: put_bodies returns inbox_changed == false,
    // so only on_threads_changed fires (no refresh_inbox()).
    let raw = b"From: Ada <ada@example.com>\r\nSubject: Archived Subject\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<p>Archived Body Loaded</p><img src=\"https://cdn.example/pic.png\">\r\n".to_vec();
    let put_res = store
        .put_bodies(
            acct,
            "[Gmail]/All Mail",
            &[BodyInput {
                uid: 201,
                raw,
                text: "Archived Body Loaded".to_string(),
            }],
        )
        .unwrap();
    assert!(!put_res.inbox_changed);
    let expected_key = thread_row_key(acct, "t-archived");
    assert_eq!(put_res.thread_keys, vec![expected_key.clone()]);

    app.on_threads_changed(&put_res.thread_keys);

    let loaded_html = app
        .reader_host
        .last_html_snapshot()
        .expect("loaded archived html");
    assert!(
        !loaded_html.contains("Downloading this message…")
            && loaded_html.contains("Archived Body Loaded"),
        "archived Reader must reload via on_threads_changed: {loaded_html}"
    );

    // 2. Unlock session remote images, then simulate a flag-only update (e.g. \Seen echo).
    assert!(app.load_reader_images(false));
    let rev_before = app.reader.as_ref().unwrap().render_revision;
    let allowed_before = app
        .reader
        .as_ref()
        .unwrap()
        .session_allowed_messages
        .clone();
    assert!(!allowed_before.is_empty());

    app.on_threads_changed(&[expected_key]);

    let open_after = app.reader.as_ref().unwrap();
    assert_eq!(
        open_after.render_revision, rev_before,
        "flag/unchanged on_threads_changed must not bump render_revision"
    );
    assert_eq!(
        open_after.session_allowed_messages, allowed_before,
        "session_allowed_messages must be preserved across on_threads_changed"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
