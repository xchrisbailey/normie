use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use normie_core::mime::{extract_attachment_content, parse_message_body, resolve_cid_images};

const ONE_BY_ONE_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0xF8, 0xCF, 0xC0, 0xF0,
    0x1F, 0x00, 0x05, 0x00, 0x01, 0xFF, 0x89, 0x99, 0x3D, 0x1D, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45,
    0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
];

fn sample_multipart_mime() -> Vec<u8> {
    let png_b64 = STANDARD.encode(ONE_BY_ONE_PNG);
    let doc_b64 = STANDARD.encode(b"Quarterly budget: $42,000");
    format!(
        "From: Ada <ada@example.com>\r\n\
         To: Me <me@example.com>\r\n\
         Subject: Inline & Attachment\r\n\
         MIME-Version: 1.0\r\n\
         Content-Type: multipart/mixed; boundary=\"mix\"\r\n\
         \r\n\
         --mix\r\n\
         Content-Type: multipart/related; boundary=\"rel\"\r\n\
         \r\n\
         --rel\r\n\
         Content-Type: text/html; charset=\"utf-8\"\r\n\
         \r\n\
         <p>Hi</p><img src=\"cid:logo@normie\"><img src=\"cid:logo2@normie\">\r\n\
         --rel\r\n\
         Content-Type: image/png; name=\"logo.png\"\r\n\
         Content-Transfer-Encoding: base64\r\n\
         Content-ID: <logo@normie>\r\n\
         Content-Disposition: inline; filename=\"logo.png\"\r\n\
         \r\n\
         {png_b64}\r\n\
         --rel--\r\n\
         --mix\r\n\
         Content-Type: text/plain; name=\"budget.txt\"\r\n\
         Content-Transfer-Encoding: base64\r\n\
         Content-Disposition: attachment; filename=\"budget.txt\"\r\n\
         \r\n\
         {doc_b64}\r\n\
         --mix--\r\n"
    )
    .into_bytes()
}

#[test]
fn parses_inline_cid_images_and_non_inline_attachments_from_mime() {
    let raw = sample_multipart_mime();
    let parsed = parse_message_body(&raw);
    let expected_data_uri = format!("data:image/png;base64,{}", STANDARD.encode(ONE_BY_ONE_PNG));

    let html = parsed.html.as_deref().expect("html body should exist");
    assert!(
        html.contains(&expected_data_uri),
        "cid:logo@normie should resolve to data:image/png;base64,...: {html}"
    );
    assert!(
        !html.contains("cid:logo@normie"),
        "resolved cid:logo@normie should be replaced: {html}"
    );
    assert!(
        html.contains("cid:logo2@normie"),
        "unrelated cid:logo2@normie must not be corrupted by prefix match: {html}"
    );

    assert_eq!(parsed.attachments.len(), 1);
    let att = &parsed.attachments[0];
    assert_eq!(att.filename, "budget.txt");
    assert_eq!(att.content_type, "text/plain");
    assert_eq!(att.size, b"Quarterly budget: $42,000".len() as u64);
    assert!(att.part_id.is_some());

    let extracted = extract_attachment_content(&raw, att.index).expect("attachment content");
    assert_eq!(extracted.filename, "budget.txt");
    assert_eq!(extracted.content_type, "text/plain");
    assert_eq!(extracted.content, b"Quarterly budget: $42,000");

    // Direct cid: resolution against existing HTML works identically.
    let resolved = resolve_cid_images("<img src=\"CID:logo@normie\">", &raw);
    assert!(resolved.contains(&expected_data_uri));
}

#[test]
fn skips_svg_cid_images_and_treats_plain_only_as_text_not_html() {
    let raw = b"From: Ada <ada@example.com>\r\n\
        To: Me <me@example.com>\r\n\
        Subject: Plain + SVG CID\r\n\
        MIME-Version: 1.0\r\n\
        Content-Type: text/plain; charset=\"utf-8\"\r\n\
        \r\n\
        Just plain text.\r\n";
    let parsed = parse_message_body(raw);
    assert_eq!(parsed.text.as_deref(), Some("Just plain text."));
    assert!(parsed.html.is_none());
    assert!(parsed.attachments.is_empty());

    let svg_raw = "From: Ada <ada@example.com>\r\n\
         Subject: SVG\r\n\
         MIME-Version: 1.0\r\n\
         Content-Type: multipart/related; boundary=\"r\"\r\n\
         \r\n\
         --r\r\n\
         Content-Type: text/html; charset=\"utf-8\"\r\n\
         \r\n\
         <img src=\"cid:x@y\">\r\n\
         --r\r\n\
         Content-Type: image/svg+xml\r\n\
         Content-ID: <x@y>\r\n\
         Content-Disposition: inline\r\n\
         \r\n\
         <svg xmlns=\"http://www.w3.org/2000/svg\"></svg>\r\n\
         --r--\r\n";
    let parsed_svg = parse_message_body(svg_raw.as_bytes());
    let html = parsed_svg.html.unwrap();
    assert!(!html.contains("data:image/svg+xml"));
}
