//! HTML5 + CSS sanitizer for untrusted email HTML rendered in `WKWebView` Shadow DOM.
//!
//! Uses `html5ever` for browser-grade HTML5 tree parsing (preventing mXSS from malformed markup
//! and foreign-content namespace confusion) and `cssparser` for token-level sanitization of both
//! `<style>` blocks and inline `style=""` attributes.

use cssparser::{ParseError, Parser, ToCss, Token};
use html5ever::tendril::TendrilSink;
use html5ever::{ParseOpts, parse_document};
use markup5ever_rcdom::{Handle, NodeData, RcDom};
use std::collections::HashSet;
use std::fmt::Write as _;

/// Options controlling HTML and CSS sanitization.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SanitizeOptions {
    /// Whether remote `https:` / `http:` / `//` images and CSS `url(...)`s are retained.
    /// When `false` (the default), remote URLs are counted and stripped.
    pub allow_remote: bool,
}

/// Result of sanitizing an HTML email body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SanitizedHtml {
    /// Sanitized HTML fragment safe to inject into an isolated Shadow DOM root.
    pub html: String,
    /// Number of remote image/resource references (`src`, `srcset`, CSS `url(...)`) encountered.
    pub remote_images: usize,
}

/// Tags dropped together with their entire subtree.
fn is_dropped_tag(name: &str) -> bool {
    matches!(
        name,
        "script"
            | "noscript"
            | "iframe"
            | "frame"
            | "frameset"
            | "object"
            | "embed"
            | "applet"
            | "form"
            | "input"
            | "button"
            | "textarea"
            | "select"
            | "option"
            | "optgroup"
            | "fieldset"
            | "label"
            | "link"
            | "meta"
            | "base"
            | "video"
            | "audio"
            | "source"
            | "track"
            | "portal"
            | "template"
            | "svg"
            | "math"
            | "title"
            | "noembed"
            | "noframes"
            | "xmp"
            | "plaintext"
            | "canvas"
            | "slot"
    )
}

/// Document wrapper tags whose sanitized children are unwrapped into the Shadow DOM fragment.
fn is_unwrapped_tag(name: &str) -> bool {
    matches!(name, "html" | "head" | "body")
}

/// Void HTML elements (must not emit a closing tag).
fn is_void_tag(name: &str) -> bool {
    matches!(
        name,
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}

/// Standard HTML elements allowed in sanitized mail bodies.
fn is_allowed_tag(name: &str) -> bool {
    matches!(
        name,
        "a" | "abbr"
            | "address"
            | "article"
            | "aside"
            | "b"
            | "bdi"
            | "bdo"
            | "blockquote"
            | "br"
            | "caption"
            | "center"
            | "cite"
            | "code"
            | "col"
            | "colgroup"
            | "dd"
            | "del"
            | "details"
            | "dfn"
            | "div"
            | "dl"
            | "dt"
            | "em"
            | "figcaption"
            | "figure"
            | "font"
            | "footer"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "header"
            | "hr"
            | "i"
            | "img"
            | "ins"
            | "kbd"
            | "li"
            | "main"
            | "mark"
            | "nav"
            | "ol"
            | "p"
            | "picture"
            | "pre"
            | "q"
            | "rp"
            | "rt"
            | "ruby"
            | "s"
            | "samp"
            | "section"
            | "small"
            | "span"
            | "strike"
            | "strong"
            | "style"
            | "sub"
            | "summary"
            | "sup"
            | "table"
            | "tbody"
            | "td"
            | "tfoot"
            | "th"
            | "thead"
            | "time"
            | "tr"
            | "tt"
            | "u"
            | "ul"
            | "var"
            | "wbr"
    )
}

fn is_forbidden_attr(name: &str) -> bool {
    if name.starts_with("on") || name.starts_with("data-") {
        return true;
    }
    matches!(
        name,
        "action"
            | "formaction"
            | "srcdoc"
            | "ping"
            | "background"
            | "poster"
            | "xlink:href"
            | "dynsrc"
            | "lowsrc"
            | "form"
            | "target"
            | "xmlns"
            | "slot"
            | "autofocus"
            | "autoplay"
            | "controls"
    )
}

/// Strips ASCII whitespace and control characters before checking a URI scheme,
/// matching browser URL parsing so `java\tscript:` cannot bypass scheme checks.
fn normalized_scheme_prefix(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_ascii_control() && !c.is_ascii_whitespace())
        .take(64)
        .collect::<String>()
        .to_ascii_lowercase()
}

