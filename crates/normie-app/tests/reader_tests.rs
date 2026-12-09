use normie_app::app::NormieApp;
use normie_app::commands::dispatch_command;
use normie_app::reader::{
    LinkDecision, build_csp, build_reader_html, classify_navigation_url, is_forwarded_reader_key,
};
use normie_app::ui::palette::filtered_items;
use normie_app::ui::theme::ThemePalette;
use normie_core::config::{Appearance, ColorMode};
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
