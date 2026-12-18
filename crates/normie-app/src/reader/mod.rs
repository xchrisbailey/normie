//! Isolated HTML Reader: CSP, Shadow DOM rendering, external-only link policy,
//! keyboard handoff, and `WKWebView` lifecycle.

pub mod webview_ios;
#[cfg(target_os = "macos")]
pub mod webview_macos;
#[cfg(not(any(target_os = "macos", target_os = "ios")))]
pub mod webview_stub;

#[cfg(target_os = "ios")]
pub use webview_ios as webview;
#[cfg(target_os = "macos")]
pub use webview_macos as webview;
#[cfg(not(any(target_os = "macos", target_os = "ios")))]
pub use webview_stub as webview;

use crate::app::NormieApp;
use crate::ui::theme::ThemePalette;
use normie_core::domain::Address;
use normie_core::reader_cache::PreparedThread;
use rune::color::srgb_encode;
use rune::{AppHandle, Key, KeyEvent, Mods, NativeView};
use serde::Deserialize;
use std::cell::RefCell;
use std::collections::HashSet;
use std::fmt::Write as _;

/// Strict Content Security Policy for the Reader `WKWebView`.
///
/// Mirrors `src/renderer/MailFrame.tsx`: disables all scripts (`default-src 'none'`),
/// allows inline `<style>` and `style=""`, allows `data:` fonts and images, and unlocks
/// remote `https:` / `http:` images only when explicitly permitted for the active `Thread` or sender.
pub fn build_csp(allow_remote: bool) -> &'static str {
    if allow_remote {
        "default-src 'none'; style-src 'unsafe-inline'; img-src data: https: http:; font-src data:; media-src 'none'"
    } else {
        "default-src 'none'; style-src 'unsafe-inline'; img-src data:; font-src data:; media-src 'none'"
    }
}

/// Decision made by `WKNavigationDelegate` / `WKUIDelegate` for a navigation URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkDecision {
    AllowInitialAboutBlank,
    OpenExternally,
    BlockAndLog,
}

/// Evaluates Normie's external-only link policy for a navigation target URL.
///
/// Permits only initial `about:blank` document load; routes `https:`, `http:`, and `mailto:`
/// externally; cancels and logs `file:`, `javascript:`, `vbscript:`, `data:`, and unexpected schemes.
pub fn classify_navigation_url(url: &str, is_initial_about_blank: bool) -> LinkDecision {
    let trimmed = url.trim();
    if is_initial_about_blank && trimmed.eq_ignore_ascii_case("about:blank") {
        return LinkDecision::AllowInitialAboutBlank;
    }
    let norm: String = trimmed
        .chars()
        .filter(|c| !c.is_ascii_control() && !c.is_ascii_whitespace())
        .take(32)
        .collect::<String>()
        .to_ascii_lowercase();
    if norm.starts_with("https://") || norm.starts_with("http://") || norm.starts_with("mailto:") {
        LinkDecision::OpenExternally
    } else {
        LinkDecision::BlockAndLog
    }
}

/// Whether a `keydown` inside `WKWebView` should be forwarded back to Rune instead of staying native.
///
/// Leaves text selection, `Cmd+C`, and `Cmd+A` native in WebKit while forwarding Reader/app
/// shortcuts (`j`, `k`, `i`, `I`, `e`, `s`, `#`, `u`, `U`, `m`, `l`, `h`, `z`, `r`, `a`, `Shift+R`, `f`, `c`, `Escape`, `Space`, `Shift+Space`, `Cmd+K`).
pub fn is_forwarded_reader_key(key: &str, shift: bool, meta: bool, ctrl: bool, alt: bool) -> bool {
    if ctrl || alt {
        return false;
    }
    if meta {
        return !shift && key.eq_ignore_ascii_case("k");
    }
    if key == "Escape" || key == " " || key == "Space" || key == "#" {
        return true;
    }
    if !shift
        && matches!(
            key,
            "j" | "k" | "i" | "e" | "s" | "u" | "m" | "l" | "h" | "z" | "r" | "a" | "f" | "c"
        )
    {
        return true;
    }
    if key == "I"
        || key == "U"
        || key == "R"
        || (shift
            && (key.eq_ignore_ascii_case("i")
                || key.eq_ignore_ascii_case("u")
                || key.eq_ignore_ascii_case("r")))
    {
        return true;
    }
    false
}

