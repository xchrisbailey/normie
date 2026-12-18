//! Hardened macOS `WKWebView` bridge for Normie's isolated HTML Reader.
//!
//! Security & focus invariants:
//! - `WKWebpagePreferences.setAllowsContentJavaScript(false)` disables all arbitrary page JS.
//! - `WKUserScript` and `WKScriptMessageHandler` (`normie`) live strictly in
//!   `WKContentWorld::defaultClientWorld()`, and are removed via
//!   `removeScriptMessageHandlerForName:contentWorld:` on `Drop`.
//! - `WKNavigationDelegate` + `WKUIDelegate` permit only our own initial `about:blank` load;
//!   `https:`, `http:`, and `mailto:` open externally via Rune `Tx::open_url`; `file:`,
//!   `javascript:`, and unexpected schemes are cancelled and logged.
//! - Local `NSEvent` monitor forwards `Escape` even when `WKWebView` holds `firstResponder`.
//! - `resign_focus()` returns `firstResponder` to Rune's content view whenever overlays open or
//!   the Reader closes.

#![allow(unsafe_code)]

use crate::app::NormieApp;
use crate::reader::{
    LinkDecision, USER_BRIDGE_JS, WebKitBridgeMessage, build_csp, build_reader_html,
    classify_navigation_url, key_event_from_bridge,
};
use crate::ui::theme::ThemePalette;
use block2::RcBlock;
use normie_core::domain::{Address, ThreadMessage};
use normie_core::mime::parse_message_body;
use normie_core::reader_cache::PreparedThread;
use normie_core::sanitize::{SanitizeOptions, sanitize_html};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSEvent, NSEventMask,
    NSResponder, NSView, NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{
    NSDate, NSDefaultRunLoopMode, NSNumber, NSObject, NSObjectProtocol, NSPoint, NSRect, NSRunLoop,
    NSSize, NSString, NSURL, ns_string,
};
use objc2_web_kit::{
    WKContentWorld, WKNavigationAction, WKNavigationActionPolicy, WKNavigationDelegate,
    WKNavigationType, WKScriptMessage, WKScriptMessageHandler, WKUIDelegate,
    WKUserContentController, WKUserScript, WKUserScriptInjectionTime, WKWebView,
    WKWebViewConfiguration, WKWebpagePreferences, WKWebsiteDataStore, WKWindowFeatures,
};
use rune::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use rune::{AppHandle, NativeView};
use std::cell::Cell;
use std::collections::HashSet;
use std::ptr::{self, NonNull};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const HANDLER_NAME: &str = "normie";

/// Sink invoked on the main thread when WebKit emits bridge messages or link navigations.
#[derive(Clone)]
pub struct BridgeCallbacks {
    pub on_message: Rc<dyn Fn(WebKitBridgeMessage)>,
    pub on_open_url: Rc<dyn Fn(String)>,
    pub on_blocked_url: Rc<dyn Fn(String)>,
}

pub struct DelegateIvars {
    callbacks: BridgeCallbacks,
    allow_initial_load: Cell<bool>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "NormieReaderDelegate"]
    #[ivars = DelegateIvars]
    struct NormieReaderDelegate;

    unsafe impl NSObjectProtocol for NormieReaderDelegate {}

    unsafe impl WKScriptMessageHandler for NormieReaderDelegate {
        #[unsafe(method(userContentController:didReceiveScriptMessage:))]
        unsafe fn user_content_controller_did_receive_script_message(
            &self,
            _user_content_controller: &WKUserContentController,
            message: &WKScriptMessage,
        ) {
            let body = unsafe { message.body() };
            let Some(ns_str) = body.downcast_ref::<NSString>() else {
                return;
            };
            let json = ns_str.to_string();
            match serde_json::from_str::<WebKitBridgeMessage>(&json) {
                Ok(parsed) => (self.ivars().callbacks.on_message)(parsed),
                Err(err) => {
                    eprintln!("[normie-reader] ignored malformed bridge message: {err}");
                }
            }
        }
    }

    unsafe impl WKNavigationDelegate for NormieReaderDelegate {
        #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
        unsafe fn web_view_decide_policy_for_navigation_action_decision_handler(
            &self,
            _web_view: &WKWebView,
            navigation_action: &WKNavigationAction,
            decision_handler: &block2::DynBlock<dyn Fn(WKNavigationActionPolicy)>,
        ) {
            let nav_type = unsafe { navigation_action.navigationType() };
            let req = unsafe { navigation_action.request() };
            let url_str = req
                .URL()
                .and_then(|u| u.absoluteString())
                .map(|s| s.to_string())
                .unwrap_or_default();

            let is_initial =
                self.ivars().allow_initial_load.get() && nav_type == WKNavigationType::Other;
            match classify_navigation_url(&url_str, is_initial) {
                LinkDecision::AllowInitialAboutBlank => {
                    self.ivars().allow_initial_load.set(false);
                    decision_handler.call((WKNavigationActionPolicy::Allow,));
                }
                LinkDecision::OpenExternally => {
                    decision_handler.call((WKNavigationActionPolicy::Cancel,));
                    (self.ivars().callbacks.on_open_url)(url_str);
                }
                LinkDecision::BlockAndLog => {
                    decision_handler.call((WKNavigationActionPolicy::Cancel,));
                    eprintln!("[normie-reader] blocked unsafe navigation URL: {url_str}");
                    (self.ivars().callbacks.on_blocked_url)(url_str);
                }
            }
        }
    }

    unsafe impl WKUIDelegate for NormieReaderDelegate {
        #[unsafe(method(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:))]
        unsafe fn web_view_create_web_view_with_configuration_for_navigation_action_window_features(
            &self,
            _web_view: &WKWebView,
            _configuration: &WKWebViewConfiguration,
            navigation_action: &WKNavigationAction,
            _window_features: &WKWindowFeatures,
        ) -> *mut WKWebView {
            let req = unsafe { navigation_action.request() };
            let url_str = req
                .URL()
                .and_then(|u| u.absoluteString())
                .map(|s| s.to_string())
                .unwrap_or_default();
            match classify_navigation_url(&url_str, false) {
                LinkDecision::OpenExternally => {
                    (self.ivars().callbacks.on_open_url)(url_str);
                }
                LinkDecision::BlockAndLog | LinkDecision::AllowInitialAboutBlank => {
                    eprintln!("[normie-reader] blocked unsafe popup/target=_blank URL: {url_str}");
                    (self.ivars().callbacks.on_blocked_url)(url_str);
                }
            }
            ptr::null_mut()
        }
    }
);

