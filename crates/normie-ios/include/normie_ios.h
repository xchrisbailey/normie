#ifndef NORMIE_IOS_H
#define NORMIE_IOS_H

#ifdef __cplusplus
extern "C" {
#endif

// Overrides Normie's iOS user-data directory (UTF-8 path, e.g.
// `<AppContainer>/Library/Application Support/normie`). Must be called before
// `normie_ios_create_view` if used.
void normie_ios_set_user_data_dir(const char *path_utf8);

// Creates the root Normie `RuneView *` (`UIView *`, +1 retained) wired to
// `NormieApp` on the UIKit main thread.
void *normie_ios_create_view(void);

#ifdef __cplusplus
}
#endif

#endif