fn is_safe_link_href(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let norm = normalized_scheme_prefix(trimmed);
    norm.starts_with("https:") || norm.starts_with("http:") || norm.starts_with("mailto:")
}

fn is_safe_raster_data_image(raw: &str) -> bool {
    let norm = normalized_scheme_prefix(raw);
    if !norm.starts_with("data:image/") {
        return false;
    }
    let rest = &norm["data:image/".len()..];
    let mime_sub = rest.split([';', ',']).next().unwrap_or("");
    matches!(
        mime_sub,
        "png"
            | "jpeg"
            | "jpg"
            | "gif"
            | "webp"
            | "bmp"
            | "x-icon"
            | "vnd.microsoft.icon"
            | "ico"
            | "avif"
            | "tiff"
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UrlClass {
    SafeLocalOrInline,
    Remote,
    Unsafe,
}

fn classify_resource_url(raw: &str, allow_fragment: bool) -> UrlClass {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return UrlClass::Unsafe;
    }
    if allow_fragment && trimmed.starts_with('#') {
        return UrlClass::SafeLocalOrInline;
    }
    let norm = normalized_scheme_prefix(trimmed);
    if norm.starts_with("cid:") || is_safe_raster_data_image(trimmed) {
        UrlClass::SafeLocalOrInline
    } else if norm.starts_with("https://") || norm.starts_with("http://") || norm.starts_with("//")
    {
        UrlClass::Remote
    } else {
        UrlClass::Unsafe
    }
}

fn sanitize_srcset(value: &str, allow_remote: bool, remote_images: &mut usize) -> Option<String> {
    let mut candidates = Vec::new();
    let mut counted_remote = false;
    let mut rest = value.trim();

    while !rest.is_empty() {
        // Handle `data:image/...;base64,AAA 1x, ...` without splitting on the `base64,` comma.
        let url_end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let url_part = &rest[..url_end];
        let after_url = rest[url_end..].trim_start();
        let (descriptor, next_rest) = if let Some(comma_idx) = after_url.find(',') {
            (
                after_url[..comma_idx].trim(),
                after_url[comma_idx + 1..].trim_start(),
            )
        } else if !after_url.is_empty() {
            (after_url.trim(), "")
        } else {
            ("", "")
        };

        let (url, desc) =
            if url_part.contains(',') && !normalized_scheme_prefix(url_part).starts_with("data:") {
                let mut split = url_part.splitn(2, ',');
                let u = split.next().unwrap_or("");
                let full_tail_start = rest.find(',').map(|i| i + 1).unwrap_or(rest.len());
                rest = rest[full_tail_start..].trim_start();
                (u.trim(), "")
            } else {
                rest = next_rest;
                (url_part.trim(), descriptor)
            };

        match classify_resource_url(url, false) {
            UrlClass::SafeLocalOrInline => {
                if desc.is_empty() {
                    candidates.push(url.to_string());
                } else {
                    candidates.push(format!("{url} {desc}"));
                }
            }
            UrlClass::Remote => {
                if !counted_remote {
                    *remote_images += 1;
                    counted_remote = true;
                }
                if allow_remote {
                    if desc.is_empty() {
                        candidates.push(url.to_string());
                    } else {
                        candidates.push(format!("{url} {desc}"));
                    }
                }
            }
            UrlClass::Unsafe => {}
        }
    }

    if candidates.is_empty() {
        None
    } else {
        Some(candidates.join(", "))
    }
}

/// Sanitizes untrusted email HTML using `html5ever` and `cssparser`.
pub fn sanitize_html(input: &str, opts: SanitizeOptions) -> SanitizedHtml {
    let dom = parse_document(RcDom::default(), ParseOpts::default()).one(input);
    let mut out = String::with_capacity(input.len().min(65_536));
    let mut remote_images = 0;

    for child in dom.document.children.borrow().iter() {
        serialize_sanitized_node(child, opts, &mut remote_images, &mut out);
    }

    SanitizedHtml {
        html: out,
        remote_images,
    }
}

fn serialize_sanitized_node(
    handle: &Handle,
    opts: SanitizeOptions,
    remote_images: &mut usize,
    out: &mut String,
) {
    match &handle.data {
        NodeData::Document => {
            for child in handle.children.borrow().iter() {
                serialize_sanitized_node(child, opts, remote_images, out);
            }
        }
        NodeData::Doctype { .. }
        | NodeData::Comment { .. }
        | NodeData::ProcessingInstruction { .. } => {}
        NodeData::Text { contents } => {
            escape_html_text(&contents.borrow(), out);
        }
        NodeData::Element { name, attrs, .. } => {
            // Only accept HTML namespace elements; drop foreign SVG/MathML elements entirely.
            if name.ns != html5ever::ns!(html) {
                return;
            }
            let tag = name.local.to_string().to_ascii_lowercase();
            if is_dropped_tag(&tag) {
                return;
            }
            if is_unwrapped_tag(&tag) {
                for child in handle.children.borrow().iter() {
                    serialize_sanitized_node(child, opts, remote_images, out);
                }
                return;
            }
            if !is_allowed_tag(&tag) {
                // Unknown non-dangerous tag (e.g., <o:p> or custom email tag): unwrap children safely.
                for child in handle.children.borrow().iter() {
                    serialize_sanitized_node(child, opts, remote_images, out);
                }
                return;
            }

            if tag == "style" {
                let mut raw_css = String::new();
                for child in handle.children.borrow().iter() {
                    if let NodeData::Text { contents } = &child.data {
                        raw_css.push_str(&contents.borrow());
                    }
                }
                let (clean_css, css_remote) = sanitize_css(&raw_css, opts.allow_remote);
                *remote_images += css_remote;
                if !clean_css.trim().is_empty() {
                    out.push_str("<style>");
                    out.push_str(&clean_css);
                    out.push_str("</style>");
                }
                return;
            }

            let borrowed_attrs = attrs.borrow();
            let mut clean_attrs: Vec<(String, String)> = Vec::with_capacity(borrowed_attrs.len());
            let mut seen_attrs: HashSet<String> = HashSet::with_capacity(borrowed_attrs.len());

            for attr in borrowed_attrs.iter() {
                let attr_name = attr.name.local.to_string().to_ascii_lowercase();
                if !seen_attrs.insert(attr_name.clone()) {
                    continue;
                }
                if is_forbidden_attr(&attr_name) {
                    continue;
                }
                let val = attr.value.as_ref();

                match attr_name.as_str() {
                    "href" => {
                        if matches!(tag.as_str(), "a" | "area") && is_safe_link_href(val) {
                            clean_attrs.push((attr_name, val.trim().to_string()));
                        }
                    }
                    "src" => match classify_resource_url(val, false) {
                        UrlClass::SafeLocalOrInline => {
                            clean_attrs.push((attr_name, val.trim().to_string()));
                        }
                        UrlClass::Remote => {
                            *remote_images += 1;
                            if opts.allow_remote {
                                clean_attrs.push((attr_name, val.trim().to_string()));
                            }
                        }
                        UrlClass::Unsafe => {}
                    },
                    "srcset" => {
                        if let Some(clean_srcset) =
                            sanitize_srcset(val, opts.allow_remote, remote_images)
                        {
                            clean_attrs.push((attr_name, clean_srcset));
                        }
                    }
                    "style" => {
                        let (clean_style, style_remote) =
                            sanitize_inline_style(val, opts.allow_remote);
                        *remote_images += style_remote;
                        if !clean_style.trim().is_empty() {
                            clean_attrs.push((attr_name, clean_style));
                        }
                    }
                    _ => {
                        if is_allowed_attr(&attr_name) {
                            clean_attrs.push((attr_name, val.to_string()));
                        }
                    }
                }
            }

            out.push('<');
            out.push_str(&tag);
            for (k, v) in &clean_attrs {
                out.push(' ');
                out.push_str(k);
                out.push_str("=\"");
                escape_html_attr(v, out);
                out.push('"');
            }
            out.push('>');

            if !is_void_tag(&tag) {
                for child in handle.children.borrow().iter() {
                    serialize_sanitized_node(child, opts, remote_images, out);
                }
                out.push_str("</");
                out.push_str(&tag);
                out.push('>');
            }
        }
    }
}

fn is_allowed_attr(name: &str) -> bool {
    matches!(
        name,
        "abbr"
            | "align"
            | "alt"
            | "axis"
            | "bgcolor"
            | "border"
            | "cellpadding"
            | "cellspacing"
            | "char"
            | "charoff"
            | "cite"
            | "class"
            | "clear"
            | "color"
            | "cols"
            | "colspan"
            | "compact"
            | "coords"
            | "datetime"
            | "dir"
            | "disabled"
            | "face"
            | "frame"
            | "headers"
            | "height"
            | "hreflang"
            | "hspace"
            | "id"
            | "ismap"
            | "lang"
            | "noshade"
            | "nowrap"
            | "open"
            | "rel"
            | "rev"
            | "role"
            | "rows"
            | "rowspan"
            | "rules"
            | "scope"
            | "shape"
            | "size"
            | "span"
            | "start"
            | "summary"
            | "tabindex"
            | "title"
            | "type"
            | "usemap"
            | "valign"
            | "value"
            | "vspace"
            | "width"
    ) || name.starts_with("aria-")
}

fn escape_html_text(text: &str, out: &mut String) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
}

