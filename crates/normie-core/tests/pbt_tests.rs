use normie_core::keymap::{fuzzy_score, normalize_key};
#[cfg(not(target_os = "ios"))]
use normie_core::safe_storage::{decrypt_v10, encrypt_v10};
use normie_core::sanitize::{SanitizeOptions, sanitize_css, sanitize_html, sanitize_inline_style};
use normie_core::search::{fts_query, parse_search_query};
use normie_core::splits::{is_valid_split_id, slugify_split_id};
use normie_core::store::Store;
use normie_core::when::{describe_when_ms, parse_when_ms, suggestions_ms};
use tear_pbt::r#gen as pbt_gen;
use tear_pbt::prelude::*;

const FORBIDDEN_TAGS: &[&str] = &[
    "script",
    "noscript",
    "iframe",
    "frame",
    "frameset",
    "object",
    "embed",
    "applet",
    "form",
    "input",
    "button",
    "textarea",
    "select",
    "option",
    "optgroup",
    "fieldset",
    "label",
    "link",
    "meta",
    "base",
    "video",
    "audio",
    "source",
    "track",
    "portal",
    "template",
    "svg",
    "math",
    "title",
    "noembed",
    "noframes",
    "xmp",
    "plaintext",
    "canvas",
    "slot",
];

fn extract_tag_segments(html: &str) -> (Vec<String>, Vec<String>) {
    let mut tags = Vec::new();
    let mut style_blocks = Vec::new();
    let mut rest = html;

    while let Some(lt) = rest.find('<') {
        let after_lt = &rest[lt + 1..];
        let Some(gt) = after_lt.find('>') else {
            break;
        };
        let tag_inner = &after_lt[..gt];
        tags.push(tag_inner.to_string());
        rest = &after_lt[gt + 1..];

        if tag_inner.eq_ignore_ascii_case("style") {
            let lower = rest.to_ascii_lowercase();
            if let Some(end_style) = lower.find("</style>") {
                style_blocks.push(rest[..end_style].to_string());
                rest = &rest[end_style + "</style>".len()..];
            }
        }
    }

    (tags, style_blocks)
}

fn tag_name_from_inner(inner: &str) -> &str {
    let trimmed = inner.trim_start_matches('/').trim_start();
    let end = trimmed
        .find(|c: char| c.is_ascii_whitespace() || c == '/')
        .unwrap_or(trimmed.len());
    &trimmed[..end]
}

fn contains_event_handler_attr(tag_inner: &str) -> bool {
    let lower = tag_inner.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    for i in 0..bytes.len() {
        if i + 3 < bytes.len()
            && &bytes[i..i + 2] == b"on"
            && (i == 0 || bytes[i - 1].is_ascii_whitespace())
            && bytes[i + 2].is_ascii_alphabetic()
        {
            let mut j = i + 2;
            while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'-') {
                j += 1;
            }
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'=' {
                return true;
            }
        }
    }
    false
}

fn adversarial_html_fragment_gen() -> Gen<String> {
    let payload_text = pbt_gen::string().max_len(40);
    let dangerous_url = pbt_gen::constant_from([
        "javascript:alert(1)",
        "java&#x09;script:alert(1)",
        "vbscript:msgbox(1)",
        "file:///etc/passwd",
        "data:text/html,<script>alert(1)</script>",
        "https://evil.example/a.png",
        "http://evil.example/b.png",
        "//evil.example/c.png",
        "https://safe.example/x",
        "mailto:a@b.c",
        "cid:logo@normie",
        "data:image/png;base64,iVBORw0KGgo=",
    ]);
    let handler = pbt_gen::constant_from([
        "onclick=\"steal()\"",
        "ONERROR='alert(1)'",
        "onload=alert(1)",
        "onmouseover=\"x()\"",
    ]);
    let style_decl = pbt_gen::constant_from([
        "color: red",
        "position: fixed; top: 0",
        "background: url(https://evil.example/bg.png)",
        "background-image: url(javascript:alert(1))",
        "width: expression(alert(1))",
    ]);

    pbt_gen::one_of([
        pbt_gen::tuple((payload_text.clone(), handler.clone()))
            .map(|(t, h)| format!("<p {h}>{t}</p>")),
        pbt_gen::tuple((dangerous_url.clone(), handler))
            .map(|(u, h)| format!("<img src=\"{u}\" srcset=\"{u} 2x\" {h}>")),
        pbt_gen::tuple((dangerous_url.clone(), payload_text.clone()))
            .map(|(u, t)| format!("<a href=\"{u}\" onclick=\"x()\">{t}</a>")),
        dangerous_url
            .clone()
            .map(|u| format!("<iframe src=\"{u}\" srcdoc=\"<script>alert(1)</script>\"></iframe>")),
        payload_text
            .clone()
            .map(|t| format!("<script>alert(1)//{t}</script>")),
        payload_text.clone().map(|t| {
            format!("<svg><script>alert(1)</script><circle onload=\"alert(1)\"/>{t}</svg>")
        }),
        constant_str_fragment(),
        pbt_gen::tuple((dangerous_url, style_decl, payload_text)).map(|(u, s, t)| {
            format!(
                "<style>@import url({u}); p {{ {s}; }}</style><div style=\"{s}\"><b>{t}</b></div>"
            )
        }),
    ])
}

