//! Thin entry point for Normie (`v0.2.0`).

#[cfg(target_os = "macos")]
mod desktop {
    use normie_app::app::{NormieApp, app_spec};
    use normie_app::commands::{color_scheme_of, configure_app_menus};
    use normie_app::credentials::{RuneCredentialStore, StartupAccounts, load_startup_accounts};
    use normie_app::reader::webview;
    use normie_app::shell::{
        NOTIFICATION_THREAD_KEY_INFO, RuneTraySink, build_tray_icon, build_tray_menu,
    };
    use normie_app::smoke;
    use normie_app::updater::{Updater, UpdaterConfig, infer_current_app_bundle};
    use normie_core::config::load_settings_or_default;
    use normie_core::credentials::CredentialStore;
    use normie_core::domain::{Account, AccountKind, AccountStatus};
    use normie_core::fake::{FakeSeedOptions, seed_fake_store_if_empty};
    use normie_core::keymap::load_keymap_or_default;
    use normie_core::paths::{PathInputs, resolve_db_path, resolve_user_data_dir};
    use normie_core::safe_storage::{AccountRecord, accounts_file_path};
    use normie_core::store::Store;
    use normie_core::watcher::ConfigWatcher;
    use normie_sync::accounts::AccountManager;
    use normie_sync::oauth::GoogleClientConfig;
    use normie_sync::provider::{FakeMailProvider, MailProvider};
    use normie_sync::scheduler::{
        MapSmtpRouter, Scheduler, SchedulerConfig, SchedulerEvent, SchedulerHandle,
    };
    use normie_sync::sync_engine::{SyncEngineConfig, SyncObserver};
    use rune::{App, AppHandle, Tray, TraySpec};
    use std::process::ExitCode;
    use std::sync::Arc;
    use tokio::sync::Notify;

    fn placeholder_init() -> NormieApp {
        unreachable!("App::init supplies runtime state")
    }

