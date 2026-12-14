import Foundation

/// One alert still sitting in Notification Center.
public struct DeliveredAlert: Equatable, Sendable {
    public let identifier: String
    /// The incident the alert names, when the extension could open it.
    public let incidentID: String?

    public init(identifier: String, incidentID: String?) {
        self.identifier = identifier
        self.incidentID = incidentID
    }

    /// The incident this alert is about. An incident alert the extension could
    /// not open still has its incident id as its identifier, because the Mac
    /// uses it as the APNs collapse id.
    var incident: String? {
        incidentID ?? (identifier.hasPrefix("inc_") ? identifier : nil)
    }

    /// The identifiers of the incident alerts whose incident is no longer
    /// open. Alerts that are not about an incident are never touched.
    ///
    /// `delivered` must have been read *before* `openIncidentIDs` was fetched:
    /// then an alert arriving in between cannot be mistaken for a resolved one.
    public static func stale(_ delivered: [DeliveredAlert], openIncidentIDs: Set<String>) -> [String] {
        delivered.compactMap { alert in
            guard let incident = alert.incident, !openIncidentIDs.contains(incident) else { return nil }
            return alert.identifier
        }
    }
}

/// Notification Center, as far as the kit needs it. The app implements it over
/// `UNUserNotificationCenter`; tests use a fake.
public protocol DeliveredAlertCenter: Sendable {
    func deliveredAlerts() async -> [DeliveredAlert]
    func removeDeliveredAlerts(identifiers: [String]) async
}
