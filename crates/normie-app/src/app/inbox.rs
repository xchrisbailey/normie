//! `Unified Inbox` loading, `Split`/`Account` filtering, selection navigation, and the
//! Palette, Search, and Settings modal triggers.

use super::*;
use rune::{Haptic, ImpactStrength, Live, LiveText, ScrollPos, ScrollSource};

/// Vertical overscroll distance (logical pt) required to trigger pull-to-refresh.
pub const PULL_REFRESH_THRESHOLD: f32 = 44.0;
/// Expanded height (logical pt) of the mobile pull-to-refresh indicator tray.
pub const PULL_INDICATOR_HEIGHT: f32 = 40.0;

#[derive(Debug)]
struct PullRefreshInner {
    armed: AtomicBool,
    pending_trigger: AtomicBool,
    checking: AtomicBool,
}

impl Default for PullRefreshInner {
    fn default() -> Self {
        Self {
            armed: AtomicBool::new(true),
            pending_trigger: AtomicBool::new(false),
            checking: AtomicBool::new(false),
        }
    }
}

/// Live UI & trigger state for mobile pull-to-refresh on the active `Thread` list.
#[derive(Clone, Debug)]
pub struct PullRefreshState {
    inner: Arc<PullRefreshInner>,
    pub height: Live<f32>,
    pub opacity: Live<f32>,
    pub rotation: Live<f32>,
    pub label: LiveText,
}

impl Default for PullRefreshState {
    fn default() -> Self {
        Self {
            inner: Arc::new(PullRefreshInner::default()),
            height: Live::new(0.0),
            opacity: Live::new(0.0),
            rotation: Live::new(0.0),
            label: LiveText::new("Pull to sync"),
        }
    }
}

impl PullRefreshState {
    /// Resets transient pull geometry when the inbox scroll list unmounts or rebinds while idle.
    pub fn reset_if_idle(&self) {
        if !self.inner.checking.load(Ordering::Relaxed) {
            self.inner.armed.store(true, Ordering::Relaxed);
            self.height.snap(0.0);
            self.opacity.snap(0.0);
            self.rotation.snap(0.0);
        }
    }

    /// Updates live indicator geometry and arms/fires a foreground sync trigger on direct pull.
    pub fn on_scroll_offset(&self, pos: ScrollPos, app_handle: Option<&AppHandle<NormieApp>>) {
        let checking = self.inner.checking.load(Ordering::Relaxed);
        if checking {
            self.height.snap(PULL_INDICATOR_HEIGHT);
            self.opacity.snap(1.0);
            self.label.set("Syncing…");
            if pos.source != ScrollSource::Direct && pos.offset[1] >= -1.0 {
                self.inner.armed.store(true, Ordering::Relaxed);
            }
            return;
        }
        if pos.source == ScrollSource::Direct {
            if pos.offset[1] < -1.0 {
                let pull = -pos.offset[1];
                let progress = (pull / PULL_REFRESH_THRESHOLD).clamp(0.0, 1.0);
                self.height.snap(pull.min(PULL_INDICATOR_HEIGHT));
                self.opacity.snap(progress);
                self.rotation.snap(progress * std::f32::consts::TAU);
                if pull >= PULL_REFRESH_THRESHOLD {
                    if self.inner.armed.swap(false, Ordering::Relaxed) {
                        self.inner.pending_trigger.store(true, Ordering::Relaxed);
                        if let Some(handle) = app_handle {
                            handle.wake();
                        }
                    }
                    self.label.set("Syncing…");
                } else {
                    self.label.set("Pull to sync");
                }
            } else {
                self.height.snap(0.0);
                self.opacity.snap(0.0);
                self.rotation.snap(0.0);
            }
        } else if pos.offset[1] < -1.0 {
            let pull = -pos.offset[1];
            let progress = (pull / PULL_REFRESH_THRESHOLD).clamp(0.0, 1.0);
            self.height.snap(pull.min(PULL_INDICATOR_HEIGHT));
            self.opacity.snap(progress);
            self.rotation.snap(progress * std::f32::consts::TAU);
        } else {
            self.inner.armed.store(true, Ordering::Relaxed);
            self.height.snap(0.0);
            self.opacity.snap(0.0);
            self.rotation.snap(0.0);
        }
    }
}

