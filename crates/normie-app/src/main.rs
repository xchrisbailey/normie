//! Thin entry point for Normie (`v0.2.0`).

use normie_app::app::{NormieApp, app_spec};
use normie_app::commands::{color_scheme_of, configure_app_menus};
use normie_app::credentials::{RuneCredentialStore, StartupAccounts, load_startup_accounts};
use normie_app::reader::webview;
use normie_app::smoke;
use normie_app::updater::{Updater, UpdaterConfig, infer_current_app_bundle};
use normie_core::config::load_settings_or_default;
use normie_core::credentials::{CredentialStore, account_service_name};
use normie_core::domain::{Account, AccountKind, AccountStatus};
use normie_core::fake::{FakeSeedOptions, seed_fake_store_if_empty};
use normie_core::keymap::load_keymap_or_default;
use normie_core::paths::{PathInputs, resolve_db_path, resolve_user_data_dir};
use normie_core::safe_storage::{AccountRecord, AccountSecretPayload, parse_account_secret};
use normie_core::store::Store;
use normie_core::watcher::ConfigWatcher;
use normie_sync::imap_provider::{
    ImapAuth, ImapConfig, ImapProvider, ImapSecurity, StaticTokenProvider,
};
use normie_sync::provider::{FakeMailProvider, MailProvider};
use normie_sync::scheduler::{MapSmtpRouter, Scheduler, SchedulerConfig};
use normie_sync::smtp::{MailSendTransport, SmtpAuth, SmtpConfig, SmtpSecurity};
use normie_sync::sync_engine::{SyncEngine, SyncEngineConfig, SyncEngineHandle, SyncObserver};
use rune::{App, AppHandle};
use std::collections::BTreeMap;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;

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

    if args.iter().any(|a| a == "--webview-selftest") {
        match webview::run_webview_selftest() {
            Ok(summary) => {
                println!("[normie-webview-selftest] PASS {summary}");
                return ExitCode::SUCCESS;
            }
            Err(err) => {
                eprintln!("[normie-webview-selftest] FAILED: {err}");
                return ExitCode::FAILURE;
            }
        }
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
    let splits_path = user_data_dir.join("splits.json");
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
            providers.push(Box::new(
                FakeMailProvider::gmail("me@example.com").with_account_id("fake:me@example.com"),
            ));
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

    let BackgroundSync {
        rt: sync_rt,
        outbox_notifier,
        handles,
        engines,
    } = if !inputs.use_fake {
        spawn_background_sync(
            &startup_accounts.records,
            &cred_store,
            &store,
            handle.clone(),
        )
    } else {
        BackgroundSync::default()
    };
    let replay_requester = handles.map(|handles| {
        Arc::new(move |account_id: &str| {
            if let Ok(map) = handles.lock()
                && let Some(h) = map.get(account_id)
            {
                h.trigger_replay();
            }
        }) as Arc<dyn Fn(&str) + Send + Sync>
    });
    let server_searcher = sync_rt.as_ref().and_then(|rt| {
        if engines.is_empty() {
            return None;
        }
        let rt_handle = rt.handle().clone();
        let engines = engines.clone();
        let app_handle = handle.clone();
        let cb: normie_app::app::ServerSearchCallback =
            Arc::new(move |query, account_filter, generation| {
                let engines = engines.clone();
                let app_handle = app_handle.clone();
                rt_handle.spawn(async move {
                    let mut total = 0usize;
                    let mut first_err: Option<String> = None;
                    for engine in &engines {
                        if account_filter
                            .as_deref()
                            .is_some_and(|want| want != engine.account_id())
                        {
                            continue;
                        }
                        match engine.search_server(&query).await {
                            Ok(n) => total += n,
                            Err(err) => {
                                if first_err.is_none() {
                                    first_err = Some(err.to_string());
                                }
                            }
                        }
                    }
                    let result = match first_err {
                        Some(err) if total == 0 => Err(err),
                        _ => Ok(total),
                    };
                    app_handle.update(move |app, _| {
                        app.finish_server_search(generation, result);
                    });
                });
            });
        Some(cb)
    });
    let _sync_rt = sync_rt;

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
        .with_splits_path(splits_path.clone())
        .with_updater(updater);
        if let Some(cb) = server_searcher {
            normie = normie.with_server_searcher(cb);
        }
        if let Some(notifier) = outbox_notifier {
            normie = normie.with_outbox_notifier(notifier);
        }
        if let Some(req) = replay_requester {
            normie = normie.with_replay_requester(req);
        }
        normie.reload_keymap_from_path(&keymap_path);
        normie
    })
    .run();

    ExitCode::SUCCESS
}

