//! iOS `WKWebView` bridge adapter for Normie's isolated HTML Reader.
//!
//! Uses a registered UIKit/Swift [`IosWebViewOps`] function table (populated by `normie-ios`
//! from `AppDelegate`/`SceneDelegate`) and a safe `u64` context registry so delayed WebKit
//! callbacks after `Drop` are ignored cleanly without dangling pointers.

#![allow(unsafe_code)]

use crate::app::NormieApp;
use crate::reader::{
    LinkDecision, WebKitBridgeMessage, classify_navigation_url, key_event_from_bridge,
};
use rune::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use rune::{AppHandle, Haptic, ImpactStrength, NativeView};
use std::collections::HashMap;
use std::ffi::{CString, c_char, c_void};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

/// C-ABI vtable registered by the Swift `ReaderWebViewBridge` via `normie-ios`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct IosWebViewOps {
    pub attach: unsafe extern "C" fn(container_view: *mut c_void, ctx_id: u64) -> *mut c_void,
    pub load_html: unsafe extern "C" fn(bridge: *mut c_void, html_utf8: *const c_char),
    pub scroll_page: unsafe extern "C" fn(bridge: *mut c_void, direction: i32),
    pub resign_focus: unsafe extern "C" fn(bridge: *mut c_void),
    pub set_scrolls_to_top: unsafe extern "C" fn(bridge: *mut c_void, active: bool),
    pub destroy: unsafe extern "C" fn(bridge: *mut c_void),
}

static REGISTERED_OPS: Mutex<Option<IosWebViewOps>> = Mutex::new(None);
static NEXT_CTX_ID: AtomicU64 = AtomicU64::new(1);

fn ctx_registry() -> &'static Mutex<HashMap<u64, Option<AppHandle<NormieApp>>>> {
    static REGISTRY: OnceLock<Mutex<HashMap<u64, Option<AppHandle<NormieApp>>>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Registers the UIKit/Swift `WKWebView` implementation used by [`WebViewBridge`].
pub fn register_webview_ops(ops: IosWebViewOps) {
    *REGISTERED_OPS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(ops);
}

fn registered_ops() -> Result<IosWebViewOps, String> {
    REGISTERED_OPS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .ok_or_else(|| "iOS WKWebView bridge ops are not registered".to_string())
}

fn lookup_app_handle(ctx_id: u64) -> Option<AppHandle<NormieApp>> {
    ctx_registry()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&ctx_id)
        .and_then(Clone::clone)
}

