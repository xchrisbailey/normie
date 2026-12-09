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
