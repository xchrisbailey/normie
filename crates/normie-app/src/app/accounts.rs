//! `Account` onboarding, OAuth/IMAP flows, `Identity` management, and sync callbacks.

use super::*;

/// Completion event posted by background OAuth / Account onboarding / removal tasks.
#[derive(Debug, Clone)]
pub enum AccountTaskEvent {
    UpsertFinished {
        result: Result<AccountRecord, String>,
        error_field: Option<String>,
        reauth_account_id: Option<AccountId>,
    },
    RemoveFinished {
        account_id: AccountId,
        result: Result<(), String>,
    },
}

/// Async server-search hook invoked when the user triggers "Search older mail on server".
pub type ServerSearchCallback = Arc<dyn Fn(ServerQuery, Option<AccountId>, u64) + Send + Sync>;

/// Native external OAuth presenter hook (e.g. iOS `ASWebAuthenticationSession`) receiving
/// `(auth_url, callback_scheme)`.
pub type ExternalOAuthStarter = Arc<dyn Fn(&str, &str) -> Result<(), String> + Send + Sync>;

#[derive(Clone)]
pub(super) struct PendingExternalOAuth {
    client: GoogleClientConfig,
    redirect_uri: String,
    pkce_verifier: String,
    state: String,
    reauth_account_id: Option<AccountId>,
}

/// How long the sync badge keeps showing the outcome of "Check for New Mail".
const MAIL_CHECK_RESULT_MS: i64 = 4_000;
/// How long "Check for New Mail" waits on an `Account` that never reports back.
const MAIL_CHECK_GIVE_UP_MS: i64 = 30_000;
/// Coalesced Rune [`WakeKey`] that advances [`MailCheck`] when its deadline passes.
const MAIL_CHECK_WAKE: WakeKey = WakeKey::new(170);

/// Progress of a user-requested "Check for New Mail", shown in the sync badge.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum MailCheck {
    #[default]
    Idle,
    Checking {
        waiting: HashSet<AccountId>,
        arrived: usize,
        failed: bool,
        give_up_at_ms: i64,
    },
    Done {
        outcome: MailCheckOutcome,
        until_ms: i64,
    },
}

/// What a finished "Check for New Mail" found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MailCheckOutcome {
    UpToDate,
    NewMail(usize),
    Failed,
    /// No `Account` has a running sync (none added, or all need sign-in).
    NoAccounts,
}

fn field_of_setup_err(err: &AccountSetupError) -> Option<String> {
    match err {
        AccountSetupError::Field { field, .. } => Some(field.clone()),
        AccountSetupError::Verify(_) | AccountSetupError::Storage(_) => None,
    }
}

impl NormieApp {
    /// Handles a permanent server rejection rollback: refreshes `Unified Inbox` from SQLite and
    /// surfaces a visible error toast.
    pub fn on_change_failed(&mut self, notice: &ChangeRollbackNotice) {
        let _ = self.refresh_inbox();
        self.pending_status = self.store.pending_status().unwrap_or_default();
        let msg = if notice.subject.is_empty() {
            "Couldn't apply a change on the server, so it's back as it was".to_string()
        } else {
            format!(
                "Couldn't change \"{}\" on the server, so it's back as it was",
                notice.subject
            )
        };
        self.push_toast(ToastKind::Error, msg);
    }

    /// Updates network reachability state and bumps `version` to refresh the status indicator.
    pub fn set_network_offline(&mut self, offline: bool) {
        if self.network_offline != offline {
            self.network_offline = offline;
            self.version = self.version.wrapping_add(1);
        }
    }

    /// Updates sync status for `account_id` and bumps `version` to refresh UI badges.
    pub fn set_sync_status(&mut self, account_id: &str, status: AccountSyncStatus) {
        if let AccountSyncStatus::Error(ref msg) = status
            && msg.contains("Sign-in required:")
        {
            if let Some(acct) = self.accounts.iter_mut().find(|a| a.id == account_id) {
                acct.status = AccountStatus::NeedsSignIn;
            }
            self.sign_in_errors
                .insert(account_id.to_string(), msg.clone());
        }
        let finished_idle = matches!(status, AccountSyncStatus::Idle);
        self.note_mail_check_status(account_id, &status, normie_core::current_epoch_ms());
        self.sync_states.insert(account_id.to_string(), status);
        if finished_idle {
            let _ = self.reconcile_scheduled_notifications();
        }
        self.version = self.version.wrapping_add(1);
    }

