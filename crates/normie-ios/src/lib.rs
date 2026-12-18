//! iOS entry crate exporting Normie's C FFI view factory for Swift/UIKit hosting.

use normie_app::app::{NormieApp, app_spec};
use normie_app::commands::color_scheme_of;
use normie_app::credentials::RuneCredentialStore;
use normie_core::config::load_settings_or_default;
use normie_core::credentials::CredentialStore;
use normie_core::domain::{Account, AccountKind, AccountStatus};
use normie_core::fake::{FakeSeedOptions, seed_fake_store_if_empty};
use normie_core::paths::{PathError, PathInputs, resolve_db_path, resolve_user_data_dir_for};
use normie_core::safe_storage::accounts_file_path;
use normie_core::store::Store;
use normie_sync::provider::{FakeMailProvider, MailProvider};
use rune::App;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use thiserror::Error;

static INJECTED_USER_DATA_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Errors returned while bootstrapping Normie's iOS runtime.
#[derive(Debug, Error)]
pub enum IosBootstrapError {
    #[error("failed to resolve iOS user-data directory: {0}")]
    Path(#[from] PathError),
    #[error("failed to initialize user-data directory: {0}")]
    Io(#[from] std::io::Error),
    #[error("failed to open or seed SQLite store: {0}")]
    Store(#[from] normie_core::store::StoreError),
}

fn placeholder_init() -> NormieApp {
    unreachable!("App::init supplies runtime state")
}

/// Injects the app-container user-data directory before [`normie_ios_create_view`] runs.
pub fn set_user_data_dir(path: PathBuf) {
    let mut slot = INJECTED_USER_DATA_DIR
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *slot = Some(path);
}

/// Returns the injected iOS user-data directory, or falls back to
/// `<HOME>/Library/Application Support/normie`.
pub fn resolve_ios_user_data_dir() -> Result<PathBuf, PathError> {
    let injected = INJECTED_USER_DATA_DIR
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    if let Some(dir) = injected {
        return Ok(dir);
    }
    let inputs = PathInputs::from_env(true);
    resolve_user_data_dir_for(&inputs, "ios")
}

/// Bootstraps Normie's fake-seeded [`App<NormieApp>`] inside `user_data_dir`.
pub fn bootstrap_app(user_data_dir: &Path) -> Result<App<NormieApp>, IosBootstrapError> {
    std::fs::create_dir_all(user_data_dir)?;
    let inputs = PathInputs {
        normie_user_data: Some(user_data_dir.to_path_buf()),
        use_fake: true,
        ..PathInputs::default()
    };
    let db_path = resolve_db_path(user_data_dir, &inputs);
    let settings_path = user_data_dir.join("settings.json");
    let splits_path = user_data_dir.join("splits.json");
    let snippets_path = user_data_dir.join("snippets.json");
    let keymap_path = user_data_dir.join("keymap.json");
    let user_themes_dir = user_data_dir.join("themes");
    let settings = load_settings_or_default(&settings_path);

    let store = Store::open(&db_path)?;
    seed_fake_store_if_empty(&store, FakeSeedOptions::default())?;

    let providers: Vec<Box<dyn MailProvider>> = vec![Box::new(
        FakeMailProvider::gmail("me@example.com").with_account_id("fake:me@example.com"),
    )];
    let accounts = vec![Account {
        id: "fake:me@example.com".to_string(),
        kind: AccountKind::Fake,
        email: "me@example.com".to_string(),
        status: AccountStatus::Connected,
        identities: Vec::new(),
    }];
    let cred_store: Arc<dyn CredentialStore> = Arc::new(RuneCredentialStore::memory());

    let app = App::new(app_spec(placeholder_init));
    let handle = app.handle();
    handle.set_color_scheme(color_scheme_of(settings.color_mode));
    let initial_families = settings.appearance.font_families();
    let font_handle = handle.clone();
    font_handle.update(move |_state, tx| {
        tx.set_font_families(initial_families.0, initial_families.1);
    });
    let init_handle = handle.clone();
    let accounts_path = accounts_file_path(user_data_dir);

    Ok(app.init(move || {
        let mut normie = NormieApp::with_config(
            store,
            providers,
            settings.appearance,
            settings.color_mode,
            settings.theme,
            Some(settings_path),
            user_themes_dir,
        )
        .expect("failed to load Unified Inbox from SQLite")
        .with_accounts(accounts)
        .with_accounts_path(accounts_path)
        .with_credential_store(cred_store)
        .with_app_handle(init_handle)
        .with_keymap_path(keymap_path.clone())
        .with_splits_path(splits_path)
        .with_snippets_path(snippets_path);
        normie.reload_keymap_from_path(&keymap_path);
        normie
    }))
}

/// Sets Normie's iOS user-data directory from a UTF-8 C string before view creation.
///
/// # Safety
/// `path_utf8` must be null or point to a valid NUL-terminated UTF-8 C string for the
/// duration of this call.
#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn normie_ios_set_user_data_dir(path_utf8: *const std::ffi::c_char) {
    if path_utf8.is_null() {
        return;
    }
    // SAFETY: caller guarantees `path_utf8` is a valid NUL-terminated C string for this call.
    if let Ok(path_str) = unsafe { std::ffi::CStr::from_ptr(path_utf8) }.to_str()
        && !path_str.is_empty()
    {
        set_user_data_dir(PathBuf::from(path_str));
    }
}

/// Creates the root Normie `RuneView *` (`UIView *`, +1 retained) on the UIKit main thread.
#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub extern "C" fn normie_ios_create_view() -> *mut std::ffi::c_void {
    let user_data_dir =
        resolve_ios_user_data_dir().expect("failed to resolve iOS user-data directory");
    let app = bootstrap_app(&user_data_dir).expect("failed to bootstrap Normie iOS app");
    rune::ios::view_app(app)
}