impl NormieReaderDelegate {
    fn new(mtm: MainThreadMarker, callbacks: BridgeCallbacks) -> Retained<Self> {
        let this = mtm.alloc::<Self>().set_ivars(DelegateIvars {
            callbacks,
            allow_initial_load: Cell::new(false),
        });
        unsafe { msg_send![super(this), init] }
    }
}

/// Live macOS `WKWebView` hosted inside a Rune `NativeView` container.
pub struct WebViewBridge {
    web_view: Retained<WKWebView>,
    ucc: Retained<WKUserContentController>,
    delegate: Retained<NormieReaderDelegate>,
    container: Retained<NSView>,
    esc_monitor: Option<Retained<AnyObject>>,
    mtm: MainThreadMarker,
}

impl WebViewBridge {
    /// Attaches a hardened `WKWebView` inside `slot`'s `NSView` container, routing bridge
    /// events onto Rune's UI thread via `app_handle`.
    pub fn attach(
        slot: &NativeView,
        app_handle: Option<AppHandle<NormieApp>>,
    ) -> Result<Self, String> {
        let handle = slot
            .window_handle()
            .map_err(|e| format!("NativeView window handle unavailable: {e}"))?;
        let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
            return Err("NativeView is not an AppKit handle".to_string());
        };
        let ns_view_ptr = appkit.ns_view.as_ptr().cast::<NSView>();
        let container = unsafe { Retained::retain(ns_view_ptr) }
            .ok_or_else(|| "null AppKit NSView pointer".to_string())?;

