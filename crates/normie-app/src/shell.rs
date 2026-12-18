//! macOS desktop shell integration: menu-bar `Tray` persistence, live unread badge,
//! native notifications, and `SMAppService` launch-at-login backends.

use normie_core::domain::{ThreadRow, parse_thread_key};
use normie_core::splits::SplitDef;
use normie_core::store::{ScheduledAlert, ScheduledAlertKind, Store, StoreError};
#[cfg(target_os = "macos")]
use rune::login_item::{self, LoginItemError, LoginItemStatus};
#[cfg(target_os = "macos")]
use rune::{Tray, TrayError, TrayIcon, TrayItem};
use std::collections::{HashMap, HashSet};
#[cfg(target_os = "macos")]
use std::sync::Arc;
use std::sync::Mutex;
#[cfg(target_os = "macos")]
use std::sync::atomic::{AtomicUsize, Ordering};

/// Quiet window in milliseconds before another notification is emitted for the same `Thread`.
pub const NOTIFY_QUIET_MS: i64 = 5 * 60_000;
/// `userInfo` key carrying the `Thread` key on native macOS notifications.
pub const NOTIFICATION_THREAD_KEY_INFO: &str = "threadKey";

/// Bundled `1x` (16×16) macOS menu-bar template icon.
#[cfg(target_os = "macos")]
pub const TRAY_TEMPLATE_1X_PNG: &[u8] = include_bytes!("../../../assets/trayTemplate.png");
/// Bundled `2x` (32×32) macOS menu-bar template icon.
#[cfg(target_os = "macos")]
pub const TRAY_TEMPLATE_2X_PNG: &[u8] = include_bytes!("../../../assets/trayTemplate@2x.png");

/// Builds Normie's multi-resolution macOS template [`TrayIcon`].
#[cfg(target_os = "macos")]
pub fn build_tray_icon() -> Result<TrayIcon, TrayError> {
    let icon_1x = TrayIcon::from_png(TRAY_TEMPLATE_1X_PNG)?;
    let icon_2x = TrayIcon::from_png(TRAY_TEMPLATE_2X_PNG)?;
    Ok(icon_1x
        .with_representation(icon_2x)
        .point_size(16.0, 16.0)
        .template(true))
}

/// Counts unread, non-snoozed `Thread`s across the `Unified Inbox`.
pub fn unread_badge_count(rows: &[ThreadRow]) -> usize {
    rows.iter()
        .filter(|r| r.tags.snoozed_until.is_none() && r.unread)
        .count()
}

/// Counts unread, non-snoozed `Thread`s across the `Unified Inbox`.
#[cfg(target_os = "macos")]
pub fn tray_unread_count(rows: &[ThreadRow]) -> usize {
    unread_badge_count(rows)
}

/// Formats the live menu-bar title beside the tray icon (`""` when `unread == 0`).
#[cfg(target_os = "macos")]
pub fn format_tray_title(unread: usize) -> String {
    if unread == 0 {
        String::new()
    } else {
        unread.to_string()
    }
}

/// Builds Normie's menu-bar context menu items (`Show Normie`, unread summary,
/// `Check for Updates` / `Restart to Update`, `Quit Normie`).
#[cfg(target_os = "macos")]
pub fn build_tray_menu(unread: usize, update_ready: bool) -> Vec<TrayItem> {
    let unread_label = if unread == 1 {
        "1 unread Thread".to_string()
    } else {
        format!("{unread} unread Threads")
    };
    let update_item = if update_ready {
        TrayItem::action("tray.update.install", "Restart to Update")
    } else {
        TrayItem::action("tray.update.check", "Check for Updates")
    };
    let mut quit_item = TrayItem::action("tray.quit", "Quit Normie");
    if let Ok(shortcut) = "mod+q".parse() {
        quit_item = quit_item.key_equivalent(shortcut);
    }

    vec![
        TrayItem::action("tray.show", "Show Normie"),
        TrayItem::action("tray.unread", unread_label).enabled(false),
        TrayItem::Separator,
        update_item,
        TrayItem::Separator,
        quit_item,
    ]
}