fn constant_str_fragment() -> Gen<String> {
    pbt_gen::constant_from([
        "<noscript><img src=\"https://evil.example/noscript.png\"></noscript>".to_string(),
        "<object data=\"https://evil.example/x.swf\"></object>".to_string(),
        "<embed src=\"https://evil.example/x\">".to_string(),
        "<form action=\"https://evil.example\"><input name=p><button>Go</button></form>"
            .to_string(),
        "<meta http-equiv=\"refresh\" content=\"0;url=https://evil.example\">".to_string(),
        "<base href=\"https://evil.example/\">".to_string(),
        "<link rel=\"stylesheet\" href=\"https://evil.example/a.css\">".to_string(),
        "<math><mtext><table><mglyph><style><!--</style><img title=\"--&gt;&lt;img src=x onerror=alert(1)&gt;\"></table></mtext></math>".to_string(),
        "<blockquote><table><tr><td bgcolor=\"#eee\">ok</td></tr></table></blockquote>"
            .to_string(),
    ])
}

#[tear_pbt::test(runs = 100)]
fn sanitize_html_arbitrary_utf8_never_panics(input: String) {
    let blocked = sanitize_html(
        &input,
        SanitizeOptions {
            allow_remote: false,
        },
    );
    let allowed = sanitize_html(&input, SanitizeOptions { allow_remote: true });
    let _ = (blocked.html.len(), allowed.html.len());
}

#[test]
fn sanitize_html_adversarial_blocks_unsafe_markup_and_is_idempotent() {
    let doc_gen =
        pbt_gen::vec(adversarial_html_fragment_gen(), 1..=6).map(|parts| parts.join("\n"));
    property(doc_gen, |_, html| {
        let opts = SanitizeOptions {
            allow_remote: false,
        };
        let out = sanitize_html(&html, opts);
        let (tags, style_blocks) = extract_tag_segments(&out.html);

        for tag_inner in &tags {
            let name = tag_name_from_inner(tag_inner).to_ascii_lowercase();
            prop_assert!(
                !FORBIDDEN_TAGS.contains(&name.as_str()),
                "forbidden tag <{name}> in {}",
                out.html
            );
            prop_assert!(
                !contains_event_handler_attr(tag_inner),
                "event handler attribute in <{tag_inner}>"
            );

            let lower_tag = tag_inner.to_ascii_lowercase();
            for bad_scheme in ["javascript:", "vbscript:", "file:", "data:text/html"] {
                prop_assert!(
                    !lower_tag.contains(bad_scheme),
                    "forbidden scheme `{bad_scheme}` in <{tag_inner}>"
                );
            }
            if name == "img" {
                prop_assert!(
                    !lower_tag.contains("evil.example"),
                    "remote image URL leaked into <img>: <{tag_inner}>"
                );
            }
            if lower_tag.contains("style=") {
                prop_assert!(
                    !lower_tag.contains("evil.example") && !lower_tag.contains("fixed"),
                    "unsafe inline style leaked in <{tag_inner}>"
                );
            }
        }

        for css in &style_blocks {
            let lower_css = css.to_ascii_lowercase();
            prop_assert!(!lower_css.contains("@import"), "leaked @import: {css}");
            prop_assert!(
                !lower_css.contains("javascript:") && !lower_css.contains("evil.example"),
                "leaked unsafe CSS URL: {css}"
            );
            prop_assert!(
                !lower_css.contains("expression(") && !lower_css.contains("fixed"),
                "leaked unsafe CSS declaration: {css}"
            );
        }

        let second = sanitize_html(&out.html, opts);
        prop_assert_eq!(second.remote_images, 0);
        prop_assert_eq!(second.html.trim(), out.html.trim());
        let third = sanitize_html(&second.html, opts);
        prop_assert_eq!(third.html, second.html);
    })
    .runs(120)
    .check();
}

#[test]
fn sanitize_css_and_inline_style_block_dangerous_constructs() {
    let css_piece = pbt_gen::one_of([
        pbt_gen::string().max_len(64),
        pbt_gen::constant_from([
            "@import url(https://evil.example/a.css);".to_string(),
            "p { position: fixed; top: 0; color: red; }".to_string(),
            ".a { background: url(https://evil.example/x.png); }".to_string(),
            ".b { background-image: url(javascript:alert(1)); }".to_string(),
            ".c { width: expression(alert(1)); }".to_string(),
            "p { color: #112233; margin: 4px; }".to_string(),
            "</style><script>alert(1)</script>".to_string(),
        ]),
    ]);

    property(
        pbt_gen::vec(css_piece, 1..=5).map(|parts| parts.join(" ")),
        |_, css| {
            let (clean_css, _) = sanitize_css(&css, false);
            let lower_css = clean_css.to_ascii_lowercase();
            prop_assert!(!lower_css.contains("@import"));
            prop_assert!(!lower_css.contains("javascript:"));
            prop_assert!(!lower_css.contains("vbscript:"));
            prop_assert!(!lower_css.contains("expression("));
            prop_assert!(!lower_css.contains("evil.example"));
            prop_assert!(!lower_css.contains("</style"));

            let (clean_inline, _) = sanitize_inline_style(&css, false);
            let lower_inline = clean_inline.to_ascii_lowercase();
            prop_assert!(!lower_inline.contains("javascript:"));
            prop_assert!(!lower_inline.contains("vbscript:"));
            prop_assert!(!lower_inline.contains("expression("));
            prop_assert!(!lower_inline.contains("evil.example"));
        },
    )
    .runs(120)
    .check();
}