        let callbacks = make_app_callbacks(app_handle);
        Self::attach_to_view(container, callbacks)
    }

    fn attach_to_view(
        container: Retained<NSView>,
        callbacks: BridgeCallbacks,
    ) -> Result<Self, String> {
        let mtm = MainThreadMarker::new()
            .ok_or_else(|| "WebViewBridge::attach must run on the main thread".to_string())?;

        let delegate = NormieReaderDelegate::new(mtm, callbacks.clone());

        let config = unsafe { WKWebViewConfiguration::new(mtm) };
        let prefs = unsafe { WKWebpagePreferences::new(mtm) };
        unsafe { prefs.setAllowsContentJavaScript(false) };
        unsafe { config.setDefaultWebpagePreferences(Some(&prefs)) };

        let data_store = unsafe { WKWebsiteDataStore::nonPersistentDataStore(mtm) };
        unsafe { config.setWebsiteDataStore(&data_store) };

        let ucc = unsafe { WKUserContentController::new(mtm) };
        let world = unsafe { WKContentWorld::defaultClientWorld(mtm) };

        let script_src = NSString::from_str(USER_BRIDGE_JS);
        let user_script = unsafe {
            WKUserScript::initWithSource_injectionTime_forMainFrameOnly_inContentWorld(
                mtm.alloc(),
                &script_src,
                WKUserScriptInjectionTime::AtDocumentEnd,
                true,
                &world,
            )
        };
        unsafe { ucc.addUserScript(&user_script) };

        let handler_proto: &ProtocolObject<dyn WKScriptMessageHandler> =
            ProtocolObject::from_ref(&*delegate);
        unsafe {
            ucc.addScriptMessageHandler_contentWorld_name(
                handler_proto,
                &world,
                ns_string!("normie"),
            );
        }
        unsafe { config.setUserContentController(&ucc) };

        let bounds = container.bounds();
        let web_view =
            unsafe { WKWebView::initWithFrame_configuration(mtm.alloc(), bounds, &config) };

        let nav_proto: &ProtocolObject<dyn WKNavigationDelegate> =
            ProtocolObject::from_ref(&*delegate);
        let ui_proto: &ProtocolObject<dyn WKUIDelegate> = ProtocolObject::from_ref(&*delegate);
        let draws_bg = NSNumber::new_bool(false);
        unsafe {
            web_view.setNavigationDelegate(Some(nav_proto));
            web_view.setUIDelegate(Some(ui_proto));
            // Allow transparent background until HTML paints.
            let _: () =
                msg_send![&*web_view, setValue: &*draws_bg, forKey: ns_string!("drawsBackground")];
            container.addSubview(&web_view);
        }

        // Install a local NSEvent monitor for Escape so pressing Esc always returns to Rune
        // even if WebKit consumes or swallows keyDown (e.g. during selection or before DOM focus).
        let wv_ptr = Retained::as_ptr(&web_view) as usize;
        let on_msg = Rc::clone(&callbacks.on_message);
        let esc_block = RcBlock::new(move |event: NonNull<NSEvent>| -> *mut NSEvent {
            let ev_ref = unsafe { event.as_ref() };
            let key_code = ev_ref.keyCode();
            if key_code == 53 {
                let wv = wv_ptr as *const WKWebView;
                if let Some(wv_ref) = unsafe { wv.as_ref() }
                    && let Some(win) = wv_ref.window()
                    && let Some(ev_win) = ev_ref.window(mtm)
                    && ptr::eq(Retained::as_ptr(&win), Retained::as_ptr(&ev_win))
                    && is_responder_inside_view(&win, wv_ref)
                {
                    on_msg(WebKitBridgeMessage::Key {
                        key: "Escape".to_string(),
                        code: "Escape".to_string(),
                        shift_key: false,
                        meta_key: false,
                        ctrl_key: false,
                        alt_key: false,
                    });
                    return ptr::null_mut();
                }
            }
            event.as_ptr()
        });
        let esc_monitor = unsafe {
            NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::KeyDown, &esc_block)
        };

        Ok(Self {
            web_view,
            ucc,
            delegate,
            container,
            esc_monitor,
            mtm,
        })
    }

    /// Loads sanitized HTML into `WKWebView` under `about:blank`.
    pub fn load_html(&self, html: &str) {
        self.delegate.ivars().allow_initial_load.set(true);
        let ns_html = NSString::from_str(html);
        let about_blank = NSURL::URLWithString(ns_string!("about:blank"));
        unsafe {
            let _ = self
                .web_view
                .loadHTMLString_baseURL(&ns_html, about_blank.as_deref());
        }
    }

    /// Scrolls the Reader document by one page (`+1` down, `-1` up) inside `defaultClientWorld()`.
    pub fn scroll_page(&self, direction: i32) {
        let sign = if direction < 0 { -1 } else { 1 };
        let script = NSString::from_str(&format!(
            "window.scrollBy({{ top: ({sign}) * window.innerHeight * 0.85, behavior: 'smooth' }});"
        ));
        let world = unsafe { WKContentWorld::defaultClientWorld(self.mtm) };
        unsafe {
            self.web_view
                .evaluateJavaScript_inFrame_inContentWorld_completionHandler(
                    &script, None, &world, None,
                );
        }
    }

    /// Reclaims `firstResponder` back to Rune's content view whenever an overlay opens or Reader closes.
    pub fn resign_focus(&self) {
        let win = self.web_view.window().or_else(|| self.container.window());
        let Some(win) = win else {
            return;
        };
        if is_responder_inside_view(&win, &self.web_view) {
            let content = win.contentView();
            if let Some(content) = content {
                let resp: &NSResponder = &content;
                let _: bool = win.makeFirstResponder(Some(resp));
            }
        }
    }

    /// No-op on macOS (status-bar `scrollsToTop` conflict is iOS-specific).
    pub fn set_scrolls_to_top(&self, _active: bool) {}
}

impl Drop for WebViewBridge {
    fn drop(&mut self) {
        if let Some(monitor) = self.esc_monitor.take() {
            unsafe { NSEvent::removeMonitor(&monitor) };
        }
        let world = unsafe { WKContentWorld::defaultClientWorld(self.mtm) };
        unsafe {
            self.ucc
                .removeScriptMessageHandlerForName_contentWorld(ns_string!(HANDLER_NAME), &world);
            self.web_view.setNavigationDelegate(None);
            self.web_view.setUIDelegate(None);
            self.web_view.removeFromSuperview();
        }
    }
}