fn escape_html_attr(val: &str, out: &mut String) {
    for ch in val.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
}

/// Sanitizes a CSS `<style>` stylesheet using `cssparser`, returning `(css, remote_url_count)`.
pub fn sanitize_css(css: &str, allow_remote: bool) -> (String, usize) {
    let mut parser = Parser::new(css);
    let mut out = String::with_capacity(css.len().min(32_768));
    let mut remote_images = 0;

    sanitize_rule_list(&mut parser, allow_remote, &mut remote_images, &mut out);
    let escaped = escape_style_breakout(&out);
    (escaped, remote_images)
}

/// Sanitizes an inline `style="..."` declaration list using `cssparser`, returning `(css, remote_url_count)`.
pub fn sanitize_inline_style(style: &str, allow_remote: bool) -> (String, usize) {
    let mut parser = Parser::new(style);
    let mut out = String::with_capacity(style.len().min(4096));
    let mut remote_images = 0;

    sanitize_declaration_list(&mut parser, allow_remote, &mut remote_images, &mut out);
    (out, remote_images)
}

fn escape_style_breakout(css: &str) -> String {
    // Prevent `</style` (any casing) inside CSS strings or idents from closing `<style>` if re-parsed.
    let lower = css.to_ascii_lowercase();
    if !lower.contains("</style") {
        return css.to_string();
    }
    let mut result = String::with_capacity(css.len() + 16);
    let mut idx = 0;
    while let Some(pos) = lower[idx..].find("</style") {
        let abs = idx + pos;
        result.push_str(&css[idx..abs]);
        result.push_str(r"\3c /style");
        idx = abs + "</style".len();
    }
    result.push_str(&css[idx..]);
    result
}