    pub fn main() -> ExitCode {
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
        let snippets_path = user_data_dir.join("snippets.json");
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
        let (startup_accounts, cred_store): (StartupAccounts, Arc<dyn CredentialStore>) = if inputs
            .use_fake
        {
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
        let app = App::new(app_spec(placeholder_init))
            .on_rest(normie_app::app::on_rest)
            .args(rune_args);
        let handle = app.handle();
        handle.set_color_scheme(color_scheme_of(settings.color_mode));
        let app = configure_app_menus(app, &keymap.actions);
        let init_handle = handle.clone();
        let font_handle = handle.clone();
        let watch_handle = handle.clone();
        let update_handle = handle.clone();
        let notify_handle = handle.clone();
        let tray_handle = handle.clone();
        let initial_families = settings.appearance.font_families();

        rune_notify::on_click(move |click| {
            let Some(thread_key) = click.get(NOTIFICATION_THREAD_KEY_INFO) else {
                return;
            };
            let key = thread_key.to_string();
            notify_handle.set_dock_icon(true);
            notify_handle.open();
            notify_handle.update(move |app, tx| {
                app.on_notification_clicked(&key, Some(tx));
            });
        });

        let app = app
            .keep_running()
            .on_close(|app, _tx| {
                app.on_window_closed();
            })
            .on_reopen(|app, _has_visible, tx| {
                app.reopen_main_window(Some(tx));
                true
            })
            .on_ready(move |_win| {
                if rune_notify::available() {
                    rune_notify::request_permission(|_| {});
                }
                if let Ok(icon) = build_tray_icon() {
                    let spec = TraySpec::new("dev.normie.app", "Normie", icon)
                        .tooltip("Normie")
                        .menu_on_primary_click(true)
                        .menu(build_tray_menu(0, false));
                    let event_handle = tray_handle.clone();
                    if let Ok(tray) = Tray::new(spec, move |ev| {
                        event_handle.update(move |app, tx| {
                            app.handle_tray_event(ev, Some(tx));
                        });
                    }) {
                        let sink = Arc::new(RuneTraySink::new(Arc::new(tray)));
                        tray_handle.update(move |app, _| {
                            app.set_tray_sink(sink);
                        });
                    }
                }
            });

        let _watcher = ConfigWatcher::start_default(&user_data_dir, move |events| {
            let batch = events;
            watch_handle.update_if(move |state, tx| state.apply_watch_events(&batch, Some(tx)));
        })
        .ok();

        font_handle.update(move |_state, tx| {
            tx.set_font_families(initial_families.0, initial_families.1);
        });

        let is_packaged = !inputs.use_fake && infer_current_app_bundle().is_some();
        let updater_config = UpdaterConfig::from_env();
        let updater = Updater::new(updater_config);
        if is_packaged {
            updater.start_background_loop(move |state| {
                update_handle.update(move |app, _tx| {
                    app.apply_update_state(state, false);
                });
            });
        }

        let account_manager = if !inputs.use_fake {
            AccountManager::new(&user_data_dir, Arc::clone(&cred_store), store.clone()).ok()
        } else {
            None
        };

        let BackgroundSync {
            rt: sync_rt,
            outbox_notifier,
            sched_handle: _sched_handle,
        } = if !inputs.use_fake {
            spawn_background_sync(
                &startup_accounts.records,
                account_manager.as_ref(),
                &store,
                handle.clone(),
            )
        } else {
            BackgroundSync::default()
        };
        let server_searcher = sync_rt
            .as_ref()
            .zip(account_manager.as_ref())
            .map(|(rt, mgr)| {
                let rt_handle = rt.handle().clone();
                let mgr = mgr.clone();
                let app_handle = handle.clone();
                let cb: normie_app::app::ServerSearchCallback =
                    Arc::new(move |query, account_filter, generation| {
                        let mgr = mgr.clone();
                        let app_handle = app_handle.clone();
                        rt_handle.spawn(async move {
                            let result = mgr.search_server(&query, account_filter.as_deref()).await;
                            app_handle.update(move |app, _| {
                                app.finish_server_search(generation, result);
                            });
                        });
                    });
                cb
            });
        let attachment_fetcher = sync_rt
            .as_ref()
            .zip(account_manager.as_ref())
            .map(|(rt, mgr)| {
                let rt_handle = rt.handle().clone();
                let mgr = mgr.clone();
                let cb: normie_app::attachments::RawMessageFetcher =
                    Arc::new(move |account_id, mailbox, uid| {
                        let mgr = mgr.clone();
                        let account_id = account_id.to_string();
                        let mailbox = mailbox.to_string();
                        rt_handle.block_on(async move {
                            mgr.fetch_message_raw(&account_id, &mailbox, uid).await
                        })
                    });
                cb
            });

        let replay_requester = account_manager.as_ref().map(|mgr| {
            let mgr_req = mgr.clone();
            Arc::new(move |account_id: &str| {
                mgr_req.trigger_replay(account_id);
            }) as Arc<dyn Fn(&str) + Send + Sync>
        });
        let drafts_requester = account_manager.as_ref().map(|mgr| {
            let mgr_req = mgr.clone();
            Arc::new(move |account_id: &str| {
                mgr_req.trigger_drafts(account_id);
            }) as Arc<dyn Fn(&str) + Send + Sync>
        });
        let sync_requester = account_manager.as_ref().map(|mgr| {
            let mgr_req = mgr.clone();
            Arc::new(move || mgr_req.trigger_sync_all()) as normie_app::app::SyncRequester
        });

        let startup_records = startup_accounts.records.clone();
        let attachment_staging_dir = user_data_dir.join("composer-attachments");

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
            .with_accounts_path(accounts_file_path(&user_data_dir))
            .with_attachment_staging_dir(attachment_staging_dir)
            .with_account_records(startup_records)
            .with_sign_in_errors(startup_accounts.sign_in_errors)
            .with_credential_store(cred_store)
            .with_app_handle(init_handle)
            .with_keymap_path(keymap_path.clone())
            .with_splits_path(splits_path.clone())
            .with_snippets_path(snippets_path.clone())
            .with_launch_at_login(settings.launch_at_login)
            .with_updater(updater);
            normie.sync_launch_at_login_on_startup(is_packaged);
            if let Some(mgr) = account_manager {
                normie = normie.with_account_manager(mgr);
            }
            if let Some(rt) = sync_rt {
                normie = normie.with_sync_runtime(rt);
            }
            if let Some(cb) = server_searcher {
                normie = normie.with_server_searcher(cb);
            }
            if let Some(fetcher) = attachment_fetcher {
                normie = normie.with_attachment_fetcher(fetcher);
            }
            if let Some(notifier) = outbox_notifier {
                normie = normie.with_outbox_notifier(notifier);
            }
            if let Some(req) = replay_requester {
                normie = normie.with_replay_requester(req);
            }
            if let Some(req) = drafts_requester {
                normie = normie.with_drafts_requester(req);
            }
            if let Some(req) = sync_requester {
                normie = normie.with_sync_requester(req);
            }
            normie.reload_keymap_from_path(&keymap_path);
            normie
        })
        .run();

