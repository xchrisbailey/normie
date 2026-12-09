use base64::Engine as _;
use mail_parser::MessageParser;
use normie_core::domain::{Address, AttachmentPayload, OutgoingMessage};
use normie_sync::imap_provider::StaticTokenProvider;
use normie_sync::mock_smtp::{MockSmtpAuthMode, MockSmtpConfig, MockSmtpServer};
use normie_sync::smtp::{
    MailSendTransport, SmtpAuth, SmtpConfig, SmtpSecurity, SmtpSender, build_draft_mime,
    build_mime, markdown_to_html,
};
use std::sync::Arc;
use std::time::Duration;

fn sample_message() -> OutgoingMessage {
    OutgoingMessage {
        account_id: "gmail:me@example.com".to_string(),
        from: Address {
            name: Some("Chris".to_string()),
            address: "me@example.com".to_string(),
        },
        to: vec![Address {
            name: Some("Alice".to_string()),
            address: "alice@example.com".to_string(),
        }],
        cc: vec![Address {
            name: None,
            address: "carol@example.com".to_string(),
        }],
        bcc: vec![Address {
            name: Some("Secret".to_string()),
            address: "bcc-secret@example.com".to_string(),
        }],
        subject: "Markdown + Bcc test".to_string(),
        body: "Hello **world**\nNext line with <script>alert(1)</script>".to_string(),
        in_reply_to: Some("<parent@example.com>".to_string()),
        references: Some(vec![
            "<root@example.com>".to_string(),
            "<parent@example.com>".to_string(),
        ]),
        attachments: vec![AttachmentPayload {
            filename: "note.txt".to_string(),
            content_type: "text/plain".to_string(),
            content_base64: base64::engine::general_purpose::STANDARD.encode(b"attachment bytes"),
            ..Default::default()
        }],
        remind_at: None,
    }
}

#[test]
fn markdown_to_html_converts_gfm_breaks_and_escapes_raw_html() {
    let html = markdown_to_html("**Bold** and ~~strike~~\nLine 2\n\n<script>alert(1)</script>");
    assert!(html.contains("<strong>Bold</strong>"));
    assert!(html.contains("<del>strike</del>"));
    assert!(html.contains("<br"));
    assert!(!html.contains("<script>"));
    assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
}

#[test]
fn build_mime_omits_bcc_header_and_populates_full_envelope_and_reply_headers() {
    let msg = sample_message();
    let built = build_mime(&msg, "<msg-123@example.com>", Some(1_700_000_000)).unwrap();

    let raw_str = String::from_utf8_lossy(&built.raw);
    assert!(
        !raw_str.to_ascii_lowercase().contains("\nbcc:")
            && !raw_str.to_ascii_lowercase().starts_with("bcc:"),
        "raw MIME must never contain Bcc header:\n{raw_str}"
    );
    assert!(!raw_str.contains("bcc-secret@example.com"));

    assert_eq!(built.envelope_from, "me@example.com");
    assert_eq!(
        built.envelope_to,
        vec![
            "alice@example.com".to_string(),
            "carol@example.com".to_string(),
            "bcc-secret@example.com".to_string(),
        ]
    );

    let parsed = MessageParser::default().parse(&built.raw).unwrap();
    assert_eq!(parsed.subject(), Some("Markdown + Bcc test"));
    assert_eq!(parsed.message_id(), Some("msg-123@example.com"));
    assert_eq!(
        parsed.in_reply_to().and_then(|l| l.iter().next()),
        Some("parent@example.com")
    );
    let refs: Vec<&str> = parsed
        .references()
        .map(|l| l.iter().collect())
        .unwrap_or_default();
    assert_eq!(refs, vec!["root@example.com", "parent@example.com"]);
    assert!(
        parsed
            .body_html(0)
            .is_some_and(|h| h.contains("<strong>world</strong>"))
    );
    assert!(
        parsed
            .body_text(0)
            .is_some_and(|t| t.contains("Hello **world**"))
    );
    assert_eq!(parsed.attachments().count(), 1);
}

#[tokio::test]
async fn smtp_delivers_xoauth2_and_bcc_envelope_without_leaking_bcc_header() {
    let server = MockSmtpServer::start(MockSmtpConfig {
        auth: MockSmtpAuthMode::XOauth2 {
            user: "me@example.com".to_string(),
            token: "tok-123".to_string(),
        },
    })
    .await
    .unwrap();

    let transport = MailSendTransport::new(SmtpConfig {
        host: "127.0.0.1".to_string(),
        port: server.port(),
        security: SmtpSecurity::Plaintext,
        auth: SmtpAuth::XOauth2 {
            user: "me@example.com".to_string(),
            token_provider: Arc::new(StaticTokenProvider("tok-123".to_string())),
        },
        tls_config: None,
        timeout: Duration::from_secs(5),
    });

    let msg = sample_message();
    let built = build_mime(&msg, "<msg-456@example.com>", Some(1_700_000_000)).unwrap();
    transport.send(&built).await.unwrap();

    let state = server.state().lock().await;
    assert_eq!(state.received.len(), 1);
    let captured = &state.received[0];
    assert_eq!(captured.mail_from, "me@example.com");
    assert_eq!(
        captured.rcpt_to,
        vec![
            "alice@example.com",
            "carol@example.com",
            "bcc-secret@example.com"
        ]
    );
    let wire_data = String::from_utf8_lossy(&captured.raw_data);
    assert!(!wire_data.to_ascii_lowercase().contains("bcc:"));
    assert!(!wire_data.contains("bcc-secret@example.com"));
    let parsed_wire = MessageParser::default().parse(&captured.raw_data).unwrap();
    assert_eq!(
        parsed_wire.in_reply_to().and_then(|l| l.iter().next()),
        Some("parent@example.com")
    );
    let wire_refs: Vec<&str> = parsed_wire
        .references()
        .map(|l| l.iter().collect())
        .unwrap_or_default();
    assert_eq!(wire_refs, vec!["root@example.com", "parent@example.com"]);
}

