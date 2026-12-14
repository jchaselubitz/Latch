import Foundation

// The `schemas/attention/v1` documents the CLI prints, and the fixed sentences
// Desktop shows for their codes.
//
// Readers are tolerant: codes stay strings, so a value from a newer CLI reads
// as a generic "Needs attention" instead of failing the whole document.

struct AttentionIncident: Decodable, Equatable, Identifiable, Sendable {
    struct Acknowledgement: Decodable, Equatable, Sendable {
        let actorKind: String
        let actorRef: String
        let at: String
        var note: String?
    }

    let incidentId: String
    let sessionRef: String
    let category: String
    let urgency: String
    let status: String
    let observation: String
    let openedAt: String
    let summaryCode: String
    let suggestedAction: String
    var acknowledgements: [Acknowledgement]
    var muted: Bool
    var coverage: String
    var resolvedAt: String?
    var resolution: String?
    var retryAt: String?

    var id: String { incidentId }
    var isOpen: Bool { status == "open" }
    /// Observation was lost, so the incident is neither confirmed nor cleared.
    var isUnconfirmed: Bool { observation != "live" }
    /// `waiting` is status only, and an unrecognised urgency never notifies.
    var isAlertable: Bool { urgency == "action_required" || urgency == "advisory" }
}

struct AttentionSessionCoverage: Decodable, Equatable, Sendable {
    let sessionRef: String
    let coverage: String
    var reason: String?
}

struct AttentionCapacity: Decodable, Equatable, Sendable {
    let watched: Int
    let limit: Int
    let dropped: Int
}

/// Whether the list is current and complete. Older CLIs leave it out.
struct AttentionHealth: Decodable, Equatable, Sendable {
    /// False when no watchdog owner runs: the incidents are as last recorded.
    let ownerRunning: Bool
    /// Incidents not opened because the open-incident limit was reached.
    let refusedOpen: Int
    let openLimit: Int
}

struct AttentionList: Decodable, Equatable, Sendable {
    let incidents: [AttentionIncident]
    let asOf: String
    let coverage: [AttentionSessionCoverage]
    let capacity: AttentionCapacity
    var health: AttentionHealth? = nil
}

struct AttentionPreferences: Codable, Equatable, Sendable {
    struct Stall: Codable, Equatable, Sendable {
        var enabled: Bool
        var afterSeconds: Int
    }

    struct ExplicitWatch: Codable, Equatable, Sendable {
        let sessionRef: String
        let agent: String
    }

    var schema = "latch.attention.preferences/1"
    var protocolVersion = 1
    var mutedCategories: [String]
    var mutedSessions: [String]
    var stall: Stall
    var explicitWatches: [ExplicitWatch]
}

/// `latch attention show --json`.
struct AttentionIncidentReport: Decodable, Sendable {
    let incident: AttentionIncident
}

/// One line of `latch attention watch --json`.
enum AttentionWatchRecord: Equatable {
    case event(incidentID: String, cursor: String)
    /// The cursor could no longer be served: replace local state.
    case gap(AttentionList)
    case failure(code: String)

    private struct Header: Decodable {
        let schema: String
    }

    private struct Event: Decodable {
        let incidentId: String
        let cursor: String
    }

    private struct Gap: Decodable {
        let gap: Bool
        let snapshot: AttentionList?
    }

    /// `nil` for a line this version does not know; it is skipped.
    static func parse(_ line: String) -> AttentionWatchRecord? {
        let data = Data(line.utf8)
        let decoder = JSONDecoder()
        guard let header = try? decoder.decode(Header.self, from: data) else { return nil }
        switch header.schema {
        case "latch.attention.event/1":
            guard let event = try? decoder.decode(Event.self, from: data) else { return nil }
            return .event(incidentID: event.incidentId, cursor: event.cursor)
        case "latch.attention.snapshot/1":
            guard let gap = try? decoder.decode(Gap.self, from: data),
                  gap.gap, let snapshot = gap.snapshot else { return nil }
            return .gap(snapshot)
        case "latch.attention.error/1":
            guard let report = try? decoder.decode(AttentionErrorReport.self, from: data) else { return nil }
            return .failure(code: report.error.code)
        default:
            return nil
        }
    }
}

struct AttentionErrorReport: Decodable, Sendable {
    struct Body: Decodable, Sendable {
        let code: String
        let message: String
    }

    let error: Body
}

/// A failed `latch attention` command, with the CLI's stable code.
struct AttentionCommandError: LocalizedError, Equatable {
    let code: String
    let message: String

    var errorDescription: String? { message }
}