fn is_responder_inside_view(win: &NSWindow, target_view: &NSView) -> bool {
    let Some(resp) = win.firstResponder() else {
        return false;
    };
    let resp_ptr = Retained::as_ptr(&resp).cast::<AnyObject>();
    let target_ptr = ptr::from_ref(target_view).cast::<AnyObject>();
    if ptr::eq(resp_ptr, target_ptr) {
        return true;
    }
    let ns_view_cls = <NSView as objc2::ClassType>::class();
    let is_view: bool = unsafe { msg_send![resp_ptr, isKindOfClass: ns_view_cls] };
    if !is_view {
        return false;
    }
    unsafe { msg_send![resp_ptr, isDescendantOf: target_ptr] }
}

fn make_app_callbacks(app_handle: Option<AppHandle<NormieApp>>) -> BridgeCallbacks {
    let handle_msg = app_handle.clone();
    let handle_url = app_handle;
    BridgeCallbacks {
        on_message: Rc::new(move |msg| {
            let Some(handle) = handle_msg.as_ref() else {
                return;
            };
            match msg {
                WebKitBridgeMessage::Attachment {
                    action,
                    message_id,
                    index,
                } => {
                    handle.update(move |app, _tx| {
                        app.handle_reader_attachment(&action, message_id, index);
                    });
                }
                WebKitBridgeMessage::Key {
                    key,
                    code: _,
                    shift_key,
                    meta_key,
                    ctrl_key,
                    alt_key,
                } => {
                    if let Some(ev) =
                        key_event_from_bridge(&key, shift_key, meta_key, ctrl_key, alt_key)
                    {
                        handle.update(move |app, tx| {
                            let _ = app.handle_key(&ev, Some(tx));
                        });
                    }
                }
            }
        }),
        on_open_url: Rc::new(move |url| {
            if let Some(handle) = handle_url.as_ref() {
                handle.update(move |_app, tx| {
                    if let Err(err) = tx.open_url(&url) {
                        eprintln!("[normie-reader] open_url failed for {url}: {err}");
                    }
                });
            }
        }),
        on_blocked_url: Rc::new(|_url| {}),
    }
}

fn pump_runloop(duration: Duration) {
    let deadline = Instant::now() + duration;
    let run_loop = NSRunLoop::currentRunLoop();
    while Instant::now() < deadline {
        let step = NSDate::dateWithTimeIntervalSinceNow(0.02);
        unsafe {
            run_loop.runMode_beforeDate(NSDefaultRunLoopMode, &step);
        }
    }
}

fn eval_client_world(
    web_view: &WKWebView,
    mtm: MainThreadMarker,
    js: &str,
) -> Result<String, String> {
    let world = unsafe { WKContentWorld::defaultClientWorld(mtm) };
    eval_in_world(web_view, &world, js)
}

fn eval_page_world(
    web_view: &WKWebView,
    mtm: MainThreadMarker,
    js: &str,
) -> Result<String, String> {
    let world = unsafe { WKContentWorld::pageWorld(mtm) };
    eval_in_world(web_view, &world, js)
}

fn eval_in_world(web_view: &WKWebView, world: &WKContentWorld, js: &str) -> Result<String, String> {
    let result: Arc<Mutex<Option<Result<String, String>>>> = Arc::new(Mutex::new(None));
    let result_cb = Arc::clone(&result);
    let block = RcBlock::new(
        move |val: *mut AnyObject, err: *mut objc2_foundation::NSError| {
            let out = if !err.is_null() {
                let desc = unsafe { (&*err).localizedDescription().to_string() };
                Err(desc)
            } else if val.is_null() {
                Ok("null".to_string())
            } else {
                let desc: Retained<NSString> = unsafe { msg_send![val, description] };
                Ok(desc.to_string())
            };
            if let Ok(mut guard) = result_cb.lock() {
                *guard = Some(out);
            }
        },
    );

    let ns_js = NSString::from_str(js);
    unsafe {
        web_view.evaluateJavaScript_inFrame_inContentWorld_completionHandler(
            &ns_js,
            None,
            world,
            Some(&block),
        );
    }

    let deadline = Instant::now() + Duration::from_secs(3);
    let run_loop = NSRunLoop::currentRunLoop();
    while Instant::now() < deadline {
        if let Ok(guard) = result.lock()
            && let Some(res) = guard.as_ref()
        {
            return res.clone();
        }
        let step = NSDate::dateWithTimeIntervalSinceNow(0.01);
        unsafe {
            run_loop.runMode_beforeDate(NSDefaultRunLoopMode, &step);
        }
    }
    Err("evaluateJavaScript timed out".to_string())
}