/// Abstract menu-bar tray sink so `NormieApp` badge and menu updates are testable headlessly.
#[cfg(target_os = "macos")]
pub trait TraySink: Send + Sync {
    fn set_title(&self, title: &str);
    fn set_menu(&self, items: Vec<TrayItem>);
}

/// Live [`rune::Tray`] implementation of [`TraySink`].
#[cfg(target_os = "macos")]
pub struct RuneTraySink {
    tray: Arc<Tray>,
}

#[cfg(target_os = "macos")]
impl RuneTraySink {
    pub fn new(tray: Arc<Tray>) -> Self {
        Self { tray }
    }

    pub fn tray(&self) -> &Arc<Tray> {
        &self.tray
    }
}

#[cfg(target_os = "macos")]
impl TraySink for RuneTraySink {
    fn set_title(&self, title: &str) {
        self.tray.set_title(title);
    }

    fn set_menu(&self, items: Vec<TrayItem>) {
        self.tray.set_menu(items);
    }
}

/// In-memory [`TraySink`] recording title and menu snapshots for unit and smoke tests.
#[cfg(target_os = "macos")]
#[derive(Default)]
pub struct RecordingTraySink {
    titles: Mutex<Vec<String>>,
    menus: Mutex<Vec<Vec<TrayItem>>>,
}

#[cfg(target_os = "macos")]
impl RecordingTraySink {
    pub fn latest_title(&self) -> String {
        self.titles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .last()
            .cloned()
            .unwrap_or_default()
    }

    pub fn titles(&self) -> Vec<String> {
        self.titles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub fn latest_menu(&self) -> Vec<TrayItem> {
        self.menus
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .last()
            .cloned()
            .unwrap_or_default()
    }
}

#[cfg(target_os = "macos")]
impl TraySink for RecordingTraySink {
    fn set_title(&self, title: &str) {
        if let Ok(mut guard) = self.titles.lock() {
            guard.push(title.to_string());
        }
    }

    fn set_menu(&self, items: Vec<TrayItem>) {
        if let Ok(mut guard) = self.menus.lock() {
            guard.push(items);
        }
    }
}

/// Payload passed to [`NotificationSink`] when a new `Thread` arrives in a notifying `Split`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationPayload {
    pub id: String,
    pub thread_key: String,
    pub title: String,
    pub body: String,
}

/// Builds a [`NotificationPayload`] from a [`ThreadRow`], matching Electron's title/body rules.
pub fn build_notification_payload(row: &ThreadRow) -> NotificationPayload {
    let title = if row.from.trim().is_empty() {
        "New mail".to_string()
    } else {
        row.from.chars().take(120).collect()
    };
    let body = if row.subject.trim().is_empty() {
        "(no subject)".to_string()
    } else {
        row.subject.chars().take(240).collect()
    };
    NotificationPayload {
        id: row.key.clone(),
        thread_key: row.key.clone(),
        title,
        body,
    }
}

/// Abstract native notification delivery sink so arrival filtering and click routing are testable.
pub trait NotificationSink: Send + Sync {
    fn post(&self, payload: &NotificationPayload) -> bool;
}

/// Live `rune-notify` (`UNUserNotificationCenter`) implementation of [`NotificationSink`].
#[derive(Debug, Default, Clone, Copy)]
pub struct RuneNotificationSink;

impl NotificationSink for RuneNotificationSink {
    fn post(&self, payload: &NotificationPayload) -> bool {
        if !rune_notify::available() {
            return false;
        }
        let note = rune_notify::Notification::new(&payload.id, &payload.title)
            .body(&payload.body)
            .info(NOTIFICATION_THREAD_KEY_INFO, &payload.thread_key);
        rune_notify::post(&note)
    }
}

