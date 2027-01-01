import Foundation
import LatchRemoteLinkCore

/// The fixed sentences the phone says about an incident.
///
/// An incident carries codes only, so every word here is chosen by this build.
/// The wording matches `latch attention` so the two inboxes read alike, and a
/// code this build does not know reads as generic.
public enum AttentionText {
    public static func reason(_ code: AttentionSummaryCode) -> String {
        switch code {
        case .waitingForDirectoryTrust: "Waiting for directory trust"
        case .waitingForPermission: "Waiting for permission"
        case .waitingForChoice: "Waiting for a choice"
        case .waitingForConfirmation: "Waiting for confirmation"
        case .waitingForAnswer: "Waiting for an answer"
        case .waitingForPlanApproval: "Waiting for plan approval"
        case .waitingForInformation: "Waiting for information"
        case .signInRequired: "Sign-in required"
        case .connectionRetrying: "Connection problem, retrying"
        case .connectionRetriesExhausted: "Connection retries exhausted"
        case .rateLimitWaiting: "Rate limited, waiting"
        case .rateLimitActionRequired: "Rate limit needs action"
        case .agentExitedUnexpectedly: "Agent exited unexpectedly"
        case .agentReturnedToShell: "Agent returned to the shell"
        case .possiblyStalled: "Possibly stalled"
        case .unknown: "Needs attention"
        }
    }

    /// What to do next, as far as this phone's grant reaches. A phone that
    /// may not take the terminal or reply is pointed at the Mac instead.
    public static func suggestion(
        _ action: AttentionSuggestedAction,
        permission: DevicePermission?
    ) -> String {
        switch action {
        case .openTerminal:
            permission?.permits(.control) == true ? "Open terminal" : "Use the terminal on your Mac"
        case .openConversation:
            permission?.permits(.interact) == true ? "Open conversation" : "Reply on your Mac"
        case .wait: "Wait"
        case .signIn: "Sign in"
        case .unknown: "Check the session"
        }
    }

    public static func category(_ category: AttentionCategory) -> String {
        switch category {
        case .needsInput: "Needs input"
        case .signInRequired: "Sign-in required"
        case .connectionProblem: "Connection problems"
        case .rateLimited: "Rate limits"
        case .agentStopped: "Agent stopped"
        case .possiblyStalled: "Possibly stalled"
        case .unknown: "Other"
        }
    }

    /// Warnings about the watchdog itself, worded like the desktop inbox. A
    /// Mac that sends no health says nothing. Counts only, no session text.
    public static func healthWarnings(_ health: AttentionHealth?) -> [String] {
        guard let health else { return [] }
        var lines: [String] = []
        if !health.ownerRunning {
            lines.append("No Latch watchdog is running on your Mac: these incidents are as last recorded and new blockers are not being detected.")
        }
        if health.refusedOpen > 0 {
            let noun = health.refusedOpen == 1 ? "blocker was" : "blockers were"
            lines.append("\(health.refusedOpen) \(noun) not recorded: the limit of \(health.openLimit) open incidents was reached.")
        }
        return lines
    }

    /// The categories Settings offers a switch for.
    public static let switchableCategories: [AttentionCategory] = [
        .needsInput, .signInRequired, .connectionProblem, .rateLimited, .agentStopped, .possiblyStalled
    ]

    /// RFC 3339 UTC as the contract writes it, with or without a fraction.
    public static func date(_ timestamp: AttentionTimestamp) -> Date? {
        ContractDate.parse(timestamp)
    }

    /// How long ago `timestamp` was, at the precision a person reads at a
    /// glance. Nil when it cannot be read.
    public static func duration(since timestamp: AttentionTimestamp, now: Date = Date()) -> String? {
        guard let start = date(timestamp) else { return nil }
        let seconds = max(0, Int(now.timeIntervalSince(start)))
        if seconds < 60 { return "<1 min" }
        if seconds < 3600 { return "\(seconds / 60) min" }
        if seconds < 86_400 { return "\(seconds / 3600) h" }
        return "\(seconds / 86_400) d"
    }
}

public extension AttentionIncident {
    var reasonText: String { AttentionText.reason(summaryCode) }

    /// Anything beyond "open": that observation was lost, that someone is
    /// looking, that alerts are muted. Nil for a plain open incident.
    var statusText: String? {
        var parts: [String] = []
        if status == .resolved { parts.append("Cleared") }
        if observation == .unknown, status == .open { parts.append("Status unknown") }
        if acknowledgements.contains(where: { $0.actorKind == .person }) {
            parts.append("Acknowledged")
        } else if !acknowledgements.isEmpty {
            parts.append("An assistant is looking")
        }
        if muted { parts.append("Muted") }
        return parts.isEmpty ? nil : parts.joined(separator: " · ")
    }

    /// "Waiting for directory trust · 3 min · Open terminal".
    func statusLine(permission: DevicePermission?, now: Date = Date()) -> String {
        [
            reasonText,
            AttentionText.duration(since: openedAt, now: now),
            observation == .unknown ? "Status unknown" : AttentionText.suggestion(suggestedAction, permission: permission)
        ].compactMap { $0 }.joined(separator: " · ")
    }

