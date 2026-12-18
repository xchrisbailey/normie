import Foundation
import NormieCoreBinary
import UserNotifications

struct ScheduledNotificationItem: Codable, Equatable {
    let id: String
    let kind: String
    let dueAtMs: Int64
    let threadKey: String?
    let title: String
    let body: String
}

/// Bridges Normie's 64-cap SQLite scheduled-notification reconciliation into
/// `UNUserNotificationCenter` using `UNCalendarNotificationTrigger`.
final class ScheduledNotificationBridge {
    static let shared = ScheduledNotificationBridge()
    static let maxPendingCount = 64
    static let threadKeyUserInfoKey = "threadKey"
    private static let dueAtMsUserInfoKey = "dueAtMs"
    private static let snoozePrefix = "snooze:"
    private static let reminderPrefix = "reminder:"

    private let queue = DispatchQueue(label: "dev.normie.app.scheduledNotifications", qos: .utility)
    private let decoder = JSONDecoder()

    static func isManagedIdentifier(_ identifier: String) -> Bool {
        identifier.hasPrefix(snoozePrefix) || identifier.hasPrefix(reminderPrefix)
    }

    static func registerWithRust() {
        normie_ios_register_scheduled_notification_handler { jsonPtr in
            guard let jsonPtr else { return }
            let json = String(cString: jsonPtr)
            ScheduledNotificationBridge.shared.reconcile(json: json)
        }
    }

    func reconcile(json: String) {
        guard let data = json.data(using: .utf8),
              let items = try? decoder.decode([ScheduledNotificationItem].self, from: data)
        else {
            return
        }
        queue.async {
            self.performReconcile(items: items)
        }
    }

    /// Synchronous reconciliation entrypoint for deterministic Simulator tests.
    func reconcileSync(items: [ScheduledNotificationItem]) {
        queue.sync {
            self.performReconcile(items: items)
        }
    }

    /// Drains any pending asynchronous reconciliations on the serial queue.
    func flush() {
        queue.sync {}
    }

    private func performReconcile(items: [ScheduledNotificationItem]) {
        let desired = Self.normalizeDesired(items)
        let desiredById = Dictionary(uniqueKeysWithValues: desired.map { ($0.id, $0) })

        let center = UNUserNotificationCenter.current()
        let pendingSem = DispatchSemaphore(value: 0)
        var existingRequests: [UNNotificationRequest] = []
        center.getPendingNotificationRequests { requests in
            existingRequests = requests
            pendingSem.signal()
        }
        _ = pendingSem.wait(timeout: .now() + 5.0)

        var existingById: [String: UNNotificationRequest] = [:]
        var toRemove: [String] = []
        for req in existingRequests where Self.isManagedIdentifier(req.identifier) {
            if desiredById[req.identifier] != nil {
                existingById[req.identifier] = req
            } else {
                toRemove.append(req.identifier)
            }
        }

        if !toRemove.isEmpty {
            center.removePendingNotificationRequests(withIdentifiers: toRemove)
        }

        let toUpsert = desired.filter { item in
            guard let existing = existingById[item.id] else {
                return true
            }
            return Self.needsUpdate(existing: existing, desired: item)
        }

        if toUpsert.isEmpty {
            return
        }

        let addGroup = DispatchGroup()
        for item in toUpsert {
            let content = UNMutableNotificationContent()
            content.title = item.title
            content.body = item.body
            content.sound = .default

            var userInfo: [AnyHashable: Any] = [
                Self.dueAtMsUserInfoKey: String(item.dueAtMs),
            ]
            if let threadKey = item.threadKey, !threadKey.isEmpty {
                userInfo[Self.threadKeyUserInfoKey] = threadKey
                content.threadIdentifier = threadKey
            }
            content.userInfo = userInfo

            let trigger = Self.calendarTrigger(dueAtMs: item.dueAtMs)
            let request = UNNotificationRequest(
                identifier: item.id,
                content: content,
                trigger: trigger
            )

            addGroup.enter()
            center.add(request) { error in
                if let error {
                    NSLog(
                        "Normie scheduled notification add failed (%@): %@",
                        item.id,
                        error.localizedDescription
                    )
                }
                addGroup.leave()
            }
        }
        _ = addGroup.wait(timeout: .now() + 10.0)
    }

    private static func normalizeDesired(_ items: [ScheduledNotificationItem]) -> [ScheduledNotificationItem] {
        let sorted = items
            .filter { isManagedIdentifier($0.id) }
            .sorted {
                if $0.dueAtMs != $1.dueAtMs {
                    return $0.dueAtMs < $1.dueAtMs
                }
                return $0.id < $1.id
            }
        var seen = Set<String>()
        var capped: [ScheduledNotificationItem] = []
        capped.reserveCapacity(min(sorted.count, maxPendingCount))
        for item in sorted {
            if seen.insert(item.id).inserted {
                capped.append(item)
                if capped.count >= maxPendingCount {
                    break
                }
            }
        }
        return capped
    }

    private static func needsUpdate(existing: UNNotificationRequest, desired: ScheduledNotificationItem) -> Bool {
        let content = existing.content
        if content.title != desired.title || content.body != desired.body {
            return true
        }
        let existingThreadKey = content.userInfo[threadKeyUserInfoKey] as? String
        if existingThreadKey != desired.threadKey {
            return true
        }
        if let dueStr = content.userInfo[dueAtMsUserInfoKey] as? String,
           let existingDueMs = Int64(dueStr)
        {
            return existingDueMs != desired.dueAtMs
        }
        if let cal = existing.trigger as? UNCalendarNotificationTrigger,
           let nextDate = cal.nextTriggerDate()
        {
            let existingSec = Int64(nextDate.timeIntervalSince1970.rounded())
            let desiredSec = desired.dueAtMs / 1000
            return existingSec != desiredSec
        }
        return true
    }

    private static func calendarTrigger(dueAtMs: Int64) -> UNCalendarNotificationTrigger {
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = TimeZone(secondsFromGMT: 0) ?? .current
        let fireDate = Date(timeIntervalSince1970: TimeInterval(dueAtMs) / 1000.0)
        var components = calendar.dateComponents(
            [.year, .month, .day, .hour, .minute, .second],
            from: fireDate
        )
        components.calendar = calendar
        components.timeZone = calendar.timeZone
        return UNCalendarNotificationTrigger(dateMatching: components, repeats: false)
    }
}