/// In-memory [`NotificationSink`] capturing posted notifications for tests.
#[derive(Default)]
pub struct RecordingNotificationSink {
    posted: Mutex<Vec<NotificationPayload>>,
}

impl RecordingNotificationSink {
    pub fn posted(&self) -> Vec<NotificationPayload> {
        self.posted
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl NotificationSink for RecordingNotificationSink {
    fn post(&self, payload: &NotificationPayload) -> bool {
        if let Ok(mut guard) = self.posted.lock() {
            guard.push(payload.clone());
        }
        true
    }
}

/// Evaluates newly arrived `Thread` keys (`"account_id:thread_key"`) against notifying `Splits`
/// and posts immediate local notifications while suppressing duplicates within [`NOTIFY_QUIET_MS`].
pub fn notify_arrived_threads(
    store: &Store,
    splits: &[SplitDef],
    all_rows: Option<&[ThreadRow]>,
    arrived_keys: &[String],
    recent_notifications: &mut HashMap<String, i64>,
    now_ms: i64,
    sink: &dyn NotificationSink,
) -> usize {
    let mut seen = HashSet::new();
    let mut emitted = 0usize;
    for key in arrived_keys {
        if !seen.insert(key.as_str()) {
            continue;
        }
        if let Some(&last_ms) = recent_notifications.get(key)
            && now_ms.saturating_sub(last_ms) < NOTIFY_QUIET_MS
        {
            continue;
        }
        let row = all_rows
            .and_then(|rows| rows.iter().find(|r| r.key == *key).cloned())
            .or_else(|| {
                parse_thread_key(key)
                    .and_then(|(acct, tkey)| store.thread_row(&acct, &tkey).ok().flatten())
            });
        let Some(row) = row else {
            continue;
        };
        if !splits.iter().any(|s| s.notify && s.matches(&row)) {
            continue;
        }
        let payload = build_notification_payload(&row);
        if sink.post(&payload) {
            recent_notifications.insert(key.clone(), now_ms);
            emitted += 1;
        }
    }
    emitted
}

/// Abstract app-icon badge sink (`UNUserNotificationCenter.setBadgeCount` on iOS).
pub trait BadgeSink: Send + Sync {
    fn set_badge(&self, count: u32) -> bool;
}

/// Live `rune-notify` badge implementation of [`BadgeSink`].
#[derive(Debug, Default, Clone, Copy)]
pub struct RuneBadgeSink;

impl BadgeSink for RuneBadgeSink {
    fn set_badge(&self, count: u32) -> bool {
        #[cfg(target_os = "ios")]
        {
            if !rune_notify::available() {
                return false;
            }
            rune_notify::set_badge(count)
        }
        #[cfg(not(target_os = "ios"))]
        {
            let _ = count;
            false
        }
    }
}

/// In-memory [`BadgeSink`] capturing badge updates for unit and integration tests.
#[derive(Default)]
pub struct RecordingBadgeSink {
    counts: Mutex<Vec<u32>>,
}

impl RecordingBadgeSink {
    pub fn counts(&self) -> Vec<u32> {
        self.counts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub fn latest(&self) -> Option<u32> {
        self.counts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .last()
            .copied()
    }
}

impl BadgeSink for RecordingBadgeSink {
    fn set_badge(&self, count: u32) -> bool {
        if let Ok(mut guard) = self.counts.lock() {
            guard.push(count);
        }
        true
    }
}

/// Maximum number of pending scheduled local notifications kept in iOS `UNUserNotificationCenter`.
pub const MAX_IOS_SCHEDULED_NOTIFICATIONS: usize = 64;
/// Identifier prefix for scheduled `Snooze` local notifications.
pub const SCHEDULED_SNOOZE_ID_PREFIX: &str = "snooze:";
/// Identifier prefix for scheduled `Reminder` local notifications.
pub const SCHEDULED_REMINDER_ID_PREFIX: &str = "reminder:";

/// Kind of scheduled future notification derived from SQLite `snoozes` / `reminders`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScheduledNotificationKind {
    Snooze,
    Reminder,
}

/// Platform-neutral scheduled notification specification for a future `Snooze` or `Reminder`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledNotification {
    pub id: String,
    pub kind: ScheduledNotificationKind,
    pub due_at_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_key: Option<String>,
    pub title: String,
    pub body: String,
}

/// Diff/replace operations required to reconcile pending OS notifications with the top-64 plan.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ScheduledNotificationDiff {
    pub remove_ids: Vec<String>,
    pub upsert: Vec<ScheduledNotification>,
}

