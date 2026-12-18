#ifndef NORMIE_IOS_H
#define NORMIE_IOS_H

#include <stdbool.h>

#ifdef __cplusplus
extern "C" {
#endif

// Overrides Normie's iOS user-data directory (UTF-8 path, e.g.
// `<AppContainer>/Library/Application Support/normie`). Must be called before
// `normie_ios_create_view` if used.
void normie_ios_set_user_data_dir(const char *path_utf8);

// Enables or disables fake-data mode before `normie_ios_create_view` runs.
void normie_ios_set_use_fake(bool use_fake);

// Creates the root Normie `RuneView *` (`UIView *`, +1 retained) wired to
// `NormieApp` on the UIKit main thread.
void *normie_ios_create_view(void);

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

#ifdef __cplusplus
}
#endif

#endif