/// Routes a JSON payload from `WKScriptMessageHandler` (`normie`) onto Rune's UI thread.
pub fn dispatch_bridge_message(ctx_id: u64, json: &str) {
    let Some(handle) = lookup_app_handle(ctx_id) else {
        return;
    };
    let parsed = match serde_json::from_str::<WebKitBridgeMessage>(json) {
        Ok(msg) => msg,
        Err(err) => {
            eprintln!("[normie-reader-ios] ignored malformed bridge message: {err}");
            return;
        }
    };
    match parsed {
        WebKitBridgeMessage::Attachment {
            action,
            message_id,
            index,
        } => {
            handle.update(move |app, tx| {
                app.handle_reader_attachment_with_tx(&action, message_id, index, Some(tx));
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
            if let Some(ev) = key_event_from_bridge(&key, shift_key, meta_key, ctrl_key, alt_key) {
                handle.update(move |app, tx| {
                    let _ = app.handle_key(&ev, Some(tx));
                });
            }
        }
    }
}

/// Routes an external link tap (`https:`, `http:`, `mailto:`) after validating with [`classify_navigation_url`].
pub fn dispatch_open_url(ctx_id: u64, url: &str) {
    let Some(handle) = lookup_app_handle(ctx_id) else {
        return;
    };
    if classify_navigation_url(url, false) != LinkDecision::OpenExternally {
        eprintln!("[normie-reader-ios] blocked unsafe external URL: {url}");
        return;
    }
    let url_owned = url.to_string();
    handle.update(move |app, tx| {
        app.last_opened_url = Some(url_owned.clone());
        if let Err(err) = tx.open_url(&url_owned) {
            eprintln!("[normie-reader-ios] open_url failed for {url_owned}: {err}");
        }
    });
}

/// Routes a left-edge swipe back gesture detected over the `WKWebView` to `NormieApp::close_reader`.
pub fn dispatch_edge_back(ctx_id: u64) {
    let Some(handle) = lookup_app_handle(ctx_id) else {
        return;
    };
    handle.update(move |app, tx| {
        tx.haptic(Haptic::Impact(ImpactStrength::Light));
        app.close_reader(Some(tx));
    });
}

/// Live iOS `WKWebView` hosted inside a Rune `NativeView` (`UIView`) container.
pub struct WebViewBridge {
    ctx_id: u64,
    bridge_ptr: *mut c_void,
    ops: IosWebViewOps,
}

impl WebViewBridge {
    /// Attaches a hardened `WKWebView` inside `slot`'s `UIView` container (`RawWindowHandle::UiKit`).
    pub fn attach(
        slot: &NativeView,
        app_handle: Option<AppHandle<NormieApp>>,
    ) -> Result<Self, String> {
        let handle = slot
            .window_handle()
            .map_err(|e| format!("NativeView window handle unavailable: {e}"))?;
        let RawWindowHandle::UiKit(uikit) = handle.as_raw() else {
            return Err("NativeView is not a UIKit handle".to_string());
        };
        // SAFETY: `uikit.ui_view` comes from a live `NativeView` (`RuneIosNativeViewContainer`) on main thread.
        unsafe { Self::attach_uikit_ptr(uikit.ui_view.as_ptr(), app_handle) }
    }

    /// Attaches using a raw `UIView *` container pointer (used directly in unit tests).
    ///
    /// # Safety
    /// `ui_view_ptr` must be a valid `UIView *` (or test sentinel understood by registered `IosWebViewOps::attach`).
    pub unsafe fn attach_uikit_ptr(
        ui_view_ptr: *mut c_void,
        app_handle: Option<AppHandle<NormieApp>>,
    ) -> Result<Self, String> {
        if ui_view_ptr.is_null() {
            return Err("null UIKit UIView pointer".to_string());
        }
        let ops = registered_ops()?;
        let ctx_id = NEXT_CTX_ID.fetch_add(1, Ordering::Relaxed);
        ctx_registry()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(ctx_id, app_handle);

        // SAFETY: `ui_view_ptr` is non-null and `ops.attach` adheres to `IosWebViewOps` contract.
        let bridge_ptr = unsafe { (ops.attach)(ui_view_ptr, ctx_id) };
        if bridge_ptr.is_null() {
            ctx_registry()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&ctx_id);
            return Err("Swift ReaderWebViewBridge attach returned null".to_string());
        }

        Ok(Self {
            ctx_id,
            bridge_ptr,
            ops,
        })
    }

    /// Loads sanitized HTML into `WKWebView` under `about:blank`.
    pub fn load_html(&self, html: &str) {
        if let Ok(c_html) = CString::new(html) {
            // SAFETY: `bridge_ptr` is live until `Drop`; `c_html` is NUL-terminated UTF-8.
            unsafe { (self.ops.load_html)(self.bridge_ptr, c_html.as_ptr()) };
        }
    }

    /// Scrolls the Reader document by one page (`+1` down, `-1` up).
    pub fn scroll_page(&self, direction: i32) {
        // SAFETY: `bridge_ptr` is live until `Drop`.
        unsafe { (self.ops.scroll_page)(self.bridge_ptr, direction) };
    }

    /// Reclaims focus and restores `RuneIosScrollToTopView` when overlays open or Reader closes.
    pub fn resign_focus(&self) {
        // SAFETY: `bridge_ptr` is live until `Drop`.
        unsafe { (self.ops.resign_focus)(self.bridge_ptr) };
    }

    /// Enables or disables `WKWebView.scrollView.scrollsToTop` while toggling Rune's
    /// `RuneIosScrollToTopView` sentinel inversely so UIKit never sees two active scroll-to-top views.
    pub fn set_scrolls_to_top(&self, active: bool) {
        // SAFETY: `bridge_ptr` is live until `Drop`.
        unsafe { (self.ops.set_scrolls_to_top)(self.bridge_ptr, active) };
    }
}

impl Drop for WebViewBridge {
    fn drop(&mut self) {
        ctx_registry()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.ctx_id);
        // SAFETY: `bridge_ptr` is non-null and owned exclusively by this `WebViewBridge`.
        unsafe {
            (self.ops.set_scrolls_to_top)(self.bridge_ptr, false);
            (self.ops.destroy)(self.bridge_ptr);
        }
    }
}
