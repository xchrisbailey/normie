import NormieCoreBinary
import UserNotifications
import WebKit
import XCTest
@testable import Normie

final class NormieScheduledNotificationTests: XCTestCase {
    private let center = UNUserNotificationCenter.current()

    override func setUp() {
        super.setUp()
        var done = false
        center.requestAuthorization(options: [.provisional, .alert, .sound, .badge]) { _, _ in
            done = true
        }
        let deadline = Date().addingTimeInterval(5.0)
        while !done && Date() < deadline {
            RunLoop.main.run(until: Date().addingTimeInterval(0.05))
        }
        clearManagedPendingRequests()
    }

    override func tearDown() {
        _ = ReaderSelftestHost.closeReader()
        _ = ReaderSelftestHost.clearSnoozes()
        ScheduledNotificationBridge.shared.flush()
        clearManagedPendingRequests()
        super.tearDown()
    }

    private func pendingManagedRequests() -> [UNNotificationRequest] {
        let sem = DispatchSemaphore(value: 0)
        var captured: [UNNotificationRequest] = []
        center.getPendingNotificationRequests { requests in
            captured = requests.filter { ScheduledNotificationBridge.isManagedIdentifier($0.identifier) }
            sem.signal()
        }
        _ = sem.wait(timeout: .now() + 5.0)
        return captured
    }

    private func clearManagedPendingRequests() {
        let ids = pendingManagedRequests().map(\.identifier)
        if !ids.isEmpty {
            center.removePendingNotificationRequests(withIdentifiers: ids)
            // Allow UserNotifications daemon a brief moment to commit removals.
            let deadline = Date().addingTimeInterval(2.0)
            while !pendingManagedRequests().isEmpty && Date() < deadline {
                RunLoop.current.run(until: Date().addingTimeInterval(0.02))
            }
        }
    }

    func testBridgeSchedules80ItemsCappedAt64NearestWithCalendarTriggersAndRemovesObsolete() throws {
        let baseSec = Int64(Date().timeIntervalSince1970) + 600
        let items80: [ScheduledNotificationItem] = (0..<80).map { i in
            ScheduledNotificationItem(
                id: i < 50 ? "snooze:acct:t-\(String(format: "%03d", i))" : "reminder:acct:m-\(String(format: "%03d", i))",
                kind: i < 50 ? "snooze" : "reminder",
                dueAtMs: (baseSec + Int64(i) * 60) * 1000,
                threadKey: "acct:t-\(String(format: "%03d", i))",
                title: i < 50 ? "Snooze · Ada" : "Reminder · Grace",
                body: "Alert \(i)"
            )
        }

        ScheduledNotificationBridge.shared.reconcileSync(items: items80)

        let pending64 = pendingManagedRequests()
        XCTAssertEqual(pending64.count, 64, "UNUserNotificationCenter must never hold more than 64 pending alerts")

        // Verify the 64 nearest items were kept, with UNCalendarNotificationTrigger and threadKey userInfo.
        let sortedPending = pending64.sorted {
            let d0 = ($0.trigger as? UNCalendarNotificationTrigger)?.nextTriggerDate() ?? .distantFuture
            let d1 = ($1.trigger as? UNCalendarNotificationTrigger)?.nextTriggerDate() ?? .distantFuture
            return d0 < d1
        }
        XCTAssertEqual(sortedPending.first?.identifier, "snooze:acct:t-000")
        XCTAssertEqual(sortedPending.last?.identifier, "reminder:acct:m-063")

        let first = try XCTUnwrap(sortedPending.first)
        let calTrigger = try XCTUnwrap(first.trigger as? UNCalendarNotificationTrigger)
        XCTAssertFalse(calTrigger.repeats)
        let nextDate = try XCTUnwrap(calTrigger.nextTriggerDate())
        XCTAssertEqual(Int64(nextDate.timeIntervalSince1970.rounded()), baseSec)
        XCTAssertEqual(first.content.userInfo["threadKey"] as? String, "acct:t-000")

        // Reconcile with an updated trigger time and only 2 items -> 62 obsolete requests must be removed.
        let updatedFirst = ScheduledNotificationItem(
            id: "snooze:acct:t-000",
            kind: "snooze",
            dueAtMs: (baseSec + 120) * 1000,
            threadKey: "acct:t-000",
            title: "Snooze · Ada",
            body: "Alert 0 Updated"
        )
        let keptSecond = items80[1]
        ScheduledNotificationBridge.shared.reconcileSync(items: [keptSecond, updatedFirst])

        let pending2 = pendingManagedRequests()
        XCTAssertEqual(pending2.count, 2)
        let ids2 = Set(pending2.map(\.identifier))
        XCTAssertEqual(ids2, Set(["snooze:acct:t-000", "snooze:acct:t-001"]))

        let updatedReq = try XCTUnwrap(pending2.first { $0.identifier == "snooze:acct:t-000" })
        XCTAssertEqual(updatedReq.content.body, "Alert 0 Updated")
        let updatedTrigger = try XCTUnwrap(updatedReq.trigger as? UNCalendarNotificationTrigger)
        XCTAssertEqual(
            Int64((try XCTUnwrap(updatedTrigger.nextTriggerDate())).timeIntervalSince1970.rounded()),
            baseSec + 120
        )
    }