/// Converts a forwarded JS key descriptor into a Rune [`KeyEvent`].
pub fn key_event_from_bridge(
    key: &str,
    shift: bool,
    meta: bool,
    ctrl: bool,
    alt: bool,
) -> Option<KeyEvent> {
    let mods = Mods {
        shift,
        cmd: meta,
        alt,
        ctrl,
        logo: meta,
    };
    let mapped = match key {
        "Escape" => Key::Escape,
        " " | "Space" => Key::Text(" ".to_string()),
        "ArrowDown" => Key::Down,
        "ArrowUp" => Key::Up,
        other if other.chars().count() == 1 => {
            if shift && other.eq_ignore_ascii_case("i") {
                Key::Text("I".to_string())
            } else if shift && other.eq_ignore_ascii_case("u") {
                Key::Text("U".to_string())
            } else if meta && other.eq_ignore_ascii_case("k") {
                Key::Text("k".to_string())
            } else {
                Key::Text(other.to_string())
            }
        }
        _ => return None,
    };
    Some(KeyEvent { key: mapped, mods })
}

/// Messages sent from the isolated `WKContentWorld::defaultClientWorld()` script to Rust.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum WebKitBridgeMessage {
    Attachment {
        action: String,
        #[serde(rename = "messageId")]
        message_id: i64,
        index: usize,
    },
    Key {
        key: String,
        #[serde(default)]
        code: String,
        #[serde(rename = "shiftKey", default)]
        shift_key: bool,
        #[serde(rename = "metaKey", default)]
        meta_key: bool,
        #[serde(rename = "ctrlKey", default)]
        ctrl_key: bool,
        #[serde(rename = "altKey", default)]
        alt_key: bool,
    },
}

/// Isolated `WKUserScript` injected strictly into `WKContentWorld::defaultClientWorld()`.
///
/// Clones `<template class="msg-html-template">` into per-message Shadow DOM roots, captures
/// `[data-attachment="open|save:<msgId>:<index>"]` clicks via `e.composedPath()`, and forwards
/// non-editing Reader keys (`j`, `k`, `i`, `I`, `e`, `r`, `Escape`, `Space`, `Shift+Space`, `Cmd+K`)
/// back to Rust while keeping text selection, `Cmd+C`, and `Cmd+A` native in WebKit.
pub const USER_BRIDGE_JS: &str = r#"(() => {
  const post = (payload) => {
    try {
      window.webkit?.messageHandlers?.normie?.postMessage(JSON.stringify(payload));
    } catch (_) {}
  };

  const mountShadowRoots = () => {
    for (const host of document.querySelectorAll('.html')) {
      if (host.shadowRoot) continue;
      const tpl = host.querySelector('template.msg-html-template');
      if (!tpl) continue;
      const root = host.attachShadow({ mode: 'open' });
      root.appendChild(tpl.content.cloneNode(true));
      tpl.remove();
    }
  };

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', mountShadowRoots, { once: true });
  } else {
    mountShadowRoots();
  }

  document.addEventListener('click', (e) => {
    const path = typeof e.composedPath === 'function' ? e.composedPath() : [];
    for (const node of path) {
      if (node && node.dataset && node.dataset.attachment) {
        e.preventDefault();
        const parts = String(node.dataset.attachment).split(':');
        if (parts.length === 3 && (parts[0] === 'open' || parts[0] === 'save')) {
          post({
            type: 'attachment',
            action: parts[0],
            messageId: Number(parts[1]),
            index: Number(parts[2]),
          });
        }
        return;
      }
    }
  }, true);

  document.addEventListener('keydown', (e) => {
    const active = document.activeElement;
    if (active && (active.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(active.tagName))) {
      if (e.key !== 'Escape' && !(e.metaKey && e.key.toLowerCase() === 'k')) {
        return;
      }
    }
    if (e.ctrlKey || e.altKey) return;
    if (e.metaKey) {
      if (!e.shiftKey && e.key.toLowerCase() === 'k') {
        e.preventDefault();
        post({
          type: 'key',
          key: e.key,
          code: e.code || '',
          shiftKey: e.shiftKey,
          metaKey: e.metaKey,
          ctrlKey: e.ctrlKey,
          altKey: e.altKey,
        });
      }
      return;
    }
    const k = e.key;
    const isReaderKey =
      k === 'Escape' ||
      k === ' ' ||
      k === '#' ||
      k === 'I' ||
      k === 'U' ||
      k === 'R' ||
      (!e.shiftKey && (k === 'j' || k === 'k' || k === 'i' || k === 'e' || k === 's' || k === 'u' || k === 'm' || k === 'l' || k === 'h' || k === 'z' || k === 'r' || k === 'a' || k === 'f' || k === 'c')) ||
      (e.shiftKey && (k.toLowerCase() === 'i' || k.toLowerCase() === 'u' || k.toLowerCase() === 'r'));
    if (isReaderKey) {
      e.preventDefault();
      post({
        type: 'key',
        key: k,
        code: e.code || '',
        shiftKey: e.shiftKey,
        metaKey: e.metaKey,
        ctrlKey: e.ctrlKey,
        altKey: e.altKey,
      });
    }
  }, true);
})();"#;