/// Returns `true` if `id` belongs to Normie's managed `Snooze` / `Reminder` scheduled namespace.
pub fn is_managed_scheduled_notification_id(id: &str) -> bool {
    id.starts_with(SCHEDULED_SNOOZE_ID_PREFIX) || id.starts_with(SCHEDULED_REMINDER_ID_PREFIX)
}

fn truncate_chars(text: &str, max: usize) -> String {
    text.trim().chars().take(max).collect()
}

/// Converts active future [`ScheduledAlert`]s into the sorted, 64-capped [`ScheduledNotification`] list.
pub fn build_desired_scheduled_notifications(
    alerts: &[ScheduledAlert],
) -> Vec<ScheduledNotification> {
    let mut sorted: Vec<&ScheduledAlert> = alerts.iter().collect();
    sorted.sort_by(|a, b| {
        a.due_at_ms
            .cmp(&b.due_at_ms)
            .then_with(|| a.target_id.cmp(&b.target_id))
    });

    let mut out = Vec::with_capacity(sorted.len().min(MAX_IOS_SCHEDULED_NOTIFICATIONS));
    let mut seen_ids = HashSet::new();
    for alert in sorted {
        let (kind, prefix, fallback_title) = match alert.kind {
            ScheduledAlertKind::Snooze => (
                ScheduledNotificationKind::Snooze,
                SCHEDULED_SNOOZE_ID_PREFIX,
                "Snoozed Thread",
            ),
            ScheduledAlertKind::Reminder => (
                ScheduledNotificationKind::Reminder,
                SCHEDULED_REMINDER_ID_PREFIX,
                "Reminder",
            ),
        };
        let id = format!("{prefix}{}", alert.target_id);
        if !seen_ids.insert(id.clone()) {
            continue;
        }
        let participant = truncate_chars(&alert.participant, 100);
        let title = if participant.is_empty() {
            fallback_title.to_string()
        } else {
            let label = match kind {
                ScheduledNotificationKind::Snooze => "Snooze",
                ScheduledNotificationKind::Reminder => "Reminder",
            };
            truncate_chars(&format!("{label} · {participant}"), 120)
        };
        let subject = truncate_chars(&alert.subject, 240);
        let body = if subject.is_empty() {
            match kind {
                ScheduledNotificationKind::Snooze => "(no subject)".to_string(),
                ScheduledNotificationKind::Reminder => "Follow up".to_string(),
            }
        } else {
            subject
        };
        out.push(ScheduledNotification {
            id,
            kind,
            due_at_ms: alert.due_at_ms,
            thread_key: alert.thread_key.clone(),
            title,
            body,
        });
        if out.len() >= MAX_IOS_SCHEDULED_NOTIFICATIONS {
            break;
        }
    }
    out
}