impl NormieApp {
    /// Returns whether an explicit pull-to-refresh / mail check is actively syncing.
    pub fn is_pull_refreshing(&self) -> bool {
        matches!(self.mail_check, MailCheck::Checking { .. })
    }

    /// Drains any pending pull-to-refresh trigger and keeps the mobile refresh indicator
    /// synchronized with active pull-to-refresh sync state.
    pub fn poll_pull_refresh(&mut self, tx: &mut Tx) -> bool {
        let triggered = self
            .pull_refresh
            .inner
            .pending_trigger
            .swap(false, Ordering::Relaxed);
        if triggered {
            tx.haptic(Haptic::Impact(ImpactStrength::Light));
            self.check_for_new_mail();
        }
        let is_checking = self.is_pull_refreshing();
        let was_checking = self
            .pull_refresh
            .inner
            .checking
            .swap(is_checking, Ordering::Relaxed);
        if is_checking {
            self.pull_refresh.height.set(PULL_INDICATOR_HEIGHT);
            self.pull_refresh.opacity.set(1.0);
            self.pull_refresh.label.set("Syncing…");
        } else if was_checking {
            self.pull_refresh.height.set(0.0);
            self.pull_refresh.opacity.set(0.0);
            self.pull_refresh.rotation.snap(0.0);
        }
        triggered || was_checking != is_checking
    }

    /// Re-queries `Unified Inbox` rows from SQLite after background sync persists updates.
    pub fn refresh_inbox(&mut self) -> Result<usize, StoreError> {
        let selected_key = self.selected_row().map(|r| r.key.clone());
        self.all_rows = self.store.unified_inbox(INBOX_LIMIT)?;
        self.recompute_visible_rows();
        if let Some(key) = selected_key
            && let Some(idx) = self.rows.iter().position(|r| r.key == key)
        {
            self.selected = idx;
        }
        self.prefetcher
            .prefetch_adjacent(&self.rows, self.selected, PREFETCH_RADIUS);
        if self.reader.as_ref().is_some_and(|open| {
            open.doc
                .as_ref()
                .is_none_or(PreparedThread::has_pending_bodies)
        }) {
            let _ = self.reload_open_reader_from_store();
        }
        let _ = self.reconcile_scheduled_notifications();
        self.version = self.version.wrapping_add(1);
        Ok(self.rows.len())
    }

    pub(super) fn refresh_splits_after_accounts_change(&mut self) {
        if let Some(path) = self.splits_path.clone() {
            self.reload_splits_from_path(&path);
        } else {
            let parsed = parse_splits_value(None, &self.split_accounts());
            self.splits = parsed.splits;
            self.split_entries = parsed.entries;
            self.split_problems = parsed.problems;
            self.recompute_visible_rows();
        }
    }

    /// Opens the Settings panel on `tab`, resigning `WKWebView` focus cleanly when Reader is open.
    pub fn open_settings(&mut self, tab: SettingsTab) {
        self.pull_refresh.reset_if_idle();
        self.row_swipe.reset();
        self.row_swipe.more_menu_key = None;
        self.reader_host.resign_focus();
        self.settings_tab = tab;
        self.settings_open = true;
    }

    /// Closes the Settings panel.
    pub fn close_settings(&mut self) {
        self.add_account.close();
        self.removing_account_id = None;
        self.settings_open = false;
    }

    /// Toggles the Settings panel open/closed.
    pub fn toggle_settings(&mut self) {
        if !self.settings_open {
            self.reader_host.resign_focus();
        }
        self.settings_open = !self.settings_open;
    }

    /// Returns the currently selected [`ThreadRow`], if any.
    pub fn selected_row(&self) -> Option<&ThreadRow> {
        self.rows.get(self.selected)
    }

    /// Looks up a [`ThreadRow`] by `key` across visible `rows`, `all_rows`, and SQLite `Store`.
    pub fn thread_row_by_key(&self, key: &str, parsed: Option<(&str, &str)>) -> Option<ThreadRow> {
        self.rows
            .iter()
            .find(|r| r.key == key)
            .cloned()
            .or_else(|| self.all_rows.iter().find(|r| r.key == key).cloned())
            .or_else(|| {
                let (acct, tkey) = parsed
                    .map(|(a, t)| (a.to_string(), t.to_string()))
                    .or_else(|| parse_thread_key(key))?;
                self.store.thread_row(&acct, &tkey).ok().flatten()
            })
    }