fn color_hex(c: rune::Color) -> String {
    let enc = |v: f32| (srgb_encode(v).clamp(0.0, 1.0) * 255.0).round() as u8;
    format!("#{:02x}{:02x}{:02x}", enc(c.r), enc(c.g), enc(c.b))
}

fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

fn format_who(addr: Option<&Address>) -> String {
    match addr {
        Some(a) => match &a.name {
            Some(name) if !name.is_empty() => format!("{name} <{}>", a.address),
            _ => a.address.clone(),
        },
        None => "Unknown sender".to_string(),
    }
}

fn format_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{} KB", (bytes + 512) / 1024)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

const PAPER_CSS: &str = ":host { display: block; contain: layout style; } img { max-width: 100%; height: auto; } table { max-width: 100%; }";

/// Builds the full Reader HTML document for `WKWebView::loadHTMLString:baseURL:` with strict CSP
/// and inert `<template class="msg-html-template">` slots ready for Shadow DOM cloning.
///
/// Returns `(html, csp_allows_remote)`.
pub fn build_reader_html(
    doc: &PreparedThread,
    session_allowed: &HashSet<i64>,
    palette: &ThemePalette,
) -> (String, bool) {
    let csp_allows_remote = doc.allows_any_remote_images(session_allowed);
    let csp = build_csp(csp_allows_remote);

    let is_dark = palette.is_dark;
    let ground = color_hex(palette.ground);
    let fg = color_hex(palette.fg);
    let fg3 = color_hex(palette.fg3);
    let line = color_hex(palette.line);
    let line2 = color_hex(palette.line2);
    let scheme = if is_dark { "dark" } else { "light" };
    let light_shadow = if is_dark {
        String::new()
    } else {
        format!("box-shadow: 0 0 0 1px {line};")
    };

    let mut out = String::with_capacity(8192);
    let _ = write!(
        out,
        "<!doctype html><html><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1.0\">\
         <meta http-equiv=\"Content-Security-Policy\" content=\"{csp}\">\
         <style>\
         :root {{ color-scheme: {scheme}; }}\
         html, body {{ margin: 0; background: {ground}; color: {fg}; font: 14px/1.55 -apple-system, BlinkMacSystemFont, system-ui, sans-serif; }}\
         body {{ padding: 0 28px 40px; }}\
         article {{ border-top: 1px solid {line}; padding: 14px 0; }}\
         article:first-child {{ border-top: 0; }}\
         header {{ display: grid; grid-template-columns: 1fr auto; gap: 2px 12px; margin-bottom: 10px; }}\
         .from {{ font-weight: 600; }}\
         time {{ color: {fg3}; font-variant-numeric: tabular-nums; font-size: 12px; }}\
         .to {{ grid-column: 1 / -1; color: {fg3}; font-size: 12px; }}\
         pre {{ margin: 0; white-space: pre-wrap; word-wrap: break-word; font: inherit; }}\
         .pending {{ color: {fg3}; font-style: italic; }}\
         .html {{ background: #fff; color: #111; border-radius: 8px; padding: 16px; overflow-x: auto; {light_shadow} }}\
         .attachments {{ display: flex; flex-wrap: wrap; gap: 8px; margin-top: 12px; }}\
         .attachment {{ display: flex; align-items: center; gap: 8px; padding: 6px 8px 6px 12px; border-radius: 6px; background: {line}; font-size: 12px; }}\
         .attachment .size {{ color: {fg3}; }}\
         .attachment button {{ font: inherit; color: {fg}; background: {line2}; border: 0; border-radius: 4px; padding: 2px 8px; cursor: pointer; }}\
         @media (max-width: 600px) {{\
         html, body {{ font-size: 16px; line-height: 1.55; -webkit-text-size-adjust: 100%; }}\
         body {{ padding: 0 14px 32px; }}\
         .html {{ padding: 12px; }}\
         .attachment button {{ min-height: 44px; padding: 8px 12px; }}\
         }}\
         </style></head><body>"
    );

    for m in &doc.messages {
        let from_str = escape_html(&format_who(m.from.as_ref()));
        let to_str = if m.to.is_empty() {
            "—".to_string()
        } else {
            m.to.iter()
                .map(|a| format_who(Some(a)))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let to_escaped = escape_html(&to_str);
        let msg_id = m.id;
        let date_ms = m.date;

        let _ = write!(
            out,
            "<article data-message-id=\"{msg_id}\"><header>\
             <div class=\"from\">{from_str}</div>\
             <time data-epoch-ms=\"{date_ms}\"></time>\
             <div class=\"to\">To: {to_escaped}</div></header>"
        );

        let session_allow = session_allowed.contains(&msg_id);
        let has_raw_html = m.raw_html.is_some();
        if has_raw_html {
            let sanitized_body = m
                .cached_sanitized(session_allow)
                .map(|s| s.html.as_str())
                .unwrap_or("");
            let _ = write!(
                out,
                "<div class=\"html\"><template class=\"msg-html-template\"><style>{PAPER_CSS}</style>{sanitized_body}</template></div>"
            );
        } else if let Some(text) = &m.text {
            let escaped = escape_html(text);
            let _ = write!(out, "<pre>{escaped}</pre>");
        } else {
            out.push_str("<p class=\"pending\">Downloading this message…</p>");
        }

        if !m.attachments.is_empty() {
            out.push_str("<div class=\"attachments\">");
            for a in &m.attachments {
                let name = escape_html(&a.filename);
                let mime = escape_html(&a.content_type);
                let size_bytes = a.size;
                let size = format_size(size_bytes);
                let idx = a.index;
                let part_attr = a
                    .part_id
                    .as_deref()
                    .map(|p| format!(" data-part-id=\"{}\"", escape_html(p)))
                    .unwrap_or_default();
                let cid_attr = a
                    .content_id
                    .as_deref()
                    .map(|c| format!(" data-content-id=\"{}\"", escape_html(c)))
                    .unwrap_or_default();
                let _ = write!(
                    out,
                    "<div class=\"attachment\" title=\"{name} ({mime})\" data-mime-type=\"{mime}\" data-size-bytes=\"{size_bytes}\"{part_attr}{cid_attr}>\
                     <span>{name}</span><span class=\"size\">{size}</span>\
                     <button type=\"button\" data-attachment=\"open:{msg_id}:{idx}\">Open</button>\
                     <button type=\"button\" data-attachment=\"save:{msg_id}:{idx}\">Save</button></div>"
                );
            }
            out.push_str("</div>");
        }

        out.push_str("</article>");
    }

    out.push_str("</body></html>");
    (out, csp_allows_remote)
}

/// Active open `Thread` state in the Reader.
#[derive(Debug, Clone)]
pub struct OpenReader {
    pub key: String,
    pub account_id: String,
    pub thread_key: String,
    pub subject: String,
    pub doc: Option<PreparedThread>,
    pub session_allowed_messages: HashSet<i64>,
    pub last_attachment_event: Option<String>,
    pub status_note: Option<String>,
    pub can_remind: bool,
    pub reminder_due_at: Option<i64>,
    pub render_revision: u64,
}

impl OpenReader {
    /// Whether any message in the open `Thread` currently has blocked remote images.
    pub fn has_blocked_remote_images(&self) -> bool {
        self.doc
            .as_ref()
            .is_some_and(|d| d.has_blocked_remote_images(&self.session_allowed_messages))
    }

    /// Number of messages currently blocking remote images.
    pub fn blocked_message_count(&self) -> usize {
        self.doc
            .as_ref()
            .map(|d| d.blocked_message_ids(&self.session_allowed_messages).len())
            .unwrap_or(0)
    }

    /// Whether CSP currently permits remote images for this open `Thread`.
    pub fn csp_allows_remote(&self) -> bool {
        self.doc
            .as_ref()
            .is_some_and(|d| d.allows_any_remote_images(&self.session_allowed_messages))
    }

    /// Unlocks remote images for the active `Thread` session (`i`). Returns `true` if anything changed.
    pub fn allow_session_images(&mut self) -> bool {
        let Some(doc) = self.doc.as_mut() else {
            return false;
        };
        let ids = doc.blocked_message_ids(&self.session_allowed_messages);
        if ids.is_empty() {
            return false;
        }
        for id in &ids {
            self.session_allowed_messages.insert(*id);
        }
        for m in &mut doc.messages {
            if ids.contains(&m.id) {
                let _ = m.sanitized_html(true);
            }
        }
        self.render_revision = self.render_revision.wrapping_add(1);
        true
    }

    /// Returns unique lowercased sender addresses whose remote images are currently blocked (`Shift+I`).
    pub fn blocked_senders(&self) -> Vec<String> {
        self.doc
            .as_ref()
            .map(|d| d.blocked_senders(&self.session_allowed_messages))
            .unwrap_or_default()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LoadedKey {
    thread_key: String,
    revision: u64,
    csp_remote: bool,
    dark: bool,
    palette_sig: (String, String, String, String, String),
}

fn palette_sig(palette: &ThemePalette) -> (String, String, String, String, String) {
    (
        color_hex(palette.ground),
        color_hex(palette.fg),
        color_hex(palette.fg3),
        color_hex(palette.line),
        color_hex(palette.line2),
    )
}

/// Hosts the `NativeView` slot and lazily manages the platform `WKWebView` bridge when a real window exists.
///
/// In headless runs (`!native_view.in_window()`), `WKWebView` creation is skipped gracefully while
/// keeping `NativeView` layout and state transitions testable.
pub struct ReaderHost {
    pub native_view: NativeView,
    bridge: RefCell<Option<webview::WebViewBridge>>,
    loaded: RefCell<Option<LoadedKey>>,
    last_html_key: RefCell<Option<LoadedKey>>,
    last_html: RefCell<Option<String>>,
    app_handle: RefCell<Option<AppHandle<NormieApp>>>,
}

impl ReaderHost {
    /// Creates a new `ReaderHost` owning an empty `NativeView` container slot.
    pub fn new() -> Self {
        Self {
            native_view: NativeView::new(),
            bridge: RefCell::new(None),
            loaded: RefCell::new(None),
            last_html_key: RefCell::new(None),
            last_html: RefCell::new(None),
            app_handle: RefCell::new(None),
        }
    }

    /// Attaches the live [`AppHandle`] used to route WebKit bridge events back onto Rune's UI thread.
    pub fn set_app_handle(&self, handle: AppHandle<NormieApp>) {
        *self.app_handle.borrow_mut() = Some(handle);
    }

    /// Synchronizes the `WKWebView` contents with `open` whenever the host container is attached to an `NSWindow`.
    pub fn sync_document(&self, open: &OpenReader, palette: &ThemePalette, overlay_active: bool) {
        if overlay_active {
            self.resign_focus();
            return;
        }
        let Some(doc) = open.doc.as_ref() else {
            return;
        };
        let csp_remote = doc.allows_any_remote_images(&open.session_allowed_messages);
        let desired = LoadedKey {
            thread_key: open.key.clone(),
            revision: open.render_revision,
            csp_remote,
            dark: palette.is_dark,
            palette_sig: palette_sig(palette),
        };
        let in_window = self.native_view.in_window();
        let needs_html = self.last_html_key.borrow().as_ref() != Some(&desired);
        let needs_load = in_window && self.loaded.borrow().as_ref() != Some(&desired);
        if !needs_html && !needs_load {
            if in_window && let Some(bridge) = self.bridge.borrow().as_ref() {
                bridge.set_scrolls_to_top(true);
            }
            return;
        }

        if needs_html {
            let (html, _) = build_reader_html(doc, &open.session_allowed_messages, palette);
            *self.last_html.borrow_mut() = Some(html);
            *self.last_html_key.borrow_mut() = Some(desired.clone());
        }

        if !in_window {
            // Headless mode or window not yet presented: skip WKWebView creation cleanly.
            return;
        }

        if self.bridge.borrow().is_none() {
            let handle = self.app_handle.borrow().clone();
            if let Ok(bridge) = webview::WebViewBridge::attach(&self.native_view, handle) {
                *self.bridge.borrow_mut() = Some(bridge);
            }
        }

        if let Some(bridge) = self.bridge.borrow().as_ref() {
            bridge.set_scrolls_to_top(true);
            if needs_load && let Some(html) = self.last_html.borrow().as_deref() {
                bridge.load_html(html);
                *self.loaded.borrow_mut() = Some(desired);
            }
        }
    }

    /// Returns the most recently built Reader HTML snapshot (used by headless smoke tests).
    pub fn last_html_snapshot(&self) -> Option<String> {
        self.last_html.borrow().clone()
    }

    /// Scrolls the hosted Reader `WKWebView` by `direction` (`+1` page down, `-1` page up).
    pub fn scroll_page(&self, direction: i32) {
        if let Some(bridge) = self.bridge.borrow().as_ref() {
            bridge.scroll_page(direction);
        }
    }

    /// Reclaims platform `firstResponder` back to Rune's content view (e.g. when a modal overlay opens or Reader closes).
    pub fn resign_focus(&self) {
        if let Some(bridge) = self.bridge.borrow().as_ref() {
            bridge.resign_focus();
        }
    }

    /// Clears the loaded snapshot marker so re-opening reloads cleanly.
    pub fn clear_loaded(&self) {
        *self.loaded.borrow_mut() = None;
        *self.last_html_key.borrow_mut() = None;
    }

    /// Returns `true` when `NativeView` just entered a window (`in_window() == true`) after
    /// building HTML headlessly on the previous frame, so `poll_app` triggers a rebuild to attach
    /// and load `WKWebView`.
    pub fn needs_window_attach_sync(&self) -> bool {
        self.native_view.in_window()
            && self.loaded.borrow().is_none()
            && self.last_html.borrow().is_some()
    }
}

impl Default for ReaderHost {
    fn default() -> Self {
        Self::new()
    }
}