/// Computes which managed pending notifications to remove and which to add/replace.
pub fn compute_scheduled_notification_diff(
    pending: &[ScheduledNotification],
    desired: &[ScheduledNotification],
) -> ScheduledNotificationDiff {
    let desired_capped = &desired[..desired.len().min(MAX_IOS_SCHEDULED_NOTIFICATIONS)];
    let mut existing_by_id: HashMap<&str, &ScheduledNotification> = HashMap::new();
    let mut desired_ids: HashSet<&str> = HashSet::with_capacity(desired_capped.len());
    for item in desired_capped {
        desired_ids.insert(item.id.as_str());
    }

    let mut remove_ids = Vec::new();
    for item in pending {
        if !is_managed_scheduled_notification_id(&item.id) {
            continue;
        }
        if !desired_ids.contains(item.id.as_str()) {
            remove_ids.push(item.id.clone());
        } else {
            existing_by_id.insert(item.id.as_str(), item);
        }
    }

    let mut upsert = Vec::new();
    for item in desired_capped {
        let changed = match existing_by_id.get(item.id.as_str()) {
            None => true,
            Some(prev) => {
                prev.due_at_ms != item.due_at_ms
                    || prev.thread_key != item.thread_key
                    || prev.title != item.title
                    || prev.body != item.body
            }
        };
        if changed {
            upsert.push(item.clone());
        }
    }

    ScheduledNotificationDiff { remove_ids, upsert }
}

/// Abstract sink reconciling future `Snooze` and `Reminder` local notifications with the OS.
pub trait ScheduledNotificationSink: Send + Sync {
    fn reconcile(&self, desired: &[ScheduledNotification]);
}

/// No-op [`ScheduledNotificationSink`] for platforms where the continuous in-process
/// `Scheduler` fires `Snooze` and `Reminder` jobs directly (or before iOS bridge registration).
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopScheduledNotificationSink;

impl ScheduledNotificationSink for NoopScheduledNotificationSink {
    fn reconcile(&self, _desired: &[ScheduledNotification]) {}
}

/// In-memory [`ScheduledNotificationSink`] simulating OS pending requests and recording diffs.
#[derive(Default)]
pub struct RecordingScheduledNotificationSink {
    pending: Mutex<Vec<ScheduledNotification>>,
    diffs: Mutex<Vec<ScheduledNotificationDiff>>,
    snapshots: Mutex<Vec<Vec<ScheduledNotification>>>,
}

