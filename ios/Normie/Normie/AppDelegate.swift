import BackgroundTasks
import Foundation
import NormieCoreBinary
import UIKit

private final class OutboxBackgroundTaskCoordinator {
    static let shared = OutboxBackgroundTaskCoordinator()

    private let lock = NSLock()
    private var taskId: UIBackgroundTaskIdentifier = .invalid
    private var wantActive = false

    func setActive(_ active: Bool) {
        lock.lock()
        wantActive = active
        if !active {
            let id = taskId
            taskId = .invalid
            lock.unlock()
            if id != .invalid {
                UIApplication.shared.endBackgroundTask(id)
            }
            return
        }
        let alreadyActive = taskId != .invalid
        lock.unlock()
        if alreadyActive {
            return
        }

        let startBlock = {
            var newId: UIBackgroundTaskIdentifier = .invalid
            newId = UIApplication.shared.beginBackgroundTask(withName: "dev.normie.undoSend") {
                OutboxBackgroundTaskCoordinator.shared.handleExpiration()
            }
            if newId == .invalid {
                return
            }
            self.lock.lock()
            if self.wantActive && self.taskId == .invalid {
                self.taskId = newId
                self.lock.unlock()
            } else {
                self.lock.unlock()
                UIApplication.shared.endBackgroundTask(newId)
            }
        }

        if Thread.isMainThread {
            startBlock()
        } else {
            DispatchQueue.main.async(execute: startBlock)
        }
    }

    private func handleExpiration() {
        lock.lock()
        wantActive = false
        let id = taskId
        taskId = .invalid
        lock.unlock()
        if id != .invalid {
            UIApplication.shared.endBackgroundTask(id)
        }
        normie_ios_outbox_background_task_expired()
    }
}

@main
final class AppDelegate: UIResponder, UIApplicationDelegate {
    static let appRefreshTaskIdentifier = "dev.normie.app.refresh"
    private(set) var bgRefreshRegistered = false