    /// Returns the active Reader's [`ThreadRow`] when open, otherwise `self.selected_row()`.
    pub fn active_thread_row(&self) -> Option<ThreadRow> {
        if let Some(open) = self.reader.as_ref() {
            self.thread_row_by_key(&open.key, Some((&open.account_id, &open.thread_key)))
        } else {
            self.selected_row().cloned()
        }
    }

    /// Moves selection to `index` (clamped to valid bounds), prefetches adjacent `Thread`s, and
    /// opens the newly selected `Thread` when the Reader is active.
    pub fn select_index(&mut self, index: usize, mut tx: Option<&mut Tx>) {
        if self.rows.is_empty() {
            return;
        }
        let next = index.min(self.rows.len() - 1);
        if next != self.selected {
            self.selected = next;
            self.prefetcher
                .prefetch_adjacent(&self.rows, self.selected, PREFETCH_RADIUS);
            if let Some(tx_ref) = tx.as_deref_mut()
                && let Some(row) = self.selected_row()
            {
                tx_ref.scroll_into_view_in(
                    "inbox-scroll",
                    format!("row-{}-{}", row.account_id, row.thread_key),
                );
            }
            if self.reader.is_some() {
                self.open_selected_thread(tx);
            }
        }
    }

    /// Moves selection by `delta` (`+1` for `j`/`Down`, `-1` for `k`/`Up`) and scrolls into view.
    pub fn move_selection(&mut self, delta: isize, tx: Option<&mut Tx>) {
        if self.rows.is_empty() {
            return;
        }
        let max = self.rows.len() - 1;
        let next = (self.selected as isize + delta).clamp(0, max as isize) as usize;
        self.select_index(next, tx);
    }

    /// Selects row `index` and opens its `Thread` in the Reader.
    pub fn open_thread_at(&mut self, index: usize, tx: Option<&mut Tx>) -> bool {
        if index >= self.rows.len() {
            return false;
        }
        self.selected = index;
        self.open_selected_thread(tx)
    }

    /// Opens the currently selected `Thread` in the Reader (instant on 32-`Thread` LRU cache hit).
    pub fn open_selected_thread(&mut self, tx: Option<&mut Tx>) -> bool {
        let Some(row) = self.rows.get(self.selected).cloned() else {
            return false;
        };
        self.open_thread_row(row, tx)
    }

    /// Opens or closes the `Cmd+K` Command Palette overlay, resigning `WKWebView` focus on open.
    pub fn toggle_palette(&mut self, tx: Option<&mut Tx>) {
        self.palette.open = !self.palette.open;
        self.palette.query.clear();
        self.palette.selected = 0;
        if self.palette.open {
            self.drafts = self.store.list_drafts().unwrap_or_default();
            self.reader_host.resign_focus();
            self.label_picker.open = false;
            self.label_picker.query.clear();
            self.label_picker.selected = 0;
            self.key_help_open = false;
            self.search.open = false;
        } else {
            self.restore_reader_focus_if_needed(tx);
        }
        self.resolver.reset();
    }

    /// Opens the fuzzy-searchable `Label` picker modal overlay (`l`) for the active Reader or selected `Thread`.
    pub fn open_label_picker(&mut self, _tx: Option<&mut Tx>) -> bool {
        let Some(row) = self.active_thread_row() else {
            return false;
        };
        let label_set = self.store.labels(&row.account_id).unwrap_or_default();
        self.reader_host.resign_focus();
        self.dismiss_overlays();
        self.label_picker = LabelPickerState {
            open: true,
            thread_key: row.key,
            account_id: row.account_id,
            moves: label_set.moves,
            available: label_set.names,
            applied: row.tags.labels,
            query: TextEdit::new(""),
            selected: 0,
        };
        true
    }