impl RecordingScheduledNotificationSink {
    pub fn pending(&self) -> Vec<ScheduledNotification> {
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub fn diffs(&self) -> Vec<ScheduledNotificationDiff> {
        self.diffs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub fn last_diff(&self) -> Option<ScheduledNotificationDiff> {
        self.diffs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .last()
            .cloned()
    }

    pub fn reconcile_count(&self) -> usize {
        self.snapshots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }
}

impl ScheduledNotificationSink for RecordingScheduledNotificationSink {
    fn reconcile(&self, desired: &[ScheduledNotification]) {
        let capped = &desired[..desired.len().min(MAX_IOS_SCHEDULED_NOTIFICATIONS)];
        let mut pending_guard = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let diff = compute_scheduled_notification_diff(&pending_guard, capped);

        if !diff.remove_ids.is_empty() {
            let remove_set: HashSet<&str> = diff.remove_ids.iter().map(String::as_str).collect();
            pending_guard.retain(|n| !remove_set.contains(n.id.as_str()));
        }
        for item in &diff.upsert {
            if let Some(slot) = pending_guard.iter_mut().find(|n| n.id == item.id) {
                *slot = item.clone();
            } else {
                pending_guard.push(item.clone());
            }
        }
        pending_guard.sort_by(|a, b| a.due_at_ms.cmp(&b.due_at_ms).then_with(|| a.id.cmp(&b.id)));
        drop(pending_guard);

        self.diffs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(diff);
        self.snapshots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(capped.to_vec());
    }
}

/// Queries SQLite for the 64 nearest active future `Snooze`s and `Reminder`s at `now_ms` and
/// reconciles them against `sink`.
pub fn reconcile_scheduled_notifications(
    store: &Store,
    now_ms: i64,
    sink: &dyn ScheduledNotificationSink,
) -> Result<Vec<ScheduledNotification>, StoreError> {
    let alerts = store.list_future_scheduled_alerts(now_ms, MAX_IOS_SCHEDULED_NOTIFICATIONS)?;
    let desired = build_desired_scheduled_notifications(&alerts);
    sink.reconcile(&desired);
    Ok(desired)
}

/// Abstract launch-at-login backend (`SMAppService` on macOS) so unit and headless tests
/// can exercise state transitions cleanly outside a signed `.app` bundle.
#[cfg(target_os = "macos")]
pub trait LoginItemBackend: Send + Sync {
    fn status(&self) -> LoginItemStatus;
    fn set_enabled(&self, enabled: bool) -> Result<LoginItemStatus, LoginItemError>;
    fn open_settings(&self) -> Result<(), LoginItemError>;
}

/// Live `rune::login_item` (`SMAppService.mainAppService`) backend.
#[cfg(target_os = "macos")]
#[derive(Debug, Default, Clone, Copy)]
pub struct RuneLoginItemBackend;

#[cfg(target_os = "macos")]
impl LoginItemBackend for RuneLoginItemBackend {
    fn status(&self) -> LoginItemStatus {
        login_item::status()
    }

    fn set_enabled(&self, enabled: bool) -> Result<LoginItemStatus, LoginItemError> {
        login_item::set_enabled(enabled)
    }

    fn open_settings(&self) -> Result<(), LoginItemError> {
        login_item::open_settings()
    }
}

/// In-memory [`LoginItemBackend`] for deterministic unit, app, and smoke tests.
#[cfg(target_os = "macos")]
pub struct MemoryLoginItemBackend {
    status: Mutex<LoginItemStatus>,
    next_enable_result: Mutex<Option<Result<LoginItemStatus, LoginItemError>>>,
    open_settings_calls: AtomicUsize,
}

#[cfg(target_os = "macos")]
impl MemoryLoginItemBackend {
    pub fn new(initial: LoginItemStatus) -> Self {
        Self {
            status: Mutex::new(initial),
            next_enable_result: Mutex::new(None),
            open_settings_calls: AtomicUsize::new(0),
        }
    }

    pub fn current_status(&self) -> LoginItemStatus {
        *self
            .status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn set_next_enable_result(&self, res: Result<LoginItemStatus, LoginItemError>) {
        if let Ok(mut guard) = self.next_enable_result.lock() {
            *guard = Some(res);
        }
    }

    pub fn open_settings_calls(&self) -> usize {
        self.open_settings_calls.load(Ordering::Relaxed)
    }
}

#[cfg(target_os = "macos")]
impl LoginItemBackend for MemoryLoginItemBackend {
    fn status(&self) -> LoginItemStatus {
        self.current_status()
    }

    fn set_enabled(&self, enabled: bool) -> Result<LoginItemStatus, LoginItemError> {
        if enabled
            && let Some(override_res) = self
                .next_enable_result
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
        {
            if let Ok(next) = override_res {
                *self
                    .status
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = next;
            }
            return override_res;
        }
        let next = if enabled {
            LoginItemStatus::Enabled
        } else {
            LoginItemStatus::Disabled
        };
        *self
            .status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = next;
        Ok(next)
    }

    fn open_settings(&self) -> Result<(), LoginItemError> {
        self.open_settings_calls.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

/// Formats the helper note shown under Settings -> General -> Launch at login.
#[cfg(target_os = "macos")]
pub fn login_item_note(status: LoginItemStatus, error: Option<&str>) -> String {
    if let Some(err) = error.filter(|s| !s.trim().is_empty()) {
        return err.to_string();
    }
    match status {
        LoginItemStatus::Enabled => {
            "Normie opens in the menu bar when you log in so Snooze, Reminders, and Send Later stay on time."
                .to_string()
        }
        LoginItemStatus::Disabled => {
            "Start Normie automatically in the menu bar when you log in.".to_string()
        }
        LoginItemStatus::RequiresApproval => {
            "Needs approval in System Settings → General → Login Items.".to_string()
        }
        LoginItemStatus::NotFound | LoginItemStatus::Unsupported => {
            "Available when running from the installed Normie.app bundle.".to_string()
        }
    }
}