#[test]
fn search_query_parser_and_fts5_match_never_fail() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let store = Store::open(tmp.path().join("search-pbt.sqlite")).expect("open store");

    let token_gen = pbt_gen::one_of([
        pbt_gen::string().max_len(24),
        pbt_gen::constant_from([
            "from:ada",
            "to:me@example.com",
            "cc:bob@example.com",
            "subject:\"quarterly report\"",
            "label:Work",
            "is:unread",
            "is:starred",
            "has:attachment",
            "after:2026-01-01",
            "before:2026/12/31",
            "AND",
            "OR",
            "NOT",
            "NEAR",
            "*",
            "^",
            "(",
            ")",
            "\"unclosed quote",
            "\"\"",
            ":::",
            "---",
        ])
        .map(str::to_string),
    ]);
    let query_gen = pbt_gen::vec(token_gen, 0..=8).map(|parts| parts.join(" "));

    property(query_gen, |_, query| {
        let parsed = parse_search_query(&query);
        let _ = parsed.is_empty();
        if let Some(fts) = fts_query(&query) {
            let count = store.with_reader(move |conn| {
                conn.query_row(
                    "SELECT count(*) FROM search WHERE search MATCH ?1",
                    [&fts],
                    |row| row.get::<_, i64>(0),
                )
            });
            prop_assert!(
                count.is_ok(),
                "FTS5 MATCH failed for query {:?} -> {:?}",
                query,
                count
            );
        }
    })
    .runs(150)
    .check();

    store.close().expect("close store");
}

#[test]
fn when_parser_and_suggestions_invariants() {
    let now_gen = pbt_gen::i64_range(1_577_836_800_000..=2_051_222_400_000);

    property(
        (pbt_gen::string().max_len(40), now_gen.clone()),
        |_, (s, now_ms)| {
            let _ = parse_when_ms(&s, now_ms);
            let items = suggestions_ms(now_ms);
            prop_assert!(!items.is_empty());
            for item in items {
                prop_assert!(!item.label.is_empty());
                prop_assert!(item.at_ms > now_ms);
                prop_assert!(!describe_when_ms(item.at_ms, now_ms, true).is_empty());
            }
        },
    )
    .runs(100)
    .check();

    let unit_gen = pbt_gen::constant_from(["minutes", "hours", "days", "weeks"]);
    property(
        (
            pbt_gen::u32_range(1..=30),
            unit_gen,
            now_gen,
            pbt_gen::bool(),
        ),
        |_, (n, unit, now_ms, hour12)| {
            let text = format!("in {n} {unit}");
            let parsed = parse_when_ms(&text, now_ms);
            prop_assert!(parsed.is_some(), "failed to parse `{text}` at {now_ms}");
            let ts = parsed.unwrap();
            prop_assert!(ts > now_ms, "expected {ts} > {now_ms} for `{text}`");
            prop_assert!(!describe_when_ms(ts, now_ms, hour12).is_empty());
        },
    )
    .runs(100)
    .check();
}

#[cfg(not(target_os = "ios"))]
#[test]
fn safe_storage_v10_roundtrip_and_malformed_inputs() {
    let pw_gen = pbt_gen::bytes_len(1..=64);
    let plain_gen = pbt_gen::bytes_len(0..=512);
    let raw_gen = pbt_gen::bytes_len(0..=256);

    property((pw_gen, plain_gen, raw_gen), |_, (pw, plain, raw)| {
        let ct = encrypt_v10(&pw, &plain);
        let dec = decrypt_v10(&pw, &ct);
        prop_assert!(dec.is_ok(), "roundtrip failed: {:?}", dec);
        prop_assert_eq!(dec.unwrap().as_slice(), plain.as_slice());

        let _ = decrypt_v10(&pw, &raw);
    })
    .runs(80)
    .check();
}

#[tear_pbt::test(runs = 100)]
fn keymap_and_splits_utilities_invariants(a: String, b: String) {
    let _ = normalize_key(&a);
    let _ = fuzzy_score(&a, &b);
    let slug = slugify_split_id(&a);
    if !slug.is_empty() {
        prop_assert!(is_valid_split_id(&slug), "invalid slug `{slug}` from `{a}`");
    }
}