fn imap_config_for_record(
    record: &AccountRecord,
    cred_store: &dyn CredentialStore,
) -> Option<ImapConfig> {
    let account = record.to_account();
    if account.status != AccountStatus::Connected || account.kind == AccountKind::Fake {
        return None;
    }
    let cred = cred_store.read(&account_service_name(&record.id)).ok()??;
    let payload = parse_account_secret(cred.secret()).ok()?;

    match (record.kind, payload) {
        (AccountKind::Gmail, AccountSecretPayload::OAuthTokenSet { access_token, .. }) => {
            Some(ImapConfig::gmail(
                record.email.clone(),
                Arc::new(StaticTokenProvider(access_token)),
            ))
        }
        (AccountKind::Imap, AccountSecretPayload::Password { password }) => {
            let settings = record.settings.as_ref()?;
            let imap = settings.get("imap")?;
            let host = imap.get("host")?.as_str()?.to_string();
            let port = imap.get("port")?.as_u64()? as u16;
            let security = match imap.get("security").and_then(|v| v.as_str()) {
                Some("starttls") => ImapSecurity::StartTls,
                Some("none") => ImapSecurity::Plaintext,
                _ => ImapSecurity::Tls,
            };
            let user = settings
                .get("user")
                .and_then(|v| v.as_str())
                .unwrap_or(&record.email)
                .to_string();
            let saves_sent = settings
                .get("savesSent")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            Some(ImapConfig {
                host,
                port,
                security,
                user,
                auth: ImapAuth::Password(password),
                saves_sent,
                tls_config: None,
                idle_timeout: Duration::from_secs(29 * 60),
            })
        }
        _ => None,
    }
}

type SyncHandlesMap = Arc<Mutex<BTreeMap<String, SyncEngineHandle>>>;

fn smtp_config_for_record(
    record: &AccountRecord,
    cred_store: &dyn CredentialStore,
) -> Option<SmtpConfig> {
    let account = record.to_account();
    if account.status != AccountStatus::Connected || account.kind == AccountKind::Fake {
        return None;
    }
    let cred = cred_store.read(&account_service_name(&record.id)).ok()??;
    let payload = parse_account_secret(cred.secret()).ok()?;

    match (record.kind, payload) {
        (AccountKind::Gmail, AccountSecretPayload::OAuthTokenSet { access_token, .. }) => {
            Some(SmtpConfig::gmail(
                record.email.clone(),
                Arc::new(StaticTokenProvider(access_token)),
            ))
        }
        (AccountKind::Imap, AccountSecretPayload::Password { password }) => {
            let settings = record.settings.as_ref()?;
            let smtp = settings.get("smtp")?;
            let host = smtp.get("host")?.as_str()?.to_string();
            let port = smtp.get("port")?.as_u64()? as u16;
            let security = match smtp.get("security").and_then(|v| v.as_str()) {
                Some("starttls") => SmtpSecurity::StartTls,
                Some("none") => SmtpSecurity::Plaintext,
                _ => SmtpSecurity::Tls,
            };
            let user = settings
                .get("user")
                .and_then(|v| v.as_str())
                .unwrap_or(&record.email)
                .to_string();
            Some(SmtpConfig {
                host,
                port,
                security,
                auth: SmtpAuth::Password { user, password },
                tls_config: None,
                timeout: Duration::from_secs(30),
            })
        }
        _ => None,
    }
}