    /// Runs "Check for New Mail": asks every running `Account` to sync now and shows progress
    /// in the sync badge.
    pub fn check_for_new_mail(&mut self) {
        self.check_for_new_mail_at(normie_core::current_epoch_ms());
    }

    /// Clock-injected variant of [`NormieApp::check_for_new_mail`] for deterministic tests.
    pub fn check_for_new_mail_at(&mut self, now_ms: i64) {
        let waiting: HashSet<AccountId> = self
            .sync_requester
            .as_ref()
            .map(|req| req().into_iter().collect())
            .unwrap_or_default();
        self.mail_check = if waiting.is_empty() {
            MailCheck::Done {
                outcome: MailCheckOutcome::NoAccounts,
                until_ms: now_ms + MAIL_CHECK_RESULT_MS,
            }
        } else {
            MailCheck::Checking {
                waiting,
                arrived: 0,
                failed: false,
                give_up_at_ms: now_ms + MAIL_CHECK_GIVE_UP_MS,
            }
        };
        self.version = self.version.wrapping_add(1);
    }

    /// Counts `Thread`s that arrived while a "Check for New Mail" is in flight.
    pub(super) fn note_mail_check_arrivals(&mut self, count: usize) {
        if let MailCheck::Checking { arrived, .. } = &mut self.mail_check {
            *arrived += count;
        }
    }

    fn note_mail_check_status(
        &mut self,
        account_id: &str,
        status: &AccountSyncStatus,
        now_ms: i64,
    ) {
        let MailCheck::Checking {
            waiting,
            arrived,
            failed,
            ..
        } = &mut self.mail_check
        else {
            return;
        };
        match status {
            AccountSyncStatus::Syncing => return,
            AccountSyncStatus::Idle => {
                waiting.remove(account_id);
            }
            AccountSyncStatus::Error(_) => {
                *failed |= waiting.remove(account_id);
            }
        }
        if waiting.is_empty() {
            let outcome = match (*arrived, *failed) {
                (0, true) => MailCheckOutcome::Failed,
                (0, false) => MailCheckOutcome::UpToDate,
                (n, _) => MailCheckOutcome::NewMail(n),
            };
            self.mail_check = MailCheck::Done {
                outcome,
                until_ms: now_ms + MAIL_CHECK_RESULT_MS,
            };
        }
    }

    /// Advances [`MailCheck`] past its deadline and keeps a wake armed while one is pending.
    pub fn poll_mail_check(&mut self, tx: &mut Tx) -> bool {
        let now_ms = normie_core::current_epoch_ms();
        let changed = self.advance_mail_check_at(now_ms);
        let deadline_ms = match &self.mail_check {
            MailCheck::Idle => return changed,
            MailCheck::Checking { give_up_at_ms, .. } => *give_up_at_ms,
            MailCheck::Done { until_ms, .. } => *until_ms,
        };
        let wait_ms = u64::try_from(deadline_ms - now_ms).unwrap_or(0);
        tx.wake_after_key(MAIL_CHECK_WAKE, Duration::from_millis(wait_ms));
        changed
    }

    /// Clock-injected step of [`NormieApp::poll_mail_check`] for deterministic tests.
    pub fn advance_mail_check_at(&mut self, now_ms: i64) -> bool {
        let next = match &self.mail_check {
            MailCheck::Checking { give_up_at_ms, .. } if now_ms >= *give_up_at_ms => {
                MailCheck::Done {
                    outcome: MailCheckOutcome::Failed,
                    until_ms: now_ms + MAIL_CHECK_RESULT_MS,
                }
            }
            MailCheck::Done { until_ms, .. } if now_ms >= *until_ms => MailCheck::Idle,
            _ => return false,
        };
        self.mail_check = next;
        self.version = self.version.wrapping_add(1);
        true
    }

    /// Returns the aggregate sync status across configured [`Account`]s.
    ///
    /// Priority: `Syncing` if any account is actively syncing, else the first `Error`, else `Idle`.
    pub fn sync_status(&self) -> AccountSyncStatus {
        if self
            .sync_states
            .values()
            .any(|s| matches!(s, AccountSyncStatus::Syncing))
        {
            return AccountSyncStatus::Syncing;
        }
        if let Some(err) = self
            .sync_states
            .values()
            .find(|s| matches!(s, AccountSyncStatus::Error(_)))
        {
            return err.clone();
        }
        AccountSyncStatus::Idle
    }

    /// Iterates over [`Account`]s whose status is [`AccountStatus::NeedsSignIn`].
    pub fn accounts_needing_sign_in(&self) -> impl Iterator<Item = &Account> {
        self.accounts
            .iter()
            .filter(|a| a.status == AccountStatus::NeedsSignIn)
    }

