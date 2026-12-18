#ifndef NORMIE_IOS_H
#define NORMIE_IOS_H

#include <stdbool.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

// C-ABI vtable implemented by Swift `ReaderWebViewBridge` for hosting `WKWebView` inside Rune's `NativeView`.
typedef struct NormieIosWebViewOps {
    void *(*attach)(void *container_view, uint64_t ctx_id);
    void (*load_html)(void *bridge, const char *html_utf8);
    void (*scroll_page)(void *bridge, int32_t direction);
    void (*resign_focus)(void *bridge);
    void (*set_scrolls_to_top)(void *bridge, bool active);
    void (*destroy)(void *bridge);
} NormieIosWebViewOps;

// C-ABI vtable implemented by Swift for native iOS attachment preview (`QLPreviewController`)
// and share/export (`UIActivityViewController`).
typedef struct NormieIosAttachmentOps {
    bool (*preview_file)(const char *path_utf8);
    bool (*share_file)(const char *path_utf8);
} NormieIosAttachmentOps;

// Overrides Normie's iOS user-data directory (UTF-8 path, e.g.
// `<AppContainer>/Library/Application Support/normie`). Must be called before
// `normie_ios_create_view` if used.
void normie_ios_set_user_data_dir(const char *path_utf8);

// Enables or disables fake-data mode before `normie_ios_create_view` runs.
void normie_ios_set_use_fake(bool use_fake);

// Creates the root Normie `RuneView *` (`UIView *`, +1 retained) wired to
// `NormieApp` on the UIKit main thread.
void *normie_ios_create_view(void);

// Registers the Swift `WKWebView` bridge implementation before `normie_ios_create_view` runs.
void normie_ios_register_webview_ops(NormieIosWebViewOps ops);

// Registers the Swift attachment preview/share implementation before `normie_ios_create_view` runs.
void normie_ios_register_attachment_ops(NormieIosAttachmentOps ops);

// Returns the static NUL-terminated `USER_BRIDGE_JS` script injected into `WKContentWorld.defaultClientWorld`.
const char *normie_ios_reader_user_bridge_js(void);

// Link navigation decision returned by `normie_ios_classify_url`.
typedef enum NormieIosUrlAction {
    NormieIosUrlActionAllowInitialAboutBlank = 0,
    NormieIosUrlActionOpenExternally = 1,
    NormieIosUrlActionBlockAndLog = 2,
} NormieIosUrlAction;

// Classifies a navigation URL using Normie's link policy.
NormieIosUrlAction normie_ios_classify_url(const char *url_utf8, bool is_initial_about_blank);

// Delivers a `WKScriptMessageHandler` (`normie`) JSON payload back to Rust.
void normie_ios_webview_on_message(uint64_t ctx_id, const char *json_utf8);

// Delivers a validated external link tap (`https:`, `http:`, `mailto:`) back to Rust.
void normie_ios_webview_on_open_url(uint64_t ctx_id, const char *url_utf8);

// Delivers a left-edge swipe back gesture detected over `WKWebView` back to Rust.
void normie_ios_webview_on_edge_back(uint64_t ctx_id);

// Pauses live IMAP IDLE sync when the iOS scene enters the background.
void normie_ios_scene_did_enter_background(void);

// Resumes live IMAP IDLE + CONDSTORE sync when the iOS scene enters the foreground.
void normie_ios_scene_will_enter_foreground(void);

// Reports device network reachability (`true` when offline) to the UI status indicator.
void normie_ios_set_network_offline(bool offline);

// Callback invoked by Rust when the 5-second Undo Send (`Outbox`) background
// grace period starts (`active == true`) or completes/cancels (`active == false`).
typedef void (*normie_ios_background_task_fn)(bool active);

// Registers the Swift `UIApplication.beginBackgroundTask` bridge callback for
// protecting the 5-second Undo Send `Outbox` window across app backgrounding.
void normie_ios_set_outbox_background_task_handler(normie_ios_background_task_fn handler);

// Notifies Rust that the OS `UIBackgroundTask` expiration handler fired so paused
// background `Outbox` delivery can stop cleanly while keeping SQLite `Outbox` queued.
void normie_ios_outbox_background_task_expired(void);

