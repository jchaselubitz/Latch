import Foundation

/// Where a notification click or a `latch://` link leads.
struct AttentionTarget: Equatable, Sendable {
    let sessionID: String
    var incidentID: String?

    init(sessionID: String, incidentID: String? = nil) {
        self.sessionID = sessionID
        self.incidentID = incidentID
    }

    /// `latch://sessions/<id>`. Anything else is ignored.
    init?(url: URL) {
        guard url.scheme?.lowercased() == "latch", url.host?.lowercased() == "sessions",
              url.pathComponents.count == 2,
              Self.isSessionID(url.pathComponents[1]) else { return nil }
        self.init(sessionID: url.pathComponents[1])
    }

    init?(userInfo: [AnyHashable: Any]) {
        guard let session = userInfo[AttentionNotification.sessionKey] as? String,
              Self.isSessionID(session) else { return nil }
        self.init(sessionID: session, incidentID: userInfo[AttentionNotification.incidentKey] as? String)
    }

    static func isSessionID(_ value: String) -> Bool {
        guard value.hasPrefix("ses_") else { return false }
        let rest = value.dropFirst(4)
        return (1...64).contains(rest.count) && rest.allSatisfy { $0.isASCII && ($0.isLetter || $0.isNumber) }
    }
}

/// What the user is told when a click cannot simply show the blocker.
struct AttentionNotice: Equatable {
    enum Kind: Equatable {
        case cleared
        case unavailable
    }

    let kind: Kind
    let message: String
}

/// Delivers links and notification clicks that arrive before the app's window
/// is ready to act on them.
@MainActor
final class AttentionRouter {
    static let shared = AttentionRouter()

    private var pending: AttentionTarget?
    var handler: ((AttentionTarget) -> Void)? {
        didSet {
            guard let handler, let target = pending else { return }
            pending = nil
            handler(target)
        }
    }

    func route(_ target: AttentionTarget) {
        if let handler { handler(target) } else { pending = target }
    }
}

extension SessionStore {
    /// The one selection path for the inbox, notification clicks and links.
    /// It never opens a terminal.
    func reveal(_ sessionID: String) {
        showsAttentionInbox = false
        filter = .all
        search = ""
        selection = [sessionID]
    }

    /// Refreshes first, then selects the session, and says what changed when
    /// the blocker or the session is no longer there.
    func navigate(to target: AttentionTarget, attention: AttentionStore) async {
        attentionNotice = nil
        await attention.waitForCLI()
        let sessionsCurrent = await refreshNow()
        let attentionCurrent = await attention.refresh()

        let exists = sessions.contains { $0.id == target.sessionID }
        if exists {
            reveal(target.sessionID)
        }

        var cleared: String?
        if let incidentID = target.incidentID, attentionCurrent {
            do {
                if let incident = try await attention.incident(incidentID) {
                    if !incident.isOpen {
                        cleared = "“\(AttentionText.summary(incident.summaryCode))” has cleared. "
                            + AttentionText.resolution(incident.resolution)
                    }
                } else {
                    cleared = "That alert has cleared and is no longer on record."
                }
            } catch {
                attentionNotice = AttentionNotice(
                    kind: .unavailable,
                    message: "Latch could not check whether this alert is still open: \(error.localizedDescription)"
                )
                return
            }
        }

        if !sessionsCurrent {
            attentionNotice = AttentionNotice(
                kind: .unavailable,
                message: "Latch could not refresh the session list, so what you see may be out of date."
            )
        } else if !exists {
            let reason = "That session is no longer in Latch. It was removed or pruned."
            attentionNotice = AttentionNotice(
                kind: .unavailable,
                message: cleared.map { "\($0) \(reason)" } ?? reason
            )
        } else if let cleared {
            attentionNotice = AttentionNotice(kind: .cleared, message: cleared)
        } else if sessions.first(where: { $0.id == target.sessionID })?.state == .lost {
            attentionNotice = AttentionNotice(
                kind: .unavailable,
                message: "Latch lost contact with this session, so it cannot be opened."
            )
        } else if target.incidentID != nil && !attentionCurrent {
            attentionNotice = AttentionNotice(
                kind: .unavailable,
                message: "Latch could not check whether this alert is still open."
            )
        }
    }
}