#[tokio::test]
async fn smtp_classifies_5xx_permanent_vs_4xx_transient_errors() {
    let server = MockSmtpServer::start(MockSmtpConfig {
        auth: MockSmtpAuthMode::PlainOrLogin {
            user: "me@example.com".to_string(),
            password: "pw".to_string(),
        },
    })
    .await
    .unwrap();

    let transport = MailSendTransport::new(SmtpConfig {
        host: "127.0.0.1".to_string(),
        port: server.port(),
        security: SmtpSecurity::Plaintext,
        auth: SmtpAuth::Password {
            user: "me@example.com".to_string(),
            password: "pw".to_string(),
        },
        tls_config: None,
        timeout: Duration::from_secs(5),
    });

    let msg = sample_message();
    let built = build_mime(&msg, "<msg-err@example.com>", Some(1_700_000_000)).unwrap();

    {
        let mut st = server.state().lock().await;
        st.next_rcpt_error = Some((550, "5.1.1 User unknown".to_string()));
    }
    let err_5xx = transport.send(&built).await.unwrap_err();
    assert!(err_5xx.is_permanent(), "expected 550 permanent: {err_5xx}");

    {
        let mut st = server.state().lock().await;
        st.next_data_error = Some((451, "4.3.0 Try again later".to_string()));
    }
    let err_4xx = transport.send(&built).await.unwrap_err();
    assert!(!err_4xx.is_permanent(), "expected 451 transient: {err_4xx}");
}

#[tokio::test]
async fn build_draft_mime_allows_empty_recipients_and_smtp_transmits_path_and_base64_attachments() {
    let tmp_dir = std::env::temp_dir().join(format!("normie-smtp-att-{}", std::process::id()));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let pdf_path = tmp_dir.join("invoice.pdf");
    let pdf_bytes = b"%PDF-1.4\nhello attachment\n";
    std::fs::write(&pdf_path, pdf_bytes).unwrap();

    // Draft with no recipients yet still builds valid MIME
    let mut draft_msg = sample_message();
    draft_msg.to.clear();
    draft_msg.cc.clear();
    draft_msg.bcc.clear();
    let draft_built =
        build_draft_mime(&draft_msg, "<draft-1@example.com>", Some(1_700_000_000)).unwrap();
    let parsed_draft = MessageParser::default().parse(&draft_built.raw).unwrap();
    assert_eq!(parsed_draft.subject(), Some("Markdown + Bcc test"));
    assert_eq!(parsed_draft.attachments().count(), 1);

    // Outgoing message with both inline base64 and file-path-backed attachments transmits over SMTP
    let mut msg = sample_message();
    msg.attachments.push(AttachmentPayload {
        filename: "invoice.pdf".to_string(),
        content_type: "application/pdf".to_string(),
        content_base64: String::new(),
        path: Some(pdf_path.to_string_lossy().to_string()),
        size_bytes: Some(pdf_bytes.len() as u64),
    });

    let server = MockSmtpServer::start(MockSmtpConfig::default())
        .await
        .unwrap();
    let transport = MailSendTransport::new(SmtpConfig {
        host: "127.0.0.1".to_string(),
        port: server.port(),
        security: SmtpSecurity::Plaintext,
        auth: SmtpAuth::None,
        tls_config: None,
        timeout: Duration::from_secs(5),
    });
    let built = build_mime(&msg, "<msg-att@example.com>", Some(1_700_000_000)).unwrap();
    transport.send(&built).await.unwrap();

    let state = server.state().lock().await;
    assert_eq!(state.received.len(), 1);
    let parsed = MessageParser::default()
        .parse(&state.received[0].raw_data)
        .unwrap();
    let atts: Vec<_> = parsed.attachments().collect();
    assert_eq!(atts.len(), 2);
    assert_eq!(atts[0].attachment_name(), Some("note.txt"));
    assert_eq!(atts[0].decoded().as_ref(), b"attachment bytes");
    assert_eq!(atts[1].attachment_name(), Some("invoice.pdf"));
    assert_eq!(atts[1].decoded().as_ref(), pdf_bytes);

    let _ = std::fs::remove_dir_all(&tmp_dir);
}
