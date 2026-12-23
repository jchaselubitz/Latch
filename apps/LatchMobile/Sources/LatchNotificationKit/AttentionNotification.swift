import Foundation

/// The words and routing for one attention alert.
///
/// Shared by the notification service extension, which rewrites the generic
/// alert with it, and the app, which reads the session id back when the
/// alert is tapped. Kept free of UserNotifications so it is testable on any
/// platform.
public struct AttentionNotification: Equatable, Sendable {
    /// `userInfo` key carrying the session id a tap opens.
    public static let sessionIDKey = "latchSessionID"
    /// `userInfo` key carrying the incident id of an incident alert, so the
    /// app can check the incident's current state when the alert is opened.
    public static let incidentIDKey = "latchIncidentID"
    /// `userInfo` key carrying the public key of the Mac that sent the alert,
    /// known from which of this phone's notification keys opened it.
    public static let macPublicKeyKey = "latchMacPublicKey"
    /// What an alert that arrives past its expiry says instead of naming the
    /// session: it has most likely been dealt with already.
    public static let expiredBody = "An earlier alert has expired. Open Latch to check."
    /// The category the control plane sets on sealed alerts.
    public static let category = "LATCH_ATTENTION"

    public let title: String
    public let body: String
    /// Groups a session's alerts together in Notification Center.
    public let threadIdentifier: String
    public let sessionID: String
    /// The incident an incident alert is about.
    public let incidentID: String?

    public init(_ payload: AttentionPayload) {
        let title = payload.title?.trimmingCharacters(in: .whitespacesAndNewlines)
        self.title = (title?.isEmpty == false ? title : nil) ?? payload.name
        if let category = payload.category {
            body = Self.body(forCategory: category)
        } else {
            body = Self.body(for: payload)
        }
        threadIdentifier = "latch-session-\(payload.sessionID)"
        sessionID = payload.sessionID
        incidentID = payload.incidentID
    }

    /// Generic wording for an incident category: what kind of blocker, never
    /// what the screen said.
    public static func body(forCategory category: String) -> String {
        return switch category {
        case "needs_input": "Needs your input"
        case "sign_in_required": "Sign-in required"
        case "connection_problem": "Connection problem"
        case "rate_limited": "Rate limited"
        case "agent_stopped": "Agent stopped"
        case "possibly_stalled": "May be stalled"
        default: "Needs attention"
        }
    }

    private static func body(for payload: AttentionPayload) -> String {
        switch payload.kind {
        case .approval:
            return switch payload.requestKind {
            case "app_access": payload.appName.map { "Wants to use \($0)" } ?? "App access requested"
            case "plan_approval": "Plan ready for approval"
            case "command": "Command approval requested"
            case "file_change": "File change approval requested"
            case "network": "Network access requested"
            case "browser": "Browser access requested"
            case "permissions": "Additional permissions requested"
            case "question": "Has a question"
            case "elicitation_form": "Information requested"
            case "elicitation_url": "Action requested"
            case "mcp_tool": "Tool approval requested"
            case "sign_in": "Sign-in requested"
            default: "Needs your input"
            }
        case .completion:
            // A turn that ends with background work still running has not
            // finished all of its work.
            return switch payload.backgroundTasks ?? 0 {
            case 0: "Finished working"
            case 1: "Turn finished · 1 background task still running"
            case let count: "Turn finished · \(count) background tasks still running"
            }
        }
    }

    /// Where the extension finds the sealed blob and its event id in a
    /// remote notification's `userInfo`: `{"latch": {"e": ..., "c": ...}}`.
    public static func sealedFields(in userInfo: [AnyHashable: Any]) -> (eventID: String, sealed: String)? {
        guard let latch = userInfo["latch"] as? [String: Any],
              let eventID = latch["e"] as? String,
              let sealed = latch["c"] as? String,
              eventID.count == 32,
              eventID.allSatisfy(\.isHexDigit)
        else { return nil }
        return (eventID, sealed)
    }

    /// The session a delivered alert should open, if the extension named one.
    public static func sessionID(in userInfo: [AnyHashable: Any]) -> String? {
        userInfo[sessionIDKey] as? String
    }

    /// The incident a delivered alert is about, if the extension named one.
    public static func incidentID(in userInfo: [AnyHashable: Any]) -> String? {
        userInfo[incidentIDKey] as? String
    }

    /// The Mac a delivered alert came from, if the extension could tell.
    public static func macPublicKey(in userInfo: [AnyHashable: Any]) -> String? {
        userInfo[macPublicKeyKey] as? String
    }
}
