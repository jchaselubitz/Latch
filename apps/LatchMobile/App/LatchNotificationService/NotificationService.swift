import LatchNotificationKit
import UserNotifications

/// Opens a sealed attention alert and says which session it is about.
///
/// The control plane delivers the same generic sentence for every alert,
/// marked mutable and carrying a blob the Mac sealed to this phone's
/// notification key. This extension opens it — locally, while the phone may
/// be locked — and replaces the sentence with the session's name and what it
/// needs. Anything it cannot open is shown exactly as delivered: the generic
/// alert is always the fallback, never a blank or an error.
final class NotificationService: UNNotificationServiceExtension {
    private var contentHandler: ((UNNotificationContent) -> Void)?
    private var delivered: UNNotificationContent?

    override func didReceive(
        _ request: UNNotificationRequest,
        withContentHandler contentHandler: @escaping (UNNotificationContent) -> Void
    ) {
        self.contentHandler = contentHandler
        delivered = request.content
        finish(with: Self.rewrite(request.content) ?? request.content)
    }

    /// Out of time before finishing: show the alert as delivered.
    override func serviceExtensionTimeWillExpire() {
        if let delivered { finish(with: delivered) }
    }

    private func finish(with content: UNNotificationContent) {
        guard let contentHandler else { return }
        self.contentHandler = nil
        contentHandler(content)
    }

    private static func rewrite(_ content: UNNotificationContent) -> UNNotificationContent? {
        guard let fields = AttentionNotification.sealedFields(in: content.userInfo),
              let (payload, macPublicKey) = AttentionPayload.open(
                  sealedHex: fields.sealed,
                  eventID: fields.eventID,
                  candidates: NotificationKeyRing.keychain(accessGroup: accessGroup).candidates()
              ),
              let mutable = content.mutableCopy() as? UNMutableNotificationContent
        else { return nil }
        var userInfo = mutable.userInfo
        // The blob has served its purpose; what the app needs is the session.
        userInfo.removeValue(forKey: "latch")
        if let macPublicKey { userInfo[AttentionNotification.macPublicKeyKey] = macPublicKey }
        if payload.isExpired(now: UInt64(Date().timeIntervalSince1970)) {
            // Stale: whatever it was about has likely been answered. An
            // extension cannot withhold an alert, so it says nothing about
            // the session, makes no sound and opens nothing in particular.
            mutable.body = AttentionNotification.expiredBody
            mutable.sound = nil
            mutable.interruptionLevel = .passive
            mutable.userInfo = userInfo
            return mutable
        }
        let notification = AttentionNotification(payload)
        mutable.title = notification.title
        mutable.body = notification.body
        mutable.threadIdentifier = notification.threadIdentifier
        userInfo[AttentionNotification.sessionIDKey] = notification.sessionID
        if let incidentID = notification.incidentID {
            userInfo[AttentionNotification.incidentIDKey] = incidentID
        }
        mutable.userInfo = userInfo
        return mutable
    }

    private static var accessGroup: String? {
        Bundle.main.object(forInfoDictionaryKey: "LatchKeychainAccessGroup") as? String
    }
}