    /// Retries sign-in for `account_id`.
    ///
    /// Fake [`Account`]s re-authenticate immediately (persisting a fake credential if a
    /// [`CredentialStore`] is attached) and transition back to [`AccountStatus::Connected`].
    /// Gmail triggers Google OAuth2 PKCE loopback sign-in; iCloud/IMAP opens the password
    /// re-authentication modal prefilled with the `Account`'s settings.
    pub fn retry_sign_in(&mut self, account_id: &str, tx: Option<&mut Tx>) -> bool {
        let Some(acct) = self.accounts.iter().find(|a| a.id == account_id).cloned() else {
            return false;
        };
        match acct.kind {
            AccountKind::Fake => {
                if let Some(store) = &self.credential_store {
                    let _ = store.write(
                        &account_service_name(&acct.id),
                        &acct.id,
                        br#"{"password":"fake"}"#,
                    );
                }
                if let Some(a) = self.accounts.iter_mut().find(|a| a.id == account_id) {
                    a.status = AccountStatus::Connected;
                }
                self.sign_in_errors.remove(account_id);
                self.version = self.version.wrapping_add(1);
                true
            }
            AccountKind::Gmail => self.start_gmail_oauth(Some(acct.email), Some(acct.id), tx),
            AccountKind::Imap => {
                self.open_reauth_password(account_id);
                true
            }
        }
    }

    pub(super) fn ensure_sync_runtime(&mut self) -> Arc<tokio::runtime::Runtime> {
        if let Some(ref rt) = self.sync_runtime {
            return Arc::clone(rt);
        }
        let rt = Arc::new(
            normie_sync::runtime::build_default_sync_runtime()
                .expect("failed to build Tokio sync runtime"),
        );
        self.sync_runtime = Some(Arc::clone(&rt));
        rt
    }

