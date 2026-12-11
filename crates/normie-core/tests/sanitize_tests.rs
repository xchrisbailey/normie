use normie_core::sanitize::{SanitizeOptions, sanitize_css, sanitize_html, sanitize_inline_style};

#[test]
fn strips_scripts_handlers_frames_forms_meta_and_unsafe_links() {
    let input = r#"
      <p onclick="steal()" ONMOUSEOVER="alert(2)">Hi<script>alert(1)</script></p>
      <noscript><img src="https://evil.example/noscript.png"></noscript>
      <img src=x onerror="alert(1)">
      <a href="javascript:alert(1)">click</a>
      <a href="java&#x09;script:alert(1)">tabbed</a>
      <a href="vbscript:x">vb</a>
      <a href="file:///etc/passwd">file</a>
      <a href="data:text/html,<script>alert(1)</script>">data-html</a>
      <form action="https://evil.example"><input name=p><button>Go</button></form>
      <iframe src="https://evil.example" srcdoc="<script>alert(1)</script>"></iframe>
      <object data="https://evil.example/x.swf"></object>
      <embed src="https://evil.example/x">
      <svg><script>alert(1)</script><circle onload="alert(1)"/></svg>
      <math><mtext><table><mglyph><style><!--</style><img title="--&gt;&lt;img src=x onerror=alert(1)&gt;"></table></mtext></math>
      <meta http-equiv="refresh" content="0;url=https://evil.example">
      <base href="https://evil.example/">
      <link rel="stylesheet" href="https://evil.example/a.css">
      <style>@import url(https://evil.example/x.css); @import "https://evil.example/y.css";</style>
    "#;

    let out = sanitize_html(input, SanitizeOptions::default());
    let lower = out.html.to_ascii_lowercase();

    assert!(
        !lower.contains("evil.example"),
        "evil.example leaked: {}",
        out.html
    );
    for bad in [
        "<script",
        "<noscript",
        "onclick",
        "onmouseover",
        "onerror",
        "onload",
        "javascript:",
        "vbscript:",
        "file:",
        "data:text/html",
        "<form",
        "<input",
        "<button",
        "<iframe",
        "<object",
        "<embed",
        "<svg",
        "<math",
        "<meta",
        "<base",
        "<link",
        "@import",
        "srcdoc",
    ] {
        assert!(
            !lower.contains(bad),
            "found forbidden `{bad}` in {}",
            out.html
        );
    }
    assert!(out.html.contains("Hi"), "lost safe text: {}", out.html);
}

#[test]
fn preserves_safe_html_formatting_style_blocks_and_safe_links() {
    let input = r##"
      <!doctype html>
      <html>
        <head>
          <meta http-equiv="refresh" content="0;url=https://evil.example">
          <style>
            p { color: red; font-weight: 600; }
            @media (max-width: 600px) { .card { width: 100%; } }
          </style>
        </head>
        <body>
          <table><tr><td bgcolor="#eee">
            <b>Bold</b>
            <a href="https://example.com/x" target="_top" data-attachment="open:1:0">link</a>
            <a href="mailto:a@b.c">mail</a>
            <img src="cid:logo@normie">
            <img src="data:image/png;base64,iVBORw0KGgo=">
          </td></tr></table>
        </body>
      </html>
    "##;

    let out = sanitize_html(input, SanitizeOptions::default());
    assert_eq!(out.remote_images, 0);
    assert!(
        out.html.contains("<style>"),
        "missing <style>: {}",
        out.html
    );
    assert!(out.html.contains("color: red") || out.html.contains("color:red"));
    assert!(out.html.contains("@media"));
    assert!(out.html.contains("<table>"));
    assert!(out.html.contains("<b>Bold</b>"));
    assert!(out.html.contains(r#"href="https://example.com/x""#));
    assert!(out.html.contains(r#"href="mailto:a@b.c""#));
    assert!(out.html.contains(r#"src="cid:logo@normie""#));
    assert!(out.html.contains("data:image/png;base64,iVBORw0KGgo="));
    assert!(!out.html.contains("target="));
    assert!(!out.html.contains("data-attachment"));
    assert!(!out.html.contains("evil.example"));
}

#[test]
fn blocks_and_counts_remote_images_and_css_urls_by_default_and_allows_when_enabled() {
    let input = r#"
      <img src="https://tracker.example/p.gif">
      <img srcset="https://cdn.example/a.png 1x, https://cdn.example/b.png 2x">
      <div style="background-image: url('https://cdn.example/bg.png')">x</div>
      <style>.h { background: url(//cdn.example/h.png) }</style>
      <img src="data:image/png;base64,iVBORw0KGgo=">
    "#;

    let blocked = sanitize_html(
        input,
        SanitizeOptions {
            allow_remote: false,
        },
    );
    assert_eq!(blocked.remote_images, 4);
    assert!(!blocked.html.contains("tracker.example"));
    assert!(!blocked.html.contains("cdn.example"));
    assert!(blocked.html.contains("data:image/png;base64"));

    let allowed = sanitize_html(input, SanitizeOptions { allow_remote: true });
    assert_eq!(allowed.remote_images, 4);
    assert!(allowed.html.contains("https://tracker.example/p.gif"));
    assert!(allowed.html.contains("https://cdn.example/a.png"));
    assert!(allowed.html.contains("https://cdn.example/bg.png"));
    assert!(allowed.html.contains("//cdn.example/h.png"));
}

#[test]
fn strips_hostile_css_fixed_position_expressions_escaped_urls_and_style_breakout() {
    let (css, remote) = sanitize_css(
        r#"
          @import "https://evil.example/a.css";
          .overlay { position: fixed; top: 0; left: 0; color: blue; }
          .escaped { pos\69tion: f\69xed; background: \75rl(javascript:alert(1)); }
          .expr { width: expression(alert(1)); -moz-binding: url("https://evil.example/x.xml"); behavior: url(evil.htc); }
          .remote { background: url("https://cdn.example/bg.jpg"); }
          .fileurl { background: url(file:///etc/passwd); }
          .breakout { content: "</style><script>alert(1)</script>"; }
        "#,
        false,
    );

    let lower = css.to_ascii_lowercase();
    assert_eq!(remote, 1);
    assert!(!lower.contains("@import"));
    assert!(!lower.contains("fixed"), "position: fixed leaked: {css}");
    assert!(!lower.contains("javascript:"));
    assert!(!lower.contains("expression("));
    assert!(!lower.contains("-moz-binding"));
    assert!(!lower.contains("behavior"));
    assert!(!lower.contains("evil.example"));
    assert!(!lower.contains("cdn.example"));
    assert!(!lower.contains("file:"));
    assert!(!lower.contains("</style"), "style breakout leaked: {css}");
    assert!(lower.contains("color:blue") || lower.contains("color: blue"));

    let (inline, inline_remote) = sanitize_inline_style(
        "position: fixed; z-index: 9999; background: url(javascript:alert(1)); background-image: url(https://cdn.example/x.png); color: green",
        false,
    );
    let inline_lower = inline.to_ascii_lowercase();
    assert_eq!(inline_remote, 1);
    assert!(!inline_lower.contains("fixed"));
    assert!(!inline_lower.contains("javascript:"));
    assert!(!inline_lower.contains("cdn.example"));
    assert!(inline_lower.contains("green"));
}

#[test]
fn blocks_svg_data_uris_and_unexpected_link_schemes() {
    let out = sanitize_html(
        r#"
          <img src="data:image/svg+xml,<svg onload='alert(1)'></svg>">
          <a href="normie://secret">n</a>
          <a href="file:///etc/passwd">f</a>
          <a href="https://ok.example/path?a=1&b=2" target="_blank">ok</a>
        "#,
        SanitizeOptions::default(),
    );
    assert!(!out.html.contains("svg+xml"));
    assert!(!out.html.contains("normie://"));
    assert!(!out.html.contains("file://"));
    assert!(!out.html.contains("target="));
    assert!(
        out.html.contains("https://ok.example/path?a=1&amp;b=2")
            || out.html.contains("https://ok.example/path?a=1&b=2")
    );
}

#[test]
fn handles_data_uri_srcset_image_set_and_important_fixed_position() {
    let out = sanitize_html(
        r#"
          <img srcset="data:image/png;base64,iVBORw0KGgo= 1x, https://cdn.example/hi.png 2x">
          <div style="position: fixed !important; background-image: image-set('https://cdn.example/a.png' 1x); color: #111">hi</div>
        "#,
        SanitizeOptions::default(),
    );
    assert_eq!(out.remote_images, 2);
    assert!(out.html.contains("data:image/png;base64,iVBORw0KGgo= 1x"));
    assert!(!out.html.contains("cdn.example"));
    assert!(!out.html.to_ascii_lowercase().contains("fixed"));
    assert!(out.html.contains("#111"));
}

#[test]
fn rejects_bare_quoted_strings_and_at_keywords_in_css_selectors() {
    let (clean, _) = sanitize_css(
        r#"" @import url(https://evil.example/a.css); " p { position: fixed; top: 0; color: red; }"#,
        false,
    );
    assert!(
        clean.is_empty(),
        "invalid quoted selector should be dropped: {clean}"
    );

    let (clean_at, _) = sanitize_css(
        r#"p @import { color: red; } a[href^="https://"] { color: blue; }"#,
        false,
    );
    assert!(!clean_at.contains("@import"));
    assert!(clean_at.contains("color: blue"));
}