fn sanitize_rule_list(
    parser: &mut Parser<'_>,
    allow_remote: bool,
    remote_images: &mut usize,
    out: &mut String,
) {
    loop {
        let state = parser.state();
        let next = match parser.next_including_whitespace_and_comments() {
            Ok(t) => t.clone(),
            Err(_) => break,
        };
        match next {
            Token::WhiteSpace(_) | Token::Comment(_) | Token::CDO | Token::CDC => continue,
            Token::AtKeyword(kw) => {
                let kw_lower = kw.to_ascii_lowercase();
                if matches!(kw_lower.as_str(), "import" | "charset" | "namespace") {
                    skip_at_rule(parser);
                    continue;
                }
                let mut prelude = String::new();
                let mut has_block = false;
                let mut prelude_safe = true;
                while let Ok(tok) = parser.next_including_whitespace_and_comments() {
                    let tok = tok.clone();
                    match tok {
                        Token::Comment(_) => continue,
                        Token::Semicolon => break,
                        Token::CurlyBracketBlock => {
                            has_block = true;
                            break;
                        }
                        Token::BadUrl(_) | Token::BadString(_) | Token::UnquotedUrl(_) => {
                            prelude_safe = false;
                        }
                        Token::Function(ref f)
                            if f.eq_ignore_ascii_case("url")
                                || f.eq_ignore_ascii_case("expression") =>
                        {
                            prelude_safe = false;
                        }
                        _ => {
                            let _ = tok.to_css(&mut prelude);
                        }
                    }
                }
                if !has_block || !prelude_safe {
                    continue;
                }
                let mut block_out = String::new();
                let is_decl_block = matches!(
                    kw_lower.as_str(),
                    "font-face" | "page" | "property" | "counter-style"
                );
                let is_nested_rule_block = matches!(
                    kw_lower.as_str(),
                    "media"
                        | "supports"
                        | "layer"
                        | "container"
                        | "keyframes"
                        | "-webkit-keyframes"
                );
                let ok = if is_decl_block {
                    parser
                        .parse_nested_block(|nested| {
                            sanitize_declaration_list(
                                nested,
                                allow_remote,
                                remote_images,
                                &mut block_out,
                            );
                            Ok::<(), ParseError<()>>(())
                        })
                        .is_ok()
                } else if is_nested_rule_block {
                    parser
                        .parse_nested_block(|nested| {
                            sanitize_rule_list(nested, allow_remote, remote_images, &mut block_out);
                            Ok::<(), ParseError<()>>(())
                        })
                        .is_ok()
                } else {
                    false
                };
                if ok && !block_out.trim().is_empty() {
                    if !out.is_empty() {
                        out.push(' ');
                    }
                    let _ = write!(out, "@{kw}{} {{ {block_out} }}", prelude);
                }
            }
            _ => {
                parser.reset(&state);
                let mut selector = String::new();
                let mut found_block = false;
                let mut selector_safe = true;
                while let Ok(tok) = parser.next_including_whitespace_and_comments() {
                    let tok = tok.clone();
                    match tok {
                        Token::Comment(_) => continue,
                        Token::CurlyBracketBlock => {
                            found_block = true;
                            break;
                        }
                        Token::Semicolon => break,
                        Token::BadUrl(_)
                        | Token::BadString(_)
                        | Token::UnquotedUrl(_)
                        | Token::QuotedString(_)
                        | Token::AtKeyword(_)
                        | Token::CloseCurlyBracket => {
                            selector_safe = false;
                        }
                        Token::Function(ref f)
                            if f.eq_ignore_ascii_case("url")
                                || f.eq_ignore_ascii_case("expression") =>
                        {
                            selector_safe = false;
                        }
                        Token::ParenthesisBlock | Token::SquareBracketBlock => {
                            let mut inner = String::new();
                            let open = if matches!(tok, Token::ParenthesisBlock) {
                                '('
                            } else {
                                '['
                            };
                            let close = if matches!(tok, Token::ParenthesisBlock) {
                                ')'
                            } else {
                                ']'
                            };
                            let inner_ok = parser
                                .parse_nested_block(|nested| {
                                    sanitize_raw_tokens(
                                        nested,
                                        allow_remote,
                                        remote_images,
                                        &mut inner,
                                        false,
                                    )
                                })
                                .is_ok();
                            if !inner_ok {
                                selector_safe = false;
                            } else {
                                selector.push(open);
                                selector.push_str(&inner);
                                selector.push(close);
                            }
                        }
                        _ => {
                            let _ = tok.to_css(&mut selector);
                        }
                    }
                }
                if !found_block {
                    continue;
                }
                let mut decls_out = String::new();
                let parsed_ok = parser
                    .parse_nested_block(|nested| {
                        sanitize_declaration_list(
                            nested,
                            allow_remote,
                            remote_images,
                            &mut decls_out,
                        );
                        Ok::<(), ParseError<()>>(())
                    })
                    .is_ok();
                let selector_trimmed = selector.trim();
                if selector_safe
                    && parsed_ok
                    && !selector_trimmed.is_empty()
                    && !decls_out.trim().is_empty()
                {
                    if !out.is_empty() {
                        out.push(' ');
                    }
                    let _ = write!(out, "{selector_trimmed} {{ {decls_out} }}");
                }
            }
        }
    }
}