    /// Most urgent first. `waiting` is status only, so it sorts last.
    private var urgencyRank: Int {
        switch urgency {
        case .actionRequired: 0
        case .advisory: 1
        case .waiting: 2
        }
    }

    /// Inbox order: urgency, then the longest-standing first.
    static func inboxOrder(_ lhs: AttentionIncident, _ rhs: AttentionIncident) -> Bool {
        if lhs.urgencyRank != rhs.urgencyRank { return lhs.urgencyRank < rhs.urgencyRank }
        if lhs.openedAt != rhs.openedAt { return lhs.openedAt < rhs.openedAt }
        return lhs.incidentId < rhs.incidentId
    }
}

public extension AttentionSessionSummary {
    /// The row line when only the session list has spoken: it has no
    /// suggested action to offer.
    func statusLine(now: Date = Date()) -> String {
        [AttentionText.reason(summaryCode), AttentionText.duration(since: since, now: now)]
            .compactMap { $0 }
            .joined(separator: " · ")
    }
}

/// The card a chat shows for a prompt it cannot show: an open incident on a
/// session whose conversation holds no Hub request. A terminal dialog, a
/// sign-in screen or a crash is only visible in the terminal.
public struct AttentionChatCard: Equatable, Sendable {
    /// What this device can do about it.
    public enum Action: Equatable, Sendable {
        /// Attaching takes the running session's terminal from the Mac.
        case takeTerminal(enabled: Bool)
        /// Nothing is running, so opening the terminal detaches nothing.
        case viewTerminal(enabled: Bool)
        /// This device may not open a terminal, or the Mac offers none.
        case useMac
    }

    public let incidentID: String
    public let title: String
    /// What is known about how current the incident is. Nil when it is live.
    public let note: String?
    public let action: Action

    public static let takeTerminalTitle = "Take terminal"
    public static let takeTerminalWarning = "Detaches it from your Mac."
    public static let viewTerminalTitle = "View terminal"
    public static let useMacText = "Use the terminal on your Mac"
}

public extension AppModel {
    /// The one card for a session's chat, or nil. `hubRequestPending` is nil
    /// until the conversation has reported its state: showing a card before
    /// then could repeat a request the chat is about to draw.
    func attentionChatCard(for session: SessionSummary, hubRequestPending: Bool?) -> AttentionChatCard? {
        guard advertisesAttention, hubRequestPending == false,
              let incident = incident(forSession: session.id)
        else { return nil }
        // The routing surface keeps what the Mac last offered while the link
        // recovers, so a control device is not sent to the Mac over a blip.
        let action: AttentionChatCard.Action = if !routingSurface.terminal {
            .useMac
        } else if session.isRunning {
            .takeTerminal(enabled: linkState.isUsable)
        } else {
            .viewTerminal(enabled: linkState.isUsable)
        }
        let note: String? = if attentionStale {
            "From before the connection dropped."
        } else if incident.observation == .unknown {
            "Status unknown"
        } else {
            nil
        }
        return AttentionChatCard(
            incidentID: incident.incidentId, title: incident.reasonText, note: note, action: action
        )
    }
}

/// What the app says after an alert or inbox row was opened and the fresh
/// state did not simply match it.
public struct AttentionNotice: Equatable, Identifiable, Sendable {
    public enum Kind: Equatable, Sendable {
        /// The incident resolved before it was opened.
        case cleared
        /// The incident could not be checked, so nothing is claimed about it.
        case unverified
        /// The Mac is not reachable yet; the request is still waiting.
        case waitingForMac
        /// The Mac no longer has the session.
        case sessionGone
        /// This phone's pairing no longer reaches the Mac.
        case accessRevoked
    }

    public let kind: Kind
    public let sessionID: String

    public init(kind: Kind, sessionID: String) {
        self.kind = kind
        self.sessionID = sessionID
    }

    public var id: String { "\(kind)-\(sessionID)" }

    /// Whether this is a brief note over a screen, rather than the reason no
    /// screen opened.
    public var isBrief: Bool {
        switch kind {
        case .cleared, .unverified, .waitingForMac: true
        case .sessionGone, .accessRevoked: false
        }
    }

    public var title: String {
        switch kind {
        case .cleared: "Cleared"
        case .unverified: "Couldn’t check this alert"
        case .waitingForMac: "Waiting for your Mac"
        case .sessionGone: "Session unavailable"
        case .accessRevoked: "Access removed"
        }
    }

    public var message: String {
        switch kind {
        case .cleared: "This no longer needs you."
        case .unverified: "It may already have been handled."
        case .waitingForMac: "The session opens once your Mac is reachable."
        case .sessionGone:
            "Your Mac no longer has this session. It may have ended and been removed."
        case .accessRevoked:
            "This phone no longer has access to that Mac, so the session can’t be opened. Pair again to restore it."
        }
    }
}