    private func waitUntil(_ timeout: TimeInterval = 5.0, condition: () -> Bool) -> Bool {
        let deadline = Date().addingTimeInterval(timeout)
        while Date() < deadline {
            if condition() {
                return true
            }
            RunLoop.main.run(until: Date().addingTimeInterval(0.05))
        }
        return condition()
    }

    func testRustFfiEndToEndReconciles80StoreSnoozesTo64NearestInUserNotificationCenter() throws {
        // Ensure the Rune host view controller has bootstrapped NormieApp + active_controller().
        XCTAssertTrue(
            waitUntil { ReaderSelftestHost.activeRuneView() != nil },
            "Host RuneView must be active"
        )

        let firstDueMs = (Int64(Date().timeIntervalSince1970) + 900) * 1000
        XCTAssertTrue(ReaderSelftestHost.scheduleSnoozes(count: 80, firstDueMs: firstDueMs, stepMs: 30_000))

        XCTAssertTrue(
            waitUntil {
                ScheduledNotificationBridge.shared.flush()
                return self.pendingManagedRequests().count == 64
            },
            "End-to-end Rust->Swift reconciliation must cap at 64 pending alerts"
        )

        let pending = pendingManagedRequests()
        XCTAssertEqual(pending.count, 64)
        XCTAssertTrue(
            pending.allSatisfy { ($0.content.userInfo["threadKey"] as? String)?.hasPrefix("fake%3Aselftest%40example.com:") == true }
        )
        let earliest = pending.compactMap { ($0.trigger as? UNCalendarNotificationTrigger)?.nextTriggerDate() }.min()
        XCTAssertEqual(
            Int64((try XCTUnwrap(earliest)).timeIntervalSince1970.rounded()),
            firstDueMs / 1000
        )

        // Tapping the scheduled notification's threadKey payload deep-links to the Thread Reader.
        let earliestReq = pending.min {
            let d0 = ($0.trigger as? UNCalendarNotificationTrigger)?.nextTriggerDate() ?? .distantFuture
            let d1 = ($1.trigger as? UNCalendarNotificationTrigger)?.nextTriggerDate() ?? .distantFuture
            return d0 < d1
        }
        let tappedThreadKey = try XCTUnwrap(earliestReq?.content.userInfo["threadKey"] as? String)
        XCTAssertTrue(
            tappedThreadKey.withCString { normie_ios_selftest_tap_notification($0) }
        )
        XCTAssertTrue(
            waitUntil {
                guard let root = ReaderSelftestHost.activeRuneView() else { return false }
                return Self.hasVisibleWebView(in: root)
            },
            "Tapping a scheduled Snooze notification must deep-link to the Thread Reader WKWebView"
        )
        _ = ReaderSelftestHost.closeReader()

        // Clearing snoozes in Store reconciles pending requests back down to 0.
        XCTAssertTrue(ReaderSelftestHost.clearSnoozes())
        XCTAssertTrue(
            waitUntil {
                ScheduledNotificationBridge.shared.flush()
                return self.pendingManagedRequests().isEmpty
            },
            "Clearing snoozes must remove all managed pending notifications"
        )
    }

    private static func hasVisibleWebView(in root: UIView) -> Bool {
        if let wv = root as? WKWebView, !wv.isHidden, wv.alpha > 0.01, wv.window != nil {
            return true
        }
        return root.subviews.contains { hasVisibleWebView(in: $0) }
    }
}