fn skip_at_rule(parser: &mut Parser<'_>) {
    while let Ok(tok) = parser.next_including_whitespace_and_comments() {
        match tok {
            Token::Semicolon => break,
            Token::CurlyBracketBlock => {
                let _ = parser.parse_nested_block(|nested| {
                    while nested.next().is_ok() {}
                    Ok::<(), ParseError<()>>(())
                });
                break;
            }
            _ => {}
        }
    }
}

fn sanitize_declaration_list(
    parser: &mut Parser<'_>,
    allow_remote: bool,
    remote_images: &mut usize,
    out: &mut String,
) {
    loop {
        // Skip leading whitespace, comments, or stray semicolons.
        let prop = loop {
            match parser.next_including_whitespace_and_comments() {
                Ok(Token::WhiteSpace(_)) | Ok(Token::Comment(_)) | Ok(Token::Semicolon) => continue,
                Ok(Token::Ident(ident)) => break ident.to_string(),
                Ok(_) => {
                    consume_to_semicolon(parser);
                    continue;
                }
                Err(_) => return,
            }
        };

        // Expect `:` after property ident.
        let saw_colon = loop {
            match parser.next_including_whitespace_and_comments() {
                Ok(Token::WhiteSpace(_)) | Ok(Token::Comment(_)) => continue,
                Ok(Token::Colon) => break true,
                Ok(Token::Semicolon) | Err(_) => break false,
                Ok(_) => {
                    consume_to_semicolon(parser);
                    break false;
                }
            }
        };
        if !saw_colon {
            continue;
        }

        let prop_lower = prop.to_ascii_lowercase();
        let forbidden_prop = matches!(prop_lower.as_str(), "behavior" | "-moz-binding");

        let mut value_tokens: Vec<Token<'static>> = Vec::new();
        let mut value_css = String::new();
        let mut value_safe = !forbidden_prop;
        let mut decl_remote = 0usize;

        while let Ok(tok) = parser.next_including_whitespace_and_comments() {
            let tok = tok.clone();
            match tok {
                Token::Semicolon => break,
                Token::Comment(_) => continue,
                Token::BadUrl(_) | Token::BadString(_) => {
                    value_safe = false;
                }
                Token::Function(ref f) if f.eq_ignore_ascii_case("expression") => {
                    value_safe = false;
                    let _ = parser.parse_nested_block(|nested| {
                        while nested.next().is_ok() {}
                        Ok::<(), ParseError<()>>(())
                    });
                }
                Token::UnquotedUrl(ref u) => {
                    let replacement = sanitize_css_url(u.as_ref(), allow_remote, &mut decl_remote);
                    value_css.push_str(&replacement);
                }
                Token::Function(ref f) if f.eq_ignore_ascii_case("url") => {
                    let mut url_str: Option<String> = None;
                    let ok = parser
                        .parse_nested_block(|nested| {
                            while let Ok(inner) = nested.next_including_whitespace_and_comments() {
                                match inner {
                                    Token::WhiteSpace(_) | Token::Comment(_) => continue,
                                    Token::QuotedString(s) | Token::UnquotedUrl(s) => {
                                        if url_str.is_none() {
                                            url_str = Some(s.to_string());
                                        }
                                    }
                                    Token::BadString(_) | Token::BadUrl(_) => {
                                        return Err(ParseError::custom(()));
                                    }
                                    _ => {}
                                }
                            }
                            Ok::<(), ParseError<()>>(())
                        })
                        .is_ok();
                    if ok {
                        if let Some(u) = url_str {
                            let replacement = sanitize_css_url(&u, allow_remote, &mut decl_remote);
                            value_css.push_str(&replacement);
                        } else {
                            value_css.push_str("none");
                        }
                    } else {
                        value_safe = false;
                    }
                }
                Token::Function(ref f) => {
                    let fname = f.to_string();
                    let is_image_set = fname.eq_ignore_ascii_case("image-set")
                        || fname.eq_ignore_ascii_case("-webkit-image-set");
                    let mut inner = String::new();
                    let ok = parser
                        .parse_nested_block(|nested| {
                            sanitize_raw_tokens(
                                nested,
                                allow_remote,
                                &mut decl_remote,
                                &mut inner,
                                is_image_set,
                            )
                        })
                        .is_ok();
                    if !ok {
                        value_safe = false;
                    } else {
                        let _ = write!(value_css, "{fname}({inner})");
                    }
                }
                Token::ParenthesisBlock | Token::SquareBracketBlock => {
                    let (open, close) = if matches!(tok, Token::ParenthesisBlock) {
                        ('(', ')')
                    } else {
                        ('[', ']')
                    };
                    let mut inner = String::new();
                    let ok = parser
                        .parse_nested_block(|nested| {
                            sanitize_raw_tokens(
                                nested,
                                allow_remote,
                                &mut decl_remote,
                                &mut inner,
                                false,
                            )
                        })
                        .is_ok();
                    if !ok {
                        value_safe = false;
                    } else {
                        value_css.push(open);
                        value_css.push_str(&inner);
                        value_css.push(close);
                    }
                }
                Token::CurlyBracketBlock => {
                    value_safe = false;
                    let _ = parser.parse_nested_block(|nested| {
                        while nested.next().is_ok() {}
                        Ok::<(), ParseError<()>>(())
                    });
                }
                _ => {
                    if let Token::Ident(ref ident) = tok {
                        value_tokens.push(Token::Ident(ident.to_string().into()));
                    }
                    let _ = tok.to_css(&mut value_css);
                }
            }
        }

        if prop_lower == "position"
            && value_tokens
                .iter()
                .any(|t| matches!(t, Token::Ident(v) if v.eq_ignore_ascii_case("fixed")))
        {
            continue;
        }

        if !value_safe {
            continue;
        }

        *remote_images += decl_remote;
        let trimmed = value_css.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push_str("; ");
        }
        let _ = write!(out, "{prop}: {trimmed}");
    }
}

