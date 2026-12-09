use normie_sync::mime::{
    INLINE_IMAGE_LIMIT_BYTES, embed_inline_cid_images, extract_text, parse_raw_message,
    snippet_of,
};

#[test]
fn parses_multipart_alternative_with_inline_cid_and_attachment() {
    let raw = concat!(
        "From: =?UTF-8?Q?Ada_Lovelace?= <ada@example.com>\r\n",
        "To: Grace Hopper <grace@example.com>\r\n",
        "Subject: =?UTF-8?B?UmVwb3J0IPCfkqE=?=\r\n",
        "Date: Tue, 08 Dec 2026 12:00:00 +0000\r\n",
        "Message-ID: <msg-1@example.com>\r\n",
        "In-Reply-To: <parent-0@example.com>\r\n",
        "References: <root-0@example.com> <parent-0@example.com>\r\n",
        "List-Unsubscribe: <https://example.com/unsub>\r\n",
        "MIME-Version: 1.0\r\n",
        "Content-Type: multipart/mixed; boundary=\"mix\"\r\n",
        "\r\n",
        "--mix\r\n",
        "Content-Type: multipart/related; boundary=\"rel\"\r\n",
        "\r\n",
        "--rel\r\n",
        "Content-Type: multipart/alternative; boundary=\"alt\"\r\n",
        "\r\n",
        "--alt\r\n",
        "Content-Type: text/plain; charset=utf-8\r\n",
        "\r\n",
        "> Quoted line\r\nHello from Ada!\r\n",
        "--alt\r\n",
        "Content-Type: text/html; charset=utf-8\r\n",
        "\r\n",
        "<p>Hello from <b>Ada</b> <img src=\"cid:logo123\"></p>\r\n",
        "--alt--\r\n",
        "--rel\r\n",
        "Content-Type: image/png; name=\"logo.png\"\r\n",
        "Content-Disposition: inline; filename=\"logo.png\"\r\n",
        "Content-ID: <logo123>\r\n",
        "Content-Transfer-Encoding: base64\r\n",
        "\r\n",
        "iVBORw0KGgo=\r\n",
        "--rel--\r\n",
        "--mix\r\n",
        "Content-Type: application/pdf; name=\"report.pdf\"\r\n",
        "Content-Disposition: attachment; filename=\"report.pdf\"\r\n",
        "Content-Transfer-Encoding: base64\r\n",
        "\r\n",
        "JVBERi0xLjQK\r\n",
        "--mix--\r\n",
    );

    let parsed = parse_raw_message(raw.as_bytes());
    assert_eq!(parsed.subject, "Report 💡");
    assert_eq!(
        parsed.from.as_ref().map(|a| a.address.as_str()),
        Some("ada@example.com")
    );
    assert_eq!(
        parsed.from.as_ref().and_then(|a| a.name.as_deref()),
        Some("Ada Lovelace")
    );
    assert_eq!(parsed.to.len(), 1);
    assert_eq!(parsed.to[0].address, "grace@example.com");
    assert_eq!(parsed.message_id.as_deref(), Some("<msg-1@example.com>"));
    assert_eq!(
        parsed.in_reply_to.as_deref(),
        Some("<parent-0@example.com>")
    );
    assert_eq!(
        parsed.references,
        vec![
            "<root-0@example.com>".to_string(),
            "<parent-0@example.com>".to_string()
        ]
    );
    assert!(parsed.date_ms > 0);
    assert!(parsed.is_list);
    assert!(parsed.text.contains("Hello from Ada!"));
    assert_eq!(parsed.snippet, "Hello from Ada!");
    assert_eq!(parsed.inline_assets.len(), 1);
    assert_eq!(parsed.inline_assets[0].content_id, "logo123");
    assert_eq!(parsed.inline_assets[0].content_type, "image/png");
    assert_eq!(parsed.attachments.len(), 1);
    assert_eq!(parsed.attachments[0].filename, "report.pdf");
    assert_eq!(parsed.attachments[0].content_type, "application/pdf");
    assert_eq!(parsed.attachments[0].size, 9);

    let html = parsed.html.as_deref().unwrap();
    let embedded = embed_inline_cid_images(html, &parsed.inline_assets, INLINE_IMAGE_LIMIT_BYTES);
    assert!(embedded.contains("data:image/png;base64,iVBORw0KGgo="));
    assert!(!embedded.contains("cid:logo123"));
}

#[test]
fn extracts_plain_text_fallback_from_html_only_message() {
    let raw = concat!(
        "From: newsletter@example.com\r\n",
        "Subject: HTML Only\r\n",
        "Content-Type: text/html; charset=utf-8\r\n",
        "\r\n",
        "<div><h1>Welcome</h1><p>First paragraph.</p></div>",
    );

    let text = extract_text(raw.as_bytes());
    assert!(text.contains("Welcome"));
    assert!(text.contains("First paragraph."));
    assert_eq!(snippet_of(&text), "Welcome First paragraph.");
}
