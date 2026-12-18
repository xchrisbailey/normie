use normie_app::attachments::IosAttachmentOps;
use normie_app::reader::USER_BRIDGE_JS;
use normie_app::reader::webview_ios::IosWebViewOps;
use normie_ios::{
    NormieIosUrlAction, normie_ios_classify_url, normie_ios_reader_user_bridge_js,
    normie_ios_register_attachment_ops, normie_ios_register_webview_ops,
};
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_void};

#[test]
fn ios_ffi_exposes_user_bridge_js_and_link_classification() {
    // SAFETY: returns static NUL-terminated UTF-8 pointer.
    let js_ptr = normie_ios_reader_user_bridge_js();
    assert!(!js_ptr.is_null());
    let js = unsafe { CStr::from_ptr(js_ptr) }
        .to_str()
        .expect("valid UTF-8 USER_BRIDGE_JS");
    assert_eq!(js, USER_BRIDGE_JS);

    let about = CString::new("about:blank").unwrap();
    let https = CString::new("https://example.com/path").unwrap();
    let mailto = CString::new("mailto:ada@example.com").unwrap();
    let js_url = CString::new("javascript:alert(1)").unwrap();
    let file_url = CString::new("file:///etc/passwd").unwrap();

    assert_eq!(
        unsafe { normie_ios_classify_url(about.as_ptr(), true) },
        NormieIosUrlAction::AllowInitialAboutBlank
    );
    assert_eq!(
        unsafe { normie_ios_classify_url(about.as_ptr(), false) },
        NormieIosUrlAction::BlockAndLog
    );
    assert_eq!(
        unsafe { normie_ios_classify_url(https.as_ptr(), false) },
        NormieIosUrlAction::OpenExternally
    );
    assert_eq!(
        unsafe { normie_ios_classify_url(mailto.as_ptr(), false) },
        NormieIosUrlAction::OpenExternally
    );
    assert_eq!(
        unsafe { normie_ios_classify_url(js_url.as_ptr(), false) },
        NormieIosUrlAction::BlockAndLog
    );
    assert_eq!(
        unsafe { normie_ios_classify_url(file_url.as_ptr(), false) },
        NormieIosUrlAction::BlockAndLog
    );
}

#[test]
fn ios_ffi_registers_webview_and_attachment_ops() {
    unsafe extern "C" fn attach(_container: *mut c_void, _ctx: u64) -> *mut c_void {
        std::ptr::null_mut()
    }
    unsafe extern "C" fn load_html(_bridge: *mut c_void, _html: *const c_char) {}
    unsafe extern "C" fn scroll_page(_bridge: *mut c_void, _dir: i32) {}
    unsafe extern "C" fn resign_focus(_bridge: *mut c_void) {}
    unsafe extern "C" fn set_scrolls_to_top(_bridge: *mut c_void, _active: bool) {}
    unsafe extern "C" fn destroy(_bridge: *mut c_void) {}

    unsafe extern "C" fn preview_file(_path: *const c_char) -> bool {
        true
    }
    unsafe extern "C" fn share_file(_path: *const c_char) -> bool {
        true
    }

    normie_ios_register_webview_ops(IosWebViewOps {
        attach,
        load_html,
        scroll_page,
        resign_focus,
        set_scrolls_to_top,
        destroy,
    });
    normie_ios_register_attachment_ops(IosAttachmentOps {
        preview_file,
        share_file,
    });
}