    /// Opens or closes the `?` keyboard shortcut help overlay, resigning `WKWebView` focus on open.
    pub fn toggle_key_help(&mut self, tx: Option<&mut Tx>) {
        let next = !self.key_help_open;
        if next {
            self.reader_host.resign_focus();
            self.dismiss_overlays();
            self.key_help_open = true;
        } else {
            self.key_help_open = false;
            self.resolver.reset();
            self.restore_reader_focus_if_needed(tx);
        }
    }

    /// Resets transient modal overlays, swipe state, and key chord resolver without changing Reader focus.
    pub(super) fn dismiss_overlays(&mut self) {
        self.row_swipe.reset();
        self.row_swipe.more_menu_key = None;
        self.palette.open = false;
        self.palette.query.clear();
        self.palette.selected = 0;
        self.label_picker.open = false;
        self.label_picker.query.clear();
        self.label_picker.selected = 0;
        self.search.reset(false);
        self.key_help_open = false;
        self.when_picker.close();
        self.reader_more_open = false;
        self.resolver.reset();
    }

    /// Dismisses any open modal overlay (`Palette`, `LabelPicker`, `Search`, `KeyHelp`, or `WhenPicker`).
    pub fn close_overlays(&mut self, tx: Option<&mut Tx>) {
        let was_open = self.palette.open
            || self.label_picker.open
            || self.key_help_open
            || self.search.open
            || self.when_picker.open
            || self.reader_more_open
            || self.row_swipe.more_menu_key.is_some();
        self.dismiss_overlays();
        if was_open {
            self.restore_reader_focus_if_needed(tx);
        }
    }

    /// Opens the `/` Search modal overlay, resigning `WKWebView` focus if Reader is active.
    pub fn open_search(&mut self, _tx: Option<&mut Tx>) {
        self.reader_host.resign_focus();
        self.dismiss_overlays();
        self.settings_open = false;
        self.search.reset(true);
        self.version = self.version.wrapping_add(1);
    }

    /// Closes the `/` Search modal overlay and restores Reader `WKWebView` focus if open.
    pub fn close_search(&mut self, tx: Option<&mut Tx>) {
        if !self.search.open {
            return;
        }
        self.search.reset(false);
        self.resolver.reset();
        self.version = self.version.wrapping_add(1);
        self.restore_reader_focus_if_needed(tx);
    }

    /// Runs live local SQLite FTS5 search for the current `search.query`.
    pub fn run_local_search(&mut self) {
        self.search.selected = 0;
        self.search.server = ServerSearchState::Idle;
        self.search.generation = self.search.generation.wrapping_add(1);
        self.search.results = self
            .store
            .search(
                &self.search.query.text,
                self.account_filter.as_deref(),
                SEARCH_LIMIT,
            )
            .unwrap_or_default();
        self.version = self.version.wrapping_add(1);
    }

    /// Triggers on-demand server search for older mail matching `search.query`.
    pub fn trigger_server_search(&mut self, _tx: Option<&mut Tx>) -> bool {
        let Some(sq) = normie_core::search::server_query(&self.search.query.text) else {
            return false;
        };
        if matches!(self.search.server, ServerSearchState::Searching) {
            return false;
        }
        self.search.generation = self.search.generation.wrapping_add(1);
        let generation = self.search.generation;
        if self.network_offline {
            self.finish_server_search(
                generation,
                Err("Offline — showing local results only".to_string()),
            );
            return true;
        }
        self.search.server = ServerSearchState::Searching;
        self.version = self.version.wrapping_add(1);

        if let Some(cb) = self.server_searcher.clone() {
            cb(sq, self.account_filter.clone(), generation);
            return true;
        }

        let mut total_fetched = 0usize;
        let mut first_err: Option<String> = None;
        let default_acct = self.accounts.first().map(|a| a.id.clone());
        let acct_filter = self.account_filter.clone();

        for prov in &mut self.providers {
            let acct_id = prov
                .account_id()
                .map(str::to_string)
                .or_else(|| default_acct.clone());
            let Some(acct_id) = acct_id else {
                continue;
            };
            if acct_filter
                .as_deref()
                .is_some_and(|want| want != acct_id.as_str())
            {
                continue;
            }
            match prov.search_server(&acct_id, &self.store, &sq) {
                Ok(n) => total_fetched += n,
                Err(err) => {
                    if first_err.is_none() {
                        first_err = Some(err.to_string());
                    }
                }
            }
        }

        let result = match first_err {
            Some(err) if total_fetched == 0 => Err(err),
            _ => Ok(total_fetched),
        };
        self.finish_server_search(generation, result);
        true
    }

