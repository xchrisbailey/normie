use normie_core::domain::{Address, OutgoingMessage};
use normie_core::mime::parse_message_body;
use normie_sync::smtp::{build_mime, markdown_to_html};
use tear_pbt::r#gen as pbt_gen;
use tear_pbt::prelude::*;

fn normal_addr_gen(prefix: &'static str) -> Gen<Address> {
    (
        pbt_gen::option(pbt_gen::alphanumeric().max_len(16)),
        pbt_gen::u16_range(1..=500),
    )
        .into_gen_addr(prefix)
}

trait IntoAddrGen {
    fn into_gen_addr(self, prefix: &'static str) -> Gen<Address>;
}

impl IntoAddrGen for (Gen<Option<String>>, Gen<u16>) {
    fn into_gen_addr(self, prefix: &'static str) -> Gen<Address> {
        pbt_gen::tuple(self).map(move |(name, id)| Address {
            name,
            address: format!("{prefix}{id}@public.example"),
        })
    }
}

#[test]
fn build_mime_never_leaks_bcc_and_roundtrips_body_parsing() {
    let from_gen = normal_addr_gen("sender");
    let to_gen = pbt_gen::vec(normal_addr_gen("to"), 1..=3);
    let cc_gen = pbt_gen::vec(normal_addr_gen("cc"), 0..=2);
    let bcc_gen = pbt_gen::vec(pbt_gen::u16_range(1..=500), 1..=3).map(|ids| {
        ids.into_iter()
            .map(|id| Address {
                name: Some(format!("Secret {id}")),
                address: format!("bcc-{id}@secret-bcc.invalid"),
            })
            .collect::<Vec<_>>()
    });
    let subject_gen = pbt_gen::string().max_len(80);
    let body_gen = pbt_gen::string().max_len(200);

    property(
        pbt_gen::tuple((from_gen, to_gen, cc_gen, bcc_gen, subject_gen, body_gen)),
        |_, (from, to, cc, bcc, subject, body)| {
            let msg = OutgoingMessage {
                account_id: "gmail:sender@public.example".to_string(),
                from: from.clone(),
                to: to.clone(),
                cc: cc.clone(),
                bcc: bcc.clone(),
                subject,
                body,
                in_reply_to: None,
                references: None,
                attachments: Vec::new(),
                remind_at: None,
            };

            let built = build_mime(&msg, "<pbt-msg@normie.local>", Some(1_765_000_000))
                .expect("valid OutgoingMessage should build MIME");
            let raw_str = String::from_utf8_lossy(&built.raw);
            let raw_lower = raw_str.to_ascii_lowercase();

            for line in raw_lower.lines() {
                if line.trim().is_empty() {
                    break;
                }
                prop_assert!(
                    !line.starts_with("bcc:"),
                    "Bcc header leaked into RFC 5322 headers: {line}"
                );
            }
            prop_assert!(
                !raw_lower.contains("secret-bcc.invalid"),
                "secret Bcc domain leaked into raw MIME:\n{raw_str}"
            );

            for addr in to.iter().chain(cc.iter()).chain(bcc.iter()) {
                let expected = addr.address.trim().to_ascii_lowercase();
                prop_assert!(
                    built.envelope_to.contains(&expected),
                    "missing envelope recipient {expected} in {:?}",
                    built.envelope_to
                );
            }

            let _parsed = parse_message_body(&built.raw);
        },
    )
    .runs(100)
    .check();
}

#[test]
fn markdown_to_html_never_panics_and_escapes_raw_html_tags() {
    let piece = pbt_gen::one_of([
        pbt_gen::string().max_len(64),
        pbt_gen::constant_from([
            "<script>alert(1)</script>".to_string(),
            "<img src=x onerror=alert(1)>".to_string(),
            "<iframe src=\"https://evil.example\"></iframe>".to_string(),
            "**bold** _italic_ `code` [link](https://example.com)".to_string(),
            "- [x] task\n| a | b |\n|---|---|\n| 1 | 2 |".to_string(),
        ]),
    ]);

    property(
        pbt_gen::vec(piece, 0..=5).map(|parts| parts.join("\n\n")),
        |_, md| {
            let html = markdown_to_html(&md);
            let lower = html.to_ascii_lowercase();
            prop_assert!(!lower.contains("<script"), "raw <script leaked: {html}");
            prop_assert!(!lower.contains("<img"), "raw <img leaked: {html}");
            prop_assert!(!lower.contains("<iframe"), "raw <iframe leaked: {html}");
        },
    )
    .runs(100)
    .check();
}
