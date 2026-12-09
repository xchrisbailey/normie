//! Thin entry point for Normie (`v0.2.0`).

use normie_app::app::{NormieApp, app_spec};
use normie_app::smoke;
use normie_core::config::load_settings_or_default;
use normie_core::fake::{FakeSeedOptions, seed_fake_store_if_empty};
use normie_core::paths::{PathInputs, resolve_db_path, resolve_user_data_dir};
use normie_core::store::Store;
use normie_core::watcher::ConfigWatcher;
use normie_sync::provider::{FakeMailProvider, MailProvider};
use rune::App;
use std::process::ExitCode;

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
    if inputs.use_fake {
        if let Err(err) = seed_fake_store_if_empty(&store, FakeSeedOptions::default()) {
            eprintln!("normie: failed to seed fake mailbox: {err}");
            return ExitCode::FAILURE;
        }
        providers.push(Box::new(FakeMailProvider::gmail("me@example.com")));
    }

    let rune_args: Vec<String> = args.into_iter().filter(|a| a != "--fake").collect();
    let app = App::new(app_spec(placeholder_init));
    let handle = app.handle();
    let init_handle = handle.clone();
    let initial_families = settings.appearance.font_families();

    let _watcher = ConfigWatcher::start_default(&user_data_dir, move |events| {
        let batch = events;
        handle.update_if(move |state, tx| state.apply_watch_events(&batch, Some(tx)));
    })
    .ok();

    let init_handle_for_state = init_handle.clone();
    init_handle.update(move |state, tx| {
        state.set_app_handle(init_handle_for_state);
        tx.set_font_families(initial_families.0, initial_families.1);
    });

    app.args(rune_args)
        .init(move || {
            NormieApp::with_config(
                store,
                providers,
                settings.appearance,
                settings.color_mode,
                settings.theme,
                Some(settings_path),
                user_themes_dir,
            )
            .expect("failed to load Unified Inbox from SQLite")
        })
        .run();

    ExitCode::SUCCESS
}
