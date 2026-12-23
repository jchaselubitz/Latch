import Foundation

/// One alert still sitting in Notification Center.
public struct DeliveredAlert: Equatable, Sendable {
    public let identifier: String
    /// The incident the alert names, when the extension could open it.
    public let incidentID: String?
    /// The Mac that sent the alert, when the extension could tell.
    public let macPublicKey: String?

    public init(identifier: String, incidentID: String?, macPublicKey: String? = nil) {
        self.identifier = identifier
        self.incidentID = incidentID
        self.macPublicKey = macPublicKey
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
    ///
    /// `macPublicKey` is the Mac those incidents are from. Its list says
    /// nothing about another Mac's alerts, so those stay, and with
    /// `hasOtherMacs` so do alerts that could not be traced to any.
    public static func stale(
        _ delivered: [DeliveredAlert],
        openIncidentIDs: Set<String>,
        macPublicKey: String? = nil,
        hasOtherMacs: Bool = false
    ) -> [String] {
        delivered.compactMap { alert in
            if let sender = alert.macPublicKey {
                guard macPublicKey == nil || sender == macPublicKey else { return nil }
            } else if hasOtherMacs {
                return nil
            }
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