    /// Completes an async server search and merges newly fetched threads into `search.results`.
    pub fn finish_server_search(&mut self, generation: u64, result: Result<usize, String>) {
        if !self.search.open || self.search.generation != generation {
            return;
        }
        let selected_key = self
            .search
            .results
            .get(self.search.selected)
            .map(|r| r.key.clone());
        self.search.server = match result {
            Ok(fetched) => ServerSearchState::Done { fetched },
            Err(err) => ServerSearchState::Error(err),
        };
        self.search.results = self
            .store
            .search(
                &self.search.query.text,
                self.account_filter.as_deref(),
                SEARCH_LIMIT,
            )
            .unwrap_or_default();
        if let Some(key) = selected_key
            && let Some(pos) = self.search.results.iter().position(|r| r.key == key)
        {
            self.search.selected = pos;
        } else {
            self.search.selected = 0;
        }
        let _ = self.refresh_inbox();
        self.version = self.version.wrapping_add(1);
    }

    /// Opens the currently selected search result `Thread` in the Reader.
    pub fn open_selected_search_result(&mut self, tx: Option<&mut Tx>) -> bool {
        self.open_search_result_at(self.search.selected, tx)
    }

    /// Opens search result at `index` in the Reader, dismissing the Search overlay.
    pub fn open_search_result_at(&mut self, index: usize, tx: Option<&mut Tx>) -> bool {
        let Some(row) = self.search.results.get(index).cloned() else {
            return false;
        };
        self.search.reset(false);
        self.resolver.reset();
        self.open_thread_row(row, tx)
    }

    /// Returns configured [`SplitAccount`] descriptors for rule resolution.
    pub fn split_accounts(&self) -> Vec<SplitAccount> {
        self.accounts.iter().map(SplitAccount::from).collect()
    }

    /// Returns `all_rows` filtered by the currently selected `Account` filter (`None` = all).
    pub fn account_filtered_rows(&self) -> Vec<ThreadRow> {
        filter_rows_by_account(&self.all_rows, self.account_filter.as_deref())
    }

    /// Computes total and unread counts for each `Split` over the active `Account` filter.
    pub fn split_summaries(&self) -> BTreeMap<String, SplitSummary> {
        let filtered = self.account_filtered_rows();
        split_summaries(&self.splits, &filtered, 0)
    }

    /// Computes total and unread counts per `Account` across `all_rows`.
    pub fn account_summaries(&self) -> Vec<AccountSummary> {
        account_summaries(&self.accounts, &self.all_rows)
    }

    /// Returns the currently active [`SplitDef`] (falling back to the first `Split`).
    pub fn active_split(&self) -> &SplitDef {
        self.splits
            .iter()
            .find(|s| s.id == self.active_split_id)
            .unwrap_or(&self.splits[0])
    }

    pub(super) fn recompute_visible_rows(&mut self) {
        if !self.splits.iter().any(|s| s.id == self.active_split_id) {
            self.active_split_id = self
                .splits
                .first()
                .map(|s| s.id.clone())
                .unwrap_or_else(|| "inbox".to_string());
        }
        let split = self.active_split().clone();
        let acct_filter = self.account_filter.as_deref();
        self.rows = self
            .all_rows
            .iter()
            .filter(|r| acct_filter.is_none_or(|id| r.account_id == id) && split.matches(r))
            .cloned()
            .collect();
        if self.rows.is_empty() {
            self.selected = 0;
        } else if self.selected >= self.rows.len() {
            self.selected = self.rows.len() - 1;
        }
        #[cfg(target_os = "macos")]
        self.sync_tray();
        self.sync_badge();
    }

