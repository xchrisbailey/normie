//! Thin entry point for Normie (`v0.2.0`).

use normie_app::app::{NormieApp, app_spec};
use normie_app::commands::{color_scheme_of, configure_app_menus};
use normie_app::credentials::{RuneCredentialStore, StartupAccounts, load_startup_accounts};
use normie_app::smoke;
use normie_app::updater::{Updater, UpdaterConfig, infer_current_app_bundle};
use normie_core::config::load_settings_or_default;
use normie_core::credentials::CredentialStore;
use normie_core::domain::{Account, AccountKind, AccountStatus};
use normie_core::fake::{FakeSeedOptions, seed_fake_store_if_empty};
use normie_core::keymap::load_keymap_or_default;
use normie_core::paths::{PathInputs, resolve_db_path, resolve_user_data_dir};
use normie_core::store::Store;
use normie_core::watcher::ConfigWatcher;
use normie_sync::provider::{FakeMailProvider, MailProvider};
use rune::App;
use std::process::ExitCode;
use std::sync::Arc;

fn placeholder_init() -> NormieApp {
    unreachable!("App::init supplies runtime state")
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--smoke") {
        if let Err(err) = smoke::run_smoke_suite() {
            eprintln!("[normie-smoke] FAILED: {err}");
            return ExitCode::FAILURE;
        }
        println!("[normie-smoke] ok");
        return ExitCode::SUCCESS;
    }

    let use_fake = args.iter().any(|a| a == "--fake");
    let inputs = PathInputs::from_env(use_fake);
    let user_data_dir = match resolve_user_data_dir(&inputs) {
        Ok(dir) => dir,
        Err(err) => {
            eprintln!("normie: {err}");
            return ExitCode::FAILURE;
        }
    };
    let db_path = resolve_db_path(&user_data_dir, &inputs);
    let settings_path = user_data_dir.join("settings.json");
    let user_themes_dir = user_data_dir.join("themes");
    let settings = load_settings_or_default(&settings_path);
    let keymap_path = user_data_dir.join("keymap.json");
    let keymap = load_keymap_or_default(&keymap_path);
    for problem in &keymap.problems {
        eprintln!("[keymap] {problem}");
    }

    let store = match Store::open(&db_path) {
        Ok(s) => s,
        Err(err) => {
            eprintln!(
                "normie: failed to open SQLite store at {}: {err}",
                db_path.display()
            );
            return ExitCode::FAILURE;
        }
    };
    let mut providers: Vec<Box<dyn MailProvider>> = Vec::new();
    let (startup_accounts, cred_store): (StartupAccounts, Arc<dyn CredentialStore>) =
        if inputs.use_fake {
            if let Err(err) = seed_fake_store_if_empty(&store, FakeSeedOptions::default()) {
                eprintln!("normie: failed to seed fake mailbox: {err}");
                return ExitCode::FAILURE;
            }
            providers.push(Box::new(FakeMailProvider::gmail("me@example.com")));
            let accounts = vec![Account {
                id: "fake:me@example.com".to_string(),
                kind: AccountKind::Fake,
                email: "me@example.com".to_string(),
                status: AccountStatus::Connected,
                identities: Vec::new(),
            }];
            (
                StartupAccounts {
                    accounts,
                    ..StartupAccounts::default()
                },
                Arc::new(RuneCredentialStore::memory()),
            )
        } else {
            let store_backend = RuneCredentialStore::system();
            let loaded = load_startup_accounts(&user_data_dir, &store_backend);
            (loaded, Arc::new(store_backend))
        };

    let rune_args: Vec<String> = args.into_iter().filter(|a| a != "--fake").collect();
    let app = App::new(app_spec(placeholder_init)).args(rune_args);
    let handle = app.handle();
    handle.set_color_scheme(color_scheme_of(settings.color_mode));
    let app = configure_app_menus(app, &keymap.actions);
    let init_handle = handle.clone();
    let font_handle = handle.clone();
    let watch_handle = handle.clone();
    let update_handle = handle.clone();
    let initial_families = settings.appearance.font_families();

    let _watcher = ConfigWatcher::start_default(&user_data_dir, move |events| {
        let batch = events;
        watch_handle.update_if(move |state, tx| state.apply_watch_events(&batch, Some(tx)));
    })
    .ok();

    font_handle.update(move |_state, tx| {
        tx.set_font_families(initial_families.0, initial_families.1);
    });

    let updater_config = UpdaterConfig::from_env();
    let updater = Updater::new(updater_config);
    if !inputs.use_fake && infer_current_app_bundle().is_some() {
        updater.start_background_loop(move |state| {
            update_handle.update(move |app, _tx| {
                app.apply_update_state(state, false);
            });
        });
    }

    app.init(move || {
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
        .with_accounts(startup_accounts.accounts)
        .with_sign_in_errors(startup_accounts.sign_in_errors)
        .with_credential_store(cred_store)
        .with_app_handle(init_handle)
        .with_keymap_path(keymap_path.clone())
        .with_updater(updater);
        normie.reload_keymap_from_path(&keymap_path);
        normie
    })
    .run();

    ExitCode::SUCCESS
}