#ifdef DEBUG
// Simulator selftest helpers used by `NormieTests`.
bool normie_ios_selftest_open_first_thread(void);
bool normie_ios_selftest_close_reader(void);
bool normie_ios_selftest_load_images(void);
bool normie_ios_selftest_set_theme(const char *theme_utf8, bool dark);
bool normie_ios_selftest_set_more_sheet(bool open);
#endif

// Callback invoked by Rust on iOS when Gmail OAuth needs ASWebAuthenticationSession.
// `auth_url_utf8` and `callback_scheme_utf8` are NUL-terminated UTF-8 strings valid
// only for the duration of this callback invocation.
typedef void (*normie_ios_oauth_present_fn)(
    const char *auth_url_utf8,
    const char *callback_scheme_utf8
);

// Configures the Google iOS OAuth public client from Info.plist before `normie_ios_create_view` runs.
// Either `client_id_utf8` or `reversed_scheme_utf8` may be NULL if the other is provided.
void normie_ios_set_google_oauth_client(
    const char *client_id_utf8,
    const char *reversed_scheme_utf8
);

// Registers the Swift handler that presents `ASWebAuthenticationSession`.
void normie_ios_register_oauth_handler(normie_ios_oauth_present_fn handler);

// Delivers the ASWebAuthenticationSession callback URL (or error/cancellation message)
// back to Rust. Pass `callback_url_utf8` on success or `error_utf8` on failure/cancellation.
void normie_ios_complete_gmail_oauth(
    const char *callback_url_utf8,
    const char *error_utf8
);

// Installs `UNUserNotificationCenter.delegate` before `application(_:didFinishLaunchingWithOptions:)`
// returns so cold-launch notification taps are buffered until `normie_ios_create_view` installs `on_click`.
void normie_ios_prepare_notifications(void);

// Requests local notification + badge authorization on iOS.
void normie_ios_request_notification_permission(void);

// Returns `true` when fake-data mode was requested.
bool normie_ios_is_fake_mode(void);

// Opaque cancellation token for a single `BGAppRefreshTask` pass.
typedef struct NormieIosBgCancelToken NormieIosBgCancelToken;

// Creates a cancellation token for `normie_ios_bg_refresh_run`.
NormieIosBgCancelToken *normie_ios_bg_refresh_cancel_new(void);

// Signals cancellation from `BGAppRefreshTask.expirationHandler` (thread-safe, idempotent).
void normie_ios_bg_refresh_cancel(const NormieIosBgCancelToken *token);

// Frees a cancellation token created by `normie_ios_bg_refresh_cancel_new`.
void normie_ios_bg_refresh_cancel_free(NormieIosBgCancelToken *token);

// Runs one Inbox-first, header-only, cancellation-aware background refresh pass synchronously
// on the calling worker thread. Returns `true` if completed without expiration/error.
bool normie_ios_bg_refresh_run(const NormieIosBgCancelToken *token);

#ifdef DEBUG
// Simulator selftest helpers for notification tap deep-linking.
bool normie_ios_selftest_tap_notification(const char *thread_key_utf8);
bool normie_ios_selftest_tap_nth_notification(uintptr_t index);
#endif

// Callback invoked by Rust whenever the 64-cap list of future `Snooze` / `Reminder`
// local notifications is reconciled against SQLite.
// `desired_json_utf8` is a NUL-terminated JSON array of scheduled notification objects
// valid only for the duration of this callback invocation.
typedef void (*normie_ios_scheduled_reconcile_fn)(const char *desired_json_utf8);

// Registers the Swift `UNUserNotificationCenter` scheduled-notification reconciliation handler.
void normie_ios_register_scheduled_notification_handler(
    normie_ios_scheduled_reconcile_fn handler
);

#ifdef DEBUG
// Simulator selftest helpers for 64-cap scheduled `Snooze` / `Reminder` reconciliation.
bool normie_ios_selftest_schedule_snoozes(
    uintptr_t count,
    int64_t first_due_ms,
    int64_t step_ms
);
bool normie_ios_selftest_clear_snoozes(void);
#endif

#ifdef __cplusplus
}
#endif

#endif