    /// Builds a [`SyncObserver`] forwarding engine status, inbox refreshes, arrived `Thread`s,
    /// pending counts, and rollback notices onto `handle`.
    pub fn sync_observer_for_app(handle: AppHandle<NormieApp>) -> SyncObserver {
        let status_handle = handle.clone();
        let inbox_handle = handle.clone();
        let arrived_handle = handle.clone();
        let threads_handle = handle.clone();
        let pending_handle = handle.clone();
        let failed_handle = handle;
        SyncObserver {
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
            on_threads_changed: Arc::new(move |keys| {
                threads_handle.update(move |app, _| {
                    app.on_threads_changed(&keys);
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
        }
    }

    /// Returns `true` when Gmail OAuth runs through an external native presenter
    /// (such as iOS `ASWebAuthenticationSession`) instead of a desktop loopback server.
    pub fn uses_external_oauth(&self) -> bool {
        self.external_oauth_starter.is_some() || cfg!(target_os = "ios")
    }

    pub(super) fn google_client_config(&self) -> Result<GoogleClientConfig, String> {
        if let Some(ref cfg) = self.google_client_override {
            return Ok(cfg.clone());
        }
        if let Some(cfg) = self
            .account_manager
            .as_ref()
            .and_then(AccountManager::google_client)
        {
            return Ok(cfg);
        }
        #[cfg(target_os = "ios")]
        {
            Err("Google OAuth client is not configured for this iOS build.".to_string())
        }
        #[cfg(not(target_os = "ios"))]
        {
            GoogleClientConfig::load_default().map_err(|e| e.to_string())
        }
    }

    /// Opens the Add `Account` modal in Settings for `mode`.
    pub fn open_add_account(&mut self, mode: AddAccountMode) {
        self.removing_account_id = None;
        self.add_account.open_new(mode);
        self.version = self.version.wrapping_add(1);
    }

    /// Opens Settings -> `Accounts` and shows the prefilled password re-auth modal for `account_id`.
    pub fn open_reauth_password(&mut self, account_id: &str) {
        self.reader_host.resign_focus();
        self.settings_tab = SettingsTab::Accounts;
        self.settings_open = true;
        self.removing_account_id = None;
        if let Some(rec) = self
            .account_records
            .iter()
            .find(|r| r.id == account_id)
            .cloned()
            .or_else(|| {
                self.account_manager
                    .as_ref()
                    .and_then(|m| m.record(account_id))
            })
        {
            self.add_account.open_reauth(&rec);
        } else if let Some(acct) = self.accounts.iter().find(|a| a.id == account_id).cloned() {
            let rec = AccountRecord {
                id: acct.id,
                kind: acct.kind,
                email: acct.email,
                status: ElectronAccountStatus::NeedsSignIn,
                identities: None,
                settings: None,
            };
            self.add_account.open_reauth(&rec);
        }
        self.version = self.version.wrapping_add(1);
    }

    /// Applies a newly added or re-authenticated [`AccountRecord`] to UI state.
    pub fn apply_account_upsert(&mut self, record: AccountRecord) {
        if let Some(pos) = self.account_records.iter().position(|r| r.id == record.id) {
            self.account_records[pos] = record.clone();
        } else {
            self.account_records.push(record.clone());
        }
        let domain_acct = record.to_account();
        if let Some(pos) = self.accounts.iter().position(|a| a.id == domain_acct.id) {
            self.accounts[pos] = domain_acct;
        } else {
            self.accounts.push(domain_acct);
        }
        self.sign_in_errors.remove(&record.id);
        if matches!(
            self.sync_states.get(&record.id),
            Some(AccountSyncStatus::Error(_))
        ) {
            self.sync_states.remove(&record.id);
        }
        self.add_account.close();
        self.refresh_splits_after_accounts_change();
        let _ = self.refresh_inbox();
        self.version = self.version.wrapping_add(1);
    }

    /// Updates UI state after an `Account` has been removed from storage.
    pub fn apply_account_removal_local(&mut self, account_id: &str) {
        self.accounts.retain(|a| a.id != account_id);
        self.account_records.retain(|r| r.id != account_id);
        self.sign_in_errors.remove(account_id);
        self.sync_states.remove(account_id);
        if self.removing_account_id.as_deref() == Some(account_id) {
            self.removing_account_id = None;
        }
        if self
            .identity_editor
            .as_ref()
            .is_some_and(|ed| ed.account_id == account_id)
        {
            self.identity_editor = None;
        }
        if self.account_filter.as_deref() == Some(account_id) {
            self.account_filter = None;
        }
        if self
            .reader
            .as_ref()
            .is_some_and(|r| r.account_id == account_id)
        {
            self.close_reader(None);
        }
        if self
            .composer
            .as_ref()
            .is_some_and(|c| c.account_id == account_id)
        {
            self.composer = None;
        }
        self.providers
            .retain(|p| p.account_id() != Some(account_id));
        self.prefetcher.invalidate_account(account_id);
        self.undo_stack
            .retain(|entry| entry.prev.account_id != account_id);
        self.refresh_outbox();
        self.drafts = self.store.list_drafts().unwrap_or_default();
        if self.search.open {
            self.run_local_search();
        }
        let _ = self.refresh_inbox();
        self.refresh_splits_after_accounts_change();
        self.version = self.version.wrapping_add(1);
    }

    /// Handles a completed background [`AccountTaskEvent`].
    pub fn on_account_task_event(&mut self, event: AccountTaskEvent) {
        match event {
            AccountTaskEvent::UpsertFinished {
                result,
                error_field,
                reauth_account_id,
            } => {
                self.add_account.busy = false;
                match result {
                    Ok(record) => {
                        self.apply_account_upsert(record);
                    }
                    Err(msg) => {
                        self.add_account.error = Some(msg.clone());
                        self.add_account.error_field = error_field;
                        if let Some(id) = reauth_account_id {
                            self.sign_in_errors.insert(id, msg);
                        }
                        self.version = self.version.wrapping_add(1);
                    }
                }
            }
            AccountTaskEvent::RemoveFinished { account_id, result } => match result {
                Ok(()) => self.apply_account_removal_local(&account_id),
                Err(msg) => {
                    self.sign_in_errors.insert(account_id, msg);
                    self.removing_account_id = None;
                    self.version = self.version.wrapping_add(1);
                }
            },
        }
    }

    /// Drains any pending headless/background `Account` tasks (for deterministic tests).
    pub fn poll_pending_account_tasks(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let events: Vec<AccountTaskEvent> = {
                let mut guard = self
                    .pending_account_events
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.drain(..).collect()
            };
            for ev in events {
                self.on_account_task_event(ev);
            }
            if self
                .in_flight_account_tasks
                .load(std::sync::atomic::Ordering::SeqCst)
                == 0
            {
                let remaining: Vec<AccountTaskEvent> = {
                    let mut guard = self
                        .pending_account_events
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard.drain(..).collect()
                };
                for ev in remaining {
                    self.on_account_task_event(ev);
                }
                break;
            }
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Validates, verifies, and persists the iCloud or IMAP `Account` in `self.add_account`.
    pub fn submit_add_password_account(&mut self) {
        let input = match self.add_account.to_password_input() {
            Ok(i) => i,
            Err(err) => {
                if let AccountSetupError::Field { ref field, .. } = err {
                    self.add_account.error_field = Some(field.clone());
                } else {
                    self.add_account.error_field = None;
                }
                self.add_account.error = Some(err.to_string());
                self.version = self.version.wrapping_add(1);
                return;
            }
        };

        let settings = match validate_password_account(&input) {
            Ok(s) => s,
            Err(err) => {
                if let AccountSetupError::Field { ref field, .. } = err {
                    self.add_account.error_field = Some(field.clone());
                } else {
                    self.add_account.error_field = None;
                }
                self.add_account.error = Some(err.to_string());
                self.version = self.version.wrapping_add(1);
                return;
            }
        };

        let rt = self.ensure_sync_runtime();
        let verifier = Arc::clone(&self.account_verifier);
        let mgr_opt = self.account_manager.clone();
        let cred_store_opt = self.credential_store.clone();
        let store = self.store.clone();
        let reauth_id = self.add_account.reauth_account_id.clone();

        if let Some(handle) = self.app_handle.clone() {
            self.add_account.busy = true;
            self.add_account.error = None;
            self.add_account.error_field = None;
            self.version = self.version.wrapping_add(1);

            let google_client = self.google_client_config().ok();
            rt.spawn(async move {
                let res = if let Some(mgr) = mgr_opt {
                    match mgr.add_or_reauth_password(input, verifier.as_ref()).await {
                        Ok(rec) => {
                            let acct = rec.to_account();
                            let eng_cfg = SyncEngineConfig::new(
                                acct.id.clone(),
                                acct.kind,
                                acct.email.clone(),
                            );
                            let observer = Self::sync_observer_for_app(handle.clone());
                            let _ = mgr
                                .start_sync_for_record(&rec, eng_cfg, observer, google_client)
                                .await;
                            Ok(rec)
                        }
                        Err(err) => Err((err.to_string(), field_of_setup_err(&err))),
                    }
                } else {
                    Self::verify_and_store_without_manager(
                        input,
                        settings,
                        verifier.as_ref(),
                        cred_store_opt.as_deref(),
                        &store,
                    )
                    .await
                };

                let event = match res {
                    Ok(rec) => AccountTaskEvent::UpsertFinished {
                        result: Ok(rec),
                        error_field: None,
                        reauth_account_id: reauth_id,
                    },
                    Err((msg, field)) => AccountTaskEvent::UpsertFinished {
                        result: Err(msg),
                        error_field: field,
                        reauth_account_id: reauth_id,
                    },
                };
                handle.update(move |app, _| {
                    app.on_account_task_event(event);
                });
            });
        } else {
            // Headless / synchronous test path
            let res = rt.block_on(async {
                if let Some(mgr) = mgr_opt {
                    mgr.add_or_reauth_password(input, verifier.as_ref())
                        .await
                        .map_err(|err| (err.to_string(), field_of_setup_err(&err)))
                } else {
                    Self::verify_and_store_without_manager(
                        input,
                        settings,
                        verifier.as_ref(),
                        cred_store_opt.as_deref(),
                        &store,
                    )
                    .await
                }
            });
            match res {
                Ok(rec) => self.apply_account_upsert(rec),
                Err((msg, field)) => {
                    self.add_account.error = Some(msg);
                    self.add_account.error_field = field;
                    self.version = self.version.wrapping_add(1);
                }
            }
        }
    }

    pub(super) async fn verify_and_store_without_manager(
        input: normie_sync::accounts::PasswordAccountInput,
        settings: normie_sync::accounts::PasswordAccountSettings,
        verifier: &dyn AccountVerifier,
        cred_store: Option<&dyn CredentialStore>,
        store: &Store,
    ) -> Result<AccountRecord, (String, Option<String>)> {
        verifier
            .verify_password(&settings, &input.password)
            .await
            .map_err(|e| (e.to_string(), field_of_setup_err(&e)))?;
        let id = account_id_for_password(&settings);
        if let Some(cs) = cred_store {
            let payload = serde_json::to_vec(&AccountSecretPayload::Password {
                password: input.password,
            })
            .map_err(|e| (e.to_string(), None))?;
            cs.write(&account_service_name(&id), &id, &payload)
                .map_err(|e| (e.to_string(), None))?;
        }
        store
            .upsert_account(&id, AccountKind::Imap, &settings.email)
            .map_err(|e| (e.to_string(), None))?;
        let settings_val = serde_json::to_value(&settings).map_err(|e| (e.to_string(), None))?;
        Ok(AccountRecord {
            id,
            kind: AccountKind::Imap,
            email: settings.email,
            status: ElectronAccountStatus::Ok,
            identities: None,
            settings: Some(settings_val),
        })
    }

    fn record_gmail_oauth_error(&mut self, msg: String, reauth_account_id: Option<AccountId>) {
        self.add_account.busy = false;
        self.add_account.error = Some(msg.clone());
        self.add_account.error_field = None;
        if let Some(id) = reauth_account_id {
            self.sign_in_errors.insert(id, msg);
        }
        self.version = self.version.wrapping_add(1);
    }

    #[allow(clippy::too_many_arguments)]
    async fn finish_gmail_code_exchange(
        client: GoogleClientConfig,
        code: String,
        redirect_uri: String,
        pkce_verifier: String,
        mgr_opt: Option<AccountManager>,
        cred_store_opt: Option<Arc<dyn CredentialStore>>,
        store: Store,
        handle_opt: Option<AppHandle<NormieApp>>,
    ) -> Result<AccountRecord, String> {
        let http = reqwest::Client::new();
        let now_ms = normie_core::current_epoch_ms();
        let tokens = exchange_code(&http, &client, &code, &redirect_uri, &pkce_verifier, now_ms)
            .await
            .map_err(|e| e.to_string())?;
        let email = fetch_gmail_address(&http, &client, &tokens.access_token)
            .await
            .map_err(|e| e.to_string())?;

        if let Some(mgr) = mgr_opt {
            let record = mgr
                .upsert_gmail_tokens(&email, tokens)
                .map_err(|e| e.to_string())?;
            if let Some(ref handle) = handle_opt {
                let acct = record.to_account();
                let eng_cfg = SyncEngineConfig::new(acct.id.clone(), acct.kind, acct.email.clone());
                let observer = Self::sync_observer_for_app(handle.clone());
                let _ = mgr
                    .start_sync_for_record(&record, eng_cfg, observer, Some(client))
                    .await;
            }
            Ok(record)
        } else {
            let id = account_id_for_gmail(&email);
            if let Some(cs) = cred_store_opt {
                let payload =
                    serde_json::to_vec(&tokens.to_secret_payload()).map_err(|e| e.to_string())?;
                cs.write(&account_service_name(&id), &id, &payload)
                    .map_err(|e| e.to_string())?;
            }
            store
                .upsert_account(&id, AccountKind::Gmail, &email)
                .map_err(|e| e.to_string())?;
            Ok(AccountRecord {
                id,
                kind: AccountKind::Gmail,
                email,
                status: ElectronAccountStatus::Ok,
                identities: None,
                settings: None,
            })
        }
    }

    fn dispatch_gmail_upsert_event(
        ev: AccountTaskEvent,
        handle_opt: Option<AppHandle<NormieApp>>,
        pending_events: &StdMutex<Vec<AccountTaskEvent>>,
    ) {
        if let Some(handle) = handle_opt {
            handle.update(move |app, _| {
                app.on_account_task_event(ev);
            });
            handle.open();
        } else {
            pending_events
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(ev);
        }
    }

    fn start_external_gmail_oauth(
        &mut self,
        starter: ExternalOAuthStarter,
        client: GoogleClientConfig,
        login_hint: Option<String>,
        reauth_account_id: Option<AccountId>,
    ) -> bool {
        let callback_scheme = match client.ios_callback_scheme() {
            Ok(s) => s,
            Err(err) => {
                self.record_gmail_oauth_error(err.to_string(), reauth_account_id);
                return false;
            }
        };
        let redirect_uri = match client.ios_redirect_uri() {
            Ok(u) => u,
            Err(err) => {
                self.record_gmail_oauth_error(err.to_string(), reauth_account_id);
                return false;
            }
        };
        let pkce = generate_pkce();
        let state = generate_state();
        let auth_url = match build_authorization_url(
            &client,
            &redirect_uri,
            &pkce.challenge,
            &state,
            login_hint.as_deref(),
        ) {
            Ok(u) => u,
            Err(err) => {
                self.record_gmail_oauth_error(err.to_string(), reauth_account_id);
                return false;
            }
        };

        self.pending_external_oauth = Some(PendingExternalOAuth {
            client,
            redirect_uri,
            pkce_verifier: pkce.verifier,
            state,
            reauth_account_id: reauth_account_id.clone(),
        });

        if let Err(err) = starter(&auth_url, &callback_scheme) {
            self.pending_external_oauth = None;
            self.record_gmail_oauth_error(err, reauth_account_id);
            return false;
        }

        self.last_opened_url = Some(auth_url);
        self.add_account.busy = true;
        self.add_account.error = None;
        self.add_account.error_field = None;
        self.version = self.version.wrapping_add(1);
        true
    }

    /// Completes an in-flight external Gmail OAuth flow (such as iOS `ASWebAuthenticationSession`)
    /// with either the redirected callback URL or a cancellation/error message.
    pub fn complete_external_gmail_oauth(&mut self, result: Result<&str, &str>) -> bool {
        let Some(pending) = self.pending_external_oauth.take() else {
            return false;
        };

        let callback_url = match result {
            Ok(url) => url,
            Err(err) => {
                self.record_gmail_oauth_error(err.to_string(), pending.reauth_account_id);
                return false;
            }
        };

        let code = match parse_callback_url(callback_url, &pending.state) {
            Ok(code) => code,
            Err(err) => {
                self.record_gmail_oauth_error(err.to_string(), pending.reauth_account_id);
                return false;
            }
        };

        let rt = self.ensure_sync_runtime();
        let mgr_opt = self.account_manager.clone();
        let cred_store_opt = self.credential_store.clone();
        let store = self.store.clone();
        let handle_opt = self.app_handle.clone();
        let pending_events = Arc::clone(&self.pending_account_events);
        let in_flight = Arc::clone(&self.in_flight_account_tasks);
        in_flight.fetch_add(1, std::sync::atomic::Ordering::SeqCst);

        rt.spawn(async move {
            let res = Self::finish_gmail_code_exchange(
                pending.client,
                code,
                pending.redirect_uri,
                pending.pkce_verifier,
                mgr_opt,
                cred_store_opt,
                store,
                handle_opt.clone(),
            )
            .await;

            let ev = AccountTaskEvent::UpsertFinished {
                result: res,
                error_field: None,
                reauth_account_id: pending.reauth_account_id,
            };
            Self::dispatch_gmail_upsert_event(ev, handle_opt, &pending_events);
            in_flight.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        });

        true
    }

    /// Starts Google OAuth2 PKCE sign-in (new `Account` or re-auth), using the external native
    /// presenter on iOS when installed or desktop loopback otherwise.
    pub fn start_gmail_oauth(
        &mut self,
        login_hint: Option<String>,
        reauth_account_id: Option<AccountId>,
        tx: Option<&mut Tx>,
    ) -> bool {
        let client = match self.google_client_config() {
            Ok(c) => c,
            Err(err) => {
                self.record_gmail_oauth_error(err, reauth_account_id);
                return false;
            }
        };

        if let Some(starter) = self.external_oauth_starter.clone() {
            return self.start_external_gmail_oauth(starter, client, login_hint, reauth_account_id);
        }

        let session = match LoopbackAuthSession::bind() {
            Ok(s) => s,
            Err(err) => {
                self.record_gmail_oauth_error(err.to_string(), reauth_account_id);
                return false;
            }
        };

        let pkce = generate_pkce();
        let state = generate_state();
        let redirect_uri = session.redirect_uri();
        let auth_url = match session.authorization_url(
            &client,
            &pkce.challenge,
            &state,
            login_hint.as_deref(),
        ) {
            Ok(u) => u,
            Err(err) => {
                self.record_gmail_oauth_error(err.to_string(), reauth_account_id);
                return false;
            }
        };

        self.last_opened_url = Some(auth_url.clone());
        if let Some(tx) = tx {
            let _ = tx.open_url(&auth_url);
        } else if self.app_handle.is_some() {
            #[cfg(target_os = "macos")]
            let _ = std::process::Command::new("/usr/bin/open")
                .arg(&auth_url)
                .spawn();
        }

        self.add_account.busy = true;
        self.add_account.error = None;
        self.add_account.error_field = None;
        self.version = self.version.wrapping_add(1);

        let rt = self.ensure_sync_runtime();
        let mgr_opt = self.account_manager.clone();
        let cred_store_opt = self.credential_store.clone();
        let store = self.store.clone();
        let handle_opt = self.app_handle.clone();
        let pending_events = Arc::clone(&self.pending_account_events);
        let in_flight = Arc::clone(&self.in_flight_account_tasks);
        in_flight.fetch_add(1, std::sync::atomic::Ordering::SeqCst);

        rt.spawn(async move {
            let res: Result<AccountRecord, String> = async {
                let code = session
                    .wait_for_code(&state, Duration::from_secs(300))
                    .await
                    .map_err(|e| e.to_string())?;
                Self::finish_gmail_code_exchange(
                    client,
                    code,
                    redirect_uri,
                    pkce.verifier,
                    mgr_opt,
                    cred_store_opt,
                    store,
                    handle_opt.clone(),
                )
                .await
            }
            .await;

            let ev = AccountTaskEvent::UpsertFinished {
                result: res,
                error_field: None,
                reauth_account_id,
            };
            Self::dispatch_gmail_upsert_event(ev, handle_opt, &pending_events);
            in_flight.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        });

        true
    }

    /// Removes `account_id`: stops its sync task, deletes credentials, clears SQLite & `accounts.json`,
    /// and refreshes `Unified Inbox` + `Splits`.
    pub fn remove_account(&mut self, account_id: &str) {
        let id = account_id.to_string();
        if let Some(mgr) = self.account_manager.clone() {
            let rt = self.ensure_sync_runtime();
            if let Some(handle) = self.app_handle.clone() {
                rt.spawn(async move {
                    let res = mgr.remove_account(&id).await.map_err(|e| e.to_string());
                    handle.update(move |app, _| {
                        app.on_account_task_event(AccountTaskEvent::RemoveFinished {
                            account_id: id,
                            result: res,
                        });
                    });
                });
            } else {
                match rt.block_on(mgr.remove_account(&id)) {
                    Ok(()) => self.apply_account_removal_local(&id),
                    Err(err) => {
                        self.sign_in_errors.insert(id, err.to_string());
                        self.removing_account_id = None;
                        self.version = self.version.wrapping_add(1);
                    }
                }
            }
        } else {
            if let Some(ref cs) = self.credential_store {
                let _ = cs.delete(&account_service_name(&id));
            }
            let _ = self.store.remove_account(&id);
            if let Some(ref path) = self.accounts_path
                && let Ok(mut records) = normie_core::safe_storage::read_accounts_file(path)
            {
                records.retain(|r| r.id != id);
                let _ = normie_core::safe_storage::write_accounts_file(path, &records);
            }
            self.apply_account_removal_local(&id);
        }
    }

    /// Opens the `Identities` editor for `account_id` inside Settings -> Accounts.
    pub fn open_identity_editor(&mut self, account_id: &str) {
        if let Some(acct) = self.accounts.iter().find(|a| a.id == account_id) {
            self.identity_editor = Some(IdentityEditorState::for_account(acct));
            self.version = self.version.wrapping_add(1);
        }
    }

    /// Replaces the [`Identity`] list for `account_id` in memory, SQLite, and `accounts.json`.
    pub fn set_account_identities(
        &mut self,
        account_id: &str,
        identities: Vec<Identity>,
    ) -> Result<(), String> {
        let Some(pos) = self.accounts.iter().position(|a| a.id == account_id) else {
            return Err(format!("Account \"{account_id}\" not found."));
        };
        let mut updated = self.accounts[pos].clone();
        updated.identities = identities;

        let mut store_addrs: Vec<String> = updated
            .effective_identities()
            .into_iter()
            .map(|i| i.address)
            .collect();
        if !store_addrs
            .iter()
            .any(|a| a.eq_ignore_ascii_case(&updated.email))
        {
            store_addrs.push(updated.email.clone());
        }
        self.store
            .set_identities(account_id, &store_addrs)
            .map_err(|e| format!("Failed to update SQLite identities: {e}"))?;

        if let Some(ref path) = self.accounts_path {
            save_account_identities(path, &updated)
                .map_err(|e| format!("Failed to save accounts.json: {e}"))?;
        }
        if let Some(rec) = self.account_records.iter_mut().find(|r| r.id == account_id) {
            rec.identities = Some(
                updated
                    .identities
                    .iter()
                    .map(|ident| AccountIdentityRecord {
                        name: ident.name.clone().filter(|n| !n.trim().is_empty()),
                        address: ident.address.clone(),
                    })
                    .collect(),
            );
        }

        self.accounts[pos] = updated;
        self.version = self.version.wrapping_add(1);
        Ok(())
    }

    /// Validates and saves the active [`IdentityEditorState`], closing it on success.
    pub fn save_identity_editor(&mut self) -> Result<(), String> {
        let Some(ed) = self.identity_editor.clone() else {
            return Ok(());
        };
        match ed
            .to_identities()
            .and_then(|idents| self.set_account_identities(&ed.account_id, idents))
        {
            Ok(()) => {
                self.identity_editor = None;
                Ok(())
            }
            Err(err) => {
                if let Some(active) = self.identity_editor.as_mut() {
                    active.error = Some(err.clone());
                }
                Err(err)
            }
        }
    }
}
