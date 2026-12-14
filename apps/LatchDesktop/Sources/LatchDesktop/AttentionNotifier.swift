import Foundation
import UserNotifications

struct AttentionNotification: Equatable, Sendable {
    static let incidentKey = "incidentId"
    static let sessionKey = "sessionRef"

    /// The incident id, so a later version replaces the earlier one.
    let identifier: String
    let title: String
    let body: String
    let userInfo: [String: String]

    /// Generic text only: a fixed sentence chosen by code, with no session
    /// name, directory or command.
    init(_ incident: AttentionIncident) {
        identifier = incident.incidentId
        title = "Latch"
        body = "\(AttentionText.summary(incident.summaryCode)). Open Latch to see the session."
        userInfo = [Self.incidentKey: incident.incidentId, Self.sessionKey: incident.sessionRef]
    }
}

@MainActor
protocol AttentionNotificationCenter: AnyObject {
    /// Asks for permission the first time; afterwards reports the answer.
    func authorize() async -> Bool
    func post(_ notification: AttentionNotification) async throws
    func remove(_ identifiers: [String])
}

/// Keeps one local notification per alertable incident and removes it when the
/// incident clears.
@MainActor
final class AttentionNotifier {
    private static let postedKey = "attentionPostedNotifications"

    private let center: AttentionNotificationCenter
    private let defaults: UserDefaults
    /// Incident id to the body last posted. Persisted so a relaunch does not
    /// alert again for a blocker it already announced. Written only once a post
    /// succeeds: quitting while macOS still asks for permission must not count.
    private var posted: [String: String] {
        didSet { defaults.set(posted, forKey: Self.postedKey) }
    }
    /// Posts in flight, so an overlapping pass cannot post twice.
    private var posting = Set<String>()
    /// The open incidents of the latest read.
    private var open = Set<String>()
    /// Set when the user has refused notifications, for Settings to say so.
    private(set) var isBlocked = false

    init(center: AttentionNotificationCenter, defaults: UserDefaults = .standard) {
        self.center = center
        self.defaults = defaults
        posted = defaults.dictionary(forKey: Self.postedKey) as? [String: String] ?? [:]
    }

    /// `incidents` must be every open incident from a successful read; a failed
    /// read must not be reported here, or live alerts would be withdrawn.
    func reconcile(_ incidents: [AttentionIncident], alertsEnabled: Bool) async {
        open = Set(incidents.filter(\.isOpen).map(\.incidentId))
        let cleared = posted.keys.filter { !open.contains($0) }
        if !cleared.isEmpty {
            for id in cleared { posted[id] = nil }
            center.remove(cleared.sorted())
        }

        for incident in incidents where incident.isOpen {
            let id = incident.incidentId
            guard alertsEnabled, incident.isAlertable, !incident.muted else {
                // Withdraw what is showing but remember it was announced, so
                // unmuting does not alert a second time.
                if posted[id] != nil { center.remove([id]) }
                continue
            }
            // Nothing is announced until observation is back.
            guard !incident.isUnconfirmed else { continue }
            let notification = AttentionNotification(incident)
            guard posted[id] != notification.body, !posting.contains(id) else { continue }
            posting.insert(id)
            defer { posting.remove(id) }
            let authorized = await center.authorize()
            isBlocked = !authorized
            guard authorized, open.contains(id) else { continue }
            guard (try? await center.post(notification)) != nil else { continue }
            if open.contains(id) {
                posted[id] = notification.body
            } else {
                // Cleared while the post was in flight.
                center.remove([id])
            }
        }
    }

    /// The watchdog was turned off or the CLI cannot report incidents.
    func removeAll() {
        open = []
        guard !posted.isEmpty else { return }
        center.remove(posted.keys.sorted())
        posted = [:]
    }
}

/// `UNUserNotificationCenter`, which exists only inside an application bundle:
/// a bare `swift run` binary would crash asking for it.
@MainActor
final class SystemAttentionNotificationCenter: AttentionNotificationCenter {
    static var isAvailable: Bool {
        Bundle.main.bundleURL.pathExtension == "app" && Bundle.main.bundleIdentifier != nil
    }

    func authorize() async -> Bool {
        guard Self.isAvailable else { return false }
        return (try? await UNUserNotificationCenter.current()
            .requestAuthorization(options: [.alert, .sound])) ?? false
    }

    func post(_ notification: AttentionNotification) async throws {
        guard Self.isAvailable else { return }
        let content = UNMutableNotificationContent()
        content.title = notification.title
        content.body = notification.body
        content.userInfo = notification.userInfo
        content.sound = .default
        try await UNUserNotificationCenter.current().add(
            UNNotificationRequest(identifier: notification.identifier, content: content, trigger: nil)
        )
    }

    func remove(_ identifiers: [String]) {
        guard Self.isAvailable else { return }
        let center = UNUserNotificationCenter.current()
        center.removePendingNotificationRequests(withIdentifiers: identifiers)
        center.removeDeliveredNotifications(withIdentifiers: identifiers)
    }
}