fn consume_to_semicolon(parser: &mut Parser<'_>) {
    while let Ok(tok) = parser.next_including_whitespace_and_comments() {
        if matches!(tok, Token::Semicolon) {
            break;
        }
    }
}

fn sanitize_raw_tokens<'i>(
    parser: &mut Parser<'i>,
    allow_remote: bool,
    remote_images: &mut usize,
    out: &mut String,
    strings_are_urls: bool,
) -> Result<(), ParseError<()>> {
    while let Ok(tok) = parser.next_including_whitespace_and_comments() {
        let tok = tok.clone();
        match tok {
            Token::Comment(_) => continue,
            Token::BadUrl(_) | Token::BadString(_) => return Err(ParseError::custom(())),
            Token::Function(ref f) if f.eq_ignore_ascii_case("expression") => {
                return Err(ParseError::custom(()));
            }
            Token::UnquotedUrl(ref u) => {
                out.push_str(&sanitize_css_url(u.as_ref(), allow_remote, remote_images));
            }
            Token::QuotedString(ref s) if strings_are_urls => {
                out.push_str(&sanitize_css_url(s.as_ref(), allow_remote, remote_images));
            }
            Token::Function(ref f) if f.eq_ignore_ascii_case("url") => {
                let mut url_str: Option<String> = None;
                parser.parse_nested_block(|nested| {
                    while let Ok(inner) = nested.next_including_whitespace_and_comments() {
                        match inner {
                            Token::WhiteSpace(_) | Token::Comment(_) => continue,
                            Token::QuotedString(s) | Token::UnquotedUrl(s) => {
                                if url_str.is_none() {
                                    url_str = Some(s.to_string());
                                }
                            }
                            Token::BadString(_) | Token::BadUrl(_) => {
                                return Err(ParseError::custom(()));
                            }
                            _ => {}
                        }
                    }
                    Ok::<(), ParseError<()>>(())
                })?;
                if let Some(u) = url_str {
                    out.push_str(&sanitize_css_url(&u, allow_remote, remote_images));
                } else {
                    out.push_str("none");
                }
            }
            Token::Function(ref f) => {
                let fname = f.to_string();
                let mut inner = String::new();
                parser.parse_nested_block(|nested| {
                    sanitize_raw_tokens(
                        nested,
                        allow_remote,
                        remote_images,
                        &mut inner,
                        strings_are_urls,
                    )
                })?;
                let _ = write!(out, "{fname}({inner})");
            }
            Token::ParenthesisBlock | Token::SquareBracketBlock => {
                let (open, close) = if matches!(tok, Token::ParenthesisBlock) {
                    ('(', ')')
                } else {
                    ('[', ']')
                };
                let mut inner = String::new();
                parser.parse_nested_block(|nested| {
                    sanitize_raw_tokens(nested, allow_remote, remote_images, &mut inner, false)
                })?;
                out.push(open);
                out.push_str(&inner);
                out.push(close);
            }
            _ => {
                let _ = tok.to_css(out);
            }
        }
    }
    Ok(())
}

fn sanitize_css_url(raw: &str, allow_remote: bool, remote_images: &mut usize) -> String {
    match classify_resource_url(raw, true) {
        UrlClass::SafeLocalOrInline => {
            let mut s = String::from("url(");
            let _ = Token::QuotedString(raw.trim().into()).to_css(&mut s);
            s.push(')');
            s
        }
        UrlClass::Remote => {
            *remote_images += 1;
            if allow_remote {
                let mut s = String::from("url(");
                let _ = Token::QuotedString(raw.trim().into()).to_css(&mut s);
                s.push(')');
                s
            } else {
                "none".to_string()
            }
        }
        UrlClass::Unsafe => "none".to_string(),
    }
}