#[derive(Default)]
struct BackgroundSync {
    rt: Option<tokio::runtime::Runtime>,
    outbox_notifier: Option<Arc<Notify>>,
    handles: Option<SyncHandlesMap>,
    engines: Vec<Arc<SyncEngine>>,
}

fn spawn_background_sync(
    records: &[AccountRecord],
    cred_store: &Arc<dyn CredentialStore>,
    store: &Store,
    app_handle: AppHandle<NormieApp>,
) -> BackgroundSync {
    let mut configs = Vec::new();
    let smtp_router = Arc::new(MapSmtpRouter::new());
    for rec in records {
        if let Some(imap_cfg) = imap_config_for_record(rec, cred_store.as_ref()) {
            configs.push((rec.clone(), imap_cfg));
        }
        if let Some(smtp_cfg) = smtp_config_for_record(rec, cred_store.as_ref()) {
            smtp_router.insert(rec.id.clone(), Arc::new(MailSendTransport::new(smtp_cfg)));
        }
    }
    if configs.is_empty() {
        return BackgroundSync::default();
    }

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(2)
        .thread_name("normie-sync")
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("normie: failed to start sync runtime: {err}");
            return BackgroundSync::default();
        }
    };

    let _guard = rt.enter();
    let handles: SyncHandlesMap = Arc::new(Mutex::new(BTreeMap::new()));
    let mut engines = Vec::with_capacity(configs.len());
    for (rec, imap_cfg) in configs {
        let acct = rec.to_account();
        let mut eng_cfg = SyncEngineConfig::new(acct.id.clone(), acct.kind, acct.email.clone());
        if !acct.identities.is_empty() {
            eng_cfg.identities = acct.identities.into_iter().map(|i| i.address).collect();
        }
        let status_handle = app_handle.clone();
        let inbox_handle = app_handle.clone();
        let pending_handle = app_handle.clone();
        let failed_handle = app_handle.clone();
        let observer = SyncObserver {
            on_status: Arc::new(move |account_id, status| {
                let id = account_id.to_string();
                status_handle.update(move |app, _| {
                    app.set_sync_status(&id, status);
                });
            }),
            on_inbox_changed: Arc::new(move |_| {
                inbox_handle.update(|app, _| {
                    let _ = app.refresh_inbox();
                });
            }),
            on_pending_changed: Arc::new(move |pending| {
                pending_handle.update(move |app, _| {
                    app.on_pending_status(pending);
                });
            }),
            on_change_failed: Arc::new(move |notice| {
                failed_handle.update(move |app, _| {
                    app.on_change_failed(&notice);
                });
            }),
        };

        let store_clone = store.clone();
        let engine = Arc::new(SyncEngine::new(
            eng_cfg,
            Box::new(ImapProvider::new(imap_cfg)),
            store_clone,
            observer,
        ));
        let engine_handle = Arc::clone(&engine).spawn_live();
        if let Ok(mut map) = handles.lock() {
            map.insert(acct.id, engine_handle);
        }
        engines.push(engine);
    }

    let outbox_handle = app_handle.clone();
    let scheduler = Arc::new(
        Scheduler::new(store.clone(), smtp_router, SchedulerConfig::default()).with_event_callback(
            Arc::new(move |_ev| {
                outbox_handle.update(|app, _| {
                    app.refresh_outbox();
                });
            }),
        ),
    );
    let sched_handle = scheduler.spawn();
    let notifier = sched_handle.notifier();

    BackgroundSync {
        rt: Some(rt),
        outbox_notifier: Some(notifier),
        handles: Some(handles),
        engines,
    }
}