        ExitCode::SUCCESS
    }

    #[derive(Default)]
    struct BackgroundSync {
        rt: Option<Arc<tokio::runtime::Runtime>>,
        outbox_notifier: Option<Arc<Notify>>,
        sched_handle: Option<SchedulerHandle>,
    }

    fn spawn_background_sync(
        records: &[AccountRecord],
        account_manager: Option<&AccountManager>,
        store: &Store,
        app_handle: AppHandle<NormieApp>,
    ) -> BackgroundSync {
        let rt = match normie_sync::runtime::build_default_sync_runtime() {
            Ok(rt) => Arc::new(rt),
            Err(err) => {
                eprintln!("normie: failed to start sync runtime: {err}");
                return BackgroundSync::default();
            }
        };

        let smtp_router = Arc::new(MapSmtpRouter::new());
        if let Some(mgr) = account_manager {
            mgr.set_smtp_router(Arc::clone(&smtp_router));
            let google_client = GoogleClientConfig::load_default().ok();

            for rec in records {
                let acct = rec.to_account();
                if acct.status != AccountStatus::Connected || acct.kind == AccountKind::Fake {
                    continue;
                }
                let mut eng_cfg =
                    SyncEngineConfig::new(acct.id.clone(), acct.kind, acct.email.clone());
                if !acct.identities.is_empty() {
                    eng_cfg.identities = acct.identities.into_iter().map(|i| i.address).collect();
                }
                let status_handle = app_handle.clone();
                let inbox_handle = app_handle.clone();
                let arrived_handle = app_handle.clone();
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
                    on_arrived_threads: Arc::new(move |keys| {
                        arrived_handle.update(move |app, _| {
                            let _ = app.refresh_inbox();
                            app.on_arrived_threads(&keys);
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

                let _ = rt.block_on(mgr.start_sync_for_record(
                    rec,
                    eng_cfg,
                    observer,
                    google_client.clone(),
                ));
            }
        }

        let _guard = rt.enter();
        let sched_app_handle = app_handle.clone();
        let mut scheduler = Scheduler::new(store.clone(), smtp_router, SchedulerConfig::default())
            .with_event_callback(Arc::new(move |ev| {
                sched_app_handle.update(move |app, _| match ev {
                    SchedulerEvent::SnoozeWoke { .. } => {
                        let _ = app.refresh_inbox();
                        app.pending_status = app.store.pending_status().unwrap_or_default();
                    }
                    SchedulerEvent::ReminderFired {
                        account_id,
                        thread_key,
                    } => {
                        app.on_reminder_fired(&account_id, &thread_key);
                    }
                    SchedulerEvent::OutboxSent { .. }
                    | SchedulerEvent::OutboxRetrying { .. }
                    | SchedulerEvent::OutboxFailed { .. } => {
                        app.refresh_outbox();
                    }
                });
            }));
        if let Some(mgr) = account_manager {
            let mgr_replay = mgr.clone();
            scheduler = scheduler
                .with_replay_callback(Arc::new(move |account_id| {
                    mgr_replay.trigger_replay(account_id);
                }))
                .with_sent_appender(Arc::new(mgr.clone()));
        }
        let scheduler = Arc::new(scheduler);
        let sched_handle = scheduler.spawn();
        let notifier = sched_handle.notifier();

        BackgroundSync {
            rt: Some(rt),
            outbox_notifier: Some(notifier),
            sched_handle: Some(sched_handle),
        }
    }
}

#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    desktop::main()
}

#[cfg(not(target_os = "macos"))]
fn main() -> std::process::ExitCode {
    eprintln!("normie-app desktop binary is only supported on macOS");
    std::process::ExitCode::FAILURE
}