/// Live `WKWebView` security & focus selftest (`--webview-selftest`).
///
/// Spins up a real offscreen `NSWindow` + `WKWebView` with Normie's full production
/// configuration (`allowsContentJavaScript(false)`, `WKContentWorld::defaultClientWorld()`,
/// `WKNavigationDelegate`, `WKUIDelegate`, Shadow DOM, strict CSP, `NSEvent` Escape monitor)
/// and verifies every security, image-toggle, link, attachment, and focus invariant.
pub fn run_webview_selftest() -> Result<String, String> {
    let mtm = MainThreadMarker::new()
        .ok_or_else(|| "webview selftest must run on macOS main thread".to_string())?;
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);

    let frame = NSRect {
        origin: NSPoint {
            x: -4000.0,
            y: -4000.0,
        },
        size: NSSize {
            width: 800.0,
            height: 600.0,
        },
    };
    let style = NSWindowStyleMask::Titled | NSWindowStyleMask::Closable;
    let window = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            mtm.alloc(),
            frame,
            style,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    let content_view = window
        .contentView()
        .ok_or_else(|| "NSWindow missing contentView".to_string())?;
    window.orderBack(None);

    let messages_rx: Arc<Mutex<Vec<WebKitBridgeMessage>>> = Arc::new(Mutex::new(Vec::new()));
    let opened_urls: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let blocked_urls: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

    let msg_sink = Arc::clone(&messages_rx);
    let open_sink = Arc::clone(&opened_urls);
    let block_sink = Arc::clone(&blocked_urls);

    let callbacks = BridgeCallbacks {
        on_message: Rc::new(move |m| {
            if let Ok(mut g) = msg_sink.lock() {
                g.push(m);
            }
        }),
        on_open_url: Rc::new(move |u| {
            if let Ok(mut g) = open_sink.lock() {
                g.push(u);
            }
        }),
        on_blocked_url: Rc::new(move |u| {
            if let Ok(mut g) = block_sink.lock() {
                g.push(u);
            }
        }),
    };

    let bridge = WebViewBridge::attach_to_view(content_view.clone(), callbacks)?;

    // Build two adversarial messages: msg1 parsed from raw RFC 5322 MIME (with inline cid: PNG,
    // data:image/png, blocked remote tracker, XSS vectors, and agenda.txt attachment).
    let png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
    let msg1_raw = format!(
        "From: Tester <tester@example.com>\r\n\
         Subject: Selftest\r\n\
         MIME-Version: 1.0\r\n\
         Content-Type: multipart/mixed; boundary=\"st-mix\"\r\n\
         \r\n\
         --st-mix\r\n\
         Content-Type: multipart/related; boundary=\"st-rel\"\r\n\
         \r\n\
         --st-rel\r\n\
         Content-Type: text/html; charset=\"utf-8\"\r\n\
         \r\n\
         <style>p {{ color: rgb(220, 20, 60); }}</style>\
         <p class=\"m1\">Message 1</p>\
         <script>window.__xss = 1;</script>\
         <img id=\"xss_img\" src=x onerror=\"window.__xss = 2\">\
         <iframe src=\"https://evil.example\"></iframe>\
         <img id=\"remote_img\" src=\"https://127.0.0.1:9/pixel.png\">\
         <img id=\"cid_img\" src=\"cid:logo@selftest\">\
         <img id=\"data_img\" src=\"data:image/png;base64,{png_b64}\">\
         <a id=\"safe_link\" href=\"https://example.com/read\">read</a>\
         <a id=\"file_link\" href=\"file:///etc/passwd\">passwd</a>\
         <a id=\"js_link\" href=\"javascript:alert(1)\">js</a>\r\n\
         --st-rel\r\n\
         Content-Type: image/png; name=\"logo.png\"\r\n\
         Content-Transfer-Encoding: base64\r\n\
         Content-ID: <logo@selftest>\r\n\
         Content-Disposition: inline; filename=\"logo.png\"\r\n\
         \r\n\
         {png_b64}\r\n\
         --st-rel--\r\n\
         --st-mix\r\n\
         Content-Type: text/plain; name=\"agenda.txt\"\r\n\
         Content-Transfer-Encoding: base64\r\n\
         Content-Disposition: attachment; filename=\"agenda.txt\"\r\n\
         \r\n\
         MS4gU2VsZnRlc3QK\r\n\
         --st-mix--\r\n"
    );
    let parsed_msg1 = parse_message_body(msg1_raw.as_bytes());
    let msg1_html = parsed_msg1
        .html
        .clone()
        .ok_or_else(|| "selftest MIME parse missing HTML body".to_string())?;
    if msg1_html.contains("cid:logo@selftest") || !msg1_html.contains("data:image/png;base64,") {
        return Err("selftest MIME parse did not resolve cid:logo@selftest".to_string());
    }
    let msg2_html = r#"<style>.m2 { color: rgb(10, 120, 200); }</style><p class="m1">Message 2</p><p class="m2">Styled 2</p>"#;

    // Also test that raw sanitizer strips XSS cleanly.
    let raw_san = sanitize_html(&msg1_html, SanitizeOptions::default());
    if raw_san.html.contains("<script")
        || raw_san.html.contains("onerror")
        || raw_san.html.contains("<iframe")
        || raw_san.html.contains("file:///")
        || raw_san.html.contains("javascript:")
    {
        return Err("sanitizer failed to strip XSS vector before WebKit load".to_string());
    }

    let mut doc = PreparedThread::from_messages(
        "fake:me@example.com",
        "t-selftest",
        "Selftest Thread",
        vec![
            ThreadMessage {
                id: 1,
                from: Some(Address {
                    name: Some("Tester".to_string()),
                    address: "tester@example.com".to_string(),
                }),
                to: Vec::new(),
                date: 1_700_000_000_000,
                subject: "Selftest".to_string(),
                text: parsed_msg1.text,
                html: Some(msg1_html),
                images_allowed: false,
                attachments: parsed_msg1.attachments,
            },
            ThreadMessage {
                id: 2,
                from: Some(Address {
                    name: Some("Second".to_string()),
                    address: "second@example.com".to_string(),
                }),
                to: Vec::new(),
                date: 1_700_000_001_000,
                subject: "Selftest".to_string(),
                text: None,
                html: Some(msg2_html.to_string()),
                images_allowed: false,
                attachments: Vec::new(),
            },
        ],
    );

    // 0. Verify WKWebpagePreferences.allowsContentJavaScript(false) blocks raw <script> & onerror=
    // at the WebKit engine level even before sanitization, and verify live WKNavigationDelegate +
    // WKUIDelegate link policies on raw links.
    bridge.load_html(
        "<!doctype html><html><body>\
         <script>window.__raw_xss=1;</script>\
         <img src=x onerror='window.__raw_xss=2'>\
         <a id='raw_unexpected' href='normie://evil/x'>unexpected</a>\
         <a id='raw_blank' href='https://example.com/blank' target='_blank'>blank</a>\
         </body></html>",
    );
    pump_runloop(Duration::from_millis(200));
    let raw_xss_type = eval_page_world(&bridge.web_view, mtm, "typeof window.__raw_xss")?;
    let allows_js = unsafe {
        bridge
            .web_view
            .configuration()
            .defaultWebpagePreferences()
            .allowsContentJavaScript()
    };
    if allows_js || raw_xss_type != "undefined" {
        return Err(format!(
            "WebKit allowsContentJavaScript(false) failed (allows_js={allows_js}, raw_xss_type={raw_xss_type})"
        ));
    }
    let _ = eval_client_world(
        &bridge.web_view,
        mtm,
        "document.getElementById('raw_unexpected').click(); 'ok'",
    )?;
    pump_runloop(Duration::from_millis(80));
    let _ = eval_client_world(
        &bridge.web_view,
        mtm,
        "document.getElementById('raw_blank').click(); 'ok'",
    )?;
    pump_runloop(Duration::from_millis(80));
    let unexpected_blocked = blocked_urls
        .lock()
        .map(|g| g.iter().any(|u| u.starts_with("normie:")))
        .unwrap_or(false);
    let blank_routed = opened_urls
        .lock()
        .map(|g| g.iter().any(|u| u == "https://example.com/blank"))
        .unwrap_or(false);
    if !unexpected_blocked || !blank_routed {
        return Err(format!(
            "raw delegate link check failed (unexpected_blocked={unexpected_blocked}, blank_routed={blank_routed})"
        ));
    }

    let session_allowed = HashSet::new();
    let palette = ThemePalette::normie_dark();
    let (html_blocked, csp_blocked) = build_reader_html(&doc, &session_allowed, &palette);
    if csp_blocked {
        return Err("CSP must default to blocking remote images".to_string());
    }
    bridge.load_html(&html_blocked);
    pump_runloop(Duration::from_millis(350));

    // 1. Verify page JS remained disabled and no XSS ran in sanitized Reader document.
    let xss_check = eval_client_world(
        &bridge.web_view,
        mtm,
        "String(typeof window.__xss === 'undefined')",
    )?;
    let xss_ran = xss_check != "true" || allows_js;
    if xss_ran {
        return Err(format!("XSS check failed (xss_check={xss_check})"));
    }

    // 2. Verify Shadow DOM isolation across both messages.
    let shadow_info = eval_client_world(
        &bridge.web_view,
        mtm,
        r#"(() => {
          const hosts = [...document.querySelectorAll('.html')];
          const roots = hosts.map(h => h.shadowRoot).filter(Boolean);
          const m1Color = getComputedStyle(roots[0].querySelector('.m1')).color;
          const m2InHost2 = getComputedStyle(roots[1].querySelector('.m1')).color;
          return JSON.stringify({
            hosts: roots.length,
            isolated: m1Color !== m2InHost2
          });
        })()"#,
    )?;
    let shadow_val: serde_json::Value =
        serde_json::from_str(&shadow_info).map_err(|e| format!("parse shadow_info: {e}"))?;
    let shadow_hosts = shadow_val["hosts"].as_u64().unwrap_or(0);
    let shadow_isolated = shadow_val["isolated"].as_bool().unwrap_or(false);
    if shadow_hosts != 2 || !shadow_isolated {
        return Err(format!("Shadow DOM isolation check failed: {shadow_info}"));
    }

    // 3. Verify strict CSP: both resolved cid: and inline data:image/png load (width > 0)
    // inside Shadow DOM while remote images remain blocked.
    let img_info = eval_client_world(
        &bridge.web_view,
        mtm,
        r#"(() => {
          const r0 = document.querySelectorAll('.html')[0].shadowRoot;
          const c = r0.getElementById('cid_img');
          const d = r0.getElementById('data_img');
          const rem = r0.getElementById('remote_img');
          const csp = document.querySelector('meta[http-equiv="Content-Security-Policy"]')?.content || '';
          return JSON.stringify({
            cid_w: c ? c.naturalWidth : 0,
            data_w: d ? d.naturalWidth : 0,
            has_remote_attr: rem ? rem.hasAttribute('src') : false,
            csp_allows_remote: csp.includes('https:')
          });
        })()"#,
    )?;
    let img_val: serde_json::Value =
        serde_json::from_str(&img_info).map_err(|e| format!("parse img_info: {e}"))?;
    let cid_img_w = img_val["cid_w"].as_u64().unwrap_or(0);
    let data_img_w = img_val["data_w"].as_u64().unwrap_or(0);
    if cid_img_w == 0
        || data_img_w == 0
        || img_val["has_remote_attr"].as_bool() != Some(false)
        || img_val["csp_allows_remote"].as_bool() != Some(false)
    {
        return Err(format!(
            "default CSP / image blocking check failed: {img_info}"
        ));
    }

    // 4. Verify attachment clicks (both Open button and a Shadow DOM Save button via
    // e.composedPath()) reach WKScriptMessageHandler.
    let _ = eval_client_world(
        &bridge.web_view,
        mtm,
        r#"(() => {
          document.querySelector('[data-attachment="open:1:1"]').click();
          const r0 = document.querySelectorAll('.html')[0].shadowRoot;
          const shadowBtn = document.createElement('button');
          shadowBtn.dataset.attachment = 'save:1:1';
          r0.appendChild(shadowBtn);
          shadowBtn.click();
          return 'ok';
        })()"#,
    )?;
    pump_runloop(Duration::from_millis(80));
    let (open_roundtrip, shadow_save_roundtrip) = messages_rx
        .lock()
        .map(|g| {
            let open_ok = g.iter().any(|m| {
                matches!(
                    m,
                    WebKitBridgeMessage::Attachment {
                        action,
                        message_id: 1,
                        index: 1
                    } if action == "open"
                )
            });
            let save_ok = g.iter().any(|m| {
                matches!(
                    m,
                    WebKitBridgeMessage::Attachment {
                        action,
                        message_id: 1,
                        index: 1
                    } if action == "save"
                )
            });
            (open_ok, save_ok)
        })
        .unwrap_or((false, false));
    let attachment_roundtrip = open_roundtrip && shadow_save_roundtrip;
    if !attachment_roundtrip {
        return Err(format!(
            "attachment composedPath click did not arrive via WKScriptMessageHandler (open={open_roundtrip}, shadow_save={shadow_save_roundtrip})"
        ));
    }

    // 5. Verify keyboard handoff for Reader keys and native retention for Cmd+C / Cmd+A.
    let _ = eval_client_world(
        &bridge.web_view,
        mtm,
        r#"(() => {
          const fire = (key, opts = {}) => {
            document.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true, ...opts }));
          };
          fire('j');
          fire('k');
          fire('i');
          fire('I', { shiftKey: true });
          fire('e');
          fire('r');
          fire('Escape');
          fire(' ');
          fire(' ', { shiftKey: true });
          fire('k', { metaKey: true });
          fire('c', { metaKey: true }); // must NOT forward
          fire('a', { metaKey: true }); // must NOT forward
          return 'ok';
        })()"#,
    )?;
    pump_runloop(Duration::from_millis(80));
    let forwarded_keys: Vec<(String, bool, bool)> = messages_rx
        .lock()
        .map(|g| {
            g.iter()
                .filter_map(|m| match m {
                    WebKitBridgeMessage::Key {
                        key,
                        shift_key,
                        meta_key,
                        ..
                    } => Some((key.clone(), *shift_key, *meta_key)),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();
    if forwarded_keys.len() != 10
        || forwarded_keys
            .iter()
            .any(|(k, _, meta)| *meta && (k == "c" || k == "a"))
    {
        return Err(format!("keyboard handoff mismatch: {forwarded_keys:?}"));
    }

    // 6. Verify `i` CSP reload allows remote images in CSP + sanitized HTML.
    let mut session_after_i = HashSet::new();
    session_after_i.insert(1);
    if let Some(m) = doc.messages.get_mut(0) {
        let _ = m.sanitized_html(true);
    }
    let (html_allowed, csp_allowed) = build_reader_html(&doc, &session_after_i, &palette);
    if !csp_allowed {
        return Err("CSP after `i` must allow remote images".to_string());
    }
    bridge.load_html(&html_allowed);
    pump_runloop(Duration::from_millis(250));
    let after_i_info = eval_client_world(
        &bridge.web_view,
        mtm,
        r#"(() => {
          const r0 = document.querySelectorAll('.html')[0].shadowRoot;
          const rem = r0.getElementById('remote_img');
          const csp = document.querySelector('meta[http-equiv="Content-Security-Policy"]')?.content || '';
          return JSON.stringify({
            has_remote_src: rem ? rem.getAttribute('src') : null,
            csp_has_https: csp.includes('https:') && csp.includes('http:')
          });
        })()"#,
    )?;
    let after_i_val: serde_json::Value =
        serde_json::from_str(&after_i_info).map_err(|e| format!("parse after_i: {e}"))?;
    let remote_allowed_after_i = after_i_val["csp_has_https"].as_bool().unwrap_or(false)
        && after_i_val["has_remote_src"].as_str().is_some();
    if !remote_allowed_after_i {
        return Err(format!(
            "`i` reload did not unlock remote image: {after_i_info}"
        ));
    }

    // 7. Verify link policy (safe external via live WKNavigationDelegate + blocked file:/javascript:).
    let _ = eval_client_world(
        &bridge.web_view,
        mtm,
        "document.querySelectorAll('.html')[0].shadowRoot.getElementById('safe_link').click(); 'ok'",
    )?;
    pump_runloop(Duration::from_millis(80));
    let external_link_routed = opened_urls
        .lock()
        .map(|g| g.iter().any(|u| u == "https://example.com/read"))
        .unwrap_or(false);
    if !external_link_routed {
        return Err("WKNavigationDelegate did not route safe https:// link externally".to_string());
    }
    if classify_navigation_url("https://example.com/read", false) != LinkDecision::OpenExternally
        || classify_navigation_url("mailto:a@b.c", false) != LinkDecision::OpenExternally
        || classify_navigation_url("file:///etc/passwd", false) != LinkDecision::BlockAndLog
        || classify_navigation_url("javascript:alert(1)", false) != LinkDecision::BlockAndLog
    {
        return Err("link policy classification failed".to_string());
    }

    // 8. Verify focus handoff + resign_focus() back to window.contentView (overlay focus test).
    let wv_resp: &NSResponder = &bridge.web_view;
    let _ = window.makeFirstResponder(Some(wv_resp));
    if !is_responder_inside_view(&window, &bridge.web_view) {
        return Err("failed to focus WKWebView for resign_focus check".to_string());
    }
    bridge.resign_focus();
    let reclaimed = !is_responder_inside_view(&window, &bridge.web_view)
        && window.firstResponder().is_some_and(|r| {
            ptr::eq(
                Retained::as_ptr(&r).cast::<AnyObject>(),
                Retained::as_ptr(&content_view).cast::<AnyObject>(),
            )
        });
    if !reclaimed {
        return Err("resign_focus() did not restore firstResponder to contentView".to_string());
    }

    // Ensure Drop cleans up message handler + NSEvent monitor cleanly.
    drop(bridge);
    window.close();

    let summary = format!(
        "{{xss_ran:{xss_ran}, shadow_isolated:{shadow_isolated}, shadow_hosts:{shadow_hosts}, \
         csp_default:\"{}\", csp_after_i:\"{}\", cid_img_w:{cid_img_w}, data_img_w:{data_img_w}, \
         attachment_roundtrip:{attachment_roundtrip}, forwarded_keys:{}, \
         remote_allowed_after_i:{remote_allowed_after_i}, focus_reclaimed:{reclaimed}}}",
        build_csp(false),
        build_csp(true),
        forwarded_keys.len(),
    );
    Ok(summary)
}
