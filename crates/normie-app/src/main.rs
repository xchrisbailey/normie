//! Thin entry point for Normie (`v0.2.0`).

use normie_app::app::{NormieApp, app_spec};
use normie_app::credentials::{RuneCredentialStore, StartupAccounts, load_startup_accounts};
use normie_app::smoke;
use normie_core::config::load_settings_or_default;
use normie_core::credentials::CredentialStore;
use normie_core::domain::{Account, AccountKind, AccountStatus};
use normie_core::fake::{FakeSeedOptions, seed_fake_store_if_empty};
use normie_core::paths::{PathInputs, resolve_db_path, resolve_user_data_dir};
use normie_core::store::Store;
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
    let settings = load_settings_or_default(&user_data_dir.join("settings.json"));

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

    App::new(app_spec(placeholder_init))
        .args(rune_args)
        .init(move || {
            NormieApp::from_store_with_providers(
                store,
                providers,
                settings.appearance,
                settings.color_mode,
            )
            .expect("failed to load Unified Inbox from SQLite")
            .with_accounts(startup_accounts.accounts)
            .with_sign_in_errors(startup_accounts.sign_in_errors)
            .with_credential_store(cred_store)
        })
        .run();

    ExitCode::SUCCESS
}