    /// Opens `Split` `id`, resetting selection to the top of the list.
    pub fn open_split(&mut self, id: &str, mut tx: Option<&mut Tx>) -> bool {
        if !self.splits.iter().any(|s| s.id == id) {
            return false;
        }
        let changed = self.active_split_id != id;
        self.pull_refresh.reset_if_idle();
        self.row_swipe.reset();
        self.row_swipe.more_menu_key = None;
        self.close_reader(tx.as_deref_mut());
        self.active_split_id = id.to_string();
        self.split_more_open = false;
        self.selected = 0;
        self.recompute_visible_rows();
        self.prefetcher
            .prefetch_adjacent(&self.rows, self.selected, PREFETCH_RADIUS);
        let _ = self.reconcile_scheduled_notifications();
        self.version = self.version.wrapping_add(1);
        if let Some(tx) = tx {
            if changed {
                tx.haptic(rune::Haptic::Selection);
            }
            tx.scroll_into_view_in("split-room", format!("split-tab-{id}"));
            if let Some(row) = self.selected_row() {
                tx.scroll_into_view_in(
                    "inbox-scroll",
                    format!("row-{}-{}", row.account_id, row.thread_key),
                );
            }
        }
        true
    }

    /// Cycles to the next (`delta > 0`) or previous (`delta < 0`) `Split` tab.
    pub fn step_split(&mut self, delta: isize, tx: Option<&mut Tx>) -> bool {
        if self.splits.is_empty() {
            return false;
        }
        let cur = self
            .splits
            .iter()
            .position(|s| s.id == self.active_split_id)
            .unwrap_or(0) as isize;
        let len = self.splits.len() as isize;
        let next = (cur + delta).rem_euclid(len) as usize;
        let next_id = self.splits[next].id.clone();
        self.open_split(&next_id, tx)
    }

    /// Switches to an adjacent `Split` on horizontal swipe without wrapping past either end.
    pub fn swipe_split(&mut self, delta: isize, tx: Option<&mut Tx>) -> bool {
        if self.splits.is_empty() || delta == 0 {
            return false;
        }
        let cur = self
            .splits
            .iter()
            .position(|s| s.id == self.active_split_id)
            .unwrap_or(0) as isize;
        let next = cur + delta;
        if next < 0 || next >= self.splits.len() as isize {
            return false;
        }
        let next_id = self.splits[next as usize].id.clone();
        self.open_split(&next_id, tx)
    }

    /// Narrows the `Unified Inbox` (and active `Split`) to `account_id`, or `None` for all `Account`s.
    pub fn set_account_filter(
        &mut self,
        account_id: Option<String>,
        mut tx: Option<&mut Tx>,
    ) -> bool {
        if let Some(ref id) = account_id
            && !self.accounts.iter().any(|a| &a.id == id)
        {
            return false;
        }
        self.pull_refresh.reset_if_idle();
        self.row_swipe.reset();
        self.row_swipe.more_menu_key = None;
        self.close_reader(tx.as_deref_mut());
        self.account_filter = account_id;
        self.selected = 0;
        self.recompute_visible_rows();
        self.prefetcher
            .prefetch_adjacent(&self.rows, self.selected, PREFETCH_RADIUS);
        let _ = self.reconcile_scheduled_notifications();
        self.version = self.version.wrapping_add(1);
        if let Some(tx) = tx
            && let Some(row) = self.selected_row()
        {
            tx.scroll_into_view_in(
                "inbox-scroll",
                format!("row-{}-{}", row.account_id, row.thread_key),
            );
        }
        true
    }

    /// Applies `0` (`All Accounts`) or `1..=9` (`Account` index `n - 1`) filter command.
    pub fn filter_account_number(&mut self, n: usize, tx: Option<&mut Tx>) -> bool {
        if n == 0 {
            return self.set_account_filter(None, tx);
        }
        let Some(acct_id) = self.accounts.get(n - 1).map(|a| a.id.clone()) else {
            return false;
        };
        self.set_account_filter(Some(acct_id), tx)
    }

    /// Reloads `splits.json` from `path`, updating `splits`, `split_entries`, and visible rows.
    pub fn reload_splits_from_path(&mut self, path: &Path) {
        let parsed = load_splits_file(path, &self.split_accounts());
        self.splits = parsed.splits;
        self.split_entries = parsed.entries;
        self.split_problems = parsed.problems;
        self.recompute_visible_rows();
        self.version = self.version.wrapping_add(1);
    }

