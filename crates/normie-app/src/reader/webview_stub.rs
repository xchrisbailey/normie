//! Cross-platform stub for `WKWebView` bridge on non-macOS targets.

use crate::app::NormieApp;
use rune::{AppHandle, NativeView};

pub struct WebViewBridge;

impl WebViewBridge {
    pub fn attach(
        _slot: &NativeView,
        _app_handle: Option<AppHandle<NormieApp>>,
    ) -> Result<Self, String> {
        Err("WKWebView is only supported on macOS".to_string())
    }

    pub fn load_html(&self, _html: &str) {}

    pub fn scroll_page(&self, _direction: i32) {}

    pub fn resign_focus(&self) {}

    pub fn set_scrolls_to_top(&self, _active: bool) {}
}

pub fn run_webview_selftest() -> Result<String, String> {
    Err("WKWebView selftest is only supported on macOS".to_string())
}
