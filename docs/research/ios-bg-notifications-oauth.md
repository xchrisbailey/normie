# Research: iOS Background Refresh, Local Notifications, and OAuth Constraints

- **Map**: [#188](https://github.com/xchrisbailey/normie/issues/188) (Normie on iPhone — iOS v1 architecture & product spec)
- **Ticket**: [#191](https://github.com/xchrisbailey/normie/issues/191)
- **Constraint**: [ADR-0002](../adr/0002-no-backend.md) (no server backend; direct IMAP/SMTP from the phone) and [ADR-0003](../adr/0003-gmail-over-imap.md) (Gmail over IMAP)
- **Date**: 2026-12-17

---

## Executive Summary

Under ADR-0002 (no server backend, no APNs push relay), iOS imposes three hard platform boundaries that directly shape Normie's iPhone v1 architecture:

1. **Background execution is short, discretionary, and never exact-time.** `BGAppRefreshTask` grants *up to* 30 seconds (often less under thermal/battery pressure) at OS-chosen intervals based on usage patterns, and is suppressed by Low Power Mode, disabled Background App Refresh, or force-quit. Persistent IMAP `IDLE` cannot run in the background. Normie needs an **Inbox-first, header-only, cancellation-aware** one-shot refresh pass, `UIApplication.beginBackgroundTask` to finish in-flight undo-send (`Outbox`) / triage replays on backgrounding, and honest UI copy for `Send Later`.
2. **Local notifications split into two paths, capped at 64 pending.** `Snooze` and `Reminder` alerts should be **pre-scheduled** via `UNCalendarNotificationTrigger` (so they fire on time even while Normie is suspended), reconciled from SQLite to stay within iOS's **64 pending local notification limit**. New-mail notifications are fired **immediately** (`trigger: nil`) during `BGAppRefreshTask` when `SyncEngine` discovers new `Thread`s in notifying `Split`s. Pinned `rune-notify` already implements iOS `UNUserNotificationCenter`, cold-launch tap buffering, and `setBadgeCount`, but lacks scheduled triggers and pending-request listing.
3. **Google OAuth2 on iOS requires an iOS OAuth client (no `client_secret`) + `ASWebAuthenticationSession` + `AfterFirstUnlock` Keychain accessibility.** Google deprecates loopback redirects on mobile and blocks `WKWebView` (`disallowed_useragent`). Crucially, pinned `rune::credentials::apple` omits `kSecAttrAccessible`, defaulting to `kSecAttrAccessibleWhenUnlocked`, which **breaks background refresh while the iPhone is locked** (`errSecInteractionNotAllowed`, `-25308`). In addition, a Google Cloud OAuth app in **External / Testing** mode expires Gmail refresh tokens every **7 days**.

---

## 1. Background Execution (`BGAppRefreshTask` / `BGProcessingTask`) under ADR-0002

### 1.1 Platform APIs and Hard Limits

| API | Intended Use | Runtime Budget | Scheduling & Constraints | Required `Info.plist` / Capability |
| --- | --- | --- | --- | --- |
| `BGAppRefreshTask` | Short periodic content refresh (IMAP Inbox delta, due jobs) | **Up to ~30 seconds** wall clock (can expire earlier, e.g., 2–5s, under system pressure) | OS-throttled cadence aligned to app usage; **1** pending refresh task max per app (resubmitting replaces previous) | `UIBackgroundModes`: `fetch`; `BGTaskSchedulerPermittedIdentifiers` |
| `BGProcessingTask` | Heavy maintenance (SQLite vacuum, FTS index, deferred body/mailbox backfill) | **Minutes** (interruptible) | Runs **only when device is idle**; terminated immediately when the user starts using the device; supports `requiresNetworkConnectivity` & `requiresExternalPower`; **10** pending tasks max | `UIBackgroundModes`: `processing`; `BGTaskSchedulerPermittedIdentifiers` |
| `UIApplication.beginBackgroundTask(withName:expirationHandler:)` | Finishing critical foreground work when user backgrounds the app | Short grace window (~30s) | Must call `endBackgroundTask(_:)` before expiry or iOS terminates the app | None |

**Key Apple constraints (primary sources):**

- **Registration rules**: Every identifier in `BGTaskSchedulerPermittedIdentifiers` must be registered via `BGTaskScheduler.shared.register(forTaskWithIdentifier:using:launchHandler:)` **before `application(_:didFinishLaunchingWithOptions:)` returns**. Registering the same identifier twice terminates the app.
  - Sources: [BGTaskScheduler.register](https://developer.apple.com/documentation/backgroundtasks/bgtaskscheduler/register(fortaskwithidentifier:using:launchhandler:)), [BGTaskSchedulerPermittedIdentifiers](https://developer.apple.com/documentation/bundleresources/information-property-list/bgtaskschedulerpermittedidentifiers)
- **Submission API**: `submit(_:)` is deprecated in iOS 27 in favor of `submitTaskRequest(_:completionHandler:)` / async `submitTaskRequest(_:)` (use `submit(_:)` on iOS < 27). Submitting a task with an identifier already queued replaces the existing pending request; exceeding 1 refresh or 10 processing tasks returns `BGTaskScheduler.Error.Code.tooManyPendingTaskRequests`.
  - Sources: [BGTaskScheduler.submit(_:)](https://developer.apple.com/documentation/backgroundtasks/bgtaskscheduler/submit(_:)), [BGTaskScheduler.submitTaskRequest](https://developer.apple.com/documentation/backgroundtasks/bgtaskscheduler/submittaskrequest(_:completionhandler:))
- **`earliestBeginDate` is a lower bound, not a timer**: Setting `earliestBeginDate` guarantees the task will not launch *before* that timestamp, never *at* it. Apple explicitly recommends keeping `earliestBeginDate` within **1 week** so the system does not drop the request.
  - Sources: [BGTaskRequest.earliestBeginDate](https://developer.apple.com/documentation/backgroundtasks/bgtaskrequest/earliestbegindate), [WWDC19 Session 707: Advances in App Background Execution](https://developer.apple.com/videos/play/wwdc2019/707/)
- **Expiration handlers & termination**: Both `BGAppRefreshTask` and `BGProcessingTask` require an `expirationHandler` that promptly cancels in-flight work, flushes incremental state, and calls `task.setTaskCompleted(success:)`. Failing to call `setTaskCompleted(success:)` causes iOS to terminate the app and penalize future scheduling priority.
  - Sources: [Choosing Background Strategies for Your App](https://developer.apple.com/documentation/backgroundtasks/choosing-background-strategies-for-your-app), [WWDC25 Session 227: Finish tasks in the background](https://developer.apple.com/videos/play/wwdc2025/227/)
- **User overrides & suppression**: iOS suspends backgrounded apps by default. Background tasks are discretionary and skipped or heavily delayed when:
  - **Low Power Mode** is enabled,
  - **Settings → Background App Refresh** is disabled globally or for Normie,
  - The user **force-quits** the app from the app switcher (cancels pending tasks and suppresses background launches until the user manually relaunches),
  - Battery, thermal state, or Low Data Mode restricts background networking.
  - Sources: [WWDC25 Session 227](https://developer.apple.com/videos/play/wwdc2025/227/), [Performing long-running tasks on iOS and iPadOS](https://developer.apple.com/documentation/backgroundtasks/performing-long-running-tasks-on-ios-and-ipados)

### 1.2 Implications for Normie's `SyncEngine` and `Scheduler`

Inspecting Normie's current desktop implementation (`crates/normie-sync/src/sync_engine.rs` and `crates/normie-sync/src/scheduler.rs`):

- **Desktop assumes a continuously running process**: `SyncEngine::spawn_live` holds an IMAP `IDLE` connection per `Account`, and `Scheduler::spawn` sleeps on `tokio::time::sleep_until` across `Outbox`, `Snooze`, and `Reminder` deadlines. On iOS, both loops pause immediately when the app suspends.
- **`SyncEngine::sync_once()` is too heavy for a ~30s multi-account `BGAppRefreshTask`**: Currently, `sync_once()` runs `replay()` and then `sync_all_mailboxes()` (replaying pending edits, syncing all mailboxes, `CONDSTORE` deltas, UID-diff deletions, and fetching message bodies). Across multiple accounts on a cellular connection—or when iOS expires a refresh task after 5–15 seconds—this risks hitting `expirationHandler` before checking the second account's Inbox.
- **Recommended iOS background refresh pipeline** (triggered inside `BGAppRefreshTask` with a `tokio_util::sync::CancellationToken` or `watch` channel wired to `task.expirationHandler`):
  1. **Immediately reschedule** the next `BGAppRefreshTaskRequest` (e.g., `earliestBeginDate = now + 15 min`, or `min(now + 15 min, next_due_outbox_or_snooze)` when a job is due sooner).
  2. **Run due local scheduler jobs first** (`Scheduler::run_due_snoozes(now_ms)`, `Scheduler::run_due_reminders(now_ms)`, `Scheduler::run_due_outbox(now_ms)`). Note: `run_due_snoozes` and `run_due_reminders` are local SQLite operations and complete in milliseconds; `run_due_outbox` opens SMTP only when an item is actually due.
  3. **Run an Inbox-only, header-only refresh pass** across configured `Account`s concurrently (bounded by cancellation token, skipping non-Inbox mailboxes and full body fetches): replay pending triage edits → fetch Inbox `CONDSTORE` header delta → invoke `on_arrived_threads` → post immediate local notifications for notifying `Split`s → update app icon badge count.
  4. **Commit incrementally to SQLite** after each account/step so an early expiration never loses already-synced headers or sent-mail state.
  5. **Defer heavy work** (non-Inbox mailboxes, body prefetch, SQLite maintenance) to foreground sessions or a `BGProcessingTask` (`requiresNetworkConnectivity = true`, `requiresExternalPower = true`).
- **Protecting undo-send (`Outbox`) and triage on backgrounding**: `crates/normie-sync/src/scheduler.rs` uses `DEFAULT_UNDO_SEND_HOLD = 5s`. If the user taps Send and immediately locks the phone or switches apps, iOS will suspend Normie before the 5-second hold expires unless Normie wraps the pending send (and any in-flight triage replay) in `UIApplication.beginBackgroundTask(withName:expirationHandler:)`.
- **Honest ADR-0002 semantics for `Send Later` (`Outbox`), `Snooze`, and `Reminder`**:
  - **`Outbox` (`Send Later`)**: Cannot guarantee exact-minute delivery when Normie is backgrounded or suspended (and will not send in Low Power Mode or after force-quit). UI must set clear expectations (e.g., *"Sends when Normie refreshes or opens after this time"*), and Normie must drain due `Outbox` items on every `BGAppRefreshTask` wake and every foreground resume.
  - **`Snooze` / `Reminder`**: The *alert* fires reliably on time via pre-scheduled local notifications (§2), while the IMAP `Snoozed` → `Inbox` move executes on the next `BGAppRefreshTask` wake or immediately when the user opens Normie / taps the notification.
- **Rune gap**: Pinned `rune` (`5139366a59856140d5703463abc706679560d013`) has no `BGTaskScheduler` or `beginBackgroundTask` bindings. Normie iOS needs a thin `BackgroundTasks.framework` / `UIKit` bridge registered before `didFinishLaunchingWithOptions` returns.

---

## 2. Local Notifications (`UNUserNotificationCenter`)

### 2.1 Two Distinct Notification Paths

| Event | Trigger Type | When Scheduled | Reliability under ADR-0002 |
| --- | --- | --- | --- |
| **`Snooze` wake-up / `Reminder` due** | `UNCalendarNotificationTrigger` (exact `DateComponents`, `repeats: false`) | Pre-scheduled when the user sets/edits a `Snooze` or `Reminder` (reconciled from SQLite) | **High** — delivered by iOS at the exact wall-clock time even when Normie is suspended or terminated |
| **New mail in a notifying `Split`** | Immediate (`trigger: nil`) | Fired during `BGAppRefreshTask` (or foreground sync) when `SyncEngine`'s `on_arrived_threads` reports new `Thread`s matching a notifying `Split` | **Opportunistic** — bounded by `BGAppRefreshTask` wake frequency |
| **Re-auth / send failure alert** | Immediate (`trigger: nil`) | Fired if background refresh hits `invalid_grant` (`needs-sign-in`) or permanent `OutboxFailed` | Fires when detected during background wake |

- Sources: [UNUserNotificationCenter](https://developer.apple.com/documentation/usernotifications/unusernotificationcenter), [Scheduling a notification locally from your app](https://developer.apple.com/documentation/usernotifications/scheduling-a-notification-locally-from-your-app), [add(_:withCompletionHandler:)](https://developer.apple.com/documentation/usernotifications/unusernotificationcenter/add(_:withcompletionhandler:))

### 2.2 The 64 Pending Local Notification Limit

- iOS enforces a hard limit of **64 pending scheduled local notifications per app** (originating from `UILocalNotification` and still enforced by `UNUserNotificationCenter`). Calls to `add(_:)` beyond 64 succeed without error, while the system silently discards overflow requests.
  - Sources: [UILocalNotification](https://developer.apple.com/documentation/uikit/uilocalnotification), [Apple Developer Forums: UNNotificationRequest 64 limit](https://developer.apple.com/forums/tags/usernotifications)
- **Required reconciliation strategy**:
  - SQLite (`Store`) remains the sole source of truth for all `Snooze` and `Reminder` schedules.
  - Maintain a deterministic identifier scheme (e.g., `snooze:<account_id>:<thread_key>`, `reminder:<account_id>:<thread_key>`) so updates overwrite cleanly and cancellations (`un-snooze`, `Done`, reply cancels reminder) call `removePendingNotificationRequests(withIdentifiers:)`.
  - On every `Snooze`/`Reminder` mutation, foreground resume, and `BGAppRefreshTask` wake, query SQLite for the **earliest 64 upcoming** `Snooze` + `Reminder` deadlines and diff/reconcile them against `getPendingNotificationRequests(completionHandler:)`.

### 2.3 App Icon Badge Updates

- Use `UNUserNotificationCenter.current().setBadgeCount(_:)` on iOS 16+ (replacing deprecated `UIApplication.applicationIconBadgeNumber`). Note a key difference: `setBadgeCount(0)` clears the icon badge **without** clearing delivered notifications from Notification Center, whereas `applicationIconBadgeNumber = 0` cleared both.
  - Sources: [setBadgeCount(_:withCompletionHandler:)](https://developer.apple.com/documentation/usernotifications/unusernotificationcenter/setbadgecount(_:withcompletionhandler:)), [Apple Developer Forums: setBadgeCount vs applicationIconBadgeNumber](https://developer.apple.com/forums/tags/notificationcenter?page=5&sortBy=activity&sortOrder=DESC)
- **Static badge pitfall on pre-scheduled notifications**: `UNNotificationContent.badge` is evaluated at *schedule* time, not *delivery* time. Pre-scheduling a `Snooze` with a hardcoded badge number will overwrite the true unread/inbox count with a stale value hours later.
  - **Rule**: Leave `content.badge` unset (`nil`) on pre-scheduled `Snooze`/`Reminder` requests. Update the badge exclusively via `setBadgeCount(...)` on foreground state changes and at the end of each `BGAppRefreshTask` pass.

### 2.4 Delegate Timing, Foreground Presentation, and Tap Deep-Linking

- `UNUserNotificationCenter.current().delegate` **must be assigned before `application(_:didFinishLaunchingWithOptions:)` returns**; otherwise, cold-launch notification taps are lost.
  - Source: [UNUserNotificationCenterDelegate](https://developer.apple.com/documentation/usernotifications/unusernotificationcenterdelegate)
- `userNotificationCenter(_:didReceive:withCompletionHandler:)` handles both notification taps (`UNNotificationDefaultActionIdentifier`) and custom notification actions (e.g., **Done** / **Snooze** buttons via `UNNotificationCategory`, which iOS can execute in the background without foregrounding the app). The completion handler **must always be called**.
  - Sources: [didReceive](https://developer.apple.com/documentation/usernotifications/unusernotificationcenterdelegate/usernotificationcenter(_:didreceive:withcompletionhandler:)), [Handling notifications and notification-related actions](https://developer.apple.com/documentation/usernotifications/handling-notifications-and-notification-related-actions)
- **Deep-linking payload**: Store `thread_key` (and `account_id` / `notification_kind`: `new_mail` | `snooze` | `reminder`) in `UNNotificationContent.userInfo` (matching desktop's `NOTIFICATION_THREAD_KEY_INFO` in `crates/normie-app/src/shell.rs`). When a `snooze` or `reminder` notification is tapped, run `run_due_snoozes(now_ms)` / `run_due_reminders(now_ms)` before routing to the `Thread` so it is already awake in the `Unified Inbox`.
- **What pinned `rune-notify` (`5139366`) already gives us vs. gaps**:
  - **Already built** (`crates/rune-notify/src/ios.rs`, `ios/delegate.rs`, `ios/badge.rs`): `UNUserNotificationCenter` backend, `prepare()` / `on_click()` delegate registration with cold-launch FIFO tap buffering and `userInfo` extraction, `willPresent` foreground presentation, `set_badge` / `clear_badge` (iOS 16+ `setBadgeCount`), `remove` / `remove_group`, and `UNNotificationCategory` actions (`Action::Button`, `Action::Reply`).
  - **Gaps to add** (either in `rune-notify` or a small iOS extension in Normie):
    1. Scheduled delivery triggers (`UNCalendarNotificationTrigger` / `UNTimeIntervalNotificationTrigger`) — `rune-notify/src/ios.rs` currently hardcodes `trigger: ptr::null()` (immediate only).
    2. `getPendingNotificationRequestsWithCompletionHandler:` for reconciling the 64-request queue.

---

## 3. Google OAuth2 on iOS, Keychain Accessibility, and iCloud / Generic IMAP

### 3.1 Google OAuth2 Client Type & Redirect URI (`oauth.rs` Delta)

Inspecting `crates/normie-sync/src/oauth.rs`:
- Desktop Normie uses a Google Cloud **Desktop app** OAuth client (`{ "installed": { "client_id", "client_secret", ... } }`), requires `client_secret` in `GoogleClientConfig::from_json_str` and `token_request`, and uses `LoopbackAuthSession` (`http://127.0.0.1:<port>`).

**iOS requirements (primary sources):**
- **iOS OAuth client type**: Create an **iOS** OAuth client ID in Google Cloud Console bound to Normie's iOS `CFBundleIdentifier` (optionally with Apple Team ID + App Check / App Attest to mitigate app impersonation). Google does **not** issue a `client_secret` for iOS clients; they are public clients secured by **PKCE (`S256`) + `state`**.
  - Sources: [Access Google APIs in an iOS app](https://developers.google.com/identity/sign-in/ios/api-access), [Get started with Google Sign-In for iOS and macOS](https://developers.google.com/identity/sign-in/ios/start-integrating)
- **Redirect URI**: Google explicitly **deprecates loopback IP redirects on mobile apps** (`iOS`, `Android`). Instead, an iOS OAuth client uses the **dot-reversed client ID custom URL scheme**, e.g.:
  - Client ID: `1234567890-abcdef.apps.googleusercontent.com`
  - Custom URL scheme in `Info.plist` (`CFBundleURLTypes` → `CFBundleURLSchemes`): `com.googleusercontent.apps.1234567890-abcdef`
  - `redirect_uri` parameter: `com.googleusercontent.apps.1234567890-abcdef:/oauth2redirect` (single slash after the colon, per Google's OAuth 2.0 specification).
  - Sources: [Get started with Google Sign-In for iOS and macOS](https://developers.google.com/identity/sign-in/ios/start-integrating), [OAuth 2.0 for Native Apps](https://developers.google.com/identity/protocols/oauth2/native-app)
- **Required refactor in `crates/normie-sync/src/oauth.rs`**:
  1. Change `GoogleClientConfig.client_secret` to `Option<String>` and only append `("client_secret", secret)` in `token_request` when `Some(...)`.
  2. Support loading an iOS client config (client ID + reversed scheme, no secret) alongside Desktop JSON.
  3. Extract `build_authorization_url(client, redirect_uri, challenge, state, login_hint)` and `parse_callback_url(url, expected_state)` out of `LoopbackAuthSession` so desktop (loopback) and iOS (`ASWebAuthenticationSession`) share all PKCE, state validation, token exchange, refresh, and Gmail profile fetch code (`https://mail.google.com/` scope remains unchanged under ADR-0003).

### 3.2 `ASWebAuthenticationSession`

- **Why not `WKWebView`?** Google's OAuth 2.0 policies block embedded web views with `disallowed_useragent`. `ASWebAuthenticationSession` (`AuthenticationServices.framework`) is the required native browser session on iOS.
  - Sources: [OAuth 2.0 for Native Apps (`disallowed_useragent`)](https://developers.google.com/identity/protocols/oauth2/native-app), [ASWebAuthenticationSession](https://developer.apple.com/documentation/authenticationservices/aswebauthenticationsession)
- **Callback security & API**: `ASWebAuthenticationSession` guarantees that **only the calling app's session receives the callback URL**, even if another app on the device registers the same custom URL scheme. Use `init(url:callback:completionHandler:)` with `ASWebAuthenticationSession.Callback.customScheme(...)` on modern iOS SDKs (`init(url:callbackURLScheme:completionHandler:)` is deprecated on newer SDKs).
  - Sources: [ASWebAuthenticationSession](https://developer.apple.com/documentation/authenticationservices/aswebauthenticationsession), [init(URL:callbackURLScheme:completionHandler:)](https://developer.apple.com/documentation/authenticationservices/aswebauthenticationsession/init(url:callbackurlscheme:completionhandler:)-7evyf)
- **`prefersEphemeralWebBrowserSession` trade-off**:
  - `false` *(default)*: Shares cookies with Safari (enables SSO if already logged into Google in Safari) and shows iOS's system confirmation prompt (*"Normie wants to use google.com to sign in"*). **Recommended for first Gmail sign-in.**
  - `true`: Requests a private session with no shared Safari cookies and **skips the system confirmation dialog**. **Recommended when adding an additional Gmail account** or re-authenticating a specific account (`login_hint`) so Safari's default Google session does not hijack the flow.
  - Sources: [prefersEphemeralWebBrowserSession](https://developer.apple.com/documentation/authenticationservices/aswebauthenticationsession/prefersephemeralwebbrowsersession), [WWDC19 Session 516: What's New in Authentication](https://developer.apple.com/videos/play/wwdc2019/516/)
- **Rune gap**: Pinned `rune` (`5139366`) has no `ASWebAuthenticationSession` wrapper; Normie iOS needs a thin `AuthenticationServices` bridge (implementing `ASWebAuthenticationPresentationContextProviding` on the key `UIWindow`).

### 3.3 Google Refresh Token Lifetime & TestFlight Beta Impact

Google's [OAuth 2.0 Refresh Token Expiration policy](https://developers.google.com/identity/protocols/oauth2) and [OAuth App State Overview](https://developers.google.com/identity/protocols/oauth2/production-readiness/overview) impose a major operational constraint for TestFlight / personal betas:

- **7-day expiration in External + Testing mode**: A Google Cloud project configured with **User Type = External** and **Publishing Status = Testing** issues refresh tokens that **expire after 7 days** for any scope beyond basic profile/email (which includes `https://mail.google.com/`), and limits allowlisted test users to 100.
- **Other invalidation triggers**:
  - User revokes access, or token unused for **6 months**,
  - User changes their Google password (specifically revokes tokens holding Gmail scopes),
  - Exceeding **100 live refresh tokens per Google Account per OAuth client ID** (silently invalidates the oldest token — relevant if reusing one client across many test installs/reinstalls).
- **Options for Normie iOS v1 (personal device + TestFlight beta)**:
  1. **Workspace Internal app** (if all beta accounts belong to one Google Workspace org): No 7-day limit, no verification required.
  2. **External + Testing** (for personal `@gmail.com` accounts): Free and zero-review, but beta testers must re-authenticate Gmail every 7 days. `GoogleTokenProvider` already maps `invalid_grant` to `on_sign_in_required`; on iOS, also post a local notification when `BGAppRefreshTask` hits `invalid_grant` so the user knows sync paused.
  3. **External + Published (Unverified)**: Removes the 7-day refresh token expiry, caps total users at 100, and shows Google's "Unverified App" warning screen during sign-in. *(Full Google verification for the restricted `https://mail.google.com/` scope requires a paid CASA security assessment and is explicitly out of scope for v1 personal/TestFlight beta.)*

### 3.4 Keychain Accessibility Class (`kSecAttrAccessible`) — Critical Finding in Rune

- **Default iOS Keychain behavior**: When `kSecAttrAccessible` is omitted from `SecItemAdd`, iOS defaults to **`kSecAttrAccessibleWhenUnlocked`**. Any `SecItemCopyMatching`, `SecItemAdd`, or `SecItemUpdate` performed while the device is locked (e.g., during `BGAppRefreshTask`) fails with **`errSecInteractionNotAllowed` (`-25308`)**.
  - Sources: [Restricting keychain item accessibility](https://developer.apple.com/documentation/security/restricting-keychain-item-accessibility), [kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly](https://developer.apple.com/documentation/security/ksecattraccessibleafterfirstunlockthisdeviceonly)
- **Confirmed gap in pinned `rune` (`5139366`)**: `crates/rune/src/credentials/apple.rs` (`write_with` and `write_account_with`) writes generic password items **without setting `kSecAttrAccessible`**, and maps `ERR_SEC_INTERACTION_NOT_ALLOWED` (`-25308`) to `CredentialError::Denied` (`CredentialStoreError::Denied` in `crates/normie-app/src/credentials.rs`).
- **Required design for Normie iOS**:
  1. **Use `kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`** (either by adding an accessibility option to `rune::credentials` or via an iOS `CredentialStore` adapter in Normie). This allows `BGAppRefreshTask` to read and refresh OAuth tokens / IMAP passwords while the iPhone is locked after the first post-reboot unlock, while preventing credentials from migrating to a different device via backup (aligned with iPhone v1's self-contained local state).
  2. **Set `kSecAttrAccessible` at `SecItemAdd` time** (Apple advises treating it as add-only; changing accessibility of an existing item requires delete + re-add).
  3. **Never delete credentials or trigger `needs-sign-in` on `errSecInteractionNotAllowed` (`CredentialStoreError::Denied`)**: Even with `AfterFirstUnlock`, iOS can rarely launch a background task before first unlock after a reboot. `GoogleTokenProvider::load_stored_tokens` and `access_token` must treat `CredentialStoreError::Denied` as a **transient background abort** (skip sync and retry later), never as revoked credentials.
  - Source: [Apple Developer Forums: Data Protection and Background Execution (`errSecInteractionNotAllowed`)](https://developer.apple.com/forums/tags/security?page=4)

### 3.5 iCloud Mail and Generic IMAP/SMTP on iPhone

- **iCloud Mail**: Uses `imap.mail.me.com:993` (TLS) and `smtp.mail.me.com:587` (STARTTLS), requiring an **app-specific password** generated at `account.apple.com` (requires Apple Account 2FA; up to 25 active app-specific passwords; all are automatically revoked if the primary Apple Account password is changed/reset). Note Apple's documented username quirk: IMAP accepts the local part or full address, while SMTP requires the full `@icloud.com` address (`crates/normie-sync/src/accounts.rs` already models `email` and `user` separately in `PasswordAccountSettings`).
  - Sources: [iCloud Mail server settings for other email client apps](https://support.apple.com/en-us/102525), [Sign in to apps with your Apple Account using app-specific passwords](https://support.apple.com/en-us/102654)
- **Generic IMAP/SMTP**: Standard username + password (or provider app password) over TLS/STARTTLS, verified via `crates/normie-sync/src/accounts.rs` and stored in the same iOS Keychain under `kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`.
- **Mobile onboarding UX**: Provide a one-tap link to `https://account.apple.com` during iCloud setup and wire iOS AutoFill (`username` / `password` content types) for password managers.

---

## 4. Actionable Summary for iPhone v1 Architecture Spec

| Component | Reuse as-is | Changes Required for iPhone v1 |
| --- | --- | --- |
| `crates/normie-sync/src/sync_engine.rs` | `replay()`, `CONDSTORE` delta, `on_arrived_threads` | Add an **Inbox-only, header-only, cancellation-aware** `sync_inbox_delta(cancel)` entry point for `BGAppRefreshTask`; defer body/non-Inbox sync to foreground or `BGProcessingTask`. |
| `crates/normie-sync/src/scheduler.rs` | `run_due_snoozes`, `run_due_reminders`, `run_due_outbox`, `next_due_at_ms` | Invoke one-shot due runners on `BGAppRefreshTask` wake and foreground resume; wrap active 5s undo-send (`Outbox`) in `UIApplication.beginBackgroundTask`; document/display best-effort `Send Later` semantics. |
| `crates/normie-sync/src/oauth.rs` | PKCE `S256`, `state`, `exchange_code`, `refresh_access_token`, `GoogleTokenProvider` | Make `GoogleClientConfig.client_secret: Option<String>`; extract `build_authorization_url` + `parse_callback_url` from `LoopbackAuthSession` for iOS `ASWebAuthenticationSession` + reversed-client-ID custom URL scheme. |
| `crates/normie-app/src/credentials.rs` + `rune::credentials` | `CredentialStore` trait, `account_service_name` | Set `kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly` on iOS Keychain writes; treat `CredentialStoreError::Denied` (`errSecInteractionNotAllowed`) as transient background skip, never `needs-sign-in` or delete. |
| `crates/normie-app/src/shell.rs` + `rune-notify` | `build_notification_payload`, iOS `UNUserNotificationCenterDelegate`, cold-launch FIFO tap buffer, `set_badge` | Add `UNCalendarNotificationTrigger` scheduling + `getPendingNotificationRequests` reconciliation (64-item cap) for `Snooze`/`Reminder`; leave `content.badge` nil on pre-scheduled alerts and update badge only via `setBadgeCount`. |
| iOS platform bridges (new, `BackgroundTasks` + `AuthenticationServices`) | — | Register `BGTaskScheduler` identifiers before `didFinishLaunchingWithOptions` returns; expose `ASWebAuthenticationSession` (with `prefersEphemeralWebBrowserSession` toggle) + `UIApplication.beginBackgroundTask`. |