    pub(super) fn apply_and_persist_split_entries(
        &mut self,
        next_entries: Vec<SplitEntry>,
    ) -> Result<(), String> {
        let val = serde_json::to_value(&next_entries).map_err(|e| e.to_string())?;
        let parsed = parse_splits_value(Some(&val), &self.split_accounts());
        if !parsed.problems.is_empty() {
            return Err(parsed.problems.join("; "));
        }
        if let Some(ref path) = self.splits_path {
            save_splits_atomic(path, &parsed.entries).map_err(|e| e.to_string())?;
        }
        self.splits = parsed.splits;
        self.split_entries = parsed.entries;
        self.split_problems.clear();
        self.recompute_visible_rows();
        self.version = self.version.wrapping_add(1);
        Ok(())
    }

    /// Appends a new custom `Split` and persists `splits.json` atomically.
    pub fn create_split(&mut self, entry: SplitEntry) -> Result<(), String> {
        if SplitEntry::is_built_in_id(&entry.id) {
            return Err(format!("\"{}\" is a reserved built-in Split id.", entry.id));
        }
        if self.split_entries.iter().any(|e| e.id == entry.id) {
            return Err(format!("A Split with id \"{}\" already exists.", entry.id));
        }
        let mut next = self.split_entries.clone();
        next.push(entry);
        self.apply_and_persist_split_entries(next)
    }

    /// Updates an existing `Split` entry by `original_id` and persists `splits.json` atomically.
    pub fn update_split(&mut self, original_id: &str, entry: SplitEntry) -> Result<(), String> {
        let Some(pos) = self.split_entries.iter().position(|e| e.id == original_id) else {
            return Err(format!("Split \"{original_id}\" not found."));
        };
        if entry.id != original_id && self.split_entries.iter().any(|e| e.id == entry.id) {
            return Err(format!("A Split with id \"{}\" already exists.", entry.id));
        }
        let was_active = self.active_split_id == original_id;
        let next_id = entry.id.clone();
        let mut next = self.split_entries.clone();
        next[pos] = entry;
        self.apply_and_persist_split_entries(next)?;
        if was_active {
            self.active_split_id = next_id;
            self.recompute_visible_rows();
        }
        Ok(())
    }

    /// Reorders `Split` `id` up (`delta = -1`) or down (`delta = 1`) in `splits.json`.
    /// `Inbox` remains pinned at index `0`.
    pub fn move_split(&mut self, id: &str, delta: isize) -> bool {
        if id == "inbox" || id == "snoozed" || delta == 0 {
            return false;
        }
        let Some(pos) = self.split_entries.iter().position(|e| e.id == id) else {
            return false;
        };
        let min_pos = usize::from(self.split_entries.first().is_some_and(|e| e.id == "inbox"));
        let target = pos as isize + delta;
        if target < min_pos as isize || target >= self.split_entries.len() as isize {
            return false;
        }
        let mut next = self.split_entries.clone();
        next.swap(pos, target as usize);
        self.apply_and_persist_split_entries(next).is_ok()
    }

    /// Toggles `SplitEntry.notify` for `id` and persists `splits.json` atomically.
    pub fn toggle_split_notify(&mut self, id: &str) -> bool {
        let Some(pos) = self.split_entries.iter().position(|e| e.id == id) else {
            return false;
        };
        let mut next = self.split_entries.clone();
        let cur = next[pos].notify.unwrap_or(id == "important");
        let next_notify = !cur;
        next[pos].notify = Some(next_notify);
        if self.split_editor.editing_id.as_deref() == Some(id) {
            self.split_editor.notify = next_notify;
        }
        self.apply_and_persist_split_entries(next).is_ok()
    }

    /// Removes `Split` `id` from `splits.json` (`inbox` and `snoozed` cannot be deleted).
    pub fn delete_split(&mut self, id: &str) -> bool {
        if id == "inbox" || id == "snoozed" {
            return false;
        }
        let Some(pos) = self.split_entries.iter().position(|e| e.id == id) else {
            return false;
        };
        let mut next = self.split_entries.clone();
        next.remove(pos);
        if self.active_split_id == id {
            self.active_split_id = "inbox".to_string();
        }
        self.apply_and_persist_split_entries(next).is_ok()
    }
}