enum AttentionText {
    static let categories = [
        "needs_input", "sign_in_required", "connection_problem",
        "rate_limited", "agent_stopped", "possibly_stalled",
    ]

    static func categoryTitle(_ code: String) -> String {
        switch code {
        case "needs_input": return "Needs your input"
        case "sign_in_required": return "Sign-in required"
        case "connection_problem": return "Connection problems"
        case "rate_limited": return "Rate limits"
        case "agent_stopped": return "Agent stopped unexpectedly"
        case "possibly_stalled": return "Possibly stalled"
        default: return "Needs attention"
        }
    }

    static func summary(_ code: String) -> String {
        switch code {
        case "waiting_for_directory_trust": return "Waiting for directory trust"
        case "waiting_for_permission": return "Waiting for permission"
        case "waiting_for_choice": return "Waiting for a choice"
        case "waiting_for_confirmation": return "Waiting for confirmation"
        case "waiting_for_answer": return "Waiting for an answer"
        case "waiting_for_plan_approval": return "Waiting for plan approval"
        case "waiting_for_information": return "Waiting for information"
        case "sign_in_required": return "Sign-in required"
        case "connection_retrying": return "Connection problem, retrying"
        case "connection_retries_exhausted": return "Connection retries exhausted"
        case "rate_limit_waiting": return "Rate limited, waiting"
        case "rate_limit_action_required": return "Rate limit needs action"
        case "agent_exited_unexpectedly": return "Agent exited unexpectedly"
        case "agent_returned_to_shell": return "Agent returned to the shell"
        case "possibly_stalled": return "Possibly stalled"
        default: return "Needs attention"
        }
    }

    static func action(_ code: String) -> String {
        switch code {
        case "open_terminal": return "Open terminal"
        case "open_conversation": return "Open conversation"
        case "wait": return "Wait"
        case "sign_in": return "Sign in"
        default: return "Check the session"
        }
    }

    static func resolution(_ code: String?) -> String {
        switch code {
        case "answered": return "It was answered."
        case "resumed": return "Work resumed."
        case "superseded": return "A newer state replaced it."
        case "session_exited": return "The session ended."
        case "expired": return "It expired."
        default: return "It is no longer waiting."
        }
    }

    static func coverageReason(_ code: String?) -> String {
        switch code {
        case "capacity": return "the watch limit was reached"
        case "no_owner": return "no Latch gateway is running"
        case "observation_lost": return "observation was lost"
        case "unsupported_agent": return "the agent is not supported"
        case "unsupported_version": return "the agent version is not supported"
        case "unsupported_language": return "the agent's language is not supported"
        case "screen_only": return "only the screen can be read"
        default: return "coverage is limited"
        }
    }

    static func acknowledgement(_ ack: AttentionIncident.Acknowledgement) -> String {
        let who = ack.actorKind == "agent" ? "an assistant (\(ack.actorRef))" : "a person (\(ack.actorRef))"
        let note: String
        switch ack.note {
        case "investigating": note = ", investigating"
        case "will_handle": note = ", will handle it"
        case "waiting_on_someone": note = ", waiting on someone"
        case "deferred": note = ", deferred"
        default: note = ""
        }
        return "Acknowledged by \(who)\(note)"
    }

    /// "45 s", "3 min", "2 h", "5 d".
    static func elapsed(seconds: Int) -> String {
        switch max(0, seconds) {
        case 0..<60: return "\(max(0, seconds)) s"
        case 60..<3600: return "\(seconds / 60) min"
        case 3600..<86_400: return "\(seconds / 3600) h"
        default: return "\(seconds / 86_400) d"
        }
    }

    static func date(_ timestamp: String) -> Date? {
        let formatter = ISO8601DateFormatter()
        formatter.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        return formatter.date(from: timestamp) ?? ISO8601DateFormatter().date(from: timestamp)
    }

    static func duration(of incident: AttentionIncident, now: Date) -> String {
        guard let opened = date(incident.openedAt) else { return "" }
        let end = incident.resolvedAt.flatMap(date) ?? now
        return elapsed(seconds: Int(end.timeIntervalSince(opened)))
    }

    /// "Waiting for directory trust · 3 min · Open terminal". A muted incident
    /// keeps its status; an unconfirmed one offers no action it cannot vouch for.
    static func statusLine(_ incident: AttentionIncident, now: Date) -> String {
        var parts = [summary(incident.summaryCode), duration(of: incident, now: now)]
        parts.append(incident.isUnconfirmed ? "Status unknown" : action(incident.suggestedAction))
        if incident.muted { parts.append("Muted") }
        return parts.filter { !$0.isEmpty }.joined(separator: " · ")
    }
}