    func application(
        _ application: UIApplication,
        didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]? = nil
    ) -> Bool {
        normie_ios_prepare_notifications()
        bgRefreshRegistered = BGTaskScheduler.shared.register(
            forTaskWithIdentifier: Self.appRefreshTaskIdentifier,
            using: nil
        ) { [weak self] task in
            guard let refreshTask = task as? BGAppRefreshTask else {
                task.setTaskCompleted(success: false)
                return
            }
            self?.handleAppRefresh(task: refreshTask)
        }

        ReaderWebViewBridge.registerWithRust()
        ScheduledNotificationBridge.registerWithRust()
        normie_ios_set_outbox_background_task_handler { active in
            OutboxBackgroundTaskCoordinator.shared.setActive(active)
        }
        let isXCTest = ProcessInfo.processInfo.environment["XCTestConfigurationFilePath"] != nil
        if isXCTest
            || ProcessInfo.processInfo.arguments.contains("--fake")
            || ProcessInfo.processInfo.environment["NORMIE_PROVIDER"] == "fake"
        {
            normie_ios_set_use_fake(true)
        }
        if isXCTest {
            let testDir = FileManager.default.temporaryDirectory
                .appendingPathComponent("normie-xctest-\(ProcessInfo.processInfo.processIdentifier)", isDirectory: true)
            testDir.path.withCString { cstr in
                normie_ios_set_user_data_dir(cstr)
            }
        } else if let appSupport = FileManager.default
            .urls(for: .applicationSupportDirectory, in: .userDomainMask)
            .first
        {
            let userDataDir = appSupport.appendingPathComponent("normie", isDirectory: true)
            userDataDir.path.withCString { cstr in
                normie_ios_set_user_data_dir(cstr)
            }
        }
        configureGoogleOAuthClient()
        GoogleOAuthPresenter.shared.register()
        if !isXCTest {
            normie_ios_request_notification_permission()
        }
        return true
    }

    func scheduleAppRefresh() {
        let request = BGAppRefreshTaskRequest(identifier: Self.appRefreshTaskIdentifier)
        request.earliestBeginDate = Date(timeIntervalSinceNow: 15 * 60)
        do {
            try BGTaskScheduler.shared.submit(request)
        } catch let error as BGTaskScheduler.Error where error.code == .unavailable {
            // Simulator and non-background-capable environments report `.unavailable`.
        } catch {
            NSLog("Normie BGAppRefreshTask schedule failed: %@", error.localizedDescription)
        }
    }

    private func handleAppRefresh(task: BGAppRefreshTask) {
        scheduleAppRefresh()

        let stateLock = NSLock()
        var token: OpaquePointer? = normie_ios_bg_refresh_cancel_new()
        var completed = false

        let finish: (Bool) -> Void = { success in
            stateLock.lock()
            let alreadyCompleted = completed
            completed = true
            stateLock.unlock()
            if !alreadyCompleted {
                task.setTaskCompleted(success: success)
            }
        }

        task.expirationHandler = {
            stateLock.lock()
            let activeToken = token
            stateLock.unlock()
            if let activeToken {
                normie_ios_bg_refresh_cancel(activeToken)
            }
        }

        DispatchQueue.global(qos: .utility).async {
            let ok: Bool
            if normie_ios_is_fake_mode() {
                ok = true
            } else {
                stateLock.lock()
                let activeToken = token
                stateLock.unlock()
                ok = activeToken.map { normie_ios_bg_refresh_run($0) } ?? false
            }

            stateLock.lock()
            let toFree = token
            token = nil
            stateLock.unlock()
            if let toFree {
                normie_ios_bg_refresh_cancel_free(toFree)
            }
            ScheduledNotificationBridge.shared.flush()
            finish(ok)
        }
    }

    private func configureGoogleOAuthClient() {
        let clientID = (Bundle.main.object(forInfoDictionaryKey: "GoogleOAuthClientID") as? String)?
            .trimmingCharacters(in: .whitespacesAndNewlines)
        let reversedScheme = oauthCallbackSchemeFromBundle()

        switch (clientID, reversedScheme) {
        case let (.some(cid), .some(scheme)) where !cid.isEmpty && !scheme.isEmpty:
            cid.withCString { cidPtr in
                scheme.withCString { schemePtr in
                    normie_ios_set_google_oauth_client(cidPtr, schemePtr)
                }
            }
        case let (.some(cid), _) where !cid.isEmpty:
            cid.withCString { cidPtr in
                normie_ios_set_google_oauth_client(cidPtr, nil)
            }
        case let (_, .some(scheme)) where !scheme.isEmpty:
            scheme.withCString { schemePtr in
                normie_ios_set_google_oauth_client(nil, schemePtr)
            }
        default:
            normie_ios_set_google_oauth_client(nil, nil)
        }
    }

    private func oauthCallbackSchemeFromBundle() -> String? {
        guard let urlTypes = Bundle.main.object(forInfoDictionaryKey: "CFBundleURLTypes") as? [[String: Any]] else {
            return nil
        }
        if let oauthEntry = urlTypes.first(where: { ($0["CFBundleURLName"] as? String) == "dev.normie.app.oauth" }),
           let schemes = oauthEntry["CFBundleURLSchemes"] as? [String],
           let first = schemes.first(where: { !$0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty })
        {
            return first.trimmingCharacters(in: .whitespacesAndNewlines)
        }
        return nil
    }

    func application(
        _ application: UIApplication,
        configurationForConnecting connectingSceneSession: UISceneSession,
        options: UIScene.ConnectionOptions
    ) -> UISceneConfiguration {
        let config = UISceneConfiguration(
            name: "Default Configuration",
            sessionRole: connectingSceneSession.role
        )
        config.delegateClass = SceneDelegate.self
        return config
    }
}